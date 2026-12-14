//! Tool-calling request/response mapping for OpenAI-compatible, Anthropic and Gemini.

use serde_json::{Map, Value, json};

use super::types::{AgentMessage, AssistantTurn, ToolCall, ToolDef, Usage};
use crate::error::AiError;
use crate::provider::{AiProviderConfig, AiProviderKind, BuiltAiRequest};

/// Largest reply asked for, in tokens.
pub const MAX_OUTPUT_TOKENS: u32 = 4096;

/// Prefix of call ids we make up for Gemini calls that came without one.
/// Gemini never saw them, so they are not echoed back.
const GEMINI_SYNTHETIC_ID: &str = "gemini_";

fn model_of(cfg: &AiProviderConfig) -> String {
    if cfg.model.trim().is_empty() {
        cfg.kind.default_model().to_string()
    } else {
        cfg.model.trim().to_string()
    }
}

fn base_of(cfg: &AiProviderConfig) -> String {
    if cfg.base_url.trim().is_empty() {
        cfg.kind.default_base_url().to_string()
    } else {
        cfg.base_url.trim().trim_end_matches('/').to_string()
    }
}

fn need_key<'a>(cfg: &AiProviderConfig, key: Option<&'a str>) -> Result<&'a str, AiError> {
    key.ok_or_else(|| {
        let var = if cfg.api_key_env.trim().is_empty() {
            cfg.kind.default_api_key_env()
        } else {
            cfg.api_key_env.trim()
        };
        AiError::ProviderNotConfigured(cfg.kind.label().into(), format!("set {var}"))
    })
}

fn args_object(v: &Value) -> Value {
    if v.is_object() { v.clone() } else { json!({}) }
}

/// Gemini accepts only a subset of JSON Schema. Keep the keys it knows,
/// collapse `["string", "null"]` style types, and take the first non-null
/// branch of `anyOf` / `oneOf`.
pub fn gemini_schema(schema: &Value) -> Value {
    const KEEP: &[&str] = &[
        "type",
        "description",
        "properties",
        "required",
        "items",
        "enum",
        "format",
        "nullable",
        "minimum",
        "maximum",
    ];
    let Some(obj) = schema.as_object() else {
        return schema.clone();
    };
    for union in ["anyOf", "oneOf"] {
        if let Some(first) = obj
            .get(union)
            .and_then(Value::as_array)
            .and_then(|branches| {
                branches
                    .iter()
                    .find(|b| b.get("type").and_then(Value::as_str) != Some("null"))
            })
        {
            let mut out = gemini_schema(first);
            if let (Some(desc), Some(map)) = (obj.get("description"), out.as_object_mut()) {
                map.entry("description").or_insert_with(|| desc.clone());
            }
            return out;
        }
    }
    let mut out = Map::new();
    for (key, value) in obj {
        if !KEEP.contains(&key.as_str()) {
            continue;
        }
        let value = match key.as_str() {
            "type" => match value {
                Value::Array(types) => {
                    if types.iter().any(|t| t == "null") {
                        out.insert("nullable".into(), Value::Bool(true));
                    }
                    types
                        .iter()
                        .find(|t| *t != "null")
                        .cloned()
                        .unwrap_or_else(|| json!("string"))
                }
                other => other.clone(),
            },
            "properties" => match value.as_object() {
                Some(props) => Value::Object(
                    props
                        .iter()
                        .map(|(k, v)| (k.clone(), gemini_schema(v)))
                        .collect(),
                ),
                None => continue,
            },
            "items" => gemini_schema(value),
            // Gemini enums must be strings.
            "enum" => match value.as_array() {
                Some(items) if items.iter().all(Value::is_string) => value.clone(),
                _ => continue,
            },
            _ => value.clone(),
        };
        out.insert(key.clone(), value);
    }
    // An object with no properties is rejected; describe it as free-form.
    if out.get("type") == Some(&json!("object"))
        && out
            .get("properties")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
    {
        out.remove("properties");
        out.remove("required");
    }
    Value::Object(out)
}

/// Appends `item` to the `field` array of the last message when that message
/// has role `role`; otherwise starts a new message. Anthropic and Gemini want
/// roles to alternate, and a cancelled turn can leave a user message right
/// after another user message or after tool results.
fn push_part(list: &mut Vec<Value>, role: &str, field: &str, item: Value) {
    if let Some(parts) = list
        .last_mut()
        .filter(|last| last["role"] == role)
        .and_then(|last| last[field].as_array_mut())
    {
        parts.push(item);
    } else {
        list.push(json!({ "role": role, field: [item] }));
    }
}

/// Builds a tool-enabled chat request (not streamed; see `HttpCompleter`).
pub fn build_agent_request(
    cfg: &AiProviderConfig,
    system_prompt: &str,
    messages: &[AgentMessage],
    tools: &[ToolDef],
    api_key: Option<&str>,
) -> Result<BuiltAiRequest, AiError> {
    let model = model_of(cfg);
    let base = base_of(cfg);
    match cfg.kind {
        AiProviderKind::Offline => Err(AiError::ProviderNotConfigured(
            "offline".into(),
            "the offline advisor does not call tools".into(),
        )),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
            let mut headers = vec![("content-type".into(), "application/json".into())];
            if cfg.kind != AiProviderKind::LocalOllama {
                let key = need_key(cfg, api_key)?;
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            Ok(BuiltAiRequest {
                url: base,
                headers,
                body: openai_body(&model, system_prompt, messages, tools),
            })
        }
        AiProviderKind::Anthropic => {
            let key = need_key(cfg, api_key)?;
            Ok(BuiltAiRequest {
                url: base,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("x-api-key".into(), key.to_string()),
                    ("anthropic-version".into(), "2023-06-01".into()),
                ],
                body: anthropic_body(&model, system_prompt, messages, tools),
            })
        }
        AiProviderKind::Gemini => {
            let key = need_key(cfg, api_key)?;
            Ok(BuiltAiRequest {
                url: format!("{base}/{model}:generateContent"),
                // Header rather than query string, so the key never appears in
                // a URL that an error message might echo.
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("x-goog-api-key".into(), key.to_string()),
                ],
                body: gemini_body(system_prompt, messages, tools),
            })
        }
    }
}

fn openai_body(model: &str, system: &str, messages: &[AgentMessage], tools: &[ToolDef]) -> Value {
    let mut list = vec![json!({"role": "system", "content": system})];
    for m in messages {
        list.push(match m {
            AgentMessage::User(t) => json!({"role": "user", "content": t}),
            AgentMessage::Assistant { text, tool_calls } => {
                let mut o = json!({"role": "assistant", "content": text});
                if !tool_calls.is_empty() {
                    o["tool_calls"] = tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id, "type": "function",
                                "function": {"name": c.name, "arguments": c.input.to_string()}
                            })
                        })
                        .collect();
                }
                o
            }
            AgentMessage::ToolResult {
                call_id, content, ..
            } => json!({"role": "tool", "tool_call_id": call_id, "content": content}),
        });
    }
    let mut body = json!({
        "model": model,
        "messages": list,
        "temperature": 0.1,
        "max_tokens": MAX_OUTPUT_TOKENS
    });
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                }})
            })
            .collect();
    }
    body
}

fn anthropic_body(
    model: &str,
    system: &str,
    messages: &[AgentMessage],
    tools: &[ToolDef],
) -> Value {
    let mut list: Vec<Value> = Vec::new();
    for m in messages {
        match m {
            AgentMessage::User(t) => {
                push_part(
                    &mut list,
                    "user",
                    "content",
                    json!({"type": "text", "text": t}),
                );
            }
            AgentMessage::Assistant { text, tool_calls } => {
                let mut blocks = Vec::new();
                if !text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for c in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use", "id": c.id,
                        "name": c.name, "input": args_object(&c.input)
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": "(no reply)"}));
                }
                list.push(json!({"role": "assistant", "content": blocks}));
            }
            AgentMessage::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } => push_part(
                &mut list,
                "user",
                "content",
                json!({
                    "type": "tool_result", "tool_use_id": call_id,
                    "content": content, "is_error": is_error
                }),
            ),
        }
    }
    let mut body = json!({
        "model": model, "max_tokens": MAX_OUTPUT_TOKENS,
        "system": system, "messages": list
    });
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|t| {
                json!({"name": t.name, "description": t.description,
                       "input_schema": t.input_schema})
            })
            .collect();
    }
    body
}

fn gemini_body(system: &str, messages: &[AgentMessage], tools: &[ToolDef]) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    for m in messages {
        match m {
            AgentMessage::User(t) => push_part(&mut contents, "user", "parts", json!({"text": t})),
            AgentMessage::Assistant { text, tool_calls } => {
                let mut parts = Vec::new();
                if !text.trim().is_empty() {
                    parts.push(json!({"text": text}));
                }
                for c in tool_calls {
                    let mut call = json!({"name": c.name, "args": args_object(&c.input)});
                    if !c.id.starts_with(GEMINI_SYNTHETIC_ID) {
                        call["id"] = Value::String(c.id.clone());
                    }
                    let mut part = json!({"functionCall": call});
                    if let Some(sig) = &c.signature {
                        part["thoughtSignature"] = Value::String(sig.clone());
                    }
                    parts.push(part);
                }
                if parts.is_empty() {
                    parts.push(json!({"text": "(no reply)"}));
                }
                contents.push(json!({"role": "model", "parts": parts}));
            }
            AgentMessage::ToolResult {
                call_id,
                name,
                content,
                is_error,
            } => {
                // Gemini documents `output` and `error` as the response keys.
                let key = if *is_error { "error" } else { "output" };
                let mut response = json!({"name": name, "response": {key: content}});
                if !call_id.starts_with(GEMINI_SYNTHETIC_ID) {
                    response["id"] = Value::String(call_id.clone());
                }
                push_part(
                    &mut contents,
                    "user",
                    "parts",
                    json!({"functionResponse": response}),
                );
            }
        }
    }
    let mut body = json!({
        "systemInstruction": {"parts": [{"text": system}]},
        "contents": contents,
        "generationConfig": {"temperature": 0.1, "maxOutputTokens": MAX_OUTPUT_TOKENS}
    });
    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": gemini_schema(&t.input_schema)
                })
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": decls}]);
    }
    body
}

/// The provider's own error message in a JSON body, if it sent one.
pub fn provider_error(v: &Value) -> Option<String> {
    v.pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| v.get("error").and_then(Value::as_str))
        .map(str::to_string)
}

/// Reads an OpenAI-style `arguments` value: a JSON string, or an object
/// from local servers that send one.
pub(crate) fn openai_args(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => args_object(&serde_json::from_str(s).unwrap_or(Value::Null)),
        Some(other @ Value::Object(_)) => other.clone(),
        _ => json!({}),
    }
}

/// One Gemini `functionCall` part as a [`ToolCall`]; `index` names calls
/// that came without an id.
pub(crate) fn gemini_call(part: &Value, index: usize) -> Option<ToolCall> {
    let fc = part.get("functionCall")?;
    let name = fc.get("name").and_then(Value::as_str)?;
    Some(ToolCall {
        id: fc
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("{GEMINI_SYNTHETIC_ID}{index}"), str::to_string),
        name: name.to_string(),
        input: args_object(fc.get("args").unwrap_or(&Value::Null)),
        signature: part
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn usage_at(v: &Value, pointer: &str) -> usize {
    v.pointer(pointer).and_then(Value::as_u64).unwrap_or(0) as usize
}

/// Parses a whole (not streamed) tool-enabled response.
pub fn parse_agent_response(kind: AiProviderKind, raw: &str) -> Result<AssistantTurn, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    if let Some(err) = provider_error(&v) {
        return Err(AiError::Http(err));
    }
    let model = v
        .get("model")
        .or_else(|| v.get("modelVersion"))
        .and_then(Value::as_str)
        .unwrap_or(kind.default_model())
        .to_string();
    match kind {
        AiProviderKind::Offline => Err(AiError::UnsupportedProvider("offline".into())),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
            let msg = v
                .pointer("/choices/0/message")
                .ok_or_else(|| AiError::Json("response has no choices[0].message".into()))?;
            let mut calls = Vec::new();
            for (i, c) in msg["tool_calls"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                let name = c["function"]["name"].as_str().unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                calls.push(ToolCall {
                    id: c["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map_or_else(|| format!("call_{i}"), str::to_string),
                    name: name.to_string(),
                    input: openai_args(c.pointer("/function/arguments")),
                    signature: None,
                });
            }
            Ok(AssistantTurn {
                text: msg["content"].as_str().unwrap_or_default().to_string(),
                tool_calls: calls,
                usage: Usage {
                    input_tokens: usage_at(&v, "/usage/prompt_tokens"),
                    output_tokens: usage_at(&v, "/usage/completion_tokens"),
                },
                model,
            })
        }
        AiProviderKind::Anthropic => {
            let blocks = v["content"]
                .as_array()
                .ok_or_else(|| AiError::Json("response has no content".into()))?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(b["text"].as_str().unwrap_or_default());
                    }
                    Some("tool_use") => calls.push(ToolCall {
                        id: b["id"].as_str().unwrap_or_default().into(),
                        name: b["name"].as_str().unwrap_or_default().into(),
                        input: args_object(&b["input"]),
                        signature: None,
                    }),
                    _ => {}
                }
            }
            Ok(AssistantTurn {
                text,
                tool_calls: calls,
                usage: Usage {
                    input_tokens: usage_at(&v, "/usage/input_tokens"),
                    output_tokens: usage_at(&v, "/usage/output_tokens"),
                },
                model,
            })
        }
        AiProviderKind::Gemini => {
            let parts = v
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if parts.is_empty() {
                let reason = v
                    .pointer("/candidates/0/finishReason")
                    .or_else(|| v.pointer("/promptFeedback/blockReason"))
                    .and_then(Value::as_str)
                    .unwrap_or("empty response");
                return Err(AiError::Json(format!(
                    "Gemini returned no content ({reason})"
                )));
            }
            let mut text = String::new();
            let mut calls = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                if let Some(t) = p["text"].as_str() {
                    text.push_str(t);
                }
                if let Some(call) = gemini_call(p, i) {
                    calls.push(call);
                }
            }
            Ok(AssistantTurn {
                text,
                tool_calls: calls,
                usage: Usage {
                    input_tokens: usage_at(&v, "/usageMetadata/promptTokenCount"),
                    output_tokens: usage_at(&v, "/usageMetadata/candidatesTokenCount"),
                },
                model,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> ToolDef {
        ToolDef {
            name: "run_select".into(),
            description: "d".into(),
            input_schema: json!({"type":"object","additionalProperties":false,
                "properties":{"sql":{"type":"string"}}}),
            server: "nexql".into(),
            read_only: true,
            returns_rows: true,
        }
    }

    fn convo() -> Vec<AgentMessage> {
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "run_select".into(),
            input: json!({"sql": "select 1"}),
            signature: None,
        };
        let res = |id: &str| AgentMessage::ToolResult {
            call_id: id.into(),
            name: "run_select".into(),
            content: "1".into(),
            is_error: false,
        };
        vec![
            AgentMessage::User("hi".into()),
            AgentMessage::Assistant {
                text: String::new(),
                tool_calls: vec![call("a"), call("b")],
            },
            res("a"),
            res("b"),
        ]
    }

    #[test]
    fn openai_roundtrip() {
        let cfg = AiProviderConfig {
            kind: AiProviderKind::OpenAi,
            ..Default::default()
        };
        let b = build_agent_request(&cfg, "S", &convo(), &[tool()], Some("k")).unwrap();
        assert_eq!(b.body["tools"][0]["function"]["name"], "run_select");
        assert_eq!(b.body["messages"][2]["tool_calls"][1]["id"], "b");
        assert_eq!(b.body["messages"][4]["role"], "tool");
        let t = parse_agent_response(
            AiProviderKind::OpenAi,
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"x","function":{"name":"run_select","arguments":"{\"sql\":\"select 2\"}"}}]}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        )
        .unwrap();
        assert_eq!(t.tool_calls[0].input["sql"], "select 2");
        assert_eq!(t.usage.input_tokens, 3);
    }

    #[test]
    fn anthropic_merges_tool_results() {
        let cfg = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let b = build_agent_request(&cfg, "S", &convo(), &[tool()], Some("k")).unwrap();
        let msgs = b.body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 2);
        let t = parse_agent_response(
            AiProviderKind::Anthropic,
            r#"{"content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"t1","name":"run_select","input":{"sql":"s"}}],"usage":{"input_tokens":1,"output_tokens":1}}"#,
        )
        .unwrap();
        assert_eq!(t.text, "ok");
        assert_eq!(t.tool_calls[0].id, "t1");
    }

    #[test]
    fn gemini_sanitizes_schema_and_merges() {
        let cfg = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let b = build_agent_request(&cfg, "S", &convo(), &[tool()], Some("k")).unwrap();
        let decl = &b.body["tools"][0]["functionDeclarations"][0];
        assert!(decl["parameters"].get("additionalProperties").is_none());
        let contents = b.body["contents"].as_array().unwrap();
        assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 2);
        let t = parse_agent_response(
            AiProviderKind::Gemini,
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"run_select","args":{"sql":"s"}}}]}}]}"#,
        )
        .unwrap();
        assert_eq!(t.tool_calls[0].name, "run_select");
    }

    #[test]
    fn consecutive_user_messages_are_joined_for_anthropic_and_gemini() {
        // A cancelled turn leaves tool results, then the next question.
        let mut msgs = convo();
        msgs.push(AgentMessage::User("again".into()));
        let anthropic = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let b = build_agent_request(&anthropic, "S", &msgs, &[], Some("k")).unwrap();
        let list = b.body["messages"].as_array().unwrap();
        assert_eq!(list.len(), 3);
        let last = list[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["type"], "tool_result");
        assert_eq!(last[2]["text"], "again");

        let gemini = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let b = build_agent_request(&gemini, "S", &msgs, &[], Some("k")).unwrap();
        assert_eq!(b.body["contents"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn gemini_key_stays_out_of_the_url() {
        let cfg = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let b = build_agent_request(&cfg, "S", &convo(), &[], Some("secret-k")).unwrap();
        assert!(b.url.ends_with(":generateContent"), "{}", b.url);
        assert!(!b.url.contains("secret-k"));
        assert!(
            b.headers
                .iter()
                .any(|(k, v)| k == "x-goog-api-key" && v == "secret-k")
        );
    }

    #[test]
    fn gemini_call_ids_and_signatures_round_trip() {
        let t = parse_agent_response(
            AiProviderKind::Gemini,
            r#"{"candidates":[{"content":{"parts":[
                {"functionCall":{"id":"fc-7","name":"get_ddl","args":{}},"thoughtSignature":"sig"},
                {"functionCall":{"name":"list_schemas","args":{}}}]}}]}"#,
        )
        .unwrap();
        assert_eq!(t.tool_calls[0].id, "fc-7");
        assert_eq!(t.tool_calls[0].signature.as_deref(), Some("sig"));
        assert_eq!(t.tool_calls[1].id, "gemini_1");

        let msgs = vec![
            AgentMessage::User("hi".into()),
            AgentMessage::Assistant {
                text: String::new(),
                tool_calls: t.tool_calls.clone(),
            },
            AgentMessage::ToolResult {
                call_id: "fc-7".into(),
                name: "get_ddl".into(),
                content: "ddl".into(),
                is_error: false,
            },
            AgentMessage::ToolResult {
                call_id: "gemini_1".into(),
                name: "list_schemas".into(),
                content: "boom".into(),
                is_error: true,
            },
        ];
        let cfg = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let b = build_agent_request(&cfg, "S", &msgs, &[], Some("k")).unwrap();
        let contents = b.body["contents"].as_array().unwrap();
        assert_eq!(contents[1]["parts"][0]["thoughtSignature"], "sig");
        assert_eq!(contents[1]["parts"][0]["functionCall"]["id"], "fc-7");
        assert!(contents[1]["parts"][1]["functionCall"].get("id").is_none());
        let responses = contents[2]["parts"].as_array().unwrap();
        assert_eq!(responses[0]["functionResponse"]["id"], "fc-7");
        assert_eq!(
            responses[0]["functionResponse"]["response"]["output"],
            "ddl"
        );
        assert!(responses[1]["functionResponse"].get("id").is_none());
        assert_eq!(
            responses[1]["functionResponse"]["response"]["error"],
            "boom"
        );

        // Stored transcripts without signatures still load.
        let old: ToolCall = serde_json::from_str(r#"{"id":"a","name":"b","input":{}}"#).unwrap();
        assert!(old.signature.is_none());
    }

    #[test]
    fn gemini_schema_drops_unsupported_keys() {
        let s = gemini_schema(&json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "limit": {"type": ["integer", "null"], "default": 10},
                "mode": {"anyOf": [{"type": "null"}, {"type": "string", "enum": ["a", "b"]}]},
                "opts": {"type": "object", "properties": {}}
            }
        }));
        assert!(s.get("additionalProperties").is_none());
        assert_eq!(s["properties"]["limit"]["type"], "integer");
        assert_eq!(s["properties"]["limit"]["nullable"], true);
        assert!(s["properties"]["limit"].get("default").is_none());
        assert_eq!(s["properties"]["mode"]["type"], "string");
        assert!(s["properties"]["opts"].get("properties").is_none());
    }

    #[test]
    fn provider_errors_and_odd_arguments() {
        let e = parse_agent_response(
            AiProviderKind::Anthropic,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("Overloaded"));
        let e = parse_agent_response(
            AiProviderKind::Gemini,
            r#"{"candidates":[{"finishReason":"SAFETY"}]}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("SAFETY"));
        // Some local servers send arguments as an object, or as "".
        let t = parse_agent_response(
            AiProviderKind::LocalOllama,
            r#"{"choices":[{"message":{"content":"","tool_calls":[
                {"function":{"name":"a","arguments":{"x":1}}},
                {"function":{"name":"b","arguments":""}}]}}]}"#,
        )
        .unwrap();
        assert_eq!(t.tool_calls[0].input["x"], 1);
        assert_eq!(t.tool_calls[0].id, "call_0");
        assert_eq!(t.tool_calls[1].input, json!({}));
    }

    #[test]
    fn offline_and_missing_keys_fail_before_any_request() {
        let offline = AiProviderConfig::default();
        assert!(build_agent_request(&offline, "S", &convo(), &[], None).is_err());
        let openai = AiProviderConfig {
            kind: AiProviderKind::OpenAi,
            ..Default::default()
        };
        assert!(build_agent_request(&openai, "S", &convo(), &[], None).is_err());
        let ollama = AiProviderConfig {
            kind: AiProviderKind::LocalOllama,
            ..Default::default()
        };
        let b = build_agent_request(&ollama, "S", &convo(), &[], None).unwrap();
        assert!(!b.headers.iter().any(|(k, _)| k == "authorization"));
    }
}
