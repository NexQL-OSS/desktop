use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    Offline,
    LocalOllama,
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
}

impl AiProviderKind {
    pub const ALL: [Self; 6] = [
        Self::Offline,
        Self::LocalOllama,
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::OpenRouter,
    ];

    pub fn is_local(self) -> bool {
        matches!(self, Self::Offline | Self::LocalOllama)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Offline => "Offline (Local Rules)",
            Self::LocalOllama => "Ollama (Local)",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Google Gemini",
            Self::OpenRouter => "OpenRouter",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Offline => "nexql-offline-advisor",
            Self::LocalOllama => "qwen2.5-coder:14b",
            Self::OpenAi => "gpt-4o-mini",
            Self::Anthropic => "claude-sonnet-4-20250514",
            Self::Gemini => "gemini-2.5-flash",
            Self::OpenRouter => "anthropic/claude-sonnet-4",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Offline => "",
            Self::LocalOllama => "http://127.0.0.1:11434/v1/chat/completions",
            Self::OpenAi => "https://api.openai.com/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta/models",
            Self::OpenRouter => "https://openrouter.ai/api/v1/chat/completions",
        }
    }

    pub fn default_api_key_env(self) -> &'static str {
        match self {
            Self::Offline | Self::LocalOllama => "",
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiProviderConfig {
    pub kind: AiProviderKind,
    pub model: String,
    pub base_url: String,
    pub api_key_env: String,
    pub monthly_budget_usd: f64,
    pub allow_cloud_under_hipaa: bool,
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
        }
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

/// Builds URL, headers, and JSON body for the configured provider.
pub fn build_request_json(
    cfg: &AiProviderConfig,
    system_prompt: &str,
    messages: &[AiMessage],
    api_key: Option<&str>,
) -> Result<BuiltAiRequest, AiError> {
    let model = if cfg.model.trim().is_empty() {
        cfg.kind.default_model().to_string()
    } else {
        cfg.model.clone()
    };
    let base = if cfg.base_url.trim().is_empty() {
        cfg.kind.default_base_url().to_string()
    } else {
        cfg.base_url.trim_end_matches('/').to_string()
    };

    match cfg.kind {
        AiProviderKind::Offline => Err(AiError::ProviderNotConfigured(
            "offline".into(),
            "Offline mode does not make HTTP requests".into(),
        )),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
            let mut msg_list = vec![json!({ "role": "system", "content": system_prompt })];
            for m in messages {
                msg_list.push(json!({ "role": m.role, "content": m.content }));
            }
            let mut headers = vec![("content-type".into(), "application/json".into())];
            if cfg.kind != AiProviderKind::LocalOllama {
                let key = api_key.ok_or_else(|| {
                    AiError::ProviderNotConfigured(
                        cfg.kind.label().into(),
                        format!("set {} in environment", cfg.api_key_env),
                    )
                })?;
                headers.push(("authorization".into(), format!("Bearer {key}")));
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
        AiProviderKind::Anthropic => {
            let key = api_key.ok_or_else(|| {
                AiError::ProviderNotConfigured(
                    cfg.kind.label().into(),
                    format!("set {} in environment", cfg.api_key_env),
                )
            })?;
            let msg_list: Vec<Value> = messages
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            let headers = vec![
                ("content-type".into(), "application/json".into()),
                ("x-api-key".into(), key.to_string()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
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
        AiProviderKind::Gemini => {
            let key = api_key.ok_or_else(|| {
                AiError::ProviderNotConfigured(
                    cfg.kind.label().into(),
                    format!("set {} in environment", cfg.api_key_env),
                )
            })?;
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
            let headers = vec![("content-type".into(), "application/json".into())];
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

pub fn parse_response_json(kind: AiProviderKind, raw: &str) -> Result<AiResponse, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    match kind {
        AiProviderKind::Offline => Err(AiError::UnsupportedProvider("offline".into())),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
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
        AiProviderKind::Anthropic => {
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
        AiProviderKind::Gemini => {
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
        let api_key = resolve_api_key(cfg);
        let built = build_request_json(cfg, system_prompt, messages, api_key.as_deref())?;
        let text = self
            .post_json(&built.url, &built.headers, &built.body, DEFAULT_TIMEOUT)
            .await?;
        parse_response_json(cfg.kind, &text)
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

        let res = tokio::time::timeout(timeout, client.request(req))
            .await
            .map_err(|_| {
                AiError::Http(format!(
                    "AI provider request timed out after {}s",
                    timeout.as_secs()
                ))
            })?
            .map_err(|e| AiError::Http(e.to_string()))?;

        let status = res.status();
        let raw_bytes = res
            .into_body()
            .collect()
            .await
            .map_err(|e| AiError::Http(e.to_string()))?
            .to_bytes();
        let text = String::from_utf8_lossy(&raw_bytes).to_string();

        if status != StatusCode::OK {
            return Err(AiError::Http(format!("HTTP {status}: {text}")));
        }
        Ok(text)
    }
}

/// How long [`AiClient::complete`] waits for a reply.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);

/// The API key for `cfg`, read from the environment variable it names (or the
/// provider's default variable). Keys are never stored in settings.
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
            model: "gpt-4o-mini".into(),
            base_url: AiProviderKind::OpenAi.default_base_url().into(),
            api_key_env: "OPENAI_API_KEY".into(),
            monthly_budget_usd: 10.0,
            allow_cloud_under_hipaa: true,
        };
        let built = build_request_json(&oa, "SYS", &msgs, Some("sk-test")).unwrap();
        assert!(built.url.contains("api.openai.com"));
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == "Bearer sk-test")
        );
        assert_eq!(built.body["messages"][0]["role"], "system");

        let parsed_oa = parse_response_json(
            AiProviderKind::OpenAi,
            r#"{"model":"gpt-4o-mini","choices":[{"message":{"content":"Add an index"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
        )
        .unwrap();
        assert_eq!(parsed_oa.content, "Add an index");
        assert_eq!(parsed_oa.input_tokens, 10);

        let ant = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let built_ant = build_request_json(&ant, "SYS", &msgs, Some("ak-test")).unwrap();
        assert!(built_ant.headers.iter().any(|(k, _)| k == "x-api-key"));
        let parsed_ant = parse_response_json(
            AiProviderKind::Anthropic,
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
            AiProviderKind::Gemini,
            r#"{"candidates":[{"content":{"parts":[{"text":"Use btree index"}]}}],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":3}}"#,
        )
        .unwrap();
        assert_eq!(parsed_gem.content, "Use btree index");
    }
}
