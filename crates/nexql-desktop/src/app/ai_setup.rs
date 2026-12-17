//! Choosing an AI provider: saving its key, listing its models, testing it.
//! The Settings page (`settings_pages/ai.rs`) draws this state.

use std::collections::BTreeMap;

use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, Context, Entity, Window};
use nexql_ai::{AiClient, AiProviderConfig, AiProviderKind, resolve_effective_api_key};

use super::{NexqlDesktopApp, UiEvent};
use crate::ai_keys::{self, KeyHome};

/// A result line: `true` for good news.
pub(super) type Note = (bool, String);

pub(super) struct AiSetup {
    /// Where the person types a new key. Cleared once it is saved.
    pub key_input: Entity<InputState>,
    /// The search box of the model picker in the chat.
    pub model_search: Entity<InputState>,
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
}

impl AiSetup {
    pub fn new(window: &mut Window, cx: &mut gpui_kit::App) -> Self {
        let key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your API key")
                .masked(true)
        });
        let model_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search models and providers"));
        Self {
            key_input,
            model_search,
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
        }
    }

    /// Forgets what was learned about the previous provider.
    pub fn reset_for_provider(&mut self) {
        self.model_note = None;
        self.test = None;
        self.key_note = None;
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
                if (kind.needs_key() || kind == AiProviderKind::Custom)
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
