//! Tool-calling request/response mapping for OpenAI-compatible, Anthropic and Gemini.

use serde_json::{Map, Value, json};

use super::types::{AgentMessage, AssistantTurn, ToolCall, ToolDef, Usage};
use crate::error::AiError;
use crate::provider::{AiProviderConfig, AiProviderKind, BuiltAiRequest};

fn model_of(cfg: &AiProviderConfig) -> String {
    if cfg.model.trim().is_empty() {
        cfg.kind.default_model().to_string()
    } else {
        cfg.model.clone()
    }
}

fn base_of(cfg: &AiProviderConfig) -> String {
    if cfg.base_url.trim().is_empty() {
        cfg.kind.default_base_url().to_string()
    } else {
        cfg.base_url.trim_end_matches('/').to_string()
    }
}

fn missing_key(cfg: &AiProviderConfig) -> AiError {
    AiError::ProviderNotConfigured(
        cfg.kind.label().into(),
        format!("set {} in environment", cfg.api_key_env),
    )
}

/// Gemini accepts only an OpenAPI subset of JSON Schema.
fn sanitize_gemini_schema(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m {
                if matches!(
                    k.as_str(),
                    "$schema" | "additionalProperties" | "$id" | "$ref" | "default"
                ) {
                    continue;
                }
                out.insert(k.clone(), sanitize_gemini_schema(val));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

fn args_object(v: &Value) -> Value {
    if v.is_object() { v.clone() } else { json!({}) }
}

/// Builds a tool-enabled chat request.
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
            "Offline mode has no tool-calling model".into(),
        )),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
            let mut list = vec![json!({"role": "system", "content": system_prompt})];
            for m in messages {
                list.push(match m {
                    AgentMessage::User(t) => json!({"role": "user", "content": t}),
                    AgentMessage::Assistant { text, tool_calls } => {
                        let mut o = json!({"role": "assistant", "content": text});
                        if !tool_calls.is_empty() {
                            o["tool_calls"] = Value::Array(
                                tool_calls
                                    .iter()
                                    .map(|c| {
                                        json!({
                                            "id": c.id, "type": "function",
                                            "function": {
                                                "name": c.name,
                                                "arguments": c.input.to_string()
                                            }
                                        })
                                    })
                                    .collect(),
                            );
                        }
                        o
                    }
                    AgentMessage::ToolResult {
                        call_id, content, ..
                    } => json!({"role": "tool", "tool_call_id": call_id, "content": content}),
                });
            }
            let mut headers = vec![("content-type".into(), "application/json".into())];
            if cfg.kind != AiProviderKind::LocalOllama {
                let key = api_key.ok_or_else(|| missing_key(cfg))?;
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            let mut body = json!({"model": model, "messages": list, "temperature": 0.1});
            if !tools.is_empty() {
                body["tools"] = Value::Array(
                    tools
                        .iter()
                        .map(|t| {
                            json!({"type": "function", "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.input_schema
                            }})
                        })
                        .collect(),
                );
            }
            Ok(BuiltAiRequest {
                url: base,
                headers,
                body,
            })
        }
        AiProviderKind::Anthropic => {
            let key = api_key.ok_or_else(|| missing_key(cfg))?;
            let mut list: Vec<Value> = Vec::new();
            for m in messages {
                match m {
                    AgentMessage::User(t) => list.push(json!({"role": "user", "content": t})),
                    AgentMessage::Assistant { text, tool_calls } => {
                        let mut blocks = Vec::new();
                        if !text.is_empty() {
                            blocks.push(json!({"type": "text", "text": text}));
                        }
                        for c in tool_calls {
                            blocks.push(json!({
                                "type": "tool_use", "id": c.id,
                                "name": c.name, "input": args_object(&c.input)
                            }));
                        }
                        if blocks.is_empty() {
                            blocks.push(json!({"type": "text", "text": "(no output)"}));
                        }
                        list.push(json!({"role": "assistant", "content": blocks}));
                    }
                    AgentMessage::ToolResult {
                        call_id,
                        content,
                        is_error,
                        ..
                    } => {
                        let block = json!({
                            "type": "tool_result", "tool_use_id": call_id,
                            "content": content, "is_error": is_error
                        });
                        // Consecutive results must share one user message.
                        let merged = list.last_mut().is_some_and(|last| {
                            last["role"] == "user"
                                && last["content"].as_array().is_some_and(|a| {
                                    a.first().is_some_and(|b| b["type"] == "tool_result")
                                })
                        });
                        if merged {
                            if let Some(a) =
                                list.last_mut().and_then(|l| l["content"].as_array_mut())
                            {
                                a.push(block);
                            }
                        } else {
                            list.push(json!({"role": "user", "content": [block]}));
                        }
                    }
                }
            }
            let mut body = json!({
                "model": model, "max_tokens": 4096,
                "system": system_prompt, "messages": list
            });
            if !tools.is_empty() {
                body["tools"] = Value::Array(
                    tools
                        .iter()
                        .map(|t| {
                            json!({"name": t.name, "description": t.description,
                                   "input_schema": t.input_schema})
                        })
                        .collect(),
                );
            }
            Ok(BuiltAiRequest {
                url: base,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("x-api-key".into(), key.to_string()),
                    ("anthropic-version".into(), "2023-06-01".into()),
                ],
                body,
            })
        }
        AiProviderKind::Gemini => {
            let key = api_key.ok_or_else(|| missing_key(cfg))?;
            let mut contents: Vec<Value> = Vec::new();
            for m in messages {
                match m {
                    AgentMessage::User(t) => {
                        contents.push(json!({"role": "user", "parts": [{"text": t}]}));
                    }
                    AgentMessage::Assistant { text, tool_calls } => {
                        let mut parts = Vec::new();
                        if !text.is_empty() {
                            parts.push(json!({"text": text}));
                        }
                        for c in tool_calls {
                            parts.push(json!({"functionCall": {
                                "name": c.name, "args": args_object(&c.input)}}));
                        }
                        if parts.is_empty() {
                            parts.push(json!({"text": "(no output)"}));
                        }
                        contents.push(json!({"role": "model", "parts": parts}));
                    }
                    AgentMessage::ToolResult {
                        name,
                        content,
                        is_error,
                        ..
                    } => {
                        let key_name = if *is_error { "error" } else { "output" };
                        let part = json!({"functionResponse": {
                            "name": name, "response": {key_name: content}}});
                        let merged = contents.last_mut().is_some_and(|last| {
                            last["role"] == "user"
                                && last["parts"].as_array().is_some_and(|a| {
                                    a.first()
                                        .is_some_and(|p| p.get("functionResponse").is_some())
                                })
                        });
                        if merged {
                            if let Some(a) =
                                contents.last_mut().and_then(|l| l["parts"].as_array_mut())
                            {
                                a.push(part);
                            }
                        } else {
                            contents.push(json!({"role": "user", "parts": [part]}));
                        }
                    }
                }
            }
            let mut body = json!({
                "systemInstruction": {"parts": [{"text": system_prompt}]},
                "contents": contents
            });
            if !tools.is_empty() {
                body["tools"] = json!([{"functionDeclarations": tools.iter().map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.input_schema)
                })).collect::<Vec<_>>()}]);
            }
            Ok(BuiltAiRequest {
                url: format!("{base}/{model}:generateContent?key={key}"),
                headers: vec![("content-type".into(), "application/json".into())],
                body,
            })
        }
    }
}

/// Parses a tool-enabled response.
pub fn parse_agent_response(kind: AiProviderKind, raw: &str) -> Result<AssistantTurn, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    match kind {
        AiProviderKind::Offline => Err(AiError::UnsupportedProvider("offline".into())),
        AiProviderKind::LocalOllama | AiProviderKind::OpenAi | AiProviderKind::OpenRouter => {
            let msg = &v["choices"][0]["message"];
            if msg.is_null() {
                return Err(AiError::Json("missing choices[0].message".into()));
            }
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
                let args = c["function"]["arguments"].as_str().unwrap_or("{}");
                calls.push(ToolCall {
                    id: c["id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{i}")),
                    name: name.to_string(),
                    input: args_object(&serde_json::from_str(args).unwrap_or(Value::Null)),
                });
            }
            Ok(AssistantTurn {
                text: msg["content"].as_str().unwrap_or_default().to_string(),
                tool_calls: calls,
                usage: Usage {
                    input_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0) as usize,
                    output_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0) as usize,
                },
                model: v["model"].as_str().unwrap_or(kind.default_model()).into(),
            })
        }
        AiProviderKind::Anthropic => {
            let blocks = v["content"]
                .as_array()
                .ok_or_else(|| AiError::Json("missing content[]".into()))?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") => text.push_str(b["text"].as_str().unwrap_or_default()),
                    Some("tool_use") => calls.push(ToolCall {
                        id: b["id"].as_str().unwrap_or_default().into(),
                        name: b["name"].as_str().unwrap_or_default().into(),
                        input: args_object(&b["input"]),
                    }),
                    _ => {}
                }
            }
            Ok(AssistantTurn {
                text,
                tool_calls: calls,
                usage: Usage {
                    input_tokens: v["usage"]["input_tokens"].as_u64().unwrap_or(0) as usize,
                    output_tokens: v["usage"]["output_tokens"].as_u64().unwrap_or(0) as usize,
                },
                model: v["model"].as_str().unwrap_or(kind.default_model()).into(),
            })
        }
        AiProviderKind::Gemini => {
            let parts = v["candidates"][0]["content"]["parts"]
                .as_array()
                .ok_or_else(|| AiError::Json("missing candidates[0].content.parts".into()))?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                if let Some(t) = p["text"].as_str() {
                    text.push_str(t);
                } else if let Some(name) = p["functionCall"]["name"].as_str() {
                    calls.push(ToolCall {
                        id: format!("call_{i}"),
                        name: name.into(),
                        input: args_object(&p["functionCall"]["args"]),
                    });
                }
            }
            Ok(AssistantTurn {
                text,
                tool_calls: calls,
                usage: Usage {
                    input_tokens: v["usageMetadata"]["promptTokenCount"].as_u64().unwrap_or(0)
                        as usize,
                    output_tokens: v["usageMetadata"]["candidatesTokenCount"]
                        .as_u64()
                        .unwrap_or(0) as usize,
                },
                model: kind.default_model().into(),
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
}
