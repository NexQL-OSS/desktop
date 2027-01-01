//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! The assistant is driven against fake providers only: a scripted HTTP server
//! on the loopback address, and a shell script standing in for an agent CLI.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::rc::Rc;
use std::sync::Mutex;

use nexql_ai::AiProviderKind;
use nexql_ai::agent::{
    AgentEvent, AgentMessage, AgentMode, ApprovalRequest, CommandAction, Rule, ToolCall, ToolDef,
    Usage,
};
use nexql_planner::ApprovalCard;
use serde_json::{Value, json};

use super::super::ai_chat::{self, ChatEvent, ChatItem, Menu, ToolStatus};
use super::super::settings_view::SettingsPage;
use super::*;
use crate::ext::{AgentExtension, AgentHost, AgentIntent, AgentPanel, Extensions, ProposedSql};

// ----- A fake provider ------------------------------------------------------

#[derive(Clone)]
struct Canned {
    status: u16,
    content_type: &'static str,
    body: String,
    /// Sends the headers and then nothing until the client goes away.
    stall: bool,
}

fn json_reply(status: u16, body: Value) -> Canned {
    Canned {
        status,
        content_type: "application/json",
        body: body.to_string(),
        stall: false,
    }
}

fn sse(events: &[Value]) -> Canned {
    let mut body = String::new();
    for event in events {
        body.push_str(&format!("data: {event}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Canned {
        status: 200,
        content_type: "text/event-stream",
        body,
        stall: false,
    }
}

fn says(text: &str) -> Canned {
    sse(&[
        json!({"model": "fake-1", "choices": [{"delta": {"content": text}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        json!({"choices": [], "usage": {"prompt_tokens": 1000, "completion_tokens": 500}}),
    ])
}

fn calls(id: &str, name: &str, args: Value) -> Canned {
    sse(&[
        json!({"model": "fake-1", "choices": [{"delta": {"reasoning_content": "Let me see."}}]}),
        json!({"model": "fake-1", "choices": [{"delta": {"tool_calls": [{
            "index": 0, "id": id,
            "function": {"name": name, "arguments": args.to_string()},
        }]}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
    ])
}

struct Fake {
    url: String,
    replies: Arc<Mutex<VecDeque<Canned>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn start(replies: Vec<Canned>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (queue, log) = (Arc::clone(&replies), Arc::clone(&seen));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (queue, log) = (Arc::clone(&queue), Arc::clone(&log));
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let n = stream.read(&mut chunk).unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&data);
                        let Some(end) = text.find("\r\n\r\n") else {
                            continue;
                        };
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= end + 4 + length {
                            break;
                        }
                    }
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&data).into_owned());
                    let reply = queue
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| json_reply(500, json!({"error": "script ran out"})));
                    let length = if reply.stall {
                        1_000_000
                    } else {
                        reply.body.len()
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{}",
                        reply.status, reply.content_type, reply.body
                    );
                    let _ = stream.flush();
                    if reply.stall {
                        // Returns when the client closes its side.
                        while stream.read(&mut chunk).is_ok_and(|n| n > 0) {}
                    }
                });
            }
        });
        Self { url, replies, seen }
    }

    fn push(&self, reply: Canned) {
        self.replies.lock().unwrap().push_back(reply);
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

// ----- Helpers ----------------------------------------------------------------

fn start(cx: &mut TestAppContext) -> (tempfile::TempDir, App, VisualTestContext) {
    start_with(cx, "")
}

fn start_with(
    cx: &mut TestAppContext,
    config: &str,
) -> (tempfile::TempDir, App, VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1600.), gpui_kit::px(2400.)));
    app.update(&mut cx, |app, cx| {
        app.ai_drawer_open = true;
        cx.notify();
    });
    draw(&mut cx);
    (dir, app, cx)
}

fn use_provider(cx: &mut VisualTestContext, app: &App, kind: AiProviderKind, url: &str) {
    app.update(cx, |app, cx| {
        let mut ai = app.env.settings.ai.switched_to(kind);
        ai.base_url = url.to_string();
        ai.model = "fake-1".into();
        ai.api_key_env = "NEXQL_COV_AI_NO_SUCH_KEY".into();
        ai.monthly_budget_usd = app.env.settings.ai.monthly_budget_usd;
        app.env.settings.ai = ai;
        cx.notify();
    });
}

/// Does what a control does, then draws the result. The app's own controls
/// are not registered for `window.click`, so tests call their handlers.
fn act(
    cx: &mut VisualTestContext,
    app: &App,
    f: impl FnOnce(&mut NexqlDesktopApp, &mut gpui_kit::Window, &mut gpui_kit::Context<NexqlDesktopApp>),
) {
    draw(cx);
    app.update_in(cx, |app, window, cx| {
        f(app, window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    draw(cx);
}

fn send(cx: &mut VisualTestContext, app: &App, prompt: &str) {
    let prompt = prompt.to_string();
    app.update(cx, |app, cx| assert!(app.send_ai_prompt(prompt, cx)));
}

fn idle(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "the answer", |app, _| !app.ai.busy);
    draw(cx);
}

fn chat(cx: &VisualTestContext, app: &App) -> String {
    app.read_with(cx, |app, _| format!("{:?}", app.ai.items))
}

fn last_error(cx: &VisualTestContext, app: &App) -> String {
    app.read_with(cx, |app, _| {
        app.ai
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                ChatItem::Error { text } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    })
}

fn type_prompt(cx: &mut VisualTestContext, app: &App, text: &str) {
    app.update_in(cx, |app, window, cx| {
        app.ai.prompt_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
            input.insert(text.to_string(), window, cx);
        });
    });
    draw(cx);
}

fn composer(cx: &VisualTestContext, app: &App) -> String {
    app.read_with(cx, |app, cx| {
        app.ai.prompt_input.read(cx).value().to_string()
    })
}

fn waiting_call(cx: &mut VisualTestContext, app: &App) -> usize {
    wait_until(cx, app, "an approval", |app, _| {
        !app.ai.approvals.is_empty()
            && app.ai.items.iter().any(|i| {
                matches!(
                    i,
                    ChatItem::Tool {
                        status: ToolStatus::Waiting,
                        ..
                    }
                )
            })
    });
    draw(cx);
    app.read_with(cx, |app, _| {
        app.ai
            .items
            .iter()
            .position(|i| {
                matches!(
                    i,
                    ChatItem::Tool {
                        status: ToolStatus::Waiting,
                        ..
                    }
                )
            })
            .unwrap()
    })
}

/// Answers the step at `idx` as its card's buttons do.
fn approve(cx: &mut VisualTestContext, app: &App, idx: usize, decision: Decision) {
    act(cx, app, |app, _, cx| {
        let ChatItem::Tool { call_id, .. } = app.ai.items[idx].clone() else {
            panic!("{:?}", app.ai.items[idx])
        };
        app.answer_tool(&call_id, decision, cx);
    });
}

// ----- Whole turns against the fake provider --------------------------------

#[gpui_kit::test]
fn a_turn_streams_an_answer_counts_usage_and_is_saved(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(vec![says(
        "Use an index:\n\n```sql\nCREATE INDEX ON public.orders (customer_id);\n```\n",
    )]);
    use_provider(&mut cx, &app, AiProviderKind::Custom, &fake.url);
    set_sql(&mut cx, &app, "SELECT * FROM orders WHERE customer_id = 7");
    send(&mut cx, &app, "Why is this slow?");
    app.read_with(&cx, |app, _| assert!(app.ai.busy));
    // A second prompt is refused while one runs.
    app.update(&mut cx, |app, cx| {
        assert!(!app.send_ai_prompt("again".into(), cx))
    });
    draw(&mut cx);
    idle(&mut cx, &app);

    app.read_with(&cx, |app, _| {
        let ChatItem::User { text, .. } = &app.ai.items[0] else {
            panic!("{:?}", app.ai.items)
        };
        assert_eq!(text, "Why is this slow?");
        let Some(ChatItem::Assistant {
            streaming: false,
            meta: Some(meta),
            candidate_index: Some(ddl),
            ..
        }) = app.ai.items.last()
        else {
            panic!("{:?}", app.ai.items)
        };
        assert!(meta.starts_with("fake-1 · 1000 in / 500 out tok"), "{meta}");
        assert!(ddl.contains("customer_id"), "{ddl}");
        // Custom is priced like a cloud model: 1000 in and 500 out.
        assert!(
            (app.ai.spent_usd - 0.0075).abs() < 1e-9,
            "{}",
            app.ai.spent_usd
        );
        assert!((app.ai.budget.spent_usd - 0.0075).abs() < 1e-9);
        // The answer proposes an index, so it can be approved.
        let card = app.ai.pending_approval.as_ref().unwrap();
        assert!(card.sql.contains("CONCURRENTLY"), "{}", card.sql);
        assert_eq!(card.requires_mode, AccessMode::Write);
        assert_eq!(app.ai.session.as_ref().unwrap().messages.len(), 2);
    });
    let request = &fake.requests()[0];
    assert!(
        request.starts_with("POST /v1/chat/completions"),
        "{request}"
    );
    assert!(
        request.contains("customer_id = 7"),
        "the editor's SQL goes along"
    );

    // READ mode on the card, the index test and dismissing it.
    let answer = app.read_with(&cx, |app, _| app.ai.items.len() - 1);
    act(&mut cx, &app, |app, _window, cx| {
        app.approve_and_run_ai_card(cx)
    });
    app.read_with(&cx, |app, _| {
        assert!(app.ai.pending_approval.is_some());
        assert!(app.messages.last().unwrap().contains("requires Write"));
    });
    act(&mut cx, &app, |app, _window, cx| {
        let ChatItem::Assistant {
            candidate_index: Some(ddl),
            ..
        } = app.ai.items[answer].clone()
        else {
            panic!()
        };
        app.run_hypopg_what_if(ddl, cx)
    });
    assert!(
        last_error(&cx, &app).contains("Connect to PostgreSQL first"),
        "{}",
        chat(&cx, &app)
    );
    act(&mut cx, &app, |app, _window, _cx| {
        app.ai.pending_approval = None
    });
    app.read_with(&cx, |app, _| assert!(app.ai.pending_approval.is_none()));

    // The saved chat comes back from the history panel.
    let (id, count) = app.read_with(&cx, |app, _| (app.ai.chat_id.clone(), app.ai.items.len()));
    act(&mut cx, &app, |app, _window, cx| app.new_chat(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ai.items.is_empty() && app.ai.session.is_none());
        assert_ne!(app.ai.chat_id, id);
        assert_eq!(app.ai.spent_usd, 0.0);
    });
    act(&mut cx, &app, |app, _window, cx| app.open_history(cx));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.menu, Some(Menu::History));
        assert_eq!(app.ai.history.len(), 1);
        assert_eq!(app.ai.history[0].title, "Why is this slow?");
        assert_eq!(app.ai.history[0].model, "fake-1");
    });
    act(&mut cx, &app, |app, _window, cx| app.open_history(cx));
    act(&mut cx, &app, |app, _window, cx| app.load_chat(&id, cx));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.chat_id, id);
        // The error from the index test came after the save.
        assert_eq!(app.ai.items.len(), count - 1);
        assert_eq!(app.ai.menu, None);
        assert_eq!(app.ai.session.as_ref().unwrap().messages.len(), 2);
    });
    // The open chat is drawn as current, and deleting it clears the thread.
    act(&mut cx, &app, |app, _window, cx| app.open_history(cx));
    act(&mut cx, &app, |app, _window, cx| app.delete_chat(&id, cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ai.history.is_empty() && app.ai.items.is_empty());
        assert_eq!(app.ai.menu, Some(Menu::History));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.load_chat(&id, cx));
    app.read_with(&cx, |app, _| {
        assert!(app.messages.last().unwrap().contains("That chat is gone."))
    });
}

#[gpui_kit::test]
fn a_change_waits_for_the_person_and_every_answer_is_honoured(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let themes: Vec<String> = nexql_theme::builtin_themes()
        .iter()
        .map(|t| t.id.to_string())
        .collect();
    let theme = themes
        .iter()
        .find(|t| **t != app.read_with(&cx, |a, _| a.env.settings.theme.clone()))
        .unwrap()
        .clone();
    let call = |id: &str| calls(id, "set_theme", json!({"id": theme}));
    let fake = Fake::start(Vec::new());
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    app.update(&mut cx, |app, cx| app.set_ai_mode(AgentMode::Agent, cx));

    // Decline.
    fake.push(call("c1"));
    fake.push(says("Fine."));
    send(&mut cx, &app, "switch theme");
    let idx = waiting_call(&mut cx, &app);
    approve(&mut cx, &app, idx, Decision::Deny);
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_ne!(app.env.settings.theme, theme);
        assert!(app.ai.items.iter().any(|i| matches!(
            i,
            ChatItem::Tool { status: ToolStatus::Failed, name, .. } if name == "set_theme"
        )));
    });

    // Approve once.
    fake.push(call("c2"));
    fake.push(says("Done."));
    send(&mut cx, &app, "switch theme");
    let idx = waiting_call(&mut cx, &app);
    // An unknown id is ignored.
    app.update(&mut cx, |app, cx| {
        app.answer_tool("nothing", Decision::Allow, cx);
        assert_eq!(app.ai.approvals.len(), 1);
    });
    approve(&mut cx, &app, idx, Decision::Allow);
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.theme, theme);
        assert!(app.ai.approvals.is_empty());
    });

    // Always for this chat: the second call does not ask.
    fake.push(call("c3"));
    fake.push(call("c4"));
    fake.push(says("Done twice."));
    send(&mut cx, &app, "switch theme");
    let idx = waiting_call(&mut cx, &app);
    approve(&mut cx, &app, idx, Decision::AllowSession);
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("Done twice."));

    // Leaving Agent mode declines what waits.
    app.update(&mut cx, |app, cx| {
        app.new_chat(cx);
        app.set_ai_mode(AgentMode::Agent, cx);
    });
    fake.push(call("c5"));
    fake.push(says("Stopped short."));
    send(&mut cx, &app, "switch theme");
    waiting_call(&mut cx, &app);
    act(&mut cx, &app, |app, _window, _cx| {
        app.ai.menu = Some(Menu::Mode)
    });
    act(&mut cx, &app, |app, _window, cx| {
        app.set_ai_mode(AgentMode::Ask, cx)
    });
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.mode, AgentMode::Ask);
        assert!(app.ai.items.iter().any(|i| matches!(
            i,
            ChatItem::Tool {
                status: ToolStatus::Failed,
                ..
            }
        )));
    });

    // Ask mode refuses the change without asking.
    fake.push(call("c6"));
    fake.push(says("I cannot."));
    send(&mut cx, &app, "switch theme again");
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("I cannot."));
    let last = fake.requests().pop().unwrap();
    assert!(last.contains("read-only"), "the model is told why: {last}");
}

#[gpui_kit::test]
fn step_limit_cancel_and_provider_errors_are_reported(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(vec![calls("s1", "app_state", json!({}))]);
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    app.update(&mut cx, |app, _| app.env.settings.ai.agentic_max_steps = 1);
    send(&mut cx, &app, "where am I?");
    idle(&mut cx, &app);
    assert!(
        chat(&cx, &app).contains("Stopped after 1 steps"),
        "{}",
        chat(&cx, &app)
    );

    fake.push(Canned {
        status: 200,
        content_type: "text/event-stream",
        body: "data: {\"choices\":[{\"delta\":{\"content\":\"Thinking about \"}}]}\n\n".into(),
        stall: true,
    });
    app.update(&mut cx, |app, cx| {
        app.env.settings.ai.agentic_max_steps = 5;
        app.new_chat(cx);
    });
    send(&mut cx, &app, "a long one");
    wait_until(&mut cx, &app, "the first words", |app, _| {
        app.ai.items.len() > 1
    });
    draw(&mut cx);
    // The send button stops while an answer runs.
    act(&mut cx, &app, |app, _window, cx| app.stop_chat(cx));
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("Stopped."), "{}", chat(&cx, &app));

    fake.push(json_reply(401, json!({"error": {"message": "bad key"}})));
    app.update(&mut cx, |app, cx| app.new_chat(cx));
    send(&mut cx, &app, "hello");
    idle(&mut cx, &app);
    let error = last_error(&cx, &app);
    assert!(error.contains("401"), "{error}");
    act(&mut cx, &app, |app, _window, cx| {
        app.host_open_ai_settings(cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Settings);
        assert_eq!(app.settings_page, SettingsPage::Ai);
    });
}

#[gpui_kit::test]
fn mcp_servers_that_fail_are_named_and_listed(cx: &mut TestAppContext) {
    let config = "[mcp_servers.broken]\ncommand = \"/nonexistent/cov-ai-mcp\"\n\n\
                  [mcp_servers.off]\ncommand = \"/nonexistent/cov-ai-mcp\"\nenabled = false\n";
    let (_dir, app, mut cx) = start_with(cx, config);
    let fake = Fake::start(vec![says("Hi.")]);
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    let status = |app: &NexqlDesktopApp, name: &str| {
        app.mcp_overview()
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s)
            .unwrap_or_default()
    };
    app.read_with(&cx, |app, _| {
        assert_eq!(status(app, "broken"), "Starts with the next question");
        assert_eq!(status(app, "off"), "", "a disabled server is not listed");
    });
    act(&mut cx, &app, |app, _window, _cx| {
        app.ai.menu = Some(Menu::Tools)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.menu, Some(Menu::Tools));
        assert!(app.current_tool_names().is_empty());
    });
    send(&mut cx, &app, "hello");
    idle(&mut cx, &app);
    assert!(
        chat(&cx, &app).contains("MCP server broken did not start"),
        "{}",
        chat(&cx, &app)
    );
    app.read_with(&cx, |app, _| {
        assert!(status(app, "broken").starts_with("Failed: "));
        assert!(
            app.current_tool_names()
                .iter()
                .any(|(n, read_only)| n == "app_state" && *read_only)
        );
    });

    // A tool rule cycles default, allow, never, and back.
    draw(&mut cx);
    let rule = |cx: &VisualTestContext, app: &App| {
        app.read_with(cx, |app, _| {
            let first = app.current_tool_names()[0].0.clone();
            app.ai.rules.get(&first).copied()
        })
    };
    act(&mut cx, &app, |app, _window, cx| {
        let first = app.current_tool_names()[0].0.clone();
        app.cycle_tool_rule(&first, cx)
    });
    assert_eq!(rule(&cx, &app), Some(Rule::Allow));
    act(&mut cx, &app, |app, _window, cx| {
        let first = app.current_tool_names()[0].0.clone();
        app.cycle_tool_rule(&first, cx)
    });
    assert_eq!(rule(&cx, &app), Some(Rule::Deny));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.session.as_ref().unwrap().policy.rules, app.ai.rules);
    });
    act(&mut cx, &app, |app, _window, cx| {
        let first = app.current_tool_names()[0].0.clone();
        app.cycle_tool_rule(&first, cx)
    });
    assert_eq!(rule(&cx, &app), None);
    app.update(&mut cx, |app, cx| {
        app.ai.rules.insert("app_state".into(), Rule::Ask);
        cx.notify();
    });
    draw(&mut cx);
    act(&mut cx, &app, |app, _window, _cx| app.ai.menu = None);
    app.read_with(&cx, |app, _| assert_eq!(app.ai.menu, None));
}

#[gpui_kit::test]
fn budget_and_hipaa_stop_a_prompt_before_it_leaves(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(Vec::new());
    use_provider(&mut cx, &app, AiProviderKind::Custom, &fake.url);
    app.update(&mut cx, |app, _| {
        app.ai.budget.monthly_limit_usd = 1.0;
        app.ai.budget.spent_usd = 1.5;
    });
    send(&mut cx, &app, "hello");
    assert!(
        last_error(&cx, &app).contains("Monthly AI budget used up ($1.50 of $1.00)"),
        "{}",
        chat(&cx, &app)
    );
    app.read_with(&cx, |app, _| assert!(!app.ai.busy));
    draw(&mut cx);

    // A local model costs nothing, so the budget does not apply.
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    fake.push(says("Free."));
    send(&mut cx, &app, "hello");
    idle(&mut cx, &app);
    assert_eq!(fake.requests().len(), 1);

    // HIPAA strict keeps cloud providers out.
    use_provider(&mut cx, &app, AiProviderKind::Custom, &fake.url);
    app.update(&mut cx, |app, cx| {
        app.new_chat(cx);
        app.ai.budget.spent_usd = 0.0;
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
    });
    send(&mut cx, &app, "patient 123-45-6789");
    assert!(!last_error(&cx, &app).is_empty(), "{}", chat(&cx, &app));
    assert_eq!(fake.requests().len(), 1, "nothing left the machine");
    draw(&mut cx);

    // An agent CLI reads results itself, so they could not be masked.
    use_provider(
        &mut cx,
        &app,
        AiProviderKind::ClaudeCode,
        "/nonexistent/claude",
    );
    app.update(&mut cx, |app, _| {
        app.env.settings.ai.allow_cloud_under_hipaa = true;
    });
    send(&mut cx, &app, "hello");
    assert!(
        last_error(&cx, &app).contains("not available in HIPAA strict mode"),
        "{}",
        chat(&cx, &app)
    );

    // Opted in: the prompt goes, with the identifier scrubbed.
    use_provider(&mut cx, &app, AiProviderKind::Custom, &fake.url);
    fake.push(says("ok"));
    set_sql(&mut cx, &app, "SELECT * FROM p WHERE ssn = '123-45-6789'");
    send(&mut cx, &app, "why?");
    idle(&mut cx, &app);
    let sent = fake.requests().pop().unwrap();
    assert!(!sent.contains("123-45-6789"), "{sent}");
    assert!(sent.contains("ssn"), "{sent}");
}

#[gpui_kit::test]
fn compacting_replaces_the_history_with_a_summary(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(vec![says("one"), says("two")]);
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    let compact = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.run_command_action(CommandAction::Compact, String::new(), window, cx)
        });
    };
    compact(&mut cx, &app);
    assert!(chat(&cx, &app).contains("Nothing to compact yet."));
    send(&mut cx, &app, "first");
    idle(&mut cx, &app);
    send(&mut cx, &app, "second");
    idle(&mut cx, &app);

    fake.push(json_reply(
        200,
        json!({"choices": [{"message": {"content": "They said first and second."}}]}),
    ));
    compact(&mut cx, &app);
    app.read_with(&cx, |app, _| assert!(app.ai.busy));
    // Busy: a second compaction does not start.
    compact(&mut cx, &app);
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("Conversation compacted."));
    app.read_with(&cx, |app, _| {
        let messages = &app.ai.session.as_ref().unwrap().messages;
        assert_eq!(messages.len(), 2);
        assert!(matches!(&messages[0], AgentMessage::User(t) if t.contains("first and second")));
    });
    assert!(fake.requests().pop().unwrap().contains("User: "));

    app.update(&mut cx, |app, _| {
        let session = app.ai.session.as_mut().unwrap();
        session.messages.push(AgentMessage::Assistant {
            text: "more".into(),
            tool_calls: vec![ToolCall {
                id: "t".into(),
                name: "run_select".into(),
                input: json!({}),
                signature: None,
            }],
            reasoning_items: Vec::new(),
        });
        session.messages.push(AgentMessage::ToolResult {
            call_id: "t".into(),
            name: "run_select".into(),
            content: "rows".into(),
            is_error: false,
        });
    });
    fake.push(json_reply(500, json!({"error": "down"})));
    compact(&mut cx, &app);
    idle(&mut cx, &app);
    assert!(last_error(&cx, &app).starts_with("Could not compact the conversation:"));
    let sent = fake.requests().pop().unwrap();
    assert!(sent.contains("called tool run_select"), "{sent}");
    assert!(sent.contains("Tool run_select returned: rows"), "{sent}");
}

// ----- An agent CLI -----------------------------------------------------------

#[cfg(unix)]
fn fake_cli(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[gpui_kit::test]
fn an_agent_cli_answers_through_its_stream(cx: &mut TestAppContext) {
    let (dir, app, mut cx) = start(cx);
    let lines = [
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "mcp__nexql__inspect_or_search",
             "input": {"query": "orders"}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1",
             "content": [{"type": "text", "text": "found orders"}]}]}}),
        json!({"type": "stream_event", "event": {"delta":
            {"type": "text_delta", "text": "From the CLI."}}}),
    ];
    let body = format!(
        "cat >/dev/null\n{}",
        lines
            .iter()
            .map(|l| format!("echo '{l}'"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let program = fake_cli(dir.path(), "claude", &body);
    use_provider(&mut cx, &app, AiProviderKind::ClaudeCode, &program);
    app.read_with(&cx, |app, _| assert!(app.ai_ready()));
    send(&mut cx, &app, "find orders");
    idle(&mut cx, &app);
    let shown = chat(&cx, &app);
    assert!(shown.contains("From the CLI."), "{shown}");
    assert!(shown.contains("inspect_or_search"), "{shown}");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.session.as_ref().unwrap().messages.len(), 2);
    });

    // A CLI that fails says so.
    let program = fake_cli(
        dir.path(),
        "claude-broken",
        "cat >/dev/null\necho 'not logged in' >&2\nexit 3",
    );
    use_provider(&mut cx, &app, AiProviderKind::ClaudeCode, &program);
    send(&mut cx, &app, "again");
    idle(&mut cx, &app);
    assert!(!last_error(&cx, &app).is_empty(), "{}", chat(&cx, &app));
}

// ----- Events, rendering and the thread -------------------------------------

fn agent(cx: &mut VisualTestContext, app: &App, event: AgentEvent) {
    app.update(cx, |app, cx| {
        let turn = app.ai.turn;
        app.on_chat_event(turn, ChatEvent::Agent(event), cx);
    });
    draw(cx);
}

fn tool(id: &str, name: &str, input: Value) -> AgentEvent {
    AgentEvent::ToolStarted(ToolCall {
        id: id.into(),
        name: name.into(),
        input,
        signature: None,
    })
}

fn finished(id: &str, name: &str, content: &str, is_error: bool) -> AgentEvent {
    AgentEvent::ToolFinished {
        call_id: id.into(),
        name: name.into(),
        content: content.into(),
        is_error,
        redacted: 0,
        summary: String::new(),
    }
}

#[gpui_kit::test]
fn steps_cards_and_messages_can_be_opened_copied_and_reused(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    app.update(&mut cx, |app, cx| {
        app.ai.items.push(ChatItem::User {
            text: "show me".into(),
            refs: vec![
                "editor".into(),
                "plan".into(),
                "error".into(),
                "f.sql".into(),
            ],
            conn: None,
        });
        app.ai.busy = true;
        app.ai.turn_started = Some(Instant::now() - Duration::from_secs(75));
        cx.notify();
    });
    // Nothing moving yet: the waiting dots show.
    draw(&mut cx);

    agent(&mut cx, &app, AgentEvent::ReasoningDelta("  ".into()));
    agent(
        &mut cx,
        &app,
        AgentEvent::ReasoningDelta("one two three".into()),
    );
    let plan = json!({"columns": ["QUERY PLAN"], "rows": (0..12)
        .map(|i| json!([format!("Seq Scan {i}")]))
        .collect::<Vec<_>>()});
    let wide = json!({"columns": ["a", "b", "c", "d", "e", "f"], "rows": (0..6)
        .map(|i| json!([i, "x\ny", null, true, {"k": 1}, "z".repeat(90)]))
        .collect::<Vec<_>>()});
    agent(
        &mut cx,
        &app,
        tool("p", "explain_query", json!({"sql": "explain select 1"})),
    );
    agent(
        &mut cx,
        &app,
        tool(
            "r",
            "mcp__nexql__run_select",
            json!({"query": "select * from t"}),
        ),
    );
    agent(
        &mut cx,
        &app,
        tool("f", "describe_object", json!({"name": "public.t"})),
    );
    // While one runs the group is open and titled with it.
    agent(
        &mut cx,
        &app,
        finished("p", "explain_query", &plan.to_string(), false),
    );
    agent(
        &mut cx,
        &app,
        finished("r", "run_select", &wide.to_string(), false),
    );
    agent(
        &mut cx,
        &app,
        finished("f", "describe_object", "no such thing", true),
    );
    agent(
        &mut cx,
        &app,
        AgentEvent::Text("Here:\n\n```sql\nSELECT 1;\n```\n\n```\nplain\n```".into()),
    );
    app.update(&mut cx, |app, cx| {
        app.ai.busy = false;
        cx.notify();
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.previews["r"].total, 6);
        assert_eq!(app.ai.previews["r"].rows[0][1], "x y");
        assert_eq!(app.ai.previews["p"].total, 12);
        assert!(app.ai.items.iter().any(|i| matches!(
            i,
            ChatItem::Tool {
                status: ToolStatus::Failed,
                ..
            }
        )));
    });

    // The group and each step open to show arguments and results.
    act(&mut cx, &app, |app, _, _| {
        app.ai.expanded.insert("open:1".into());
        for step in 1..5usize {
            app.ai.expanded.insert(format!("step:{step}"));
        }
    });
    act(&mut cx, &app, |app, _, _| {
        app.ai.expanded.clear();
        app.ai.expanded.insert("shut:1".into());
    });
    act(&mut cx, &app, |app, window, cx| app.rewind_chat(window, cx));
    assert_eq!(composer(&cx, &app), "show me");
    app.read_with(&cx, |app, _| assert!(app.ai.items.is_empty()));
    app.update_in(&mut cx, |app, window, cx| app.rewind_chat(window, cx));
    assert!(chat(&cx, &app).contains("Nothing to rewind."));
    draw(&mut cx);
}

#[gpui_kit::test]
fn events_update_the_thread_and_finishing_settles_it(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    app.update(&mut cx, |app, _| app.ai.busy = true);
    // A stale turn is dropped.
    app.update(&mut cx, |app, cx| {
        let turn = app.ai.turn + 7;
        app.on_chat_event(
            turn,
            ChatEvent::Agent(AgentEvent::TextDelta("old".into())),
            cx,
        );
        assert!(app.ai.items.is_empty());
    });
    // Only thought: the group is titled for it.
    agent(&mut cx, &app, AgentEvent::ReasoningDelta("hm".into()));
    agent(&mut cx, &app, AgentEvent::TextDelta("par".into()));
    agent(&mut cx, &app, AgentEvent::Text("partial done".into()));
    for i in 0..14 {
        let id = format!("n{i}");
        agent(&mut cx, &app, tool(&id, "get_join_path", json!({"a": i})));
        agent(
            &mut cx,
            &app,
            finished(
                &id,
                "get_join_path",
                r#"{"columns":["x"],"rows":[[1]]}"#,
                false,
            ),
        );
    }
    app.read_with(&cx, |app, _| assert_eq!(app.ai.tables.len(), 12));
    agent(&mut cx, &app, AgentEvent::TextDelta("trailing".into()));
    agent(&mut cx, &app, tool("open", "sample_values", json!({})));
    app.read_with(&cx, |app, _| {
        assert!(app.ai.items.iter().all(|i| !matches!(
            i,
            ChatItem::Assistant {
                streaming: true,
                ..
            }
        )));
    });

    // An approval that arrives before its step still marks it waiting.
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.update(&mut cx, |app, cx| {
        let turn = app.ai.turn;
        app.on_chat_event(
            turn,
            ChatEvent::Approval(ApprovalRequest {
                call: ToolCall {
                    id: "w".into(),
                    name: "run_write".into(),
                    input: json!({"sql": "DELETE FROM t"}),
                    signature: None,
                },
                def: ToolDef {
                    name: "run_write".into(),
                    description: String::new(),
                    input_schema: json!({}),
                    server: "nexql".into(),
                    read_only: false,
                    returns_rows: false,
                },
                reply,
            }),
            cx,
        );
    });
    agent(
        &mut cx,
        &app,
        tool("w", "run_write", json!({"sql": "DELETE FROM t"})),
    );
    app.read_with(&cx, |app, _| {
        assert!(matches!(
            app.ai.items.last(),
            Some(ChatItem::Tool {
                status: ToolStatus::Waiting,
                ..
            })
        ));
    });
    assert!(answer.try_recv().is_err(), "nothing runs until answered");
    app.update(&mut cx, |app, cx| {
        app.stop_chat(cx);
        app.set_ai_mode(AgentMode::Plan, cx);
    });
    assert_eq!(answer.try_recv().unwrap(), Decision::Deny);

    agent(
        &mut cx,
        &app,
        AgentEvent::Usage(Usage {
            input_tokens: 1234,
            output_tokens: 1,
            cache_read_tokens: 0,
        }),
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ai.usage.input_tokens, 1234));
    for mode in [AccessMode::Write, AccessMode::Admin, AccessMode::Read] {
        app.update(&mut cx, |app, cx| {
            app.ws.access_mode = mode;
            app.ws.profile = Some("cov_ai".into());
            app.env.settings.privacy = PrivacyMode::HipaaStrict;
            cx.notify();
        });
        draw(&mut cx);
    }
}

#[gpui_kit::test]
fn the_index_test_result_joins_the_thread_beside_the_reply(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let what_if: nexql_planner::WhatIfResult = {
        let plan = || {
            nexql_planner::ExplainPlan::from_json_str(
                r#"[{"Plan":{"Node Type":"Seq Scan","Total Cost":10.0,"Plan Rows":1}}]"#,
            )
            .unwrap()
        };
        let (before, after) = (plan(), plan());
        let diff = nexql_planner::PlanDiff::compare(&before, &after);
        nexql_planner::WhatIfResult {
            index_ddl: "CREATE INDEX ON t (a)".into(),
            safe_migration_sql: "CREATE INDEX CONCURRENTLY ON t (a)".into(),
            before,
            after,
            diff,
        }
    };
    app.update(&mut cx, |app, cx| {
        app.hold_for_index_test();
        assert!(app.ai.busy);
        app.ai.items.push(ChatItem::Assistant {
            text: "writing".into(),
            streaming: true,
            meta: None,
            candidate_index: None,
            conn: None,
            links: Vec::new(),
            actions: Vec::new(),
        });
        app.on_what_if_done(Ok(what_if.clone()), cx);
        assert!(!app.ai.busy);
        // Above the answer still being written.
        assert!(matches!(
            app.ai.items.last(),
            Some(ChatItem::Assistant {
                streaming: true,
                ..
            })
        ));
        let card = app.ai.pending_approval.as_ref().unwrap();
        assert_eq!(card.sql, what_if.safe_migration_sql);
        assert_eq!(card.title, "hypopg did not lower cost");
        app.on_what_if_done(Err("extension missing".into()), cx);
        app.on_what_if_dropped();
    });
    draw(&mut cx);
    let shown = chat(&cx, &app);
    assert!(shown.contains("hypopg: extension missing"), "{shown}");
    assert!(shown.contains("was dropped"), "{shown}");

    let mut improved = what_if.clone();
    improved.diff.improved = true;
    app.update(&mut cx, |app, cx| {
        app.on_what_if_done(Ok(improved), cx);
        let card = app.ai.pending_approval.as_ref().unwrap();
        assert_eq!(card.title, "Verified hypopg index improvement");

        // A card proposed somewhere else is neither run nor tested here.
        app.ai.approval_target = Some(WorkspaceKey {
            profile: Some("elsewhere".into()),
            database: None,
        });
        let sql = card.sql.clone();
        app.run_hypopg_what_if(sql, cx);
        assert!(
            app.messages
                .last()
                .unwrap()
                .contains("Switch to it to test")
        );
        app.approve_and_run_ai_card(cx);
        assert!(
            app.messages
                .last()
                .unwrap()
                .contains("Switch to it to approve")
        );
        assert!(app.ai.pending_approval.is_some());

        // Allowed here, but there is no connection to run it on.
        app.ai.approval_target = None;
        app.ws.access_mode = AccessMode::Write;
        app.approve_and_run_ai_card(cx);
        assert!(app.ai.pending_approval.is_none());
        app.approve_and_run_ai_card(cx);
    });
    app.update(&mut cx, |app, cx| {
        app.ai.pending_approval = Some(ApprovalCard {
            id: uuid::Uuid::new_v4(),
            title: "Drop it".into(),
            rationale: "why".into(),
            sql: "DROP TABLE t".into(),
            plan_diff: None,
            requires_mode: AccessMode::Write,
        });
        cx.notify();
    });
    draw(&mut cx);

    // A tool call that belongs to another connection cannot be allowed here.
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.update(&mut cx, |app, cx| {
        app.ai.approvals.insert(
            "x".into(),
            (
                reply,
                Some(WorkspaceKey {
                    profile: Some("elsewhere".into()),
                    database: None,
                }),
            ),
        );
        app.answer_tool("x", Decision::Allow, cx);
        assert!(
            app.messages
                .last()
                .unwrap()
                .contains("Switch to it to allow")
        );
        assert!(app.ai.approvals.contains_key("x"));
        app.answer_tool("x", Decision::Deny, cx);
    });
    assert_eq!(answer.try_recv().unwrap(), Decision::Deny);
}

#[gpui_kit::test]
fn a_long_thread_can_jump_to_the_latest_message(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1400.), gpui_kit::px(700.)));
    app.update(&mut cx, |app, cx| {
        app.ai.items = (0..60)
            .map(|i| ChatItem::Notice(format!("line {i}")))
            .collect();
        app.ai.follow_tail = false;
        cx.notify();
    });
    draw(&mut cx);
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert!(app.chat_distance_to_end() > 40.));
    act(&mut cx, &app, |app, _window, cx| app.jump_to_latest(cx));
    app.read_with(&cx, |app, _| assert!(app.ai.follow_tail));
    for _ in 0..80 {
        draw(&mut cx);
    }
    app.update(&mut cx, |app, cx| {
        app.chat_scrolled(10., cx);
        assert!(!app.ai.follow_tail);
        app.chat_scrolled(-10_000., cx);
        assert!(app.ai.follow_tail);
    });
    act(&mut cx, &app, |app, _window, _cx| {
        app.ai_drawer_open = false
    });
    app.read_with(&cx, |app, _| assert!(!app.ai_drawer_open));
}

// ----- Composer: commands, references, attachments ---------------------------

#[gpui_kit::test]
fn slash_commands_run_expand_or_are_refused(cx: &mut TestAppContext) {
    let (dir, app, mut cx) = start(cx);
    let commands = dir.path().join("config").join("commands");
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        commands.join("covgreet.md"),
        "---\ndescription: Greets\n---\nSay hello to $ARGS",
    )
    .unwrap();
    let submit = |cx: &mut VisualTestContext, app: &App, text: &str| {
        type_prompt(cx, app, text);
        app.update_in(cx, |app, window, cx| app.submit_chat(window, cx));
        draw(cx);
    };
    submit(&mut cx, &app, "/nothing-like-this");
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ai.note.as_deref(),
            Some("No command named /nothing-like-this. Type / to see them.")
        );
        assert!(app.ai.items.is_empty());
    });
    app.update(&mut cx, |app, _| app.load_slash_commands());

    // A prompt command shows what was typed and sends its template.
    let fake = Fake::start(vec![says("hello")]);
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    submit(&mut cx, &app, "/covgreet the world");
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("/covgreet the world"));
    assert!(fake.requests()[0].contains("Say hello to the world"));

    submit(&mut cx, &app, "/plan");
    app.read_with(&cx, |app, _| assert_eq!(app.ai.mode, AgentMode::Plan));
    assert!(chat(&cx, &app).contains("Plan mode"));
    fake.push(says("a plan"));
    submit(&mut cx, &app, "/plan tidy the schema");
    idle(&mut cx, &app);
    assert!(chat(&cx, &app).contains("a plan"));
    submit(&mut cx, &app, "/model");
    app.read_with(&cx, |app, _| assert_eq!(app.ai.menu, Some(Menu::Model)));
    submit(&mut cx, &app, "/permissions");
    app.read_with(&cx, |app, _| assert_eq!(app.ai.menu, Some(Menu::Tools)));
    submit(&mut cx, &app, "/rules");
    assert!(
        chat(&cx, &app).contains("No rules yet."),
        "{}",
        chat(&cx, &app)
    );
    act(&mut cx, &app, |app, window, cx| {
        app.run_command_action(CommandAction::Rewind, String::new(), window, cx)
    });
    assert_eq!(composer(&cx, &app), "tidy the schema");
    submit(&mut cx, &app, "/clear");
    app.read_with(&cx, |app, _| assert!(app.ai.items.is_empty()));
    app.update_in(&mut cx, |app, window, cx| {
        app.run_command_action(CommandAction::Notebook, String::new(), window, cx);
    });
    // Nothing typed and no file: nothing is sent.
    submit(&mut cx, &app, "   ");
    app.read_with(&cx, |app, _| assert!(app.ai.items.is_empty()));
}

#[gpui_kit::test]
fn the_popup_offers_commands_and_references_and_takes_keys(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    set_sql(&mut cx, &app, "SELECT 1");
    app.update(&mut cx, |app, _| {
        app.ws.explain_text = "Seq Scan".into();
        app.ws.pane.last_error = Some("ERROR boom".into());
        let mut idx = app.ws.schema_index.borrow_mut();
        idx.objects = vec![object(1, "public", "cov_orders")];
        app.ws.schema_read = true;
    });
    let labels = |cx: &VisualTestContext, app: &App| {
        app.read_with(cx, |app, cx| {
            app.composer_popup(cx)
                .map(|(_, e)| e.into_iter().map(|e| e.label).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    let key = |cx: &mut VisualTestContext, app: &App, key: &'static str| {
        let key = gpui_kit::Keystroke::parse(key).unwrap();
        let used = app.update_in(cx, |app, window, cx| {
            app.composer_keystroke(&key, window, cx)
        });
        draw(cx);
        used
    };
    let index = |cx: &VisualTestContext, app: &App| app.read_with(cx, |a, _| a.ai.popup_index);

    app.update(&mut cx, |app, _| app.load_slash_commands());
    type_prompt(&mut cx, &app, "/");
    let all = labels(&cx, &app);
    assert!(all.len() > 3, "{all:?}");
    assert!(key(&mut cx, &app, "up"));
    assert_eq!(index(&cx, &app), all.len() - 1);
    assert!(key(&mut cx, &app, "down"));
    assert_eq!(index(&cx, &app), 0);
    assert!(key(&mut cx, &app, "down"));
    assert!(key(&mut cx, &app, "up"));
    assert_eq!(index(&cx, &app), 0);
    assert!(!key(&mut cx, &app, "x"));
    assert!(!key(&mut cx, &app, "ctrl-down"));
    assert!(key(&mut cx, &app, "escape"));
    assert!(labels(&cx, &app).is_empty());
    assert!(!key(&mut cx, &app, "down"));

    // Tab completes a prompt command; an action command runs at once.
    type_prompt(&mut cx, &app, "/comp");
    assert!(key(&mut cx, &app, "tab"));
    assert!(chat(&cx, &app).contains("Nothing to compact yet."));
    type_prompt(&mut cx, &app, "/");
    let prompt = app.read_with(&cx, |app, cx| {
        app.composer_popup(cx).and_then(|(_, entries)| {
            entries
                .iter()
                .position(|e| matches!(e.action, ai_chat::PopupAction::InsertCommand(_)))
        })
    });
    if let Some(at) = prompt {
        let want = labels(&cx, &app)[at].clone();
        act(&mut cx, &app, |app, window, cx| {
            assert!(app.accept_popup(at, window, cx));
        });
        assert_eq!(composer(&cx, &app).trim_end(), want);
    }

    // `@` offers the editor, the plan, the error, a file and the tables.
    type_prompt(&mut cx, &app, "look at @");
    let all = labels(&cx, &app);
    for want in ["editor", "plan", "error", "file", "public.cov_orders"] {
        assert!(all.iter().any(|l| l == want), "{want} in {all:?}");
    }
    type_prompt(&mut cx, &app, "look at @cov_or");
    assert_eq!(labels(&cx, &app), ["public.cov_orders"]);
    act(&mut cx, &app, |app, window, cx| {
        assert!(app.accept_popup(0, window, cx));
    });
    assert_eq!(composer(&cx, &app).trim_end(), "look at @public.cov_orders");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.mentions.len(), 1);
        assert!(app.ai.mentions[0].content.starts_with("columns:"));
        let (items, kept) = app.chat_context("look at @public.cov_orders", "SELECT 1");
        assert_eq!(kept, ["public.cov_orders"]);
        assert_eq!(items.len(), 2);
        // Removed from the text, it does not go along.
        assert_eq!(app.chat_context("look", "").0.len(), 0);
    });
    type_prompt(&mut cx, &app, "@editor");
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.accept_popup(0, window, cx));
    });
    draw(&mut cx);
    act(&mut cx, &app, |app, window, cx| {
        app.ai
            .prompt_input
            .update(cx, |input, cx| input.insert("@", window, cx))
    });
    assert!(composer(&cx, &app).contains('@'));
    // The editor chip can be taken off.
    type_prompt(&mut cx, &app, "no mention");
    act(&mut cx, &app, |app, _window, _cx| app.ai.skip_editor = true);
    app.read_with(&cx, |app, _| {
        assert!(app.ai.skip_editor);
        assert!(app.chat_context("hi", "SELECT 1").0.is_empty());
    });
    assert!(!key(&mut cx, &app, "tab"), "no pop-up");
    app.update(&mut cx, |app, _| app.ai.menu = Some(Menu::Mode));
    assert!(key(&mut cx, &app, "escape"));
    app.read_with(&cx, |app, _| assert_eq!(app.ai.menu, None));
    app.update(&mut cx, |app, _| app.ai_drawer_open = false);
    assert!(!key(&mut cx, &app, "down"));
}

#[gpui_kit::test]
fn attachments_are_limited_and_problems_are_said(cx: &mut TestAppContext) {
    let (dir, app, mut cx) = start(cx);
    let file = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let good = file("a.sql", b"select 1");
    let attach = |cx: &mut VisualTestContext, app: &App, paths: Vec<std::path::PathBuf>| {
        app.update(cx, |app, cx| app.attach_paths(&paths, cx));
        draw(cx);
        app.read_with(cx, |app, _| {
            (app.ai.files.len(), app.ai.note.clone().unwrap_or_default())
        })
    };
    assert_eq!(attach(&mut cx, &app, vec![]), (0, String::new()));
    assert_eq!(
        attach(&mut cx, &app, vec![good.clone()]),
        (1, "Attached 1 file(s).".into())
    );
    // The same name twice is one attachment.
    assert_eq!(attach(&mut cx, &app, vec![good]).0, 1);
    // PNG/JPEG/WebP/GIF files attach as images.
    let img_path = file("p.png", b"x");
    let (n, note) = attach(&mut cx, &app, vec![img_path]);
    assert_eq!(n, 1);
    assert_eq!(note, "Attached 1 file(s).");
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ai.images.len(), 1);
        app.remove_chat_image(0, cx);
    });
    for (path, why) in [
        (file("doc.pdf", b"x"), "images and PDFs"),
        (file("bin.dat", &[0xff, 0xfe]), "not a text file"),
        (file("big.txt", &vec![b'a'; 200_001]), "too large"),
        (dir.path().to_path_buf(), "not a file"),
        (dir.path().join("absent.txt"), "absent.txt: "),
    ] {
        let (n, note) = attach(&mut cx, &app, vec![path]);
        assert_eq!(n, 1);
        assert!(note.contains(why), "{note}");
    }
    let many = (0..9).map(|i| file(&format!("f{i}.txt"), b"x")).collect();
    let (n, note) = attach(&mut cx, &app, many);
    assert_eq!(n, 8);
    assert_eq!(note, "At most 8 files per message.");
    act(&mut cx, &app, |app, _window, cx| {
        app.remove_chat_file(0, cx)
    });
    app.read_with(&cx, |app, _| assert_eq!(app.ai.files.len(), 7));
    app.update(&mut cx, |app, cx| {
        app.remove_chat_file(99, cx);
        assert_eq!(app.ai.files.len(), 7);
    });

    // Files alone can be sent; the offline advisor answers them.
    act(&mut cx, &app, |app, window, cx| app.submit_chat(window, cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ai.files.is_empty());
        let ChatItem::User { text, refs, .. } = &app.ai.items[0] else {
            panic!("{:?}", app.ai.items)
        };
        assert_eq!(text, "(see the attached files)");
        assert_eq!(refs.len(), 7);
        assert!(matches!(&app.ai.items[1], ChatItem::Assistant { meta: Some(m), .. } if m == "Offline rule engine"));
    });
    // The system dialog's choice is attached.
    act(&mut cx, &app, |app, window, cx| {
        app.pick_chat_files(window, cx)
    });
    let picked = dir.path().join("a.sql");
    cx.simulate_path_prompt_response(|_| Some(vec![picked.clone()]));
    cx.run_until_parked();
    app.read_with(&cx, |app, _| assert_eq!(app.ai.files.len(), 1));
    // And `@file` opens the same dialog.
    type_prompt(&mut cx, &app, "@file");
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.accept_popup(0, window, cx));
    });
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert_eq!(composer(&cx, &app), "");
}

// ----- Welcome, header and the model picker ----------------------------------

#[gpui_kit::test]
fn the_welcome_page_suggests_what_can_be_asked(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    set_sql(&mut cx, &app, "SELECT 1");
    app.update(&mut cx, |app, cx| {
        app.ws.explain_text = "Seq Scan".into();
        app.ws.pane.last_error = Some("ERROR boom".into());
        cx.notify();
    });
    for (intent, want) in [
        (
            AgentIntent::Optimize {
                sql: "SELECT 1".into(),
            },
            "Optimize the query",
        ),
        (
            AgentIntent::AnalyzePlan {
                sql: "SELECT 1".into(),
                plan: "Seq Scan".into(),
            },
            "slowest operators",
        ),
        (
            AgentIntent::ExplainError {
                sql: "SELECT 1".into(),
                error: "ERROR boom".into(),
            },
            "ERROR boom",
        ),
    ] {
        act(&mut cx, &app, |app, window, cx| {
            app.open_assistant(intent, window, cx)
        });
        assert!(chat(&cx, &app).contains(want), "{}", chat(&cx, &app));
        act(&mut cx, &app, |app, _, cx| app.new_chat(cx));
    }
    // A provider with no key says so and links to its settings.
    use_provider(&mut cx, &app, AiProviderKind::Mistral, "");
    app.read_with(&cx, |app, _| assert!(!app.ai_ready()));
    draw(&mut cx);
    act(&mut cx, &app, |app, _window, cx| {
        app.host_open_ai_settings(cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.settings_page, SettingsPage::Ai);
    });
}

#[gpui_kit::test]
fn the_model_picker_searches_and_switches_providers(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let search = |cx: &mut VisualTestContext, app: &App, text: &str| {
        act(cx, app, |app, window, cx| {
            app.ai.menu = Some(Menu::Model);
            app.ai_setup.model_search.update(cx, |input, cx| {
                input.set_value(text.to_string(), window, cx)
            });
        });
    };
    // Offline has no models, so the provider is picked as a whole.
    search(&mut cx, &app, "");
    act(&mut cx, &app, |app, window, cx| {
        app.pick_first_model(window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.kind, AiProviderKind::Offline);
        assert_eq!(app.ai.menu, None);
    });
    search(&mut cx, &app, "no such model anywhere");

    // A provider with a saved key is offered in the picker.
    act(&mut cx, &app, |app, _, _| {
        app.ai_setup
            .saved_keys
            .insert(AiProviderKind::Anthropic, crate::ai_keys::KeyHome::Keyring);
        app.ai_setup.models.insert(
            AiProviderKind::Anthropic,
            vec!["cov-sonnet".into(), "cov-haiku".into()],
        );
    });
    search(&mut cx, &app, "cov-hai");
    act(&mut cx, &app, |app, window, cx| {
        app.pick_first_model(window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.kind, AiProviderKind::Anthropic);
        assert_eq!(app.env.settings.ai.model, "cov-haiku");
        assert_eq!(app.ai.menu, None);
    });
    // Enter outside the picker does nothing.
    act(&mut cx, &app, |app, window, cx| {
        app.pick_first_model(window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.model, "cov-haiku")
    });
    search(&mut cx, &app, "");
    // A model the list does not know can be typed.
    search(&mut cx, &app, "my-own-model");
    act(&mut cx, &app, |app, window, cx| {
        app.pick_first_model(window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.model, "my-own-model")
    });
}

// ----- The settings page and key handling -----------------------------------

fn settings_page(cx: &mut VisualTestContext, app: &App) {
    app.update_in(cx, |app, window, cx| {
        app.ai_drawer_open = false;
        app.active_rail = RailSection::Settings;
        app.settings_page = SettingsPage::Ai;
        app.sync_ai_form(window, cx);
        cx.notify();
    });
    draw(cx);
}

fn fill(cx: &mut VisualTestContext, app: &App, model: &str, url: &str, env: &str, budget: &str) {
    app.update_in(cx, |app, window, cx| {
        let form = &app.settings_form;
        for (input, value) in [
            (form.ai_model.clone(), model),
            (form.ai_base_url.clone(), url),
            (form.ai_key_env.clone(), env),
            (form.ai_budget.clone(), budget),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        }
        cx.notify();
    });
    draw(cx);
}

#[gpui_kit::test]
fn the_ai_settings_page_draws_every_provider_and_saves_a_model(cx: &mut TestAppContext) {
    // Picking NexQL AI looks up the shared session and asks the gateway.
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    let (dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    act(&mut cx, &app, |app, window, cx| {
        app.pick_ai_provider(AiProviderKind::OpenAi, window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.kind, AiProviderKind::OpenAi);
        assert!(app.ai_setup.keys_scanned);
    });
    // Unsaved fields draw the save bar; nothing is applied until saved.
    let saved_url = app.read_with(&cx, |a, _| a.env.settings.ai.base_url.clone());
    for (model, url, env, budget) in [
        ("", "", "", "5"),
        ("m", "ftp://x", "", "5"),
        ("m", "http://x", "", "5"),
        ("m", "https://x", "sk-secret!", "5"),
        ("m", "https://x", "", "lots"),
    ] {
        fill(&mut cx, &app, model, url, env, budget);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.env.settings.ai.base_url, saved_url)
        });
    }
    act(&mut cx, &app, |app, window, cx| {
        app.sync_ai_form(window, cx)
    });
    app.read_with(&cx, |app, cx| {
        let shown = app.form_value(&app.settings_form.ai_base_url, cx);
        assert_eq!(shown, app.env.settings.ai.base_url);
    });
    act(&mut cx, &app, |app, window, cx| {
        app.choose_ai_model("cov-model".into(), window, cx)
    });
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.env.settings.ai.model, "cov-model");
        assert_eq!(app.form_value(&app.settings_form.ai_model, cx), "cov-model");
    });
    let saved = std::fs::read_to_string(dir.path().join("config").join("settings.json")).unwrap();
    assert!(saved.contains("cov-model"), "{saved}");

    // Every kind of provider draws its own card, open or shut.
    for kind in AiProviderKind::ALL {
        for advanced in [false, true] {
            act(&mut cx, &app, |app, window, cx| {
                app.pick_ai_provider(kind, window, cx);
                app.ai_setup.show_advanced = advanced;
            });
        }
        app.read_with(&cx, |app, _| assert_eq!(app.env.settings.ai.kind, kind));
    }
    act(&mut cx, &app, |app, _, _| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        app.env.settings.ai.tool_profile = "dba".into();
        app.ai_setup.testing = true;
        app.ai_setup.fetching_models = true;
        app.ai_setup.saving_key = true;
        app.ai_setup.test = Some((false, "no".into()));
        app.ai_setup.model_note = Some((true, "yes".into()));
    });
}

#[gpui_kit::test]
fn keys_models_and_the_connection_test_report_back(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(vec![
        json_reply(200, json!({"data": [{"id": "m-b"}, {"id": "m-a"}]})),
        json_reply(200, json!({"data": []})),
        json_reply(401, json!({"error": "nope"})),
        json_reply(
            200,
            json!({"model": "served-model", "choices": [{"message": {"content": "ok"}}]}),
        ),
        json_reply(403, json!({"error": "nope"})),
    ]);
    settings_page(&mut cx, &app);
    act(&mut cx, &app, |app, window, cx| {
        app.pick_ai_provider(AiProviderKind::Custom, window, cx)
    });
    fill(&mut cx, &app, "m", &fake.url, "", "5");

    let note = |cx: &mut VisualTestContext, app: &App| {
        wait_until(cx, app, "models", |a, _| !a.ai_setup.fetching_models);
        draw(cx);
        app.read_with(cx, |a, _| a.ai_setup.model_note.clone().unwrap())
    };
    act(&mut cx, &app, |app, _, cx| app.fetch_ai_models(cx));
    assert_eq!(note(&mut cx, &app), (true, "2 models available.".into()));
    act(&mut cx, &app, |app, window, cx| {
        app.choose_ai_model("m-b".into(), window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ai.model, "m-b");
        assert_eq!(app.env.settings.ai.last_models["custom"], "m-b");
    });
    fill(&mut cx, &app, "", &fake.url, "", "5");
    act(&mut cx, &app, |app, _, cx| app.fetch_ai_models(cx));
    assert!(note(&mut cx, &app).1.contains("returned no models"));
    act(&mut cx, &app, |app, _, cx| app.fetch_ai_models(cx));
    let (good, why) = note(&mut cx, &app);
    assert!(!good && why.contains("401"), "{why}");

    let tested = |cx: &mut VisualTestContext, app: &App| {
        act(cx, app, |app, _, cx| app.test_ai_connection(cx));
        wait_until(cx, app, "the test", |a, _| !a.ai_setup.testing);
        draw(cx);
        app.read_with(cx, |a, _| a.ai_setup.test.clone().unwrap())
    };
    assert_eq!(
        tested(&mut cx, &app),
        (
            true,
            "Connected. The provider answered as served-model.".into()
        )
    );
    let (good, why) = tested(&mut cx, &app);
    assert!(!good && why.contains("403"), "{why}");
    // A result for a provider no longer chosen is dropped.
    app.update(&mut cx, |app, cx| {
        app.ai_setup.test = None;
        app.on_ai_test(AiProviderKind::Gemini, Ok("late".into()), cx);
        assert!(app.ai_setup.test.is_none());
    });

    // Saving a key: nothing, a bad one, a good one, then removing it.
    let key = |cx: &mut VisualTestContext, app: &App, typed: &str| {
        app.update_in(cx, |app, window, cx| {
            app.ai_setup.key_input.update(cx, |input, cx| {
                input.set_value(typed.to_string(), window, cx)
            });
            cx.notify();
        });
        draw(cx);
        app.update(cx, |app, cx| app.save_ai_key(cx));
        draw(cx);
        wait_until(cx, app, "the key", |a, _| !a.ai_setup.saving_key);
        draw(cx);
        app.read_with(cx, |a, _| a.ai_setup.key_note.clone().unwrap())
    };
    assert_eq!(key(&mut cx, &app, ""), (false, "Paste a key first.".into()));
    assert!(!key(&mut cx, &app, "two words").0);
    let (good, said) = key(&mut cx, &app, "cov-ai-test-key");
    assert!(good && said.starts_with("Key saved in "), "{said}");
    app.read_with(&cx, |app, cx| {
        assert!(
            app.ai_setup
                .saved_keys
                .contains_key(&AiProviderKind::Custom)
        );
        assert!(app.ai_setup.key_input.read(cx).value().is_empty());
    });
    act(&mut cx, &app, |app, _window, cx| app.remove_ai_key(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ai_setup.saved_keys.is_empty());
        assert_eq!(app.ai_setup.key_note, Some((true, "Key removed.".into())));
    });

    // With no key, and with one from the environment or the keyring.
    act(&mut cx, &app, |app, window, cx| {
        app.pick_ai_provider(AiProviderKind::DeepSeek, window, cx)
    });
    app.update(&mut cx, |app, cx| {
        app.env.settings.ai.api_key_env = "NEXQL_COV_AI_NO_SUCH_KEY".into();
        cx.notify();
    });
    draw(&mut cx);
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.env.settings.ai.api_key_env = "PATH".into();
        app.ai_setup.saved_keys.insert(
            AiProviderKind::DeepSeek,
            crate::ai_keys::KeyHome::EncryptedFile,
        );
        cx.notify();
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn a_model_list_comes_from_a_cli_without_starting_a_chat(cx: &mut TestAppContext) {
    let (dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    let status = |cx: &VisualTestContext, app: &App, kind: AiProviderKind| {
        app.read_with(cx, |a, _| {
            super::super::ai_setup::key_status(&a.ai_setup, &a.env.settings.ai, kind).0
        })
    };
    assert_eq!(status(&cx, &app, AiProviderKind::Offline), "No network");
    assert_eq!(
        status(&cx, &app, AiProviderKind::LocalOllama),
        "On this machine"
    );
    use_provider(&mut cx, &app, AiProviderKind::Codex, "/nonexistent/codex");
    assert_eq!(status(&cx, &app, AiProviderKind::Codex), "Not installed");
    use_provider(&mut cx, &app, AiProviderKind::Custom, "");
    assert_eq!(status(&cx, &app, AiProviderKind::Custom), "Key optional");
    app.update(&mut cx, |app, _| {
        app.env.settings.ai.api_key_env = "PATH".into()
    });
    assert_eq!(
        status(&cx, &app, AiProviderKind::Custom),
        "Key from environment"
    );

    #[cfg(unix)]
    {
        let program = fake_cli(dir.path(), "codex", "echo 'codex 9.9'");
        use_provider(&mut cx, &app, AiProviderKind::Codex, &program);
        assert_eq!(status(&cx, &app, AiProviderKind::Codex), "Installed");
        settings_page(&mut cx, &app);
        act(&mut cx, &app, |app, _, cx| app.test_ai_connection(cx));
        wait_until(&mut cx, &app, "the test", |a, _| !a.ai_setup.testing);
        app.read_with(&cx, |a, _| {
            assert_eq!(
                a.ai_setup.test,
                Some((
                    true,
                    "Connected. The provider answered as codex 9.9.".into()
                ))
            );
        });
    }
    #[cfg(not(unix))]
    let _ = dir;
}

// ----- The extension's agent panel -------------------------------------------

#[derive(Default)]
struct Seen {
    host: Option<AgentHost>,
    intents: Vec<AgentIntent>,
}

struct Panel(Rc<RefCell<Seen>>);

impl AgentPanel for Panel {
    fn view(&self) -> gpui_kit::AnyView {
        unreachable!("the drawer is not drawn in this test")
    }
    fn invoke(&self, intent: AgentIntent, _: &mut gpui_kit::Window, _: &mut gpui_kit::App) {
        self.0.borrow_mut().intents.push(intent);
    }
}

struct Extension(Rc<RefCell<Seen>>);

impl AgentExtension for Extension {
    fn name(&self) -> &'static str {
        "Cov Agent"
    }
    fn open(
        &self,
        host: AgentHost,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::App,
    ) -> Rc<dyn AgentPanel> {
        self.0.borrow_mut().host = Some(host);
        Rc::new(Panel(Rc::clone(&self.0)))
    }
}

#[gpui_kit::test]
fn an_extension_panel_gets_the_intents_and_a_guarded_host(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let seen = Rc::new(RefCell::new(Seen::default()));
    app.update(&mut cx, |app, _| {
        app.env.extensions = Extensions {
            agent: Some(Rc::new(Extension(Rc::clone(&seen)))),
        };
    });
    app.update_in(&mut cx, |app, window, cx| {
        assert_eq!(
            app.env.extensions.agent.as_ref().unwrap().name(),
            "Cov Agent"
        );
        app.open_assistant(AgentIntent::Focus, window, cx);
        // Not drawn: this fake has no view of its own.
        app.ai_drawer_open = false;
    });
    cx.run_until_parked();
    assert_eq!(seen.borrow().intents, [AgentIntent::Focus]);
    let host = seen.borrow().host.clone().unwrap();

    // The panel is made once.
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.ensure_agent_panel(window, cx).is_some());
        app.ai_drawer_open = false;
        app.ws.schema_index.borrow_mut().objects = vec![object(1, "public", "t")];
    });
    cx.update(|window, cx| {
        let snap = host.snapshot(cx).unwrap();
        assert!(!snap.connected);
        assert_eq!(snap.access_mode, AccessMode::Read);
        assert_eq!(snap.profile, None);
        assert_eq!(host.schema_objects(cx)[0].name, "t");
        assert!(host.object_columns("public", "t", cx).is_empty());
        assert!(host.tool_scope(cx).is_none());
        host.open_in_new_tab("select 1".into(), window, cx);
        host.replace_editor_sql("select 2".into(), window, cx);
        assert_eq!(host.snapshot(cx).unwrap().editor_sql, "select 2");

        let proposal = |sql: &str| ProposedSql {
            title: "t".into(),
            rationale: "r".into(),
            sql: sql.into(),
        };
        let refused = host.run_approved(proposal("DROP TABLE t"), cx).unwrap_err();
        assert!(refused.contains("Write"), "{refused}");
        let refused = host.run_approved(proposal("SELECT 1"), cx).unwrap_err();
        assert!(refused.contains("did not start"), "{refused}");
        let refused = host
            .run_approved_on("other", "db", proposal("SELECT 1"), cx)
            .unwrap_err();
        assert!(refused.contains("proposed for other/db"), "{refused}");
        let refused = host
            .test_index("CREATE INDEX ON t (a)".into(), cx)
            .err()
            .unwrap();
        assert!(refused.contains("Connect to PostgreSQL first"), "{refused}");

        let mut config = host.snapshot(cx).unwrap().ai;
        config.kind = AiProviderKind::OpenAi;
        config.monthly_budget_usd = 3.0;
        host.set_ai_config(config, cx).unwrap();
        let cost = host.record_ai_usage(1_000_000, 0, cx);
        assert_eq!(cost, 2.5);
        let snap = host.snapshot(cx).unwrap();
        assert_eq!(snap.ai_spent_usd, 2.5);
        assert_eq!(snap.ai_budget_usd, 3.0);
        host.open_ai_settings(cx);
        host.log("from the panel".into(), cx);
        host.close_panel(cx);
        let _ = host.runtime();
        let _ = host.state_store();
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.settings_page, SettingsPage::Ai);
        assert!(app.messages.iter().any(|m| m.contains("from the panel")));
        assert!(!app.ai_drawer_open);
    });
    // The panel has worked nowhere else; then it has.
    app.update(&mut cx, |app, _| {
        app.panel_targets.borrow_mut().insert(WorkspaceKey {
            profile: Some("elsewhere".into()),
            database: None,
        });
    });
    cx.update(|_, cx| {
        let refused = host
            .run_approved(
                ProposedSql {
                    title: "t".into(),
                    rationale: "r".into(),
                    sql: "SELECT 1".into(),
                },
                cx,
            )
            .unwrap_err();
        assert!(refused.contains("elsewhere"), "{refused}");
    });
}

#[gpui_kit::test]
fn ask_ai_controls_focus_send_or_keep_the_prompt(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_assistant(AgentIntent::Focus, window, cx);
        app.open_assistant(
            AgentIntent::TestIndex {
                ddl: "CREATE INDEX ON t (a)".into(),
            },
            window,
            cx,
        );
        app.ai.busy = true;
        app.open_assistant(AgentIntent::Ask("later please".into()), window, cx);
        assert_eq!(
            app.ai.prompt_input.read(cx).value().as_str(),
            "later please"
        );
        app.ai.busy = false;
        app.open_assistant(
            AgentIntent::FixQuery {
                sql: String::new(),
                error: "bad syntax".into(),
            },
            window,
            cx,
        );
    });
    assert!(chat(&cx, &app).contains("Connect to PostgreSQL first"));
    assert!(chat(&cx, &app).contains("bad syntax"));
}

// ----- Commands the assistant runs on the window -----------------------------

#[gpui_kit::test]
fn window_commands_validate_their_arguments(cx: &mut TestAppContext) {
    let config = "[profiles.cov]\nurl = \"postgres://x@127.0.0.1:1/x\"\n";
    let (_dir, app, mut cx) = start_with(cx, config);
    app.update_in(&mut cx, |app, window, cx| {
        let mut refused = |app: &mut NexqlDesktopApp,
                           cx: &mut gpui_kit::Context<NexqlDesktopApp>,
                           name: &str,
                           args: Value,
                           want: &str| {
            let r = ask_app(app, window, cx, name, args);
            assert!(
                r.is_error && r.content.contains(want),
                "{name}: {}",
                r.content
            );
        };
        for (name, args, want) in [
            ("no_such_command", json!({}), "unknown command"),
            ("app_navigate", json!({}), "id is required"),
            ("app_navigate", json!({"id": "nope"}), "unknown id"),
            ("open_settings_page", json!({}), "page is required"),
            (
                "open_settings_page",
                json!({"page": "nope"}),
                "unknown page",
            ),
            (
                "open_command_palette",
                json!({"mode": "nope"}),
                "unknown mode",
            ),
            ("set_theme", json!({}), "id is required"),
            ("set_theme", json!({"id": "nope"}), "unknown theme"),
            ("switch_tab", json!({}), "index must be"),
            ("switch_tab", json!({"index": 99}), "tabs."),
            ("close_tab", json!({"index": 99}), "tabs."),
            ("editor_set_sql", json!({}), "sql is required"),
            (
                "editor_set_sql",
                json!({"sql": "x".repeat(200_001)}),
                "longer than",
            ),
            ("open_object", json!({}), "name is required"),
            ("open_object", json!({"name": "ghost"}), "no object named"),
            ("list_databases", json!({}), ""),
            ("open_notebook", json!({}), "name is required"),
            (
                "open_notebook",
                json!({"name": "ghost"}),
                "no notebook called",
            ),
            ("open_saved_query", json!({}), "title is required"),
            (
                "open_saved_query",
                json!({"title": "ghost"}),
                "no saved query",
            ),
            ("test_connection_form", json!({}), "not open"),
            ("save_connection_form", json!({}), "not open"),
            (
                "edit_connection_form",
                json!({"name": "ghost"}),
                "no saved connection called",
            ),
            ("test_connection", json!({}), "name is required"),
            ("open_ddl_dialog", json!({}), "kind is required"),
            ("open_ddl_dialog", json!({"kind": "nope"}), "unknown kind"),
            ("set_access_mode", json!({}), "mode is required"),
            ("set_access_mode", json!({"mode": "nope"}), "read or write"),
            (
                "set_access_mode",
                json!({"mode": "write"}),
                "cannot be raised",
            ),
            ("set_setting", json!({}), "key is required"),
            ("set_setting", json!({"key": "zoom"}), "true or false"),
            (
                "set_setting",
                json!({"key": "zoom", "value": true}),
                "cannot be changed",
            ),
            ("run_sql", json!({}), "sql is required"),
            ("run_sql", json!({"sql": "  "}), "sql is empty"),
            ("run_sql", json!({"sql": "select 1"}), "not connected"),
            (
                "run_readonly_sql",
                json!({"sql": "delete from t"}),
                "not read-only",
            ),
            ("run_notebook_cell", json!({"index": 99}), "cells."),
            ("test_index_hypopg", json!({}), "index_ddl is required"),
            (
                "test_index_hypopg",
                json!({"index_ddl": "CREATE INDEX idx_a ON t (a)"}),
                "not connected",
            ),
        ] {
            refused(app, cx, name, args, want);
        }
    });
    app.update_in(&mut cx, |app, window, cx| {
        let mut ok = |app: &mut NexqlDesktopApp,
                      cx: &mut gpui_kit::Context<NexqlDesktopApp>,
                      name: &str,
                      args: Value| {
            let r = ask_app(app, window, cx, name, args);
            assert!(!r.is_error, "{name}: {}", r.content);
            r.content
        };
        let listed = ok(app, cx, "app_list_actions", json!({}));
        assert!(listed.contains("asks_first") && listed.contains("themes"));
        let all = ok(app, cx, "list_connections", json!({}));
        assert!(all.contains("\"cov\""), "{all}");
        assert!(ok(app, cx, "list_saved_queries", json!({})).contains("saved_queries"));
        assert!(ok(app, cx, "list_notebooks", json!({})).contains("notebooks"));
        ok(app, cx, "open_command_palette", json!({}));
        ok(app, cx, "close_overlays", json!({}));
        ok(app, cx, "close_page", json!({}));
        assert!(!app.palette_open);
        ok(
            app,
            cx,
            "set_setting",
            json!({"key": "autocomplete", "value": false}),
        );
        assert!(!app.env.settings.autocomplete);
        ok(
            app,
            cx,
            "set_setting",
            json!({"key": "reduce_motion", "value": false}),
        );
        ok(
            app,
            cx,
            "open_ddl_dialog",
            json!({"kind": nexql_ddl_kind(app)}),
        );
        ok(app, cx, "close_overlays", json!({}));
        app.ws.access_mode = AccessMode::Admin;
        ok(app, cx, "set_access_mode", json!({"mode": "read"}));
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        ok(app, cx, "set_default_connection", json!({"name": "COV"}));
        ok(app, cx, "edit_connection_form", json!({"name": "cov"}));
        ok(app, cx, "close_overlays", json!({}));
        ok(app, cx, "switch_tab", json!({"index": 0}));
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        ok(app, cx, "editor_set_sql", json!({"sql": "select 'Maya'"}));
        let got = ok(app, cx, "editor_get_sql", json!({}));
        assert!(!got.contains("Maya"), "{got}");
        app.ws.pane.last_error = Some("Key (name)=(Maya) exists".into());
        let summary = ok(app, cx, "result_summary", json!({}));
        assert!(summary.contains("withheld"), "{summary}");
        ok(app, cx, "close_tab", json!({"index": 0}));
        ok(app, cx, "delete_connection", json!({"name": "cov"}));
        assert!(app.profile_names.is_empty());
    });
    draw(&mut cx);
}

/// The first dialog kind the assistant may open.
fn nexql_ddl_kind(app: &NexqlDesktopApp) -> String {
    let _ = app;
    let tools = super::super::agent_ui::app_command_tools();
    let tool = tools.iter().find(|t| t.name == "open_ddl_dialog").unwrap();
    tool.input_schema["properties"]["kind"]["enum"][0]
        .as_str()
        .unwrap()
        .to_string()
}

// ----- On a live server -------------------------------------------------------

#[gpui_kit::test]
fn the_assistant_on_a_live_server(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let config =
        format!("default_profile = \"cov_ai_live\"\n\n[profiles.cov_ai_live]\nurl = \"{url}\"\n");
    let (_dir, app, mut cx) = start_with(cx, &config);
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    // A table left by an earlier run is dropped without the lock question.
    app.update(&mut cx, |app, _| {
        use crate::connection_marks::{Mark, set};
        set(&app.env.state_store, Mark::LockForecastQuiet, "cov_ai_live").unwrap();
    });
    run_and_wait(
        &mut cx,
        &app,
        "DROP TABLE IF EXISTS cov_ai_t; CREATE TABLE cov_ai_t (id int PRIMARY KEY, note text); INSERT INTO cov_ai_t VALUES (1, 'x')",
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));

    // The model reads with a database tool, then asks to run a statement.
    let fake = Fake::start(vec![
        calls(
            "q1",
            "run_select",
            json!({"sql": "SELECT id, note FROM cov_ai_t"}),
        ),
        calls(
            "q2",
            "run_sql",
            json!({"sql": "INSERT INTO cov_ai_t VALUES (2, 'y')"}),
        ),
        says("Added."),
    ]);
    use_provider(&mut cx, &app, AiProviderKind::LmStudio, &fake.url);
    app.update(&mut cx, |app, cx| app.set_ai_mode(AgentMode::Agent, cx));
    send(&mut cx, &app, "add a row");
    let idx = waiting_call(&mut cx, &app);
    approve(&mut cx, &app, idx, Decision::Allow);
    idle(&mut cx, &app);
    let shown = chat(&cx, &app);
    assert!(shown.contains("Added."), "{shown}");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ai.previews["q1"].columns, ["id", "note"]);
        assert!(!app.current_tool_names().is_empty());
    });
    run_and_wait(&mut cx, &app, "SELECT count(*) FROM cov_ai_t");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("2"));

    // The second question reuses the tools.
    fake.push(says("Again."));
    send(&mut cx, &app, "and again?");
    idle(&mut cx, &app);

    // Window commands that need a connection.
    app.update_in(&mut cx, |app, window, cx| {
        app.agent_target.replace(None);
        app.ws.access_mode = AccessMode::Write;
        let state = ask_app(app, window, cx, "app_state", json!({}));
        assert!(
            state.content.contains("\"state\":\"connected\""),
            "{}",
            state.content
        );
        let dbs = ask_app(app, window, cx, "list_databases", json!({}));
        assert!(!dbs.is_error, "{}", dbs.content);
        let opened = ask_app(app, window, cx, "open_object", json!({"name": "cov_ai_t"}));
        assert!(!opened.is_error, "{}", opened.content);
        let missing = ask_app(
            app,
            window,
            cx,
            "connect_connection",
            json!({"name": "cov_ai_live", "database": "cov_ai_no_db"}),
        );
        assert!(
            missing.content.contains("no database"),
            "{}",
            missing.content
        );
        let again = ask_app(
            app,
            window,
            cx,
            "connect_connection",
            json!({"name": "cov_ai_live"}),
        );
        assert!(!again.is_error, "{}", again.content);
    });
    // A query started by the assistant is answered when it ends.
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.update_in(&mut cx, |app, window, cx| {
        app.run_app_command(
            nexql_ai::agent::AppRequest {
                name: "run_readonly_sql".into(),
                args: json!({"sql": "SELECT * FROM cov_ai_t"}),
                reply,
            },
            window,
            cx,
        );
    });
    wait_until(&mut cx, &app, "the query", |app, _| {
        app.ws.running.is_none()
    });
    let answered = answer.try_recv().unwrap();
    assert!(
        !answered.is_error && answered.content.contains("\"row_count\":2"),
        "{}",
        answered.content
    );

    // The panel's scope, approvals and index test on this connection.
    app.update(&mut cx, |app, cx| {
        assert!(app.host_tool_scope().is_some());
        assert!(app.host_panel_scope().is_some());
        assert!(!app.host_object_columns("public", "cov_ai_t").is_empty());
        let database = app.database_name();
        app.host_run_approved(
            ProposedSql {
                title: "t".into(),
                rationale: "r".into(),
                sql: "SELECT 41 + 1".into(),
            },
            Some(("cov_ai_live", &database)),
            cx,
        )
        .unwrap();
    });
    wait_until(&mut cx, &app, "the run", |app, _| app.ws.running.is_none());
    set_sql(&mut cx, &app, "");
    app.update(&mut cx, |app, cx| {
        let err = app.host_test_index("CREATE INDEX ON cov_ai_t (note)".into(), cx);
        assert!(err.is_err());
        // In Agent mode an empty editor hands the test to the agent, so
        // check the plain error in Ask mode.
        app.ai.mode = AgentMode::Ask;
        app.run_hypopg_what_if("CREATE INDEX ON cov_ai_t (note)".into(), cx);
        app.ai.mode = AgentMode::Agent;
    });
    assert!(last_error(&cx, &app).contains("Put the target SELECT"));
    set_sql(&mut cx, &app, "SELECT * FROM cov_ai_t WHERE note = 'x'");
    app.update(&mut cx, |app, cx| {
        app.run_hypopg_what_if("CREATE INDEX ON cov_ai_t (note)".into(), cx);
        assert!(app.ai.busy);
    });
    idle(&mut cx, &app);
    let shown = chat(&cx, &app);
    assert!(shown.contains("hypopg"), "{shown}");
    let handle = app.update(&mut cx, |app, cx| {
        app.host_test_index("CREATE INDEX ON cov_ai_t (note)".into(), cx)
    });
    assert!(handle.is_ok());

    // An agent CLI is served this window's tools for the connection.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let line = json!({"type": "stream_event", "event": {"delta":
            {"type": "text_delta", "text": "Served."}}});
        let program = fake_cli(
            dir.path(),
            "claude",
            &format!("cat >/dev/null\necho '{line}'"),
        );
        use_provider(&mut cx, &app, AiProviderKind::ClaudeCode, &program);
        app.update(&mut cx, |app, cx| app.new_chat(cx));
        send(&mut cx, &app, "hello");
        idle(&mut cx, &app);
        assert!(chat(&cx, &app).contains("Served."), "{}", chat(&cx, &app));
    }
    run_and_wait(&mut cx, &app, "DROP TABLE cov_ai_t");
    // The schema index the database tools built for this profile.
    let index = nexql_tools::session::default_index_root().join("dbindex");
    let _ = std::fs::remove_dir_all(index.join("cov_ai_live"));
}

// ----- NexQL AI ---------------------------------------------------------------

/// Points the gateway and GitHub at a local server for one test.
struct GatewayEnv(Vec<&'static str>);

impl GatewayEnv {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        for (name, value) in vars {
            // SAFETY: the tests that read these variables take `TEST_LOCK`.
            unsafe { std::env::set_var(name, value) };
        }
        Self(vars.iter().map(|(name, _)| *name).collect())
    }
}

impl Drop for GatewayEnv {
    fn drop(&mut self) {
        for name in &self.0 {
            // SAFETY: as in `set`.
            unsafe { std::env::remove_var(name) };
        }
    }
}

const SESSION_REPLY: &str = r#"{"access_token":"acc-1","refresh_token":"ref-1","expires_in":3600,"email":"ada@example.com","tier":"sponsor"}"#;
const USAGE_REPLY: &str = r#"{"tier":"sponsor","used":188000,"limit":3000000,"remaining":2812000,"resetAt":"2027-01-01T00:00:00.000Z"}"#;

fn raw_json(status: u16, body: &str) -> Canned {
    Canned {
        status,
        content_type: "application/json",
        body: body.into(),
        stall: false,
    }
}

fn nexql_note(cx: &mut VisualTestContext, app: &App) -> Option<(bool, String)> {
    app.read_with(cx, |a, _| a.ai_setup.nexql.note.clone())
}

fn type_license(cx: &mut VisualTestContext, app: &App, text: &str) {
    app.update_in(cx, |app, window, cx| {
        app.ai_setup.key_input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        });
        cx.notify();
    });
    draw(cx);
}

#[gpui_kit::test]
fn a_license_key_signs_in_to_nexql_ai_and_out_again(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    let fake = Fake::start(vec![
        raw_json(200, SESSION_REPLY),
        raw_json(200, USAGE_REPLY),
    ]);
    let _env = GatewayEnv::set(&[("NEXQL_API_BASE", &fake.url)]);
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    draw(&mut cx);

    // Nothing typed: it says so and sends nothing.
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_license(cx));
    assert_eq!(
        nexql_note(&mut cx, &app),
        Some((false, "Paste your NexQL license key first.".into()))
    );
    assert!(fake.requests().is_empty());

    type_license(&mut cx, &app, "NXQL-TEST-KEY");
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_license(cx));
    // A second press while it works does nothing.
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_license(cx));
    wait_until(&mut cx, &app, "the sign-in", |a, _| {
        !a.ai_setup.nexql.busy && a.ai_setup.nexql.allowance.is_some()
    });
    app.read_with(&cx, |a, cx| {
        assert_eq!(
            a.ai_setup.nexql.who.as_deref(),
            Some("ada@example.com (Sponsor)")
        );
        assert_eq!(
            a.ai_setup.nexql.allowance.as_deref(),
            Some("2.8M of 3.0M tokens left this month")
        );
        assert!(
            a.ai_setup
                .saved_keys
                .contains_key(&AiProviderKind::NexqlFree)
        );
        assert!(a.ai_setup.key_input.read(cx).value().is_empty());
        assert!(a.ai_ready());
    });
    assert!(fake.requests()[0].contains("NXQL-TEST-KEY"));
    assert!(fake.requests()[1].to_lowercase().contains("bearer acc-1"));
    draw(&mut cx);

    act(&mut cx, &app, |app, _, cx| app.nexql_sign_out(cx));
    app.read_with(&cx, |a, _| {
        assert_eq!(a.ai_setup.nexql.who, None);
        assert_eq!(a.ai_setup.nexql.note, Some((true, "Signed out.".into())));
        assert!(a.ai_setup.saved_keys.is_empty());
        assert!(!a.ai_ready());
    });
    crate::ai_session::delete();
}

#[gpui_kit::test]
fn a_refused_license_says_why_and_leaves_nothing_saved(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    let fake = Fake::start(vec![raw_json(400, r#"{"error":"License not found"}"#)]);
    let _env = GatewayEnv::set(&[("NEXQL_API_BASE", &fake.url)]);
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    type_license(&mut cx, &app, "NXQL-NOPE");
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_license(cx));
    wait_until(&mut cx, &app, "the answer", |a, _| !a.ai_setup.nexql.busy);
    let (good, why) = nexql_note(&mut cx, &app).unwrap();
    assert!(!good && why.contains("License not found"), "{why}");
    app.read_with(&cx, |a, _| {
        assert!(a.ai_setup.nexql.who.is_none() && a.ai_setup.saved_keys.is_empty());
    });
    assert!(crate::ai_session::load().is_none());
}

#[gpui_kit::test]
fn github_signs_a_free_user_in_through_the_device_code(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    let device = r#"{"device_code":"dc","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":1}"#;
    let fake = Fake::start(vec![
        raw_json(200, device),
        raw_json(200, r#"{"error":"authorization_pending"}"#),
        raw_json(200, r#"{"access_token":"gho_test"}"#),
        raw_json(
            200,
            r#"{"access_token":"acc-2","refresh_token":"ref-2","expires_in":3600,"email":null,"tier":"free"}"#,
        ),
        raw_json(
            200,
            r#"{"tier":"free","used":1000,"limit":600000,"remaining":599000,"resetAt":""}"#,
        ),
    ]);

    // A build without a GitHub app id explains itself.
    {
        let _env = GatewayEnv::set(&[("NEXQL_GITHUB_CLIENT_ID", "")]);
        let (_dir, app, mut cx) = start(cx);
        settings_page(&mut cx, &app);
        use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
        act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_github(cx));
        let (good, why) = nexql_note(&mut cx, &app).unwrap();
        assert!(!good && why.contains("not set up"), "{why}");
        assert!(fake.requests().is_empty());
    }

    let _env = GatewayEnv::set(&[
        ("NEXQL_GITHUB_CLIENT_ID", "cid"),
        ("NEXQL_GITHUB_BASE", &fake.url),
        ("NEXQL_API_BASE", &fake.url),
    ]);
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_github(cx));
    wait_until(&mut cx, &app, "the sign-in", |a, _| {
        !a.ai_setup.nexql.busy && a.ai_setup.nexql.allowance.is_some()
    });
    app.read_with(&cx, |a, _| {
        assert_eq!(a.ai_setup.nexql.who.as_deref(), Some("Free plan"));
        assert!(a.ai_setup.nexql.code.is_none());
        assert!(
            a.ai_setup
                .saved_keys
                .contains_key(&AiProviderKind::NexqlFree)
        );
    });
    assert!(fake.requests()[0].contains("\"client_id\":\"cid\""));
    assert!(fake.requests()[3].contains("gho_test"));
    crate::ai_session::delete();
}

#[gpui_kit::test]
fn the_github_code_is_copied_and_the_wait_can_be_cancelled(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    // The next poll is a minute away, so the sign-in stays open.
    let device = r#"{"device_code":"dc","user_code":"WXYZ-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":60}"#;
    let fake = Fake::start(vec![raw_json(200, device)]);
    let _env = GatewayEnv::set(&[
        ("NEXQL_GITHUB_CLIENT_ID", "cid"),
        ("NEXQL_GITHUB_BASE", &fake.url),
    ]);
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_github(cx));
    wait_until(&mut cx, &app, "the code", |a, _| {
        a.ai_setup.nexql.code.is_some()
    });
    let clipboard =
        |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(clipboard(&mut cx).as_deref(), Some("WXYZ-1234"));
    draw(&mut cx);

    // Something else was copied since.
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("other".into()));
    act(&mut cx, &app, |app, _, cx| app.copy_nexql_code(cx));
    assert_eq!(clipboard(&mut cx).as_deref(), Some("WXYZ-1234"));

    act(&mut cx, &app, |app, _, cx| app.nexql_cancel_github(cx));
    // A code that was still on its way changes nothing.
    act(&mut cx, &app, |app, window, cx| {
        let late = super::super::ai_setup::NexqlAiEvent::Code {
            user_code: "LATE-0000".into(),
            uri: "https://github.com/login/device".into(),
        };
        app.on_nexql_ai(late, window, cx);
    });
    app.read_with(&cx, |a, _| {
        assert!(!a.ai_setup.nexql.busy);
        assert!(a.ai_setup.nexql.code.is_none());
        assert!(a.ai_setup.nexql.note.is_none());
    });
    assert_eq!(clipboard(&mut cx).as_deref(), Some("WXYZ-1234"));
}

#[gpui_kit::test]
fn a_github_sign_in_that_is_denied_says_so(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::ai_session::delete();
    let device = r#"{"device_code":"dc","user_code":"WXYZ-0000","verification_uri":"https://github.com/login/device","expires_in":900,"interval":1}"#;
    let fake = Fake::start(vec![
        raw_json(200, device),
        raw_json(200, r#"{"error":"access_denied"}"#),
    ]);
    let _env = GatewayEnv::set(&[
        ("NEXQL_GITHUB_CLIENT_ID", "cid"),
        ("NEXQL_GITHUB_BASE", &fake.url),
    ]);
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    act(&mut cx, &app, |app, _, cx| app.nexql_sign_in_github(cx));
    wait_until(&mut cx, &app, "the answer", |a, _| !a.ai_setup.nexql.busy);
    let (good, why) = nexql_note(&mut cx, &app).unwrap();
    assert!(!good && why.contains("cancelled"), "{why}");
    assert!(crate::ai_session::load().is_none());
}

#[gpui_kit::test]
fn a_saved_nexql_session_is_found_at_startup_and_an_unsigned_chat_asks_to_sign_in(
    cx: &mut TestAppContext,
) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let settings = || Settings {
        onboarding_done: true,
        connect_at_startup: true,
        ai: nexql_ai::AiProviderConfig::default().switched_to(AiProviderKind::NexqlFree),
        ..Default::default()
    };

    // Not signed in: the chat says what to do.
    crate::ai_session::delete();
    let dir = tempfile::tempdir().unwrap();
    let (app, mut vcx) = open_app_with_settings(cx, dir.path(), "", store(), settings());
    vcx.simulate_resize(gpui_kit::size(gpui_kit::px(1600.), gpui_kit::px(2400.)));
    app.update(&mut vcx, |app, cx| {
        app.ai_drawer_open = true;
        cx.notify();
    });
    draw(&mut vcx);
    wait_until(&mut vcx, &app, "the startup look-up", |a, _| {
        a.ai_setup.keys_scanned
    });
    app.read_with(&vcx, |a, _| {
        assert!(!a.ai_ready());
        assert!(a.ai_setup.nexql.who.is_none());
    });
    draw(&mut vcx);

    // Signed in before: found at startup, with the allowance.
    // The first window's look-up may still be running and ask as well.
    let fake = Fake::start(vec![raw_json(200, USAGE_REPLY), raw_json(200, USAGE_REPLY)]);
    let _env = GatewayEnv::set(&[("NEXQL_API_BASE", &fake.url)]);
    crate::ai_session::save(&nexql_ai::gateway::GatewaySession {
        access_token: "acc-3".into(),
        refresh_token: "ref-3".into(),
        expires_at: nexql_ai::gateway::now_secs() + 3600,
        email: Some("grace@example.com".into()),
        tier: Some("sponsor".into()),
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (app, mut vcx) = open_app_with_settings(cx, dir.path(), "", store(), settings());
    wait_until(&mut vcx, &app, "the saved session", |a, _| {
        a.ai_setup.nexql.allowance.is_some()
    });
    app.read_with(&vcx, |a, _| {
        assert_eq!(
            a.ai_setup.nexql.who.as_deref(),
            Some("grace@example.com (Sponsor)")
        );
        assert!(a.ai_ready());
    });
    crate::ai_session::delete();
}

#[gpui_kit::test]
fn nexql_ai_asks_for_a_sign_in_and_shows_the_account_once_it_has_one(cx: &mut TestAppContext) {
    let _turn = crate::ai_session::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_dir, app, mut cx) = start(cx);
    settings_page(&mut cx, &app);
    use_provider(&mut cx, &app, AiProviderKind::NexqlFree, "");
    let status = |cx: &VisualTestContext, app: &App| {
        app.read_with(cx, |a, _| {
            super::super::ai_setup::key_status(
                &a.ai_setup,
                &a.env.settings.ai,
                AiProviderKind::NexqlFree,
            )
        })
    };
    assert_eq!(status(&cx, &app), ("Sign in to start", false));
    app.read_with(&cx, |a, _| assert!(!a.ai_ready()));
    draw(&mut cx);

    // A finished GitHub sign-in marks the provider ready and names the account.
    app.update(&mut cx, |app, cx| {
        let session = nexql_ai::gateway::GatewaySession {
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at: i64::MAX / 2,
            email: Some("ada@example.com".into()),
            tier: Some("free".into()),
        };
        app.ai_setup.saved_keys.insert(
            AiProviderKind::NexqlFree,
            crate::ai_keys::KeyHome::EncryptedFile,
        );
        app.ai_setup.nexql.who = Some(session.who());
        cx.notify();
    });
    assert_eq!(status(&cx, &app), ("Signed in", true));
    app.read_with(&cx, |a, _| {
        assert!(a.ai_ready());
        assert_eq!(
            a.ai_setup.nexql.who.as_deref(),
            Some("ada@example.com (Free)")
        );
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn clipboard_images_attach_validate_and_remove(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let png = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, vec![1, 2, 3, 4]);
    let bmp = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Bmp, vec![1, 2, 3, 4]);
    let big =
        gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Jpeg, vec![0; 5 * 1024 * 1024 + 1]);

    act(&mut cx, &app, |app, _, cx| {
        app.attach_clipboard_image(&png, cx);
        app.attach_clipboard_image(&bmp, cx);
        app.attach_clipboard_image(&big, cx);
    });
    app.read_with(&cx, |a, _| {
        assert_eq!(a.ai.images.len(), 1);
        assert_eq!(a.ai.images[0].label, "pasted-image-1.png");
        assert_eq!(a.ai.images[0].mime_type, "image/png");
    });

    act(&mut cx, &app, |app, _, cx| {
        app.attach_clipboard_image(&png, cx);
    });
    app.read_with(&cx, |a, _| {
        assert_eq!(a.ai.images.len(), 2);
        assert_eq!(a.ai.images[1].label, "pasted-image-2.png");
    });

    act(&mut cx, &app, |app, _, cx| {
        app.remove_chat_image(0, cx);
    });
    app.read_with(&cx, |a, _| {
        assert_eq!(a.ai.images.len(), 1);
        assert_eq!(a.ai.images[0].label, "pasted-image-2.png");
    });
}

#[gpui_kit::test]
fn hypopg_in_agent_mode_delegates_when_offline(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    let fake = Fake::start(vec![json_reply(
        200,
        json!({"choices":[{"message":{"content":"Checking hypopg."}}]}),
    )]);
    use_provider(&mut cx, &app, AiProviderKind::Custom, &fake.url);
    act(&mut cx, &app, |app, _, cx| {
        app.set_ai_mode(AgentMode::Agent, cx);
        app.run_hypopg_what_if("CREATE INDEX idx_t_a ON t (a);".into(), cx);
    });
    idle(&mut cx, &app);
    let text = chat(&cx, &app);
    assert!(!text.contains("Connect to PostgreSQL first"), "{text}");
    assert!(text.contains("hypopg"), "{text}");
    assert!(text.contains("idx_t_a"), "{text}");
}

#[gpui_kit::test]
fn cleanup_bot_tabs_only_removes_untouched_bot_tabs(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    app.update_in(&mut cx, |app, window, cx| {
        // Existing user tab(s).
        let base = app.tabs.len();
        assert!(base >= 1);
        let user_id = app.tabs[0].id;

        // Simulate bot creating a new tab and running a scratch query.
        let before = app.before_bot_command();
        app.open_tab(None, "SELECT 2".into(), window, cx);
        let bot_idx = app.tabs.len() - 1;
        let bot_id = app.tabs[bot_idx].id;
        app.panel_open = true;
        app.mark_bot_changes("run_readonly_sql", &before);
        assert_eq!(app.tabs.len(), base + 1);
        assert!(!app.bot_marks.is_bot_created_tab(user_id));
        assert!(app.bot_marks.is_bot_created_tab(bot_id));

        // Passing both user tab index 0 and the bot tab index only closes the bot tab.
        let res = ask_app(
            app,
            window,
            cx,
            "cleanup_bot_tabs",
            json!({"tab_indices": [0, bot_idx]}),
        );
        assert!(!res.is_error, "{}", res.content);
        assert!(
            res.content.contains("closed 1 temporary tab"),
            "{}",
            res.content
        );
        assert!(
            res.content.contains("cleared scratch results"),
            "{}",
            res.content
        );
        assert_eq!(app.tabs.len(), base);
        assert_eq!(app.tabs[0].id, user_id);
        assert!(!app.panel_open);
    });
}

#[gpui_kit::test]
fn auto_cleanup_closes_scratch_tabs_unless_requested_or_touched(cx: &mut TestAppContext) {
    let (_dir, app, mut cx) = start(cx);
    app.update_in(&mut cx, |app, window, cx| {
        let base = app.tabs.len();
        let user_id = app.tabs[0].id;

        // Scratch tab is automatically closed and previous tab restored.
        app.ai.turn_keep_tabs = false;
        app.ai.turn_prev_tab = Some(user_id);
        let before = app.before_bot_command();
        app.open_tab(None, "SELECT 99".into(), window, cx);
        app.panel_open = true;
        app.mark_bot_changes("run_readonly_sql", &before);
        app.auto_cleanup_bot_tabs(window, cx);
        assert_eq!(app.tabs.len(), base);
        assert_eq!(app.tabs[app.active_tab].id, user_id);
        assert!(!app.panel_open);

        // When user asked to keep/open tabs, scratch tab stays open.
        app.ai.turn_keep_tabs = true;
        let before = app.before_bot_command();
        app.open_tab(None, "SELECT 100".into(), window, cx);
        let kept_id = app.tabs.last().unwrap().id;
        app.mark_bot_changes("run_readonly_sql", &before);
        app.auto_cleanup_bot_tabs(window, cx);
        assert_eq!(app.tabs.len(), base + 1);
        assert!(app.tabs.iter().any(|t| t.id == kept_id));

        // When user interacts with the scratch tab, it is never auto-closed.
        app.ai.turn_keep_tabs = false;
        app.use_bot_surface(crate::app::bot_marks::BotSurface::Tab(kept_id), cx);
        app.auto_cleanup_bot_tabs(window, cx);
        assert_eq!(app.tabs.len(), base + 1);
        assert!(app.tabs.iter().any(|t| t.id == kept_id));
    });
}
