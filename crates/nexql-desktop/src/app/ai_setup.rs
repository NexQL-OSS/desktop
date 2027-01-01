//! Choosing an AI provider: saving its key, listing its models, testing it.
//! The Settings page (`settings_pages/ai.rs`) draws this state.

use std::collections::BTreeMap;

use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, Context, Entity, ScrollHandle, Window};
use nexql_ai::gateway::{self, GatewaySession, GithubPoll};
use nexql_ai::{AiClient, AiProviderConfig, AiProviderKind, resolve_effective_api_key};

use super::{NexqlDesktopApp, UiEvent};
use crate::ai_keys::{self, KeyHome};
use crate::ai_session;

/// A result line: `true` for good news.
pub(super) type Note = (bool, String);

pub(super) struct AiSetup {
    /// Where the person types a new key. Cleared once it is saved.
    pub key_input: Entity<InputState>,
    /// The search box of the model picker in the chat.
    pub model_search: Entity<InputState>,
    /// Whether the model dropdown combobox in AI Settings is open.
    pub model_menu_open: bool,
    /// Search/custom-id input inside the AI Settings model dropdown combobox.
    pub settings_model_search: Entity<InputState>,
    /// Persistent scroll handle for the AI Settings model dropdown list.
    pub settings_model_scroll: ScrollHandle,
    pub saved_keys: BTreeMap<AiProviderKind, KeyHome>,
    pub keys_scanned: bool,
    pub models: BTreeMap<AiProviderKind, Vec<String>>,
    pub fetching_models: bool,
    pub model_note: Option<Note>,
    pub testing: bool,
    pub test: Option<Note>,
    pub key_note: Option<Note>,
    pub saving_key: bool,
    pub show_advanced: bool,
    pub nexql: NexqlAccount,
}

/// The NexQL AI sign-in, as the settings page shows it.
#[derive(Default)]
pub(super) struct NexqlAccount {
    /// "ada@example.com (Free)" while signed in.
    pub who: Option<String>,
    /// "412k of 600k tokens left this month".
    pub allowance: Option<String>,
    pub busy: bool,
    /// The GitHub code to type, and where: shown while waiting.
    pub code: Option<(String, String)>,
    /// The GitHub sign-in that is under way, to stop it.
    pub github: Option<tokio::task::AbortHandle>,
    pub note: Option<Note>,
}

/// What the sign-in tells the window as it goes.
#[derive(Debug)]
pub(crate) enum NexqlAiEvent {
    /// The saved session, looked up at start or after a sign-in.
    Session {
        who: Option<String>,
        allowance: Option<String>,
    },
    /// GitHub gave a code to type at the address.
    Code { user_code: String, uri: String },
    /// Signed in and saved; the session is also on disk.
    SignedIn(Result<(GatewaySession, KeyHome), String>),
}

impl AiSetup {
    pub fn new(window: &mut Window, cx: &mut gpui_kit::App) -> Self {
        let key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your key")
                .masked(true)
        });
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let settings_model_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search models or type a custom id…")
        });
        Self {
            key_input,
            model_search,
            model_menu_open: false,
            settings_model_search,
            settings_model_scroll: ScrollHandle::new(),
            saved_keys: BTreeMap::new(),
            keys_scanned: false,
            models: BTreeMap::new(),
            fetching_models: false,
            model_note: None,
            testing: false,
            test: None,
            key_note: None,
            saving_key: false,
            show_advanced: false,
            nexql: NexqlAccount::default(),
        }
    }

    /// Forgets what was learned about the previous provider.
    pub fn reset_for_provider(&mut self) {
        self.model_menu_open = false;
        self.settings_model_scroll = ScrollHandle::new();
        self.model_note = None;
        self.test = None;
        self.key_note = None;
        self.nexql.note = None;
    }
}

/// Human-friendly display metadata for a model entry in the chat picker and
/// the AI settings page.
pub(super) struct ModelMeta {
    pub title: String,
    pub subtitle: Option<&'static str>,
    pub badge: Option<&'static str>,
}

/// Maps a `(provider, model)` pair to its display title, one-line description,
/// and optional tier/locality badge.
pub(super) fn model_meta(kind: AiProviderKind, model: Option<&str>) -> ModelMeta {
    match (kind, model) {
        (AiProviderKind::NexqlFree, Some("smart")) => ModelMeta {
            title: "Smart".into(),
            subtitle: Some("Fast everyday SQL and answers"),
            badge: Some("Free"),
        },
        (AiProviderKind::NexqlFree, Some("engineer")) => ModelMeta {
            title: "Engineer".into(),
            subtitle: Some("Deeper query tuning and analysis"),
            badge: Some("Sponsor"),
        },
        (AiProviderKind::NexqlFree, Some("architect")) => ModelMeta {
            title: "Architect".into(),
            subtitle: Some("Complex schemas and migrations"),
            badge: Some("Singularity"),
        },
        (AiProviderKind::Offline, _) => ModelMeta {
            title: "Offline advisor".into(),
            subtitle: Some("Local rules for plans and indexes · no network"),
            badge: Some("Local"),
        },
        (k, Some("auto")) if k.is_cli() => ModelMeta {
            title: "Auto".into(),
            subtitle: Some("Use the CLI's default model"),
            badge: Some("CLI"),
        },
        (AiProviderKind::ClaudeCode, Some("opus")) => ModelMeta {
            title: "Opus".into(),
            subtitle: Some("Most capable for complex tasks"),
            badge: None,
        },
        (AiProviderKind::ClaudeCode, Some("sonnet")) => ModelMeta {
            title: "Sonnet".into(),
            subtitle: Some("Balanced speed and intelligence"),
            badge: None,
        },
        (AiProviderKind::ClaudeCode, Some("haiku")) => ModelMeta {
            title: "Haiku".into(),
            subtitle: Some("Fastest for quick questions"),
            badge: None,
        },
        (AiProviderKind::Anthropic, Some(m)) if m.contains("opus") => ModelMeta {
            title: m.to_string(),
            subtitle: Some("Most capable for complex tasks"),
            badge: None,
        },
        (AiProviderKind::Anthropic, Some(m)) if m.contains("sonnet") => ModelMeta {
            title: m.to_string(),
            subtitle: Some("Balanced speed and intelligence"),
            badge: None,
        },
        (AiProviderKind::Anthropic, Some(m)) if m.contains("haiku") => ModelMeta {
            title: m.to_string(),
            subtitle: Some("Fastest for quick questions"),
            badge: None,
        },
        (k, None) => ModelMeta {
            title: format!("Use {}", k.short_label()),
            subtitle: Some(k.blurb()),
            badge: k.is_local().then_some("Local"),
        },
        (k, Some(m)) => ModelMeta {
            title: m.to_string(),
            subtitle: None,
            badge: k.is_local().then_some("Local"),
        },
    }
}

/// What the page says about a provider's key, and whether it is ready to use.
pub(super) fn key_status(
    setup: &AiSetup,
    cfg: &AiProviderConfig,
    kind: AiProviderKind,
) -> (&'static str, bool) {
    match kind {
        AiProviderKind::Offline => ("No network", true),
        AiProviderKind::NexqlFree => {
            if setup.saved_keys.contains_key(&kind) {
                ("Signed in", true)
            } else {
                ("Sign in to start", false)
            }
        }
        k if k.is_cli() => {
            let program = if cfg.kind == k {
                cfg.program()
            } else {
                k.default_base_url()
            };
            if nexql_ai::agent::find_program(program).is_some() {
                ("Installed", true)
            } else {
                ("Not installed", false)
            }
        }
        AiProviderKind::LocalOllama | AiProviderKind::LmStudio => ("On this machine", true),
        _ if setup.saved_keys.contains_key(&kind) => ("Key saved", true),
        _ => {
            let probe = AiProviderConfig {
                kind,
                api_key_env: if cfg.kind == kind {
                    cfg.api_key_env.clone()
                } else {
                    kind.default_api_key_env().into()
                },
                ..Default::default()
            };
            if nexql_ai::resolve_api_key(&probe).is_some() {
                ("Key from environment", true)
            } else if kind == AiProviderKind::Custom {
                ("Key optional", true)
            } else {
                ("Needs a key", false)
            }
        }
    }
}

impl NexqlDesktopApp {
    /// Looks up which providers already have a saved key. Off the UI thread:
    /// the keyring may be slow to answer.
    pub(super) fn scan_ai_keys(&mut self, cx: &mut Context<Self>) {
        if self.ai_setup.keys_scanned {
            return;
        }
        self.ai_setup.keys_scanned = true;
        let events = self.events.clone();
        self.env.runtime.spawn_blocking(move || {
            let mut found = BTreeMap::new();
            for kind in AiProviderKind::ALL {
                if kind.needs_sign_in() {
                    if let Some((_, home)) = ai_session::load() {
                        found.insert(kind, home);
                    }
                } else if (kind.needs_key() || kind == AiProviderKind::Custom)
                    && let Some((_, home)) = ai_keys::load_key(kind)
                {
                    found.insert(kind, home);
                }
            }
            let _ = events.send(UiEvent::AiKeys(found));
        });
        cx.notify();
    }

    /// The AI settings with the Settings page's unsaved fields applied.
    pub(super) fn ai_config_from_form(&self, cx: &gpui_kit::App) -> AiProviderConfig {
        let mut cfg = self.env.settings.ai.clone();
        let form = &self.settings_form;
        cfg.model = self.form_value(&form.ai_model, cx);
        cfg.base_url = self.form_value(&form.ai_base_url, cx);
        cfg.api_key_env = self.form_value(&form.ai_key_env, cx);
        cfg
    }

    pub(super) fn save_ai_key(&mut self, cx: &mut Context<Self>) {
        let typed = self.ai_setup.key_input.read(cx).value().trim().to_string();
        let kind = self.env.settings.ai.kind;
        if typed.is_empty() {
            self.ai_setup.key_note = Some((false, "Paste a key first.".into()));
            cx.notify();
            return;
        }
        self.ai_setup.saving_key = true;
        self.ai_setup.key_note = None;
        let events = self.events.clone();
        self.env.runtime.spawn_blocking(move || {
            let result = ai_keys::save_key(kind, &typed);
            let _ = events.send(UiEvent::AiKeySaved { kind, result });
        });
        cx.notify();
    }

    pub(super) fn remove_ai_key(&mut self, cx: &mut Context<Self>) {
        let kind = self.env.settings.ai.kind;
        self.ai_setup.saved_keys.remove(&kind);
        self.ai_setup.key_note = Some((true, "Key removed.".into()));
        self.ai_setup.test = None;
        self.env
            .runtime
            .spawn_blocking(move || ai_keys::delete_key(kind));
        cx.notify();
    }

    pub(super) fn fetch_ai_models(&mut self, cx: &mut Context<Self>) {
        if self.ai_setup.fetching_models {
            return;
        }
        let cfg = self.ai_config_from_form(cx);
        let kind = cfg.kind;
        let typed = self.ai_setup.key_input.read(cx).value().trim().to_string();
        self.ai_setup.fetching_models = true;
        self.ai_setup.model_note = None;
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let key = key_for(&cfg, &typed).await;
            let result = AiClient
                .list_models(&cfg, key.as_deref())
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::AiModels { kind, result });
        });
        cx.notify();
    }

    pub(super) fn test_ai_connection(&mut self, cx: &mut Context<Self>) {
        if self.ai_setup.testing {
            return;
        }
        let cfg = self.ai_config_from_form(cx);
        let kind = cfg.kind;
        let typed = self.ai_setup.key_input.read(cx).value().trim().to_string();
        self.ai_setup.testing = true;
        self.ai_setup.test = None;
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let key = key_for(&cfg, &typed).await;
            let result = AiClient
                .test_connection(&cfg, key.as_deref())
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::AiTest { kind, result });
        });
        cx.notify();
    }

    pub(super) fn on_ai_keys(
        &mut self,
        found: BTreeMap<AiProviderKind, KeyHome>,
        cx: &mut Context<Self>,
    ) {
        self.ai_setup.saved_keys = found;
        cx.notify();
    }

    pub(super) fn on_ai_key_saved(
        &mut self,
        kind: AiProviderKind,
        result: Result<KeyHome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ai_setup.saving_key = false;
        match result {
            Ok(home) => {
                self.ai_setup.saved_keys.insert(kind, home);
                self.publish(super::windows::Change::AiKeys(
                    self.ai_setup.saved_keys.clone(),
                ));
                self.ai_setup.key_note = Some((true, format!("Key saved in {}.", home.label())));
                self.ai_setup
                    .key_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(why) => self.ai_setup.key_note = Some((false, why)),
        }
        cx.notify();
    }

    pub(super) fn on_ai_models(
        &mut self,
        kind: AiProviderKind,
        result: Result<Vec<String>, String>,
        cx: &mut Context<Self>,
    ) {
        self.ai_setup.fetching_models = false;
        match result {
            Ok(models) if models.is_empty() => {
                self.ai_setup.model_note = Some((
                    false,
                    "The provider returned no models. Type a model id.".into(),
                ));
            }
            Ok(models) => {
                self.ai_setup.model_note =
                    Some((true, format!("{} models available.", models.len())));
                self.ai_setup.models.insert(kind, models);
            }
            Err(why) => self.ai_setup.model_note = Some((false, why)),
        }
        cx.notify();
    }

    pub(super) fn on_ai_test(
        &mut self,
        kind: AiProviderKind,
        result: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.ai_setup.testing = false;
        if kind != self.env.settings.ai.kind {
            return; // The person switched provider while it ran.
        }
        self.ai_setup.test = Some(match result {
            Ok(model) => (
                true,
                format!("Connected. The provider answered as {model}."),
            ),
            Err(why) => (false, why),
        });
        cx.notify();
    }
}

/// The key to send: what was typed, else what was saved, else the environment.
pub(super) async fn key_for(cfg: &AiProviderConfig, typed: &str) -> Option<String> {
    let kind = cfg.kind;
    if kind.needs_sign_in() {
        // The box holds a license key being typed, not a credential to send.
        return ai_session::access_token().await;
    }
    let typed = typed.to_string();
    let saved = if typed.is_empty() {
        tokio::task::spawn_blocking(move || ai_keys::load_key(kind).map(|(k, _)| k))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    resolve_effective_api_key(
        cfg,
        Some(&typed)
            .filter(|t| !t.is_empty())
            .map(String::as_str)
            .or(saved.as_deref()),
    )
}

impl NexqlDesktopApp {
    /// Reads the saved NexQL AI session and, when there is one, what is left
    /// of this month's allowance.
    pub(super) fn scan_nexql_session(&mut self, cx: &mut Context<Self>) {
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let loaded = tokio::task::spawn_blocking(ai_session::load)
                .await
                .ok()
                .flatten();
            let Some((session, _)) = loaded else {
                let _ = events.send(UiEvent::NexqlAi(NexqlAiEvent::Session {
                    who: None,
                    allowance: None,
                }));
                return;
            };
            let who = session.who();
            // Renews the session when it is about to end.
            let allowance = match ai_session::access_token().await {
                Some(token) => {
                    let fresh = GatewaySession {
                        access_token: token,
                        ..session
                    };
                    gateway::allowance(&AiClient, &gateway::api_base(), &fresh)
                        .await
                        .ok()
                        .map(|a| a.summary())
                }
                None => None,
            };
            let _ = events.send(UiEvent::NexqlAi(NexqlAiEvent::Session {
                who: Some(who),
                allowance,
            }));
        });
        cx.notify();
    }

    /// Free sign-in: GitHub's device flow, then the gateway's free session.
    pub(super) fn nexql_sign_in_github(&mut self, cx: &mut Context<Self>) {
        if self.ai_setup.nexql.busy {
            return;
        }
        let Some(client_id) = gateway::github_client_id() else {
            self.ai_setup.nexql.note = Some((
                false,
                "GitHub sign-in is not set up in this build. Sign in with your NexQL license instead, or use another provider.".into(),
            ));
            cx.notify();
            return;
        };
        self.ai_setup.nexql.busy = true;
        self.ai_setup.nexql.note = None;
        self.ai_setup.nexql.code = None;
        let events = self.events.clone();
        let task = self.env.runtime.spawn(async move {
            let result = match github_sign_in(&client_id, &events).await {
                Ok(session) => save_session(session).await,
                Err(why) => Err(why),
            };
            let _ = events.send(UiEvent::NexqlAi(NexqlAiEvent::SignedIn(result)));
        });
        self.ai_setup.nexql.github = Some(task.abort_handle());
        cx.notify();
    }

    /// Stops waiting for GitHub, so another way to sign in can be used.
    pub(super) fn nexql_cancel_github(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.ai_setup.nexql.github.take() else {
            return;
        };
        task.abort();
        self.ai_setup.nexql.busy = false;
        self.ai_setup.nexql.code = None;
        cx.notify();
    }

    /// Puts the GitHub code on the clipboard.
    pub(super) fn copy_nexql_code(&self, cx: &mut Context<Self>) {
        if let Some((code, _)) = &self.ai_setup.nexql.code {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(code.clone()));
        }
    }

    /// Paid sign-in with the license key typed in the box.
    pub(super) fn nexql_sign_in_license(&mut self, cx: &mut Context<Self>) {
        let typed = self.ai_setup.key_input.read(cx).value().trim().to_string();
        if self.ai_setup.nexql.busy {
            return;
        }
        if typed.is_empty() {
            self.ai_setup.nexql.note = Some((false, "Paste your NexQL license key first.".into()));
            cx.notify();
            return;
        }
        self.ai_setup.nexql.busy = true;
        self.ai_setup.nexql.note = None;
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let (id, name) = tokio::task::spawn_blocking(ai_session::device)
                .await
                .unwrap_or_else(|_| ("nexql-desktop".into(), "NexQL Desktop".into()));
            let result = match gateway::sign_in_with_license(
                &AiClient,
                &gateway::api_base(),
                &typed,
                &id,
                &name,
            )
            .await
            {
                Ok(session) => save_session(session).await,
                Err(e) => Err(e.to_string()),
            };
            let _ = events.send(UiEvent::NexqlAi(NexqlAiEvent::SignedIn(result)));
        });
        cx.notify();
    }

    pub(super) fn nexql_sign_out(&mut self, cx: &mut Context<Self>) {
        self.env.runtime.spawn_blocking(ai_session::delete);
        self.ai_setup.saved_keys.remove(&AiProviderKind::NexqlFree);
        self.ai_setup.nexql = NexqlAccount {
            note: Some((true, "Signed out.".into())),
            ..NexqlAccount::default()
        };
        self.publish(super::windows::Change::AiKeys(
            self.ai_setup.saved_keys.clone(),
        ));
        cx.notify();
    }

    pub(super) fn on_nexql_ai(
        &mut self,
        event: NexqlAiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            NexqlAiEvent::Session { who, allowance } => {
                self.ai_setup.nexql.who = who;
                self.ai_setup.nexql.allowance = allowance;
            }
            NexqlAiEvent::Code { user_code, uri } => {
                // Sent just before the sign-in was cancelled.
                if self.ai_setup.nexql.github.is_none() {
                    return;
                }
                // Copied first: the browser covers this window.
                self.ai_setup.nexql.code = Some((user_code, uri.clone()));
                self.copy_nexql_code(cx);
                cx.open_url(&uri);
            }
            NexqlAiEvent::SignedIn(result) => {
                self.ai_setup.nexql.busy = false;
                self.ai_setup.nexql.code = None;
                self.ai_setup.nexql.github = None;
                match result {
                    Ok((session, home)) => {
                        self.ai_setup.nexql.who = Some(session.who());
                        self.ai_setup.nexql.note = Some((true, "Signed in.".into()));
                        self.ai_setup
                            .saved_keys
                            .insert(AiProviderKind::NexqlFree, home);
                        self.publish(super::windows::Change::AiKeys(
                            self.ai_setup.saved_keys.clone(),
                        ));
                        self.ai_setup
                            .key_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        self.scan_nexql_session(cx);
                    }
                    Err(why) => self.ai_setup.nexql.note = Some((false, why)),
                }
            }
        }
        cx.notify();
    }
}

/// Runs GitHub's device flow to the end and trades the result for a gateway
/// session. Tells the window the code to type as soon as GitHub has one.
async fn github_sign_in(
    client_id: &str,
    events: &tokio::sync::mpsc::UnboundedSender<UiEvent>,
) -> Result<GatewaySession, String> {
    let (device_url, token_url) = gateway::github_urls();
    let device = gateway::github_start(&AiClient, &device_url, client_id)
        .await
        .map_err(|e| e.to_string())?;
    let _ = events.send(UiEvent::NexqlAi(NexqlAiEvent::Code {
        user_code: device.user_code.clone(),
        uri: device.verification_uri.clone(),
    }));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(device.expires_in);
    let mut every = device.interval;
    let token = loop {
        tokio::time::sleep(std::time::Duration::from_secs(every)).await;
        if std::time::Instant::now() >= deadline {
            return Err("The code expired. Start again.".into());
        }
        match gateway::github_poll(&AiClient, &token_url, client_id, &device.device_code)
            .await
            .map_err(|e| e.to_string())?
        {
            GithubPoll::Pending => {}
            GithubPoll::SlowDown => every += 5,
            GithubPoll::Token(token) => break token,
            GithubPoll::Failed(why) => return Err(why),
        }
    };
    let (id, name) = tokio::task::spawn_blocking(ai_session::device)
        .await
        .unwrap_or_else(|_| ("nexql-desktop".into(), "NexQL Desktop".into()));
    gateway::sign_in_with_github(&AiClient, &gateway::api_base(), &token, &id, &name)
        .await
        .map_err(|e| e.to_string())
}

/// Stores a fresh session off the UI thread.
async fn save_session(session: GatewaySession) -> Result<(GatewaySession, KeyHome), String> {
    let stored = session.clone();
    let home = tokio::task::spawn_blocking(move || ai_session::save(&stored))
        .await
        .map_err(|e| e.to_string())??;
    Ok((session, home))
}
