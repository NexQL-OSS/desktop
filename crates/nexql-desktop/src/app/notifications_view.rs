//! The Notifications tab: LISTEN on a connection of its own, so that the
//! person's session and its transaction are left alone, and NOTIFY through
//! `pg_notify`. The list lives in `crate::notifications`.

use crate::access::{Control as _, FollowsFocus as _, Role, spoken};
use crate::kit::zpx;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
    uniform_list,
};
use nexql_desktop_engine::{ActiveQueryRegistry, ServerEvent, quote_ident};
use nexql_policy::AccessMode;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use super::conn_workspace::WorkspaceId;
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent};
use crate::notifications::{CAP, Entry, Log, channel_problem};
use crate::profiles::{self, ConnectError, ConnectRequest};

const POOLER: &str = "LISTEN does not work through a transaction pooler. \
    Connect to the server directly, or use session pooling.";

pub(super) enum ListenCommand {
    Listen(String),
    Unlisten(String),
}

pub(super) enum NotifyEvent {
    Listening(String),
    Refused(String, String),
    Received {
        channel: String,
        payload: String,
        pid: i32,
    },
    /// The connection could not be opened.
    Failed(String),
    /// The connection was open and is gone.
    Lost(String),
    /// Notifications arrived faster than they were read.
    Skipped(u64),
    Sent(String, Result<(), String>),
}

pub(super) struct NotifyState {
    /// What was asked for, and whether the server has confirmed it.
    pub channels: BTreeMap<String, bool>,
    /// Dropping it closes the listening connection.
    pub listener: Option<mpsc::UnboundedSender<ListenCommand>>,
    /// Tells the current listener's events from an earlier one's.
    pub generation: u64,
    pub log: Log,
    pub problem: Option<String>,
    /// How the last send went.
    pub sent: Option<Result<String, String>>,
    pub channel_input: Entity<InputState>,
    pub filter_input: Entity<InputState>,
    pub send_channel_input: Entity<InputState>,
    pub payload_input: Entity<InputState>,
    pub filter: String,
    /// The entry whose whole payload is on show, counted from the first one
    /// ever listed.
    pub open: Option<usize>,
}

impl NotifyState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let channel_input = cx.new(|cx| InputState::new(window, cx).placeholder("Channel name"));
        cx.subscribe_in(&channel_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.subscribe_typed_channel(window, cx);
            }
        })
        .detach();
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter channel or payload"));
        cx.subscribe(&filter_input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.ws.dba.notify.filter = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        Self {
            channels: BTreeMap::new(),
            listener: None,
            generation: 0,
            log: Log::default(),
            problem: None,
            sent: None,
            channel_input,
            filter_input,
            send_channel_input: cx.new(|cx| InputState::new(window, cx).placeholder("Channel")),
            payload_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("Payload (optional)")),
            filter: String::new(),
            open: None,
        }
    }

    pub(super) fn subscribed(&self) -> bool {
        !self.channels.is_empty()
    }

    fn close_listener(&mut self) -> bool {
        self.generation += 1;
        self.listener.take().is_some()
    }

    fn missed(&mut self, why: impl Into<String>) {
        self.log.push(Entry::Gap {
            time: now(),
            why: why.into(),
        });
    }

    /// The connection went away: what was asked for is kept, to subscribe to
    /// again after connecting.
    pub(super) fn forget_server(&mut self) {
        if self.close_listener() {
            self.missed("Disconnected. Notifications sent until subscribed again are missed.");
        }
        self.channels.values_mut().for_each(|on| *on = false);
        self.problem = None;
        self.sent = None;
    }

    /// The person closed the connection.
    pub(super) fn close(&mut self) {
        self.close_listener();
        self.channels.clear();
        self.log.clear();
        self.open = None;
        self.problem = None;
        self.sent = None;
    }
}

fn now() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn refusal(error: ConnectError) -> String {
    match error {
        ConnectError::Failed(message) => message,
        ConnectError::UnknownHost { .. } | ConnectError::KeyPassphrase { .. } => {
            "the SSH tunnel needs your confirmation. Reconnect first.".into()
        }
    }
}

/// Owns the listening connection until the command channel is dropped or the
/// server goes away.
async fn listen(
    request: ConnectRequest,
    mut commands: mpsc::UnboundedReceiver<ListenCommand>,
    events: mpsc::UnboundedSender<UiEvent>,
    workspace: WorkspaceId,
    generation: u64,
) {
    let report = move |event| {
        let _ = events.send(UiEvent::Notify {
            workspace,
            generation,
            event,
        });
    };
    let session = match profiles::open_single(request, ActiveQueryRegistry::default()).await {
        Ok(session) => session,
        Err(error) => return report(NotifyEvent::Failed(refusal(error))),
    };
    let mut server = session.subscribe_events();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(ListenCommand::Listen(channel)) => match session.listen(&channel).await {
                    Ok(()) => report(NotifyEvent::Listening(channel)),
                    Err(e) => report(NotifyEvent::Refused(channel, e.to_string())),
                },
                Some(ListenCommand::Unlisten(channel)) => {
                    // A failure here is the connection's, which reports itself.
                    let _ = session.unlisten(&channel).await;
                }
            },
            event = server.recv() => match event {
                Ok(ServerEvent::Notification { channel, payload, process_id }) => {
                    report(NotifyEvent::Received { channel, payload, pid: process_id });
                }
                Ok(ServerEvent::Disconnected(why)) => {
                    report(NotifyEvent::Lost(why));
                    break;
                }
                Ok(ServerEvent::Notice { .. }) => {}
                Err(RecvError::Lagged(count)) => report(NotifyEvent::Skipped(count)),
                Err(RecvError::Closed) => break,
            },
        }
    }
}

impl NexqlDesktopApp {
    /// Why this connection cannot listen, if it cannot.
    fn listen_problem(&self) -> Option<&'static str> {
        match self.live() {
            None => Some("Connect to a database to subscribe."),
            Some(live) if !live.session.capabilities().supports_listen => Some(POOLER),
            Some(_) => None,
        }
    }

    pub(super) fn subscribe_typed_channel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ws.dba.notify.channel_input.clone();
        let channel = input.read(cx).value().to_string();
        if self.subscribe_channel(channel) {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(super) fn subscribe_channel(&mut self, channel: String) -> bool {
        if let Some(why) = channel_problem(&channel).or_else(|| self.listen_problem()) {
            self.ws.dba.notify.problem = Some(why.into());
            return false;
        }
        let notify = &mut self.ws.dba.notify;
        notify.problem = None;
        if notify.channels.contains_key(&channel) {
            return true;
        }
        notify.channels.insert(channel.clone(), false);
        match &notify.listener {
            Some(listener) => {
                let _ = listener.send(ListenCommand::Listen(channel));
            }
            None => self.start_listener(),
        }
        true
    }

    pub(super) fn unsubscribe_channel(&mut self, channel: &str) {
        let notify = &mut self.ws.dba.notify;
        notify.channels.remove(channel);
        notify.problem = None;
        if notify.channels.is_empty() {
            notify.close_listener();
        } else if let Some(listener) = &notify.listener {
            let _ = listener.send(ListenCommand::Unlisten(channel.to_string()));
        }
    }

    /// Opens the listening connection for every channel asked for. Called on
    /// the first subscription and again after a reconnect.
    pub(super) fn start_listener(&mut self) {
        if !self.ws.dba.notify.subscribed() {
            return;
        }
        if let Some(why) = self.listen_problem() {
            self.ws.dba.notify.problem = Some(why.into());
            return;
        }
        let Some(name) = self.ws.profile.clone() else {
            return;
        };
        let request = match self.connect_request(&name) {
            Ok(request) => request,
            Err(why) => {
                self.ws.dba.notify.problem = Some(why);
                return;
            }
        };
        let notify = &mut self.ws.dba.notify;
        notify.close_listener();
        notify.problem = None;
        let (commands, receiver) = mpsc::unbounded_channel();
        for (channel, confirmed) in &mut notify.channels {
            *confirmed = false;
            let _ = commands.send(ListenCommand::Listen(channel.clone()));
        }
        notify.listener = Some(commands);
        let generation = notify.generation;
        self.env.runtime.spawn(listen(
            request,
            receiver,
            self.events.clone(),
            self.ws.id,
            generation,
        ));
    }

    pub(super) fn on_notify_event(&mut self, generation: u64, event: NotifyEvent) {
        let notify = &mut self.ws.dba.notify;
        if let NotifyEvent::Sent(channel, result) = event {
            notify.sent = Some(match result {
                Ok(()) => Ok(format!("Sent on {}.", quote_ident(&channel))),
                Err(why) => Err(format!("Not sent: {why}")),
            });
            return;
        }
        if generation != notify.generation {
            return;
        }
        match event {
            NotifyEvent::Listening(channel) => {
                if let Some(confirmed) = notify.channels.get_mut(&channel) {
                    *confirmed = true;
                }
            }
            NotifyEvent::Refused(channel, why) => {
                notify.channels.remove(&channel);
                notify.problem = Some(format!(
                    "Could not subscribe to {}: {why}",
                    quote_ident(&channel)
                ));
                if notify.channels.is_empty() {
                    notify.close_listener();
                }
            }
            NotifyEvent::Received {
                channel,
                payload,
                pid,
            } => notify.log.push(Entry::Message {
                time: now(),
                channel,
                payload,
                pid,
            }),
            NotifyEvent::Failed(why) => {
                notify.close_listener();
                notify.problem = Some(format!(
                    "Could not open a connection to listen on, so nothing is received: {why}"
                ));
            }
            NotifyEvent::Lost(why) => {
                notify.close_listener();
                notify.missed(format!(
                    "Connection lost ({why}). Notifications may have been missed."
                ));
                // Once: a server that is still away fails it and stops here.
                self.start_listener();
            }
            NotifyEvent::Skipped(count) => notify.missed(format!(
                "{count} server messages arrived too fast to read. Notifications were missed."
            )),
            NotifyEvent::Sent(..) => {}
        }
    }

    /// Sends what is in the form. Sending changes something for others, so it
    /// needs WRITE mode.
    pub(super) fn send_notification(&mut self, cx: &mut Context<Self>) {
        let notify = &self.ws.dba.notify;
        let channel = notify.send_channel_input.read(cx).value().to_string();
        let payload = notify.payload_input.read(cx).value().to_string();
        if let Some(why) = channel_problem(&channel) {
            self.ws.dba.notify.sent = Some(Err(why.into()));
        } else if let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) {
            if self.ws.access_mode == AccessMode::Read {
                self.ws.dba.notify.sent = Some(Err("Not sent: sending needs WRITE mode.".into()));
                self.offer_mode(
                    AccessMode::Write,
                    "Sending a notification needs WRITE mode.",
                    None,
                    cx,
                );
            } else {
                self.ws.dba.notify.sent = None;
                let (events, workspace) = (self.events.clone(), self.ws.id);
                self.env.runtime.spawn(async move {
                    let result = meta
                        .notify(&channel, &payload)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = events.send(UiEvent::Notify {
                        workspace,
                        generation: 0,
                        event: NotifyEvent::Sent(channel, result),
                    });
                });
            }
        } else {
            self.ws.dba.notify.sent = Some(Err("Not connected.".into()));
        }
        cx.notify();
    }

    pub(super) fn render_notifications(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex().size_full().min_h_0().p_3().gap_2();
        if self.live().is_none() && !self.ws.dba.notify.subscribed() {
            return body.child(self.muted("Connect to a database to use LISTEN and NOTIFY."));
        }
        let pooled = self.listen_problem() == Some(POOLER);
        if pooled {
            body = body.child(self.render_notify_problem(POOLER.into()));
        }
        if let Some(problem) = &self.ws.dba.notify.problem
            && !(pooled && problem == POOLER)
        {
            body = body.child(self.render_notify_problem(problem.clone()));
        }
        body.child(self.render_subscriptions(pooled, cx))
            .child(self.render_send_form(cx))
            .child(self.render_notification_list(cx))
    }

    fn render_notify_problem(&self, text: String) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_start()
            .child(self.kit().chip("Warning", self.palette.warn))
            .child(div().flex_1().min_w_0().text_ui().child(spoken(text)))
    }

    fn render_subscriptions(&self, pooled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let notify = &self.ws.dba.notify;
        let mut chips = h_flex().gap_1().flex_wrap();
        for (i, (channel, confirmed)) in notify.channels.iter().enumerate() {
            let state = if *confirmed { "" } else { " (waiting)" };
            let name = channel.clone();
            chips = chips.child(
                self.button(
                    ("notify-unsubscribe", i),
                    format!("Unsubscribe {}{state}", quote_ident(channel)),
                    Btn::Normal,
                )
                .debug_selector(move || format!("notify-unsubscribe-{i}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.unsubscribe_channel(&name);
                    cx.notify();
                })),
            );
        }
        // A listener that gave up stays down until asked again.
        let down = notify.subscribed() && notify.listener.is_none() && self.live().is_some();
        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().w(zpx(260.)).child(
                            Input::new(&notify.channel_input)
                                .aria_label("Channel to subscribe to")
                                .disabled(pooled),
                        ),
                    )
                    .child(
                        self.button(
                            "notify-subscribe",
                            "Subscribe",
                            if pooled { Btn::Disabled } else { Btn::Primary },
                        )
                        .debug_selector(|| "notify-subscribe".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.subscribe_typed_channel(window, cx);
                        })),
                    )
                    .when(down, |row| {
                        row.child(
                            self.button("notify-retry", "Listen again", Btn::Normal)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_listener();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(chips)
            .child(self.muted(
                "Names are case-sensitive. Listening uses one more connection to the server. \
                 A transaction pooler that was not detected drops notifications without an error.",
            ))
    }

    fn render_send_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let notify = &self.ws.dba.notify;
        let form = h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(zpx(200.))
                    .child(Input::new(&notify.send_channel_input).aria_label("Channel to send on")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&notify.payload_input).aria_label("Payload")),
            )
            .child(
                self.button("notify-send", "Send", Btn::Normal)
                    .debug_selector(|| "notify-send".into())
                    .on_click(cx.listener(|this, _, _, cx| this.send_notification(cx))),
            );
        let outcome = notify.sent.as_ref().map(|sent| match sent {
            Ok(text) | Err(text) => self.muted(text.clone()),
        });
        v_flex().gap_1().child(form).children(outcome)
    }

    fn render_notification_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let notify = &self.ws.dba.notify;
        let shown = notify.log.shown(&notify.filter);
        let count = match (shown.len(), notify.log.len()) {
            (_, 0) => "No notifications yet.".to_string(),
            (shown, all) if shown == all => format!("{all} listed."),
            (shown, all) => format!("{shown} of {all} match."),
        };
        let mut list = v_flex().flex_1().min_h_0().gap_1p5().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(zpx(260.))
                        .child(Input::new(&notify.filter_input).aria_label("Filter notifications")),
                )
                .child(
                    self.button("notify-clear", "Clear", Btn::Ghost)
                        .debug_selector(|| "notify-clear".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ws.dba.notify.log.clear();
                            this.ws.dba.notify.open = None;
                            cx.notify();
                        })),
                )
                .child(self.muted(count)),
        );
        if notify.log.dropped > 0 {
            list = list.child(self.muted(format!(
                "Only the newest {CAP} are kept. {} older ones were dropped.",
                notify.log.dropped
            )));
        }
        let rows = shown.len();
        list = list.child(
            uniform_list(
                "notify-list",
                rows,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|row| shown.get(row).copied())
                        .filter_map(|index| this.render_notification(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .min_h(zpx(120.)),
        );
        let open = notify
            .open
            .and_then(|seq| seq.checked_sub(notify.log.dropped))
            .and_then(|index| notify.log.get(index));
        if let Some(Entry::Message {
            channel, payload, ..
        }) = open
        {
            let copy = payload.clone();
            list = list.child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(self.muted(format!("Payload on {}", quote_ident(channel))))
                            .child(self.button("notify-copy", "Copy", Btn::Ghost).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                        copy.clone(),
                                    ));
                                }),
                            )),
                    )
                    .child(
                        div()
                            .id("notify-payload")
                            .max_h(zpx(160.))
                            .scrolls("notify-payload")
                            .text_ui()
                            .child(payload.clone()),
                    ),
            );
        }
        list
    }

    /// One row of the list. Rows are one line high; a click shows the whole
    /// payload underneath.
    fn render_notification(
        &self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let notify = &self.ws.dba.notify;
        let seq = notify.log.dropped + index;
        let row = h_flex()
            .id(("notify-row", seq))
            .h(zpx(24.))
            .w_full()
            .gap_3()
            .items_center()
            .text_ui();
        Some(match notify.log.get(index)? {
            Entry::Message {
                time,
                channel,
                payload,
                pid,
            } => row
                .control(
                    Role::ListItem,
                    format!("{time}, {channel}, {payload}, from process {pid}"),
                )
                .aria_expanded(notify.open == Some(seq))
                .debug_selector(move || format!("notify-row-{seq}"))
                .cursor_pointer()
                .when(notify.open == Some(seq), |row| {
                    row.bg(self.ca(self.palette.accent, 0.12))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let open = &mut this.ws.dba.notify.open;
                    *open = (*open != Some(seq)).then_some(seq);
                    cx.notify();
                }))
                .child(div().w(zpx(72.)).flex_shrink_0().child(time.clone()))
                .child(
                    div()
                        .w(zpx(180.))
                        .flex_shrink_0()
                        .truncate()
                        .child(channel.clone()),
                )
                .child(
                    div()
                        .w(zpx(80.))
                        .flex_shrink_0()
                        .child(format!("pid {pid}")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(payload.replace(['\n', '\r'], " ")),
                ),
            Entry::Gap { time, why } => row
                .child(div().w(zpx(72.)).flex_shrink_0().child(time.clone()))
                .child(self.kit().chip("Missed", self.palette.warn))
                .child(div().flex_1().min_w_0().truncate().child(why.clone())),
        })
    }
}
