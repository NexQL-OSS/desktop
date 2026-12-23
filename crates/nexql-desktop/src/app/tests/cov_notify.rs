//! LISTEN and NOTIFY through the Notifications tab, against a real server.

use super::cov_health::{Side, pg_url};
use super::*;

use crate::notifications::Entry;
use crate::palette::PaletteAction;

/// The app on the test server, in READ mode, on the Notifications tab.
fn listening_app(
    cx: &mut TestAppContext,
    url: &str,
    extra: &str,
) -> (tempfile::TempDir, App, VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let config =
        format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n{extra}");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| app.live().is_some());
    app.update_in(&mut cx, |app, window, cx| {
        app.set_access_mode(AccessMode::Read, cx);
        app.perform_action(PaletteAction::OpenNotifications, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.dba.tab, DbaTab::Notifications);
    });
    (dir, app, cx)
}

fn type_into(
    cx: &mut VisualTestContext,
    app: &App,
    input: impl Fn(&NexqlDesktopApp) -> Entity<gpui_kit::component::input::InputState>,
    text: &str,
) {
    app.update_in(cx, |app, window, cx| {
        input(app).update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        });
        if input(app) == app.ws.dba.notify.filter_input {
            app.ws.dba.notify.filter = text.to_string();
        }
        cx.notify();
    });
    draw(cx);
}

fn subscribe(cx: &mut VisualTestContext, app: &App, channel: &str) {
    type_into(cx, app, |a| a.ws.dba.notify.channel_input.clone(), channel);
    click_control(cx, "notify-subscribe");
    wait_until(cx, app, "the subscription", |app, _| {
        app.ws.dba.notify.channels.get(channel) == Some(&true)
    });
    draw(cx);
}

fn received(cx: &VisualTestContext, app: &App) -> Vec<(String, String, i32)> {
    app.read_with(cx, |app, _| {
        let log = &app.ws.dba.notify.log;
        (0..log.len())
            .filter_map(|i| match log.get(i)? {
                Entry::Message {
                    channel,
                    payload,
                    pid,
                    ..
                } => Some((channel.clone(), payload.clone(), *pid)),
                Entry::Gap { .. } => None,
            })
            .collect()
    })
}

fn wait_for(cx: &mut VisualTestContext, app: &App, payload: &str) {
    wait_until(cx, app, payload, |app, _| {
        let log = &app.ws.dba.notify.log;
        (0..log.len())
            .any(|i| matches!(log.get(i), Some(Entry::Message { payload: p, .. }) if p == payload))
    });
    draw(cx);
}

fn gaps(cx: &VisualTestContext, app: &App) -> Vec<String> {
    app.read_with(cx, |app, _| {
        let log = &app.ws.dba.notify.log;
        (0..log.len())
            .filter_map(|i| match log.get(i)? {
                Entry::Gap { why, .. } => Some(why.clone()),
                Entry::Message { .. } => None,
            })
            .collect()
    })
}

/// The listening backend, known by the last statement it ran.
fn listener_pid(side: &Side, last: &str) -> String {
    side.value(&format!(
        "SELECT coalesce(string_agg(pid::text, ','), '') FROM pg_stat_activity \
         WHERE query = '{last}'"
    ))
}

#[gpui_kit::test]
fn notifications_from_another_session_arrive_and_can_be_filtered(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let side = Side::connect(&url);
    let (_dir, app, mut cx) = listening_app(cx, &url, "");
    subscribe(&mut cx, &app, "Cov Orders");
    app.read_with(&cx, |app, cx| {
        assert_eq!(
            app.ws.dba.notify.channel_input.read(cx).value().as_ref(),
            ""
        );
        // The person's session has nothing to do with it.
        assert!(!app.live().unwrap().session.in_transaction());
    });

    let sender = side.value("SELECT pg_backend_pid()");
    side.run("SELECT pg_notify('cov orders', 'other case')");
    side.run("SELECT pg_notify('Cov Orders', 'first order')");
    side.run("SELECT pg_notify('Cov Orders', 'second\nparcel')");
    wait_for(&mut cx, &app, "second\nparcel");
    let got = received(&cx, &app);
    assert_eq!(
        got,
        [
            (
                "Cov Orders".into(),
                "first order".into(),
                sender.parse().unwrap()
            ),
            (
                "Cov Orders".into(),
                "second\nparcel".into(),
                sender.parse().unwrap()
            ),
        ]
    );
    app.read_with(&cx, |app, _| {
        assert!(
            !app.messages.iter().any(|m| m.contains("first order")),
            "payloads are not logged"
        );
    });

    // A click on a row shows its whole payload.
    click_control(&mut cx, "notify-row-1");
    app.read_with(&cx, |app, _| assert_eq!(app.ws.dba.notify.open, Some(1)));

    type_into(
        &mut cx,
        &app,
        |a| a.ws.dba.notify.filter_input.clone(),
        "PARCEL",
    );
    app.read_with(&cx, |app, _| {
        let notify = &app.ws.dba.notify;
        assert_eq!(notify.log.shown(&notify.filter), [1]);
    });

    // A second channel, then away from the first.
    subscribe(&mut cx, &app, "cov_second");
    app.update(&mut cx, |app, _| app.unsubscribe_channel("Cov Orders"));
    side.run("SELECT pg_sleep(0.2)");
    side.run("SELECT pg_notify('Cov Orders', 'after leaving')");
    side.run("SELECT pg_notify('cov_second', 'still here')");
    wait_for(&mut cx, &app, "still here");
    assert!(!received(&cx, &app).iter().any(|m| m.1 == "after leaving"));

    click_control(&mut cx, "notify-clear");
    assert!(received(&cx, &app).is_empty());

    // Leaving the last channel closes the connection.
    let pid = listener_pid(&side, "UNLISTEN \"Cov Orders\"");
    assert!(!pid.is_empty());
    click_control(&mut cx, "notify-unsubscribe-0");
    let gone = format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {pid}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while side.value(&gone) != "0" {
        assert!(Instant::now() < deadline, "the connection closes");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui_kit::test]
fn sending_needs_write_mode_and_takes_any_text(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let (_dir, app, mut cx) = listening_app(cx, &url, "");
    let channel = "cov \"send\"";
    let payload = "it's $1; \\ DROP TABLE x";
    // Listening is allowed in READ.
    subscribe(&mut cx, &app, channel);
    type_into(
        &mut cx,
        &app,
        |a| a.ws.dba.notify.send_channel_input.clone(),
        channel,
    );
    type_into(
        &mut cx,
        &app,
        |a| a.ws.dba.notify.payload_input.clone(),
        payload,
    );
    click_control(&mut cx, "notify-send");
    app.read_with(&cx, |app, _| {
        assert!(matches!(&app.ws.dba.notify.sent, Some(Err(e)) if e.contains("WRITE")));
        assert_eq!(app.toasts.len(), 1, "the other mode is offered");
    });
    // Had it been sent, it would be here before this one.
    Side::connect(&url).run("SELECT pg_notify('cov \"send\"', 'marker')");
    wait_for(&mut cx, &app, "marker");
    assert_eq!(received(&cx, &app).len(), 1);

    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    draw(&mut cx);
    click_control(&mut cx, "notify-send");
    wait_for(&mut cx, &app, payload);
    wait_until(&mut cx, &app, "the outcome", |app, _| {
        matches!(&app.ws.dba.notify.sent, Some(Ok(_)))
    });
}

#[gpui_kit::test]
fn a_reconnect_subscribes_again_and_says_what_may_be_missed(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let side = Side::connect(&url);
    let (_dir, app, mut cx) = listening_app(cx, &url, "");
    subscribe(&mut cx, &app, "cov_again");

    // The listening connection alone is lost: it comes back by itself.
    let first = listener_pid(&side, "LISTEN \"cov_again\"");
    side.run(&format!("SELECT pg_terminate_backend({first})"));
    wait_until(&mut cx, &app, "a second listener", |app, _| {
        app.ws.dba.notify.log.len() == 1 && app.ws.dba.notify.channels["cov_again"]
    });
    assert!(gaps(&cx, &app)[0].contains("may have been missed"));
    side.run("SELECT pg_notify('cov_again', 'back')");
    wait_for(&mut cx, &app, "back");

    app.update(&mut cx, |app, cx| app.reconnect(cx));
    wait_until(&mut cx, &app, "the reconnect", |app, _| {
        app.live().is_some() && app.ws.dba.notify.channels["cov_again"]
    });
    assert!(gaps(&cx, &app).iter().any(|g| g.contains("missed")));
    side.run("SELECT pg_notify('cov_again', 'after reconnect')");
    wait_for(&mut cx, &app, "after reconnect");

    // Disconnecting on purpose ends the subscriptions.
    app.update(&mut cx, |app, cx| assert!(app.disconnect(cx)));
    app.read_with(&cx, |app, _| {
        assert!(!app.ws.dba.notify.subscribed() && app.ws.dba.notify.listener.is_none());
        assert_eq!(app.ws.dba.notify.log.len(), 0);
    });
}

#[gpui_kit::test]
fn a_listening_connection_is_not_idle(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let side = Side::connect(&url);
    let (_dir, app, mut cx) = listening_app(cx, &url, "");
    subscribe(&mut cx, &app, "cov_idle");
    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.idle_close_minutes = 1;
        app.switch_database("template1", window, cx);
    });
    wait_until(&mut cx, &app, "the other database", |app, _| {
        app.live().is_some() && app.database_name() == "template1"
    });
    let later = Instant::now() + Duration::from_secs(3600);
    app.update(&mut cx, |app, cx| app.close_idle_connections(later, cx));
    app.read_with(&cx, |app, _| assert_eq!(app.parked.len(), 1));
    // It still receives while another database is on screen.
    side.run("SELECT pg_notify('cov_idle', 'while away')");
    wait_until(&mut cx, &app, "the parked notification", |app, _| {
        app.parked.values().any(|ws| ws.dba.notify.log.len() == 1)
    });

    // Without a subscription it is closed like any other.
    app.update(&mut cx, |app, cx| {
        for ws in app.parked.values_mut() {
            ws.dba.notify.close();
        }
        app.close_idle_connections(later, cx);
    });
    app.read_with(&cx, |app, _| assert!(app.parked.is_empty()));
}

#[gpui_kit::test]
fn a_transaction_pooler_is_said_not_to_work(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let extra = "\n[profiles.local.desktop]\npooler_mode = \"transaction\"\n";
    let (_dir, app, mut cx) = listening_app(cx, &url, extra);
    type_into(
        &mut cx,
        &app,
        |a| a.ws.dba.notify.channel_input.clone(),
        "cov_pooled",
    );
    click_control(&mut cx, "notify-subscribe");
    app.read_with(&cx, |app, _| {
        let notify = &app.ws.dba.notify;
        assert!(!notify.subscribed() && notify.listener.is_none());
        // Refused here, before any connection is opened for it.
        let problem = notify.problem.as_deref().unwrap();
        assert!(
            problem.starts_with("LISTEN does not work through a transaction pooler. Connect"),
            "{problem}"
        );
    });
}

#[gpui_kit::test]
fn a_refused_connection_is_said(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let side = Side::connect(&url);
    side.run("DROP ROLE IF EXISTS cov_notify_two");
    // Enough for the editor and the explorer, none left to listen on.
    side.run("CREATE ROLE cov_notify_two LOGIN CONNECTION LIMIT 2");
    let limited = url.replace("//postgres@", "//cov_notify_two@");
    assert_ne!(limited, url, "the test URL names the postgres user");
    let (_dir, app, mut cx) = listening_app(cx, &limited, "");
    app.update(&mut cx, |app, _| {
        assert!(app.subscribe_channel("cov_limit".into()));
    });
    wait_until(&mut cx, &app, "the refusal", |app, _| {
        app.ws.dba.notify.problem.is_some()
    });
    app.read_with(&cx, |app, _| {
        let notify = &app.ws.dba.notify;
        let problem = notify.problem.as_deref().unwrap();
        assert!(problem.contains("nothing is received"), "{problem}");
        assert!(problem.contains("too many connections"), "{problem}");
        assert!(notify.listener.is_none() && notify.subscribed());
        assert!(app.live().is_some(), "the workspace keeps working");
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.disconnect(cx);
    });
    // The role goes once its sessions have ended.
    let left = "SELECT count(*) FROM pg_stat_activity WHERE usename = 'cov_notify_two'";
    let deadline = Instant::now() + Duration::from_secs(10);
    while side.value(left) != "0" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    side.run("DROP ROLE cov_notify_two");
}
