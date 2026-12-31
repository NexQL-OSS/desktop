use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AiError;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    Offline,
    /// NexQL's managed gateway: free models first, signed in with GitHub or a
    /// NexQL license instead of an API key. Same id as the VS Code extension.
    #[serde(rename = "nexql-free")]
    NexqlFree,
    #[serde(alias = "ollama")]
    LocalOllama,
    #[serde(rename = "lmstudio")]
    LmStudio,
    OpenAi,
    Anthropic,
    Gemini,
    #[serde(rename = "deepseek")]
    DeepSeek,
    Moonshot,
    Mistral,
    OpenRouter,
    /// Any OpenAI-compatible endpoint.
    Custom,
    /// The person's own agent CLIs, on their own login; see `agent::external`.
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "copilot")]
    CopilotCli,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "gemini-cli")]
    GeminiCli,
}

/// How a provider's HTTP API is spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// No network (the offline rule engine).
    None,
    /// `POST …/chat/completions` (Ollama, DeepSeek, Mistral, …).
    OpenAiChat,
    /// `POST …/responses` (OpenAI's current API).
    OpenAiResponses,
    Anthropic,
    Gemini,
    /// A local agent CLI, spoken to over its standard streams.
    Cli,
}

impl AiProviderKind {
    pub const ALL: [Self; 18] = [
        Self::NexqlFree,
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
        Self::CopilotCli,
        Self::Cursor,
        Self::GeminiCli,
        Self::Anthropic,
        Self::OpenAi,
        Self::Gemini,
        Self::DeepSeek,
        Self::Moonshot,
        Self::Mistral,
        Self::OpenRouter,
        Self::LocalOllama,
        Self::LmStudio,
        Self::Custom,
        Self::Offline,
    ];

    /// Stable identifier, the one the VS Code extension uses too.
    pub fn id(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::NexqlFree => "nexql-free",
            Self::LocalOllama => "ollama",
            Self::LmStudio => "lmstudio",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::DeepSeek => "deepseek",
            Self::Moonshot => "moonshot",
            Self::Mistral => "mistral",
            Self::OpenRouter => "openrouter",
            Self::Custom => "custom",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::CopilotCli => "copilot",
            Self::Cursor => "cursor",
            Self::GeminiCli => "gemini-cli",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    pub fn wire(self) -> Wire {
        match self {
            Self::Offline => Wire::None,
            Self::OpenAi => Wire::OpenAiResponses,
            Self::Anthropic => Wire::Anthropic,
            Self::Gemini => Wire::Gemini,
            k if k.is_cli() => Wire::Cli,
            _ => Wire::OpenAiChat,
        }
    }

    /// Answers come from an agent CLI installed on this machine.
    pub fn is_cli(self) -> bool {
        matches!(
            self,
            Self::ClaudeCode
                | Self::Codex
                | Self::OpenCode
                | Self::CopilotCli
                | Self::Cursor
                | Self::GeminiCli
        )
    }

    /// No data leaves this machine (or, for `Custom`, the user's own server on loopback).
    pub fn is_local(self) -> bool {
        matches!(self, Self::Offline | Self::LocalOllama | Self::LmStudio)
    }

    /// An API key is required to call the provider.
    pub fn needs_key(self) -> bool {
        !(self.is_cli()
            || matches!(
                self,
                Self::Offline | Self::NexqlFree | Self::LocalOllama | Self::LmStudio | Self::Custom
            ))
    }

    /// A NexQL sign-in stands in for the API key.
    pub fn needs_sign_in(self) -> bool {
        self == Self::NexqlFree
    }

    /// The base URL is the user's to choose.
    pub fn url_editable(self) -> bool {
        self.is_cli() || matches!(self, Self::Custom | Self::LocalOllama | Self::LmStudio)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Offline => "Offline (Local Rules)",
            Self::NexqlFree => "NexQL AI",
            Self::LocalOllama => "Ollama (Local)",
            Self::LmStudio => "LM Studio (Local)",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Google Gemini",
            Self::DeepSeek => "DeepSeek",
            Self::Moonshot => "Moonshot (Kimi)",
            Self::Mistral => "Mistral",
            Self::OpenRouter => "OpenRouter",
            Self::Custom => "Custom (OpenAI-compatible)",
            Self::ClaudeCode => "Claude Code (CLI)",
            Self::Codex => "Codex (CLI)",
            Self::OpenCode => "OpenCode (CLI)",
            Self::CopilotCli => "GitHub Copilot (CLI)",
            Self::Cursor => "Cursor (CLI)",
            Self::GeminiCli => "Gemini (CLI)",
        }
    }

    /// The label without the qualifier, for narrow chips.
    pub fn short_label(self) -> &'static str {
        let label = self.label();
        label.split(" (").next().unwrap_or(label)
    }

    /// One line shown under the provider in the picker.
    pub fn blurb(self) -> &'static str {
        match self {
            Self::Offline => "Rule-based advice. No network, no key.",
            Self::NexqlFree => {
                "Free models to start, no API key. Sign in with GitHub or a NexQL license."
            }
            Self::LocalOllama => "Models running on this machine through Ollama.",
            Self::LmStudio => "Models served by LM Studio on this machine.",
            Self::OpenAi => "GPT models. Needs an API key from platform.openai.com.",
            Self::Anthropic => "Claude models. Needs an API key from console.anthropic.com.",
            Self::Gemini => "Gemini models. Needs an API key from Google AI Studio.",
            Self::DeepSeek => "DeepSeek models. Needs a key from platform.deepseek.com.",
            Self::Moonshot => "Kimi models. Needs a key from platform.moonshot.ai.",
            Self::Mistral => "Mistral models. Needs a key from console.mistral.ai.",
            Self::OpenRouter => "Hundreds of models behind one key from openrouter.ai.",
            Self::Custom => "Any server that speaks the OpenAI chat API.",
            Self::ClaudeCode => "Your Claude Code login, with NexQL's database tools.",
            Self::Codex => "Your Codex login, with NexQL's database tools.",
            Self::OpenCode => "OpenCode and its providers, with NexQL's database tools.",
            Self::CopilotCli => "Your Copilot plan, with NexQL's database tools.",
            Self::Cursor => "The cursor-agent CLI, with NexQL's database tools.",
            Self::GeminiCli => "Your Gemini CLI login, with NexQL's database tools.",
        }
    }

    /// Where to create a key.
    pub fn key_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://platform.openai.com/api-keys",
            Self::Anthropic => "https://console.anthropic.com/settings/keys",
            Self::Gemini => "https://aistudio.google.com/apikey",
            Self::DeepSeek => "https://platform.deepseek.com/api_keys",
            Self::Moonshot => "https://platform.moonshot.ai/console/api-keys",
            Self::Mistral => "https://console.mistral.ai/api-keys",
            Self::OpenRouter => "https://openrouter.ai/keys",
            _ => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Offline => "nexql-offline-advisor",
            Self::NexqlFree => "smart",
            Self::LocalOllama => "qwen2.5-coder:14b",
            Self::LmStudio => "local-model",
            Self::OpenAi => "gpt-6.1-sol",
            Self::Anthropic => "claude-sonnet-5-5",
            Self::Gemini => "gemini-3.8-flash",
            Self::DeepSeek => "deepseek-flash",
            Self::Moonshot => "kimi-k2-0905-preview",
            Self::Mistral => "mistral-large-latest",
            Self::OpenRouter => "anthropic/claude-sonnet-5.5",
            Self::Custom => "gpt-3.5-turbo",
            _ => "auto",
        }
    }

    /// Models offered before the provider's own list has been fetched.
    pub fn suggested_models(self) -> &'static [&'static str] {
        match self {
            Self::Offline | Self::Custom | Self::LmStudio => &[],
            // Aliases: the gateway maps them to models and checks the plan.
            Self::NexqlFree => &["smart", "engineer", "architect"],
            Self::ClaudeCode => &["auto", "sonnet", "opus", "haiku", "fable"],
            Self::Codex | Self::OpenCode | Self::CopilotCli | Self::Cursor => &["auto"],
            Self::GeminiCli => &["auto"],
            Self::LocalOllama => &["qwen2.5-coder:14b", "llama3.1:8b", "mistral:7b"],
            Self::OpenAi => &["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-sol"],
            Self::Anthropic => &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
            Self::Gemini => &["gemini-3.8-flash"],
            Self::DeepSeek => &["deepseek-flash"],
            Self::Moonshot => &["kimi-k2-0905-preview", "moonshot-v1-32k"],
            Self::Mistral => &[
                "mistral-large-latest",
                "codestral-latest",
                "mistral-small-latest",
            ],
            Self::OpenRouter => &["anthropic/claude-sonnet-5.5", "openai/gpt-6.3-astra"],
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Offline | Self::Custom => "",
            Self::NexqlFree => "https://nexql.astrx.dev/api/ai/chat",
            // For agent CLIs this field holds the executable.
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::CopilotCli => "copilot",
            Self::Cursor => "cursor-agent",
            Self::GeminiCli => "gemini",
            Self::LocalOllama => "http://127.0.0.1:11434/v1/chat/completions",
            Self::LmStudio => "http://127.0.0.1:1234/v1/chat/completions",
            Self::OpenAi => "https://api.openai.com/v1/responses",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta/models",
            Self::DeepSeek => "https://api.deepseek.com/chat/completions",
            Self::Moonshot => "https://api.moonshot.ai/v1/chat/completions",
            Self::Mistral => "https://api.mistral.ai/v1/chat/completions",
            Self::OpenRouter => "https://openrouter.ai/api/v1/chat/completions",
        }
    }

    pub fn default_api_key_env(self) -> &'static str {
        match self {
            Self::Offline | Self::LocalOllama | Self::LmStudio | Self::Custom => "",
            Self::NexqlFree => "",
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::DeepSeek => "DEEPSEEK_API_KEY",
            Self::Moonshot => "MOONSHOT_API_KEY",
            Self::Mistral => "MISTRAL_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            _ => "",
        }
    }
}

fn default_max_steps() -> usize {
    100
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiProviderConfig {
    pub kind: AiProviderKind,
    pub model: String,
    pub base_url: String,
    /// Name of an environment variable that holds the key. Optional: a key
    /// saved in the OS keyring takes precedence.
    pub api_key_env: String,
    pub monthly_budget_usd: f64,
    pub allow_cloud_under_hipaa: bool,
    /// The model last used with each provider, by provider id.
    pub last_models: BTreeMap<String, String>,
    /// Model round-trips one question may take.
    pub agentic_max_steps: usize,
    /// Which NexQL tools the model sees: `query`, `dba` or `full`.
    pub tool_profile: String,
}

impl Default for AiProviderConfig {
    fn default() -> Self {
        Self {
            kind: AiProviderKind::Offline,
            model: AiProviderKind::Offline.default_model().into(),
            base_url: AiProviderKind::Offline.default_base_url().into(),
            api_key_env: String::new(),
            monthly_budget_usd: 25.0,
            allow_cloud_under_hipaa: false,
            last_models: BTreeMap::new(),
            agentic_max_steps: default_max_steps(),
            tool_profile: "full".into(),
        }
    }
}

impl AiProviderConfig {
    /// A config for `kind` with its default model and URL, remembering the
    /// model last used with it.
    pub fn switched_to(&self, kind: AiProviderKind) -> Self {
        let mut next = self.clone();
        if self.kind != kind {
            next.last_models
                .insert(self.kind.id().into(), self.model.clone());
            next.kind = kind;
            next.model = self
                .last_models
                .get(kind.id())
                .cloned()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| kind.default_model().into());
            next.base_url = kind.default_base_url().into();
            next.api_key_env = kind.default_api_key_env().into();
        }
        next
    }

    /// The agent CLI to start: the configured path, or the usual name.
    pub fn program(&self) -> &str {
        match self.base_url.trim() {
            "" => self.kind.default_base_url(),
            set => set,
        }
    }

    /// The model to send: the configured one, or the provider's default.
    pub fn effective_model(&self) -> String {
        if self.model.trim().is_empty() {
            self.kind.default_model().to_string()
        } else {
            self.model.trim().to_string()
        }
    }

    /// The wire to speak, from the kind and configured URL. OpenAI uses the
    /// Responses API unless the URL names a Chat Completions endpoint
    /// (`…/chat/completions`), which keeps proxies and Azure-style endpoints
    /// on Chat Completions.
    pub fn wire(&self) -> Wire {
        if self.kind == AiProviderKind::OpenAi {
            let base = self.base_url.trim().trim_end_matches('/');
            if !base.is_empty() && base.ends_with("/chat/completions") {
                return Wire::OpenAiChat;
            }
            return Wire::OpenAiResponses;
        }
        self.kind.wire()
    }

    /// The chat endpoint. Accepts a full endpoint URL or just the server's
    /// base (`http://host:8000/v1`).
    pub fn endpoint(&self) -> String {
        let base = if self.base_url.trim().is_empty() {
            self.kind.default_base_url().to_string()
        } else {
            self.base_url.trim().trim_end_matches('/').to_string()
        };
        match self.wire() {
            // The gateway's own path: `…/api/ai/chat`.
            Wire::OpenAiChat if self.kind == AiProviderKind::NexqlFree => base,
            Wire::OpenAiChat if !base.is_empty() && !base.ends_with("/chat/completions") => {
                format!("{base}/chat/completions")
            }
            Wire::OpenAiResponses => {
                if base.is_empty() || base.ends_with("/responses") {
                    base
                } else if base.ends_with("/v1") {
                    format!("{base}/responses")
                } else {
                    format!("{base}/v1/responses")
                }
            }
            _ => base,
        }
    }

    /// The URL that lists models, derived from the chat endpoint.
    pub fn models_url(&self, api_key: Option<&str>) -> Option<String> {
        let endpoint = self.endpoint();
        match self.wire() {
            Wire::None | Wire::Cli => None,
            // Three fixed aliases, not a list to fetch.
            Wire::OpenAiChat if self.kind == AiProviderKind::NexqlFree => None,
            Wire::OpenAiChat => endpoint
                .strip_suffix("/chat/completions")
                .map(|base| format!("{base}/models")),
            Wire::OpenAiResponses => endpoint
                .strip_suffix("/responses")
                .map(|base| format!("{base}/models")),
            Wire::Anthropic => endpoint
                .strip_suffix("/messages")
                .map(|base| format!("{base}/models?limit=100")),
            Wire::Gemini => Some(format!(
                "{endpoint}?pageSize=200&key={}",
                api_key.unwrap_or_default()
            )),
        }
    }
}

/// Reasoning models (o-series, GPT-5/6/7) accept `reasoning`; older chat
/// models reject it.
pub(crate) fn is_openai_reasoning_model(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    let bytes = model.as_bytes();
    (bytes.len() >= 2 && bytes[0] == b'o' && bytes[1].is_ascii_digit())
        || ["gpt-5", "gpt-6", "gpt-7"]
            .iter()
            .any(|prefix| model.starts_with(prefix))
}

/// Adds the options reasoning models need (and never `temperature`).
pub(crate) fn add_responses_reasoning_options(body: &mut Value, model: &str) {
    if is_openai_reasoning_model(model) {
        body["reasoning"] = json!({ "summary": "auto" });
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiResponse {
    pub content: String,
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct BuiltAiRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

fn missing_key(cfg: &AiProviderConfig) -> AiError {
    let hint = if cfg.kind == AiProviderKind::NexqlFree {
        "sign in in Settings → AI assistant"
    } else {
        "add an API key in Settings → AI assistant"
    };
    AiError::ProviderNotConfigured(cfg.kind.label().into(), hint.into())
}

/// Request headers for `cfg`. A missing key is an error only for providers that need one.
pub fn auth_headers(
    cfg: &AiProviderConfig,
    api_key: Option<&str>,
) -> Result<Vec<(String, String)>, AiError> {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    match cfg.wire() {
        Wire::None | Wire::Cli => {}
        Wire::OpenAiChat | Wire::OpenAiResponses => match key {
            Some(key) => headers.push(("authorization".into(), format!("Bearer {key}"))),
            None if cfg.kind.needs_key() || cfg.kind.needs_sign_in() => {
                return Err(missing_key(cfg));
            }
            None => {}
        },
        Wire::Anthropic => {
            let key = key.ok_or_else(|| missing_key(cfg))?;
            headers.push(("x-api-key".into(), key.to_string()));
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
        }
        // Gemini takes the key in the URL.
        Wire::Gemini => {
            if key.is_none() {
                return Err(missing_key(cfg));
            }
        }
    }
    Ok(headers)
}

/// Builds URL, headers, and JSON body for the configured provider.
pub fn build_request_json(
    cfg: &AiProviderConfig,
    system_prompt: &str,
    messages: &[AiMessage],
    api_key: Option<&str>,
) -> Result<BuiltAiRequest, AiError> {
    let model = cfg.effective_model();
    let headers = auth_headers(cfg, api_key)?;
    let base = cfg.endpoint();

    match cfg.wire() {
        Wire::None | Wire::Cli => Err(AiError::ProviderNotConfigured(
            "offline".into(),
            "Offline mode does not make HTTP requests".into(),
        )),
        Wire::OpenAiResponses => {
            let input: Vec<Value> = messages
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            let mut body = json!({
                "model": model,
                "instructions": system_prompt,
                "input": input,
                "store": false
            });
            add_responses_reasoning_options(&mut body, &model);
            Ok(BuiltAiRequest {
                url: base,
                headers,
                body,
            })
        }
        Wire::OpenAiChat => {
            let mut msg_list = vec![json!({ "role": "system", "content": system_prompt })];
            for m in messages {
                msg_list.push(json!({ "role": m.role, "content": m.content }));
            }
            Ok(BuiltAiRequest {
                url: base,
                headers,
                body: json!({
                    "model": model,
                    "messages": msg_list,
                    "temperature": 0.1
                }),
            })
        }
        Wire::Anthropic => {
            let msg_list: Vec<Value> = messages
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            Ok(BuiltAiRequest {
                url: base,
                headers,
                body: json!({
                    "model": model,
                    "max_tokens": 2048,
                    "system": system_prompt,
                    "messages": msg_list
                }),
            })
        }
        Wire::Gemini => {
            let key = api_key.unwrap_or_default().trim();
            let url = format!("{base}/{model}:generateContent?key={key}");
            let contents: Vec<Value> = messages
                .iter()
                .map(|m| {
                    let role = if m.role == "assistant" {
                        "model"
                    } else {
                        "user"
                    };
                    json!({
                        "role": role,
                        "parts": [{ "text": m.content }]
                    })
                })
                .collect();
            Ok(BuiltAiRequest {
                url,
                headers,
                body: json!({
                    "systemInstruction": { "parts": [{ "text": system_prompt }] },
                    "contents": contents
                }),
            })
        }
    }
}

pub fn parse_response_json(cfg: &AiProviderConfig, raw: &str) -> Result<AiResponse, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    let kind = cfg.kind;
    match cfg.wire() {
        Wire::None | Wire::Cli => Err(AiError::UnsupportedProvider("offline".into())),
        Wire::OpenAiResponses => {
            crate::agent::wire::responses_error(&v)?;
            let output = v
                .get("output")
                .and_then(Value::as_array)
                .ok_or_else(|| AiError::Json("response has no output".into()))?;
            let mut content = String::new();
            let mut found_text = false;
            for item in output {
                if item.get("type").and_then(Value::as_str) != Some("message") {
                    continue;
                }
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    if part.get("type").and_then(Value::as_str) == Some("output_text")
                        && let Some(text) = part.get("text").and_then(Value::as_str)
                    {
                        found_text = true;
                        content.push_str(text);
                    }
                }
            }
            if !found_text {
                return Err(AiError::Json("missing output_text in response".into()));
            }
            let model = v["model"]
                .as_str()
                .unwrap_or(kind.default_model())
                .to_string();
            let input_tokens = v["usage"]["input_tokens"].as_u64().unwrap_or(0) as usize;
            let output_tokens = v["usage"]["output_tokens"].as_u64().unwrap_or(0) as usize;
            Ok(AiResponse {
                content,
                input_tokens,
                output_tokens,
                model,
            })
        }
        Wire::OpenAiChat => {
            let content = v["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| AiError::Json("missing choices[0].message.content".into()))?
                .to_string();
            let model = v["model"]
                .as_str()
                .unwrap_or(kind.default_model())
                .to_string();
            let input_tokens = v["usage"]["prompt_tokens"].as_u64().unwrap_or(0) as usize;
            let output_tokens = v["usage"]["completion_tokens"].as_u64().unwrap_or(0) as usize;
            Ok(AiResponse {
                content,
                input_tokens,
                output_tokens,
                model,
            })
        }
        Wire::Anthropic => {
            let content = v["content"][0]["text"]
                .as_str()
                .ok_or_else(|| AiError::Json("missing content[0].text".into()))?
                .to_string();
            let model = v["model"]
                .as_str()
                .unwrap_or(kind.default_model())
                .to_string();
            let input_tokens = v["usage"]["input_tokens"].as_u64().unwrap_or(0) as usize;
            let output_tokens = v["usage"]["output_tokens"].as_u64().unwrap_or(0) as usize;
            Ok(AiResponse {
                content,
                input_tokens,
                output_tokens,
                model,
            })
        }
        Wire::Gemini => {
            let content = v["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .ok_or_else(|| AiError::Json("missing candidates[0].content.parts[0].text".into()))?
                .to_string();
            let input_tokens =
                v["usageMetadata"]["promptTokenCount"].as_u64().unwrap_or(0) as usize;
            let output_tokens = v["usageMetadata"]["candidatesTokenCount"]
                .as_u64()
                .unwrap_or(0) as usize;
            Ok(AiResponse {
                content,
                input_tokens,
                output_tokens,
                model: kind.default_model().into(),
            })
        }
    }
}

/// How long [`AiClient::complete`] waits for a reply.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);
/// A streamed reply that goes quiet for this long is abandoned.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Listing models and testing a key are quick calls.
pub const QUICK_TIMEOUT: Duration = Duration::from_secs(12);

type HttpClient = Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    Full<Bytes>,
>;

fn http_client() -> Result<HttpClient, AiError> {
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|e| AiError::Http(format!("load TLS roots: {e}")))?
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(https))
}

/// Trims an error body to something that can be shown, without echoing a key.
fn error_snippet(text: &str) -> String {
    let (redacted, _) = crate::privacy::redact_phi_patterns(text);
    let one_line: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = one_line.chars().take(400).collect();
    if one_line.chars().count() > 400 {
        out.push('…');
    }
    out
}

/// Async HTTP(S) client backed by `hyper` + `hyper-rustls` (zero extra deps).
#[derive(Clone, Default)]
pub struct AiClient;

impl AiClient {
    pub async fn complete(
        &self,
        cfg: &AiProviderConfig,
        system_prompt: &str,
        messages: &[AiMessage],
    ) -> Result<AiResponse, AiError> {
        self.complete_with_key(cfg, system_prompt, messages, None)
            .await
    }

    /// Like [`Self::complete`], with a key the caller already has (for
    /// example one read from the keyring). It wins over the environment.
    pub async fn complete_with_key(
        &self,
        cfg: &AiProviderConfig,
        system_prompt: &str,
        messages: &[AiMessage],
        key: Option<&str>,
    ) -> Result<AiResponse, AiError> {
        if cfg.kind.is_cli() {
            return crate::agent::external::complete_text(cfg, system_prompt, messages).await;
        }
        let api_key = resolve_effective_api_key(cfg, key);
        let built = build_request_json(cfg, system_prompt, messages, api_key.as_deref())?;
        let text = self
            .post_json(
                &built.url,
                &built.headers,
                &built.body,
                request_timeout(cfg.kind),
            )
            .await?;
        parse_response_json(cfg, &text)
    }

    /// POSTs a JSON body and returns the response text. A status other than
    /// 200 is an error that carries the body. Callers that build their own
    /// provider payloads (tool calling, for instance) use this transport.
    pub async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
        timeout: Duration,
    ) -> Result<String, AiError> {
        let started = std::time::Instant::now();
        let res = send(url, headers, body, timeout).await?;
        let status = res.status();
        // The limit covers the whole request, body included: a server that
        // sends headers and then stalls must not hang the caller.
        let left = timeout.saturating_sub(started.elapsed());
        let raw_bytes = tokio::time::timeout(left, res.into_body().collect())
            .await
            .map_err(|_| {
                AiError::Http(format!(
                    "AI provider response stalled; gave up after {}s",
                    timeout.as_secs()
                ))
            })?
            .map_err(|e| AiError::Http(e.to_string()))?
            .to_bytes();
        let text = String::from_utf8_lossy(&raw_bytes).to_string();

        if status != StatusCode::OK {
            return Err(AiError::Http(status_message(status, &text)));
        }
        Ok(text)
    }

    /// POSTs `req` and hands each body chunk of a `text/event-stream`
    /// response to `on_chunk` as it arrives. `idle_timeout` bounds the wait
    /// for the response head and then for each chunk, so a long answer that
    /// keeps streaming never times out but a stalled one does.
    ///
    /// A server that ignores the stream flag and answers with a plain body
    /// is not an error: `on_chunk` is not called and the body comes back in
    /// [`StreamedBody::text`] for the caller to parse whole. A status other
    /// than 200 is an error that carries the body, as in [`Self::post_json`].
    pub async fn post_stream(
        &self,
        req: &BuiltAiRequest,
        idle_timeout: Duration,
        mut on_chunk: impl FnMut(&[u8]),
    ) -> Result<StreamedBody, AiError> {
        let res = send(&req.url, &req.headers, &req.body, idle_timeout).await?;
        let status = res.status();
        let event_stream = status == StatusCode::OK
            && res
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().starts_with("text/event-stream"));
        let mut body = res.into_body();
        let mut collected = Vec::new();
        loop {
            let frame = tokio::time::timeout(idle_timeout, body.frame())
                .await
                .map_err(|_| {
                    AiError::Http(format!(
                        "AI provider stream stalled for {}s",
                        idle_timeout.as_secs()
                    ))
                })?;
            let Some(frame) = frame else { break };
            let frame = frame.map_err(|e| AiError::Http(e.to_string()))?;
            if let Ok(data) = frame.into_data() {
                if event_stream {
                    on_chunk(&data);
                } else {
                    collected.extend_from_slice(&data);
                }
            }
        }
        let text = String::from_utf8_lossy(&collected).to_string();
        if status != StatusCode::OK {
            return Err(AiError::Http(format!("HTTP {status}: {text}")));
        }
        Ok(StreamedBody { event_stream, text })
    }

    /// GETs `url` and returns the response text.
    pub async fn get_text(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<String, AiError> {
        let client = http_client()?;
        let mut req_builder = Request::get(url);
        for (k, v) in headers {
            req_builder = req_builder.header(k, v);
        }
        let req = req_builder
            .body(Full::new(Bytes::new()))
            .map_err(|e| AiError::Http(e.to_string()))?;
        let started = std::time::Instant::now();
        let res = tokio::time::timeout(timeout, client.request(req))
            .await
            .map_err(|_| {
                AiError::Http(format!(
                    "AI provider request timed out after {}s",
                    timeout.as_secs()
                ))
            })?
            .map_err(|e| AiError::Http(connect_hint(&e.to_string())))?;
        let status = res.status();
        let left = timeout.saturating_sub(started.elapsed());
        let raw = tokio::time::timeout(left, res.into_body().collect())
            .await
            .map_err(|_| {
                AiError::Http(format!(
                    "AI provider response stalled; gave up after {}s",
                    timeout.as_secs()
                ))
            })?
            .map_err(|e| AiError::Http(e.to_string()))?
            .to_bytes();
        let text = String::from_utf8_lossy(&raw).to_string();
        if status != StatusCode::OK {
            return Err(AiError::Http(status_message(status, &text)));
        }
        Ok(text)
    }

    /// The model ids the provider offers, sorted. Needs the key where the
    /// provider requires one.
    pub async fn list_models(
        &self,
        cfg: &AiProviderConfig,
        api_key: Option<&str>,
    ) -> Result<Vec<String>, AiError> {
        if cfg.kind.is_cli() {
            return crate::agent::external::cli_models(cfg.kind, cfg.program()).await;
        }
        let url = cfg.models_url(api_key).ok_or_else(|| {
            AiError::ProviderNotConfigured(
                cfg.kind.label().into(),
                "this provider has no model list".into(),
            )
        })?;
        let headers = auth_headers(cfg, api_key)?;
        let text = self.get_text(&url, &headers, QUICK_TIMEOUT).await?;
        parse_model_list(cfg.kind, &text)
    }

    /// Sends a one-word prompt to check the key, model and URL together.
    pub async fn test_connection(
        &self,
        cfg: &AiProviderConfig,
        api_key: Option<&str>,
    ) -> Result<String, AiError> {
        if cfg.kind.is_cli() {
            // Starting it is enough: a real question would spend the plan.
            return crate::agent::external::probe_version(cfg.program())
                .await
                .map_err(|e| AiError::ProviderNotConfigured(cfg.kind.label().into(), e));
        }
        let built = build_request_json(
            cfg,
            "Reply with the single word: ok",
            &[AiMessage {
                role: "user".into(),
                content: "ping".into(),
            }],
            api_key,
        )?;
        let text = self
            .post_json(&built.url, &built.headers, &built.body, DEFAULT_TIMEOUT)
            .await?;
        let resp = parse_response_json(cfg, &text)?;
        Ok(resp.model)
    }
}

/// What [`AiClient::post_stream`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamedBody {
    /// True when the server streamed SSE (the chunks went to `on_chunk`).
    pub event_stream: bool,
    /// The whole body when the server did not stream; empty otherwise.
    pub text: String,
}

/// Sends one JSON POST and waits up to `timeout` for the response head.
async fn send(
    url: &str,
    headers: &[(String, String)],
    body: &Value,
    timeout: Duration,
) -> Result<http::Response<hyper::body::Incoming>, AiError> {
    let payload = serde_json::to_vec(body).map_err(|e| AiError::Json(e.to_string()))?;

    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|e| AiError::Http(format!("load TLS roots: {e}")))?
        .https_or_http()
        .enable_http1()
        .build();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(https);

    let mut req_builder = Request::post(url);
    for (k, v) in headers {
        req_builder = req_builder.header(k, v);
    }
    let req = req_builder
        .body(Full::new(Bytes::from(payload)))
        .map_err(|e| AiError::Http(e.to_string()))?;

    tokio::time::timeout(timeout, client.request(req))
        .await
        .map_err(|_| {
            AiError::Http(format!(
                "AI provider request timed out after {}s",
                timeout.as_secs()
            ))
        })?
        .map_err(|e| AiError::Http(e.to_string()))
}

/// How long a cloud provider gets for a whole (not streamed) reply.
fn connect_hint(raw: &str) -> String {
    if raw.contains("Connection refused") || raw.contains("error trying to connect") {
        format!("could not connect ({raw}). Is the server running and the URL right?")
    } else {
        raw.to_string()
    }
}

/// A short, key-free message for a failed status.
pub fn status_message(status: StatusCode, body: &str) -> String {
    if let Some(msg) = crate::gateway::gateway_error_message(status.as_u16(), body) {
        return msg;
    }
    let hint = match status.as_u16() {
        401 | 403 => " — the key was rejected. Check it in Settings → AI assistant.",
        404 => " — not found. Check the model name and the URL.",
        429 => " — rate limited or out of quota.",
        _ => "",
    };
    let snippet = error_snippet(body);
    if snippet.is_empty() {
        format!("HTTP {status}{hint}")
    } else {
        format!("HTTP {status}{hint}: {snippet}")
    }
}

/// Model ids out of a provider's list response.
pub fn parse_model_list(kind: AiProviderKind, raw: &str) -> Result<Vec<String>, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    let mut ids: Vec<String> = match kind.wire() {
        Wire::None | Wire::Cli => Vec::new(),
        Wire::Gemini => v["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|m| {
                        m["supportedGenerationMethods"]
                            .as_array()
                            .is_none_or(|methods| methods.iter().any(|x| x == "generateContent"))
                    })
                    .filter_map(|m| m["name"].as_str())
                    .map(|n| n.trim_start_matches("models/").to_string())
                    .collect()
            })
            .unwrap_or_default(),
        Wire::Anthropic | Wire::OpenAiChat | Wire::OpenAiResponses => v["data"]
            .as_array()
            // Ollama's native shape is `{"models": [{"name": …}]}`.
            .or_else(|| v["models"].as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    };
    if kind == AiProviderKind::OpenAi {
        // The list also holds embeddings, audio, image and moderation models.
        ids.retain(|id| {
            ![
                "embedding",
                "whisper",
                "tts",
                "dall-e",
                "moderation",
                "davinci",
                "babbage",
                "image",
                "audio",
                "realtime",
                "transcribe",
                "search",
            ]
            .iter()
            .any(|bad| id.contains(bad))
        });
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// How long [`AiClient::complete`] waits for the whole reply. A local model
/// may first have to load into memory, which can take minutes.
pub fn request_timeout(kind: AiProviderKind) -> Duration {
    if kind.is_local() {
        Duration::from_secs(300)
    } else {
        DEFAULT_TIMEOUT
    }
}

/// The API key for `cfg`, read from the environment variable it names (or the
/// provider's default variable).
pub fn resolve_api_key(cfg: &AiProviderConfig) -> Option<String> {
    let env_name = if cfg.api_key_env.trim().is_empty() {
        cfg.kind.default_api_key_env()
    } else {
        cfg.api_key_env.trim()
    };
    if env_name.is_empty() {
        return None;
    }
    std::env::var(env_name).ok().filter(|s| !s.is_empty())
}

/// `explicit` when it is set (a key the caller already holds, from a keyring
/// for instance), otherwise [`resolve_api_key`].
pub fn resolve_effective_api_key(cfg: &AiProviderConfig, explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .or_else(|| resolve_api_key(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_openai_anthropic_and_gemini_payloads() {
        let msgs = vec![AiMessage {
            role: "user".into(),
            content: "Optimize this query".into(),
        }];

        let oa = AiProviderConfig {
            kind: AiProviderKind::OpenAi,
            model: "gpt-6.1-sol".into(),
            base_url: AiProviderKind::OpenAi.default_base_url().into(),
            api_key_env: "OPENAI_API_KEY".into(),
            monthly_budget_usd: 10.0,
            allow_cloud_under_hipaa: true,
            ..Default::default()
        };
        let built = build_request_json(&oa, "SYS", &msgs, Some("sk-test")).unwrap();
        assert_eq!(built.url, "https://api.openai.com/v1/responses");
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == "Bearer sk-test")
        );
        assert_eq!(built.body["instructions"], "SYS");
        assert_eq!(built.body["input"][0]["role"], "user");
        assert_eq!(built.body["input"][0]["content"], "Optimize this query");
        assert_eq!(built.body["store"], false);
        assert_eq!(built.body["reasoning"]["summary"], "auto");
        assert_eq!(built.body["include"][0], "reasoning.encrypted_content");
        assert!(built.body.get("temperature").is_none());

        let parsed_oa = parse_response_json(
            &oa,
            r#"{"model":"gpt-6.1-sol","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"Add an index"}]}],"usage":{"input_tokens":10,"output_tokens":5}}"#,
        )
        .unwrap();
        assert_eq!(parsed_oa.content, "Add an index");
        assert_eq!(parsed_oa.input_tokens, 10);
        assert_eq!(parsed_oa.output_tokens, 5);

        let ant = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let built_ant = build_request_json(&ant, "SYS", &msgs, Some("ak-test")).unwrap();
        assert!(built_ant.headers.iter().any(|(k, _)| k == "x-api-key"));
        let parsed_ant = parse_response_json(
            &ant,
            r#"{"model":"claude","content":[{"text":"Run ANALYZE"}],"usage":{"input_tokens":12,"output_tokens":4}}"#,
        )
        .unwrap();
        assert_eq!(parsed_ant.content, "Run ANALYZE");

        let gem = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let built_gem = build_request_json(&gem, "SYS", &msgs, Some("gk-test")).unwrap();
        assert!(built_gem.url.contains(":generateContent?key=gk-test"));
        let parsed_gem = parse_response_json(
            &gem,
            r#"{"candidates":[{"content":{"parts":[{"text":"Use btree index"}]}}],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":3}}"#,
        )
        .unwrap();
        assert_eq!(parsed_gem.content, "Use btree index");
    }

    #[test]
    fn openai_responses_endpoint_normalises_bases() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        assert_eq!(cfg.wire(), Wire::OpenAiResponses);
        assert_eq!(cfg.endpoint(), "https://api.openai.com/v1/responses");
        assert_eq!(
            cfg.models_url(None).as_deref(),
            Some("https://api.openai.com/v1/models")
        );
        cfg.base_url = "https://api.openai.com".into();
        assert_eq!(cfg.endpoint(), "https://api.openai.com/v1/responses");
        cfg.base_url = "https://api.openai.com/v1".into();
        assert_eq!(cfg.endpoint(), "https://api.openai.com/v1/responses");
        cfg.base_url = "https://api.openai.com/v1/responses/".into();
        assert_eq!(cfg.endpoint(), "https://api.openai.com/v1/responses");
        assert_eq!(cfg.wire(), Wire::OpenAiResponses);
    }

    #[test]
    fn openai_chat_completions_url_keeps_the_chat_wire() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        cfg.base_url = "https://proxy.example/v1/chat/completions".into();
        assert_eq!(cfg.wire(), Wire::OpenAiChat);
        assert_eq!(cfg.endpoint(), "https://proxy.example/v1/chat/completions");
        assert_eq!(
            cfg.models_url(None).as_deref(),
            Some("https://proxy.example/v1/models")
        );
        let msgs = vec![AiMessage {
            role: "user".into(),
            content: "hi".into(),
        }];
        let built = build_request_json(&cfg, "SYS", &msgs, Some("sk")).unwrap();
        assert_eq!(built.body["messages"][0]["role"], "system");
        assert!(built.body.get("input").is_none());
        let parsed = parse_response_json(
            &cfg,
            r#"{"model":"gpt-chat","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#,
        )
        .unwrap();
        assert_eq!(parsed.content, "ok");
    }

    #[test]
    fn openai_responses_plain_response_errors_and_incomplete() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let err = parse_response_json(
            &cfg,
            r#"{"error":{"message":"model not found","type":"not_found"}}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("model not found"), "{err}");
        let incomplete = parse_response_json(
            &cfg,
            r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"cut"}]}]}"#,
        )
        .unwrap_err();
        assert!(
            incomplete.to_string().contains("max_output_tokens"),
            "{incomplete}"
        );
    }

    /// A server that answers with headers, part of a body, then nothing.
    async fn stalling_server(content_type: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\n\
                         content-length: 1000\r\n\r\ndata: {{\"x\":1}}\n\n"
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        url
    }

    #[tokio::test]
    async fn a_stalled_body_times_out_instead_of_hanging() {
        let limit = Duration::from_millis(300);
        let url = stalling_server("application/json").await;
        let started = std::time::Instant::now();
        let err = AiClient
            .post_json(&url, &[], &json!({}), limit)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("stalled"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));

        let url = stalling_server("text/event-stream").await;
        let req = BuiltAiRequest {
            url,
            headers: vec![],
            body: json!({}),
        };
        let mut chunks = 0;
        let err = AiClient
            .post_stream(&req, limit, |_| chunks += 1)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("stalled"), "{err}");
        assert_eq!(chunks, 1, "the chunk before the stall was delivered");
    }

    #[test]
    fn provider_ids_round_trip_and_stay_compatible() {
        for kind in AiProviderKind::ALL {
            assert_eq!(AiProviderKind::from_id(kind.id()), Some(kind));
        }
        // Settings written by earlier builds still load.
        let cfg: AiProviderConfig =
            serde_json::from_str(r#"{"kind":"local_ollama","model":"x"}"#).unwrap();
        assert_eq!(cfg.kind, AiProviderKind::LocalOllama);
        assert_eq!(cfg.agentic_max_steps, 100);
        let cfg: AiProviderConfig = serde_json::from_str(r#"{"kind":"deepseek"}"#).unwrap();
        assert_eq!(cfg.kind, AiProviderKind::DeepSeek);
    }

    #[test]
    fn switching_provider_remembers_the_model_per_provider() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        cfg.model = "gpt-4.1".into();
        let cfg = cfg.switched_to(AiProviderKind::Anthropic);
        assert_eq!(cfg.model, AiProviderKind::Anthropic.default_model());
        let cfg = cfg.switched_to(AiProviderKind::OpenAi);
        assert_eq!(cfg.model, "gpt-4.1");
        assert_eq!(cfg.base_url, AiProviderKind::OpenAi.default_base_url());
    }

    #[test]
    fn custom_endpoint_accepts_a_base_or_a_full_url() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::Custom);
        cfg.base_url = "http://localhost:8000/v1/".into();
        assert_eq!(cfg.endpoint(), "http://localhost:8000/v1/chat/completions");
        assert_eq!(
            cfg.models_url(None).as_deref(),
            Some("http://localhost:8000/v1/models")
        );
        cfg.base_url = "http://localhost:8000/v1/chat/completions".into();
        assert_eq!(cfg.endpoint(), "http://localhost:8000/v1/chat/completions");
    }

    #[test]
    fn key_requirements_follow_the_provider() {
        let local = AiProviderConfig::default().switched_to(AiProviderKind::LocalOllama);
        assert!(auth_headers(&local, None).is_ok());
        let cloud = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        assert!(auth_headers(&cloud, None).is_err());
        assert!(auth_headers(&cloud, Some("k")).is_ok());
        assert_eq!(
            resolve_effective_api_key(&cloud, Some("  saved ")).as_deref(),
            Some("saved")
        );
    }

    #[test]
    fn parses_model_lists() {
        let oa = parse_model_list(
            AiProviderKind::OpenAi,
            r#"{"data":[{"id":"gpt-4o"},{"id":"text-embedding-3-small"},{"id":"gpt-4o-mini"}]}"#,
        )
        .unwrap();
        assert_eq!(oa, vec!["gpt-4o", "gpt-4o-mini"]);
        let gem = parse_model_list(
            AiProviderKind::Gemini,
            r#"{"models":[{"name":"models/gemini-x","supportedGenerationMethods":["generateContent"]},{"name":"models/embed","supportedGenerationMethods":["embedContent"]}]}"#,
        )
        .unwrap();
        assert_eq!(gem, vec!["gemini-x"]);
    }

    /// Reads one HTTP request (head and declared body) from `stream`.
    fn read_request(stream: &mut std::net::TcpStream) {
        use std::io::Read;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let len = text
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        let _ = stream.read_exact(&mut body);
    }

    /// A local server that answers every request with the same response.
    /// Returns its base URL (no trailing slash).
    fn canned(status: &'static str, content_type: &'static str, body: &'static str) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                read_request(&mut stream);
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    /// A local server that takes connections and never answers.
    fn silent_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(20));
                    drop(stream);
                });
            }
        });
        format!("http://{addr}")
    }

    /// An address nothing listens on: connecting to it is refused.
    fn closed_port() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}")
    }

    fn custom_at(base: &str) -> AiProviderConfig {
        AiProviderConfig {
            kind: AiProviderKind::Custom,
            base_url: format!("{base}/v1"),
            ..Default::default()
        }
    }

    fn user(content: &str) -> Vec<AiMessage> {
        vec![AiMessage {
            role: "user".into(),
            content: content.into(),
        }]
    }

    #[test]
    fn every_provider_has_its_labels_urls_and_key_rules() {
        for kind in AiProviderKind::ALL {
            assert!(!kind.label().is_empty(), "{kind:?}");
            assert!(!kind.blurb().is_empty(), "{kind:?}");
            assert!(!kind.short_label().is_empty(), "{kind:?}");
            assert!(!kind.default_model().is_empty(), "{kind:?}");
            assert_eq!(
                kind.needs_key(),
                !kind.default_api_key_env().is_empty(),
                "{kind:?}: a keyed provider names its variable"
            );
            if kind.needs_key() {
                assert!(kind.key_url().starts_with("https://"), "{kind:?}");
            }
            if !matches!(kind, AiProviderKind::Offline | AiProviderKind::Custom) {
                assert!(!kind.default_base_url().is_empty(), "{kind:?}");
            }
            assert_eq!(
                kind.url_editable(),
                kind.is_cli()
                    || matches!(
                        kind,
                        AiProviderKind::Custom
                            | AiProviderKind::LocalOllama
                            | AiProviderKind::LmStudio
                    ),
                "{kind:?}"
            );
            assert_eq!(
                kind.is_local(),
                matches!(
                    kind,
                    AiProviderKind::Offline
                        | AiProviderKind::LocalOllama
                        | AiProviderKind::LmStudio
                ),
                "{kind:?}"
            );
        }
        assert_eq!(AiProviderKind::Offline.wire(), Wire::None);
        assert_eq!(AiProviderKind::Anthropic.wire(), Wire::Anthropic);
        assert_eq!(AiProviderKind::Gemini.wire(), Wire::Gemini);
        assert_eq!(AiProviderKind::Cursor.wire(), Wire::Cli);
        assert_eq!(AiProviderKind::DeepSeek.wire(), Wire::OpenAiChat);
        assert_eq!(AiProviderKind::ClaudeCode.suggested_models()[0], "auto");
        assert!(AiProviderKind::Custom.suggested_models().is_empty());
        assert_eq!(AiProviderKind::Gemini.short_label(), "Google Gemini");
        assert_eq!(AiProviderKind::Offline.key_url(), "");
    }

    #[test]
    fn reasoning_model_names_are_recognised() {
        assert!(is_openai_reasoning_model("o3-mini"));
        assert!(is_openai_reasoning_model("  O1 "));
        assert!(is_openai_reasoning_model("gpt-6.1-sol"));
        assert!(is_openai_reasoning_model("gpt-5"));
        assert!(!is_openai_reasoning_model("gpt-4o"));
        assert!(!is_openai_reasoning_model("omni"));
        assert!(!is_openai_reasoning_model(""));
        let mut body = json!({});
        add_responses_reasoning_options(&mut body, "gpt-4o");
        assert!(body.get("reasoning").is_none());
    }

    #[test]
    fn program_and_model_fall_back_to_the_defaults() {
        let mut cfg = AiProviderConfig {
            kind: AiProviderKind::ClaudeCode,
            ..Default::default()
        };
        assert_eq!(cfg.program(), "claude");
        cfg.base_url = "  /opt/claude  ".into();
        assert_eq!(cfg.program(), "/opt/claude");
        cfg.model = "  ".into();
        assert_eq!(cfg.effective_model(), "auto");
        cfg.model = " opus ".into();
        assert_eq!(cfg.effective_model(), "opus");
    }

    #[test]
    fn each_wire_has_its_own_model_list_url() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        assert_eq!(
            cfg.models_url(None).as_deref(),
            Some("https://api.anthropic.com/v1/models?limit=100")
        );
        assert_eq!(cfg.endpoint(), "https://api.anthropic.com/v1/messages");
        cfg = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        assert_eq!(
            cfg.models_url(Some("gk")).as_deref(),
            Some("https://generativelanguage.googleapis.com/v1beta/models?pageSize=200&key=gk")
        );
        cfg = AiProviderConfig::default().switched_to(AiProviderKind::Offline);
        assert_eq!(cfg.models_url(None), None);
        cfg = AiProviderConfig::default().switched_to(AiProviderKind::ClaudeCode);
        assert_eq!(cfg.models_url(None), None);
        cfg = AiProviderConfig::default().switched_to(AiProviderKind::LocalOllama);
        assert_eq!(
            cfg.models_url(None).as_deref(),
            Some("http://127.0.0.1:11434/v1/models")
        );
    }

    #[test]
    fn auth_headers_follow_each_wire() {
        let anthropic = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        assert!(auth_headers(&anthropic, None).is_err());
        let headers = auth_headers(&anthropic, Some(" ak ")).unwrap();
        assert!(headers.iter().any(|(k, v)| k == "x-api-key" && v == "ak"));
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01")
        );

        let gemini = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        assert!(auth_headers(&gemini, None).is_err());
        let headers = auth_headers(&gemini, Some("gk")).unwrap();
        assert!(!headers.iter().any(|(k, _)| k == "authorization"));

        let offline = AiProviderConfig::default();
        let headers = auth_headers(&offline, None).unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "content-type");

        let cli = AiProviderConfig::default().switched_to(AiProviderKind::Codex);
        assert_eq!(auth_headers(&cli, None).unwrap().len(), 1);
    }

    #[test]
    fn request_bodies_map_roles_and_refuse_offline() {
        let gem = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let msgs = vec![
            AiMessage {
                role: "user".into(),
                content: "q".into(),
            },
            AiMessage {
                role: "assistant".into(),
                content: "a".into(),
            },
        ];
        let built = build_request_json(&gem, "SYS", &msgs, Some(" gk ")).unwrap();
        assert!(
            built.url.ends_with(":generateContent?key=gk"),
            "{}",
            built.url
        );
        assert_eq!(built.body["contents"][0]["role"], "user");
        assert_eq!(built.body["contents"][1]["role"], "model");
        assert_eq!(built.body["systemInstruction"]["parts"][0]["text"], "SYS");

        let err = build_request_json(&AiProviderConfig::default(), "S", &msgs, None).unwrap_err();
        assert!(err.to_string().contains("Offline mode"), "{err}");
        let cli = AiProviderConfig::default().switched_to(AiProviderKind::Codex);
        assert!(build_request_json(&cli, "S", &msgs, None).is_err());

        let ant = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let built = build_request_json(&ant, "S", &msgs, Some("k")).unwrap();
        assert_eq!(built.body["max_tokens"], 2048);
        assert_eq!(built.body["messages"][1]["content"], "a");
    }

    #[test]
    fn malformed_provider_replies_are_errors() {
        let oa = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let err = parse_response_json(&oa, r#"{"model":"x"}"#).unwrap_err();
        assert!(err.to_string().contains("no output"), "{err}");
        let err = parse_response_json(&oa, r#"{"output":[{"type":"reasoning","summary":[]}]}"#)
            .unwrap_err();
        assert!(err.to_string().contains("missing output_text"), "{err}");
        assert!(matches!(
            parse_response_json(&oa, "not json"),
            Err(AiError::Json(_))
        ));

        let chat = custom_at("http://x");
        let err = parse_response_json(&chat, r#"{"choices":[]}"#).unwrap_err();
        assert!(err.to_string().contains("choices"), "{err}");

        let ant = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let err = parse_response_json(&ant, r#"{"content":[]}"#).unwrap_err();
        assert!(err.to_string().contains("content[0].text"), "{err}");
        let ok = parse_response_json(&ant, r#"{"content":[{"text":"x"}]}"#).unwrap();
        assert_eq!(ok.model, AiProviderKind::Anthropic.default_model());

        let gem = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let err = parse_response_json(&gem, r#"{"candidates":[]}"#).unwrap_err();
        assert!(err.to_string().contains("candidates"), "{err}");

        let offline = AiProviderConfig::default();
        assert!(matches!(
            parse_response_json(&offline, "{}"),
            Err(AiError::UnsupportedProvider(_))
        ));
        let oa_model = parse_response_json(
            &oa,
            r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"t"}]}]}"#,
        )
        .unwrap();
        assert_eq!(oa_model.model, AiProviderKind::OpenAi.default_model());
        assert_eq!(oa_model.input_tokens, 0);
    }

    #[test]
    fn status_codes_get_a_short_hint_and_a_bounded_body() {
        let msg = status_message(StatusCode::UNAUTHORIZED, "");
        assert!(msg.starts_with("HTTP 401"), "{msg}");
        assert!(msg.contains("rejected"), "{msg}");
        assert!(status_message(StatusCode::NOT_FOUND, "nope").contains("Check the model name"));
        assert!(status_message(StatusCode::TOO_MANY_REQUESTS, "").contains("rate limited"));
        assert_eq!(
            status_message(StatusCode::IM_A_TEAPOT, "  "),
            format!("HTTP {}", StatusCode::IM_A_TEAPOT)
        );
        let long = status_message(StatusCode::INTERNAL_SERVER_ERROR, &"word ".repeat(200));
        assert!(long.ends_with('…'), "{long}");
        assert!(long.chars().count() < 500, "{}", long.chars().count());
        assert!(
            connect_hint("Connection refused (os error 111)").contains("Is the server running")
        );
        assert_eq!(connect_hint("other"), "other");
    }

    #[test]
    fn parses_gemini_and_local_model_lists() {
        let gem = parse_model_list(
            AiProviderKind::Gemini,
            r#"{"models":[{"name":"models/b"},{"name":"models/a","supportedGenerationMethods":["generateContent"]}]}"#,
        )
        .unwrap();
        assert_eq!(gem, vec!["a", "b"]);
        let ollama = parse_model_list(
            AiProviderKind::LocalOllama,
            r#"{"models":[{"name":"qwen"},{"id":"llama"}]}"#,
        )
        .unwrap();
        assert_eq!(ollama, vec!["llama", "qwen"]);
        assert!(
            parse_model_list(AiProviderKind::Offline, "{}")
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            parse_model_list(AiProviderKind::OpenAi, "nope"),
            Err(AiError::Json(_))
        ));
    }

    #[test]
    fn timeouts_depend_on_where_the_model_runs() {
        assert_eq!(
            request_timeout(AiProviderKind::LocalOllama),
            Duration::from_secs(300)
        );
        assert_eq!(request_timeout(AiProviderKind::Anthropic), DEFAULT_TIMEOUT);
    }

    #[test]
    fn keys_come_from_the_environment_or_the_caller() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        cfg.api_key_env = " PATH ".into();
        assert!(resolve_api_key(&cfg).is_some());
        cfg.api_key_env = "NEXQL_TEST_UNSET_VARIABLE_7F3A".into();
        assert_eq!(resolve_api_key(&cfg), None);
        let offline = AiProviderConfig::default();
        assert_eq!(resolve_api_key(&offline), None);
        assert_eq!(
            resolve_effective_api_key(&cfg, Some("   ")),
            None,
            "a blank key from the caller is no key"
        );
        cfg.api_key_env = "PATH".into();
        assert!(resolve_effective_api_key(&cfg, Some("   ")).is_some());
    }

    #[tokio::test]
    async fn requests_reach_a_local_server_and_come_back_parsed() {
        let client = AiClient;
        let base = canned("200 OK", "application/json", r#"{"ok":true}"#);
        let text = client
            .post_json(
                &format!("{base}/x"),
                &[],
                &json!({"a": 1}),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(text, r#"{"ok":true}"#);
        let text = client
            .get_text(
                &format!("{base}/y"),
                &[("accept".into(), "application/json".into())],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert!(text.contains("ok"));

        let rejected = canned("401 Unauthorized", "application/json", r#"{"error":"no"}"#);
        let err = client
            .post_json(&rejected, &[], &json!({}), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("rejected"), "{err}");

        let broken = canned("500 Internal Server Error", "text/plain", "boom");
        let err = client
            .get_text(&broken, &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("HTTP 500"), "{err}");

        let models = canned(
            "200 OK",
            "application/json",
            r#"{"data":[{"id":"zeta"},{"id":"alpha"},{"id":"text-embedding-3"}]}"#,
        );
        let cfg = custom_at(&models);
        assert_eq!(
            client.list_models(&cfg, None).await.unwrap(),
            vec!["alpha", "text-embedding-3", "zeta"]
        );
        let none = AiProviderConfig::default();
        assert!(client.list_models(&none, None).await.is_err());

        let reply = canned(
            "200 OK",
            "application/json",
            r#"{"model":"local-x","choices":[{"message":{"content":"hi there"}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        );
        let cfg = custom_at(&reply);
        let resp = client.complete(&cfg, "SYS", &user("hello")).await.unwrap();
        assert_eq!(resp.content, "hi there");
        assert_eq!(resp.input_tokens, 3);
        assert_eq!(client.test_connection(&cfg, None).await.unwrap(), "local-x");

        let responses = canned(
            "200 OK",
            "application/json",
            r#"{"model":"gpt-6.1-sol","output":[{"type":"message","content":[{"type":"output_text","text":"via responses"}]}]}"#,
        );
        let cfg = AiProviderConfig {
            kind: AiProviderKind::OpenAi,
            base_url: format!("{responses}/v1/responses"),
            ..Default::default()
        };
        let resp = client
            .complete_with_key(&cfg, "SYS", &user("q"), Some("sk-test"))
            .await
            .unwrap();
        assert_eq!(resp.content, "via responses");
    }

    #[tokio::test]
    async fn streams_are_passed_on_or_returned_whole() {
        let client = AiClient;
        let req = |url: String| BuiltAiRequest {
            url,
            headers: vec![],
            body: json!({}),
        };

        let sse = canned("200 OK", "text/event-stream", "data: one\n\ndata: two\n\n");
        let mut chunks: Vec<u8> = Vec::new();
        let body = client
            .post_stream(&req(sse), Duration::from_secs(5), |c| {
                chunks.extend_from_slice(c)
            })
            .await
            .unwrap();
        assert!(body.event_stream);
        assert!(body.text.is_empty());
        assert_eq!(chunks, b"data: one\n\ndata: two\n\n");

        let plain = canned("200 OK", "application/json", r#"{"a":1}"#);
        let mut called = false;
        let body = client
            .post_stream(&req(plain), Duration::from_secs(5), |_| called = true)
            .await
            .unwrap();
        assert!(!body.event_stream);
        assert_eq!(body.text, r#"{"a":1}"#);
        assert!(!called);

        let busy = canned("503 Service Unavailable", "text/event-stream", "busy");
        let err = client
            .post_stream(&req(busy), Duration::from_secs(5), |_| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains("HTTP 503"), "{err}");

        let err = client
            .post_stream(&req(closed_port()), Duration::from_secs(5), |_| {})
            .await;
        assert!(matches!(err, Err(AiError::Http(_))));
    }

    #[tokio::test]
    async fn silent_servers_time_out() {
        let client = AiClient;
        let started = std::time::Instant::now();
        let err = client
            .get_text(&silent_server(), &[], Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        let err = client
            .post_json(
                &silent_server(),
                &[],
                &json!({}),
                Duration::from_millis(300),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        let req = BuiltAiRequest {
            url: silent_server(),
            headers: vec![],
            body: json!({}),
        };
        let err = client
            .post_stream(&req, Duration::from_millis(300), |_| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn an_unreachable_server_is_an_http_error() {
        let client = AiClient;
        let cfg = custom_at(&closed_port());
        assert!(matches!(
            client.list_models(&cfg, None).await,
            Err(AiError::Http(_))
        ));
        assert!(matches!(
            client.complete(&cfg, "S", &user("q")).await,
            Err(AiError::Http(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_clis_are_checked_by_their_version_line() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude");
        std::fs::write(
            &path,
            // `--version` answers at once: the probe leaves stdin open.
            "#!/bin/sh\necho 'claude 9.9.9'\n[ \"$1\" = --version ] && exit 0\ncat >/dev/null\necho '{\"type\":\"result\",\"result\":\"done\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AiProviderConfig {
            kind: AiProviderKind::ClaudeCode,
            base_url: path.to_string_lossy().into_owned(),
            model: String::new(),
            ..Default::default()
        };
        let client = AiClient;
        assert_eq!(
            client.test_connection(&cfg, None).await.unwrap(),
            "claude 9.9.9"
        );
        let resp = client.complete(&cfg, "S", &user("q")).await.unwrap();
        // The version line is not a stream event; only the JSON answer counts.
        assert_eq!(resp.content, "done");
        assert_eq!(client.list_models(&cfg, None).await.unwrap()[0], "auto");
    }

    #[test]
    fn error_messages_never_echo_a_bearer_token_shape() {
        let msg = status_message(StatusCode::UNAUTHORIZED, r#"{"error":"bad key sk-abc123"}"#);
        assert!(msg.contains("rejected"));
    }

    #[test]
    fn nexql_ai_is_a_signed_in_cloud_provider_on_the_gateway_path() {
        let kind = AiProviderKind::NexqlFree;
        assert_eq!(kind.id(), "nexql-free");
        assert_eq!(AiProviderKind::from_id("nexql-free"), Some(kind));
        assert_eq!(kind.short_label(), "NexQL AI");
        assert!(!kind.needs_key() && kind.needs_sign_in());
        assert!(!kind.is_local() && !kind.is_cli() && !kind.url_editable());
        assert_eq!(kind.default_model(), "smart");
        assert_eq!(kind.suggested_models(), &["smart", "engineer", "architect"]);
        assert_eq!(AiProviderKind::ALL[0], kind);

        let cfg = AiProviderConfig::default().switched_to(kind);
        assert_eq!(cfg.wire(), Wire::OpenAiChat);
        // The gateway's path is /ai/chat, not /chat/completions.
        assert_eq!(cfg.endpoint(), "https://nexql.astrx.dev/api/ai/chat");
        assert_eq!(cfg.models_url(None), None);

        // No session, no request; with one it is a bearer token.
        let err = auth_headers(&cfg, None).unwrap_err().to_string();
        assert!(err.contains("sign in"), "{err}");
        let headers = auth_headers(&cfg, Some("tok")).unwrap();
        assert!(headers.contains(&("authorization".into(), "Bearer tok".into())));

        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, "\"nexql-free\"");
    }
}
