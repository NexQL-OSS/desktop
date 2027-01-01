//! Tool-calling request/response mapping for OpenAI-compatible, Anthropic and Gemini.

use serde_json::{Map, Value, json};

use super::types::{AgentMessage, AssistantTurn, ToolCall, ToolDef, Usage};
use crate::error::AiError;
use crate::provider::{
    AiProviderConfig, AiProviderKind, BuiltAiRequest, Wire, add_responses_reasoning_options,
    auth_headers,
};

/// Largest reply asked for, in tokens.
pub const MAX_OUTPUT_TOKENS: u32 = 4096;

/// Prefix of call ids we make up for Gemini calls that came without one.
/// Gemini never saw them, so they are not echoed back.
const GEMINI_SYNTHETIC_ID: &str = "gemini_";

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
    let model = cfg.effective_model();
    let base = cfg.endpoint();
    let headers = auth_headers(cfg, api_key)?;
    match cfg.wire() {
        Wire::None | Wire::Cli => Err(AiError::ProviderNotConfigured(
            "offline".into(),
            "the offline advisor does not call tools".into(),
        )),
        Wire::OpenAiChat => Ok(BuiltAiRequest {
            url: base,
            headers,
            body: if cfg.kind == AiProviderKind::NexqlFree {
                openai_body(&model, system_prompt, messages, &gateway_tools(tools))
            } else {
                openai_body(&model, system_prompt, messages, tools)
            },
        }),
        Wire::OpenAiResponses => Ok(BuiltAiRequest {
            url: base,
            headers,
            body: openai_responses_body(&model, system_prompt, messages, tools),
        }),
        Wire::Anthropic => Ok(BuiltAiRequest {
            url: base,
            headers,
            body: anthropic_body(&model, system_prompt, messages, tools),
        }),
        Wire::Gemini => {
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

fn openai_tool(t: &ToolDef) -> Value {
    json!({"type": "function", "function": {
        "name": t.name,
        "description": t.description,
        "parameters": t.input_schema
    }})
}

/// The NexQL gateway takes this many tools, in this many bytes of JSON. It cuts
/// a longer list and drops one that is too big as a whole, so the model would
/// be left without any.
const GATEWAY_TOOLS: usize = 16;
const GATEWAY_TOOL_BYTES: usize = 8192;

/// What the gateway's models get first: finding the schema, reading data and
/// working with the editor. Other tools follow while there is room.
const GATEWAY_FIRST: &[&str] = &[
    "run_select",
    "inspect_or_search",
    "describe_object",
    "orient",
    "app_state",
    "editor_get_sql",
    "editor_set_sql",
    "run_sql",
    "refresh_index",
    "explain_query",
    "result_summary",
    "open_object",
];

/// The tools that fit the gateway's limits, the most useful ones first.
fn gateway_tools(tools: &[ToolDef]) -> Vec<ToolDef> {
    let rank = |t: &ToolDef| {
        GATEWAY_FIRST
            .iter()
            .position(|name| *name == t.name)
            .unwrap_or(GATEWAY_FIRST.len())
    };
    let mut ordered: Vec<&ToolDef> = tools.iter().collect();
    ordered.sort_by_key(|t| rank(t));
    // The brackets of the list, then each tool with its comma.
    let mut bytes = 2;
    let mut out = Vec::new();
    for tool in ordered {
        let size = openai_tool(tool).to_string().len() + 1;
        if out.len() < GATEWAY_TOOLS && bytes + size <= GATEWAY_TOOL_BYTES {
            bytes += size;
            out.push(tool.clone());
        }
    }
    out
}

fn openai_body(model: &str, system: &str, messages: &[AgentMessage], tools: &[ToolDef]) -> Value {
    let mut list = vec![json!({"role": "system", "content": system})];
    for m in messages {
        list.push(match m {
            AgentMessage::User(t) => json!({"role": "user", "content": t}),
            AgentMessage::UserWithImages { text, images } => {
                let mut parts = vec![json!({"type": "text", "text": text})];
                for img in images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {"url": format!("data:{};base64,{}", img.mime_type, img.data_base64)}
                    }));
                }
                json!({"role": "user", "content": parts})
            }
            AgentMessage::Assistant {
                text, tool_calls, ..
            } => {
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
        body["tools"] = tools.iter().map(openai_tool).collect();
    }
    body
}

fn openai_responses_body(
    model: &str,
    system: &str,
    messages: &[AgentMessage],
    tools: &[ToolDef],
) -> Value {
    let mut input = Vec::new();
    for m in messages {
        match m {
            AgentMessage::User(t) => input.push(json!({"role": "user", "content": t})),
            AgentMessage::UserWithImages { text, images } => {
                let mut parts = vec![json!({"type": "input_text", "text": text})];
                for img in images {
                    parts.push(json!({
                        "type": "input_image",
                        "image_url": format!("data:{};base64,{}", img.mime_type, img.data_base64)
                    }));
                }
                input.push(json!({"role": "user", "content": parts}));
            }
            AgentMessage::Assistant {
                text,
                tool_calls,
                reasoning_items,
            } => {
                // Reasoning items must be replayed verbatim before the next
                // turn when store is false.
                for item in reasoning_items {
                    input.push(item.clone());
                }
                if !text.trim().is_empty() {
                    input.push(json!({"role": "assistant", "content": text}));
                }
                for c in tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": c.id,
                        "name": c.name,
                        "arguments": c.input.to_string()
                    }));
                }
            }
            AgentMessage::ToolResult {
                call_id, content, ..
            } => input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": content
            })),
        }
    }
    let mut body = json!({
        "model": model,
        "instructions": system,
        "input": input,
        "store": false
    });
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                })
            })
            .collect();
    }
    add_responses_reasoning_options(&mut body, model);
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
            AgentMessage::UserWithImages { text, images } => {
                push_part(
                    &mut list,
                    "user",
                    "content",
                    json!({"type": "text", "text": text}),
                );
                for img in images {
                    push_part(
                        &mut list,
                        "user",
                        "content",
                        json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": img.mime_type,
                                "data": img.data_base64
                            }
                        }),
                    );
                }
            }
            AgentMessage::Assistant {
                text, tool_calls, ..
            } => {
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
            AgentMessage::UserWithImages { text, images } => {
                push_part(&mut contents, "user", "parts", json!({"text": text}));
                for img in images {
                    push_part(
                        &mut contents,
                        "user",
                        "parts",
                        json!({
                            "inlineData": {
                                "mimeType": img.mime_type,
                                "data": img.data_base64
                            }
                        }),
                    );
                }
            }
            AgentMessage::Assistant {
                text, tool_calls, ..
            } => {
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

/// Surface a failed or incomplete OpenAI Responses body.
pub(crate) fn responses_error(v: &Value) -> Result<(), AiError> {
    if let Some(err) = provider_error(v) {
        return Err(AiError::Http(err));
    }
    match v.get("status").and_then(Value::as_str) {
        Some("failed") => Err(AiError::Http(
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("OpenAI response failed")
                .to_string(),
        )),
        Some("incomplete") => {
            let reason = v
                .pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown reason");
            Err(AiError::Json(format!(
                "OpenAI response incomplete: {reason}"
            )))
        }
        _ => Ok(()),
    }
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
pub fn parse_agent_response(cfg: &AiProviderConfig, raw: &str) -> Result<AssistantTurn, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    if let Some(err) = provider_error(&v) {
        return Err(AiError::Http(err));
    }
    if cfg.wire() == Wire::OpenAiResponses {
        return parse_openai_responses_turn(&v, cfg.kind);
    }
    let kind = cfg.kind;
    let model = v
        .get("model")
        .or_else(|| v.get("modelVersion"))
        .and_then(Value::as_str)
        .unwrap_or(kind.default_model())
        .to_string();
    match cfg.wire() {
        Wire::None | Wire::Cli => Err(AiError::UnsupportedProvider("offline".into())),
        Wire::OpenAiResponses => unreachable!(),
        Wire::OpenAiChat => {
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
            let turn = AssistantTurn {
                text: msg["content"].as_str().unwrap_or_default().to_string(),
                tool_calls: calls,
                usage: Usage {
                    input_tokens: usage_at(&v, "/usage/prompt_tokens"),
                    output_tokens: usage_at(&v, "/usage/completion_tokens"),
                    cache_read_tokens: usage_at(&v, "/usage/prompt_tokens_details/cached_tokens"),
                },
                model,
                reasoning_items: Vec::new(),
            }
            .with_written_calls()?;
            if v.pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                == Some("length")
                && turn.text.trim().is_empty()
                && turn.tool_calls.is_empty()
            {
                return Err(AiError::Http(
                    "The model hit its output token limit while thinking and produced no reply. Say \"continue\" or switch to a model with a higher limit."
                        .into(),
                ));
            }
            Ok(turn)
        }
        Wire::Anthropic => {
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
                    cache_read_tokens: usage_at(&v, "/usage/cache_read_input_tokens"),
                },
                model,
                reasoning_items: Vec::new(),
            })
        }
        Wire::Gemini => {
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
                    cache_read_tokens: usage_at(&v, "/usageMetadata/cachedContentTokenCount"),
                },
                model,
                reasoning_items: Vec::new(),
            })
        }
    }
}

fn parse_openai_responses_turn(v: &Value, kind: AiProviderKind) -> Result<AssistantTurn, AiError> {
    responses_error(v)?;
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(kind.default_model())
        .to_string();
    let output = v
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| AiError::Json("response has no output".into()))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut reasoning_items = Vec::new();
    for item in output {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    if part.get("type").and_then(Value::as_str) == Some("output_text")
                        && let Some(t) = part.get("text").and_then(Value::as_str)
                    {
                        text.push_str(t);
                    }
                }
            }
            Some("function_call") => {
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .map_or_else(|| format!("call_{}", calls.len()), str::to_string);
                calls.push(ToolCall {
                    id,
                    name: name.to_string(),
                    input: openai_args(item.get("arguments")),
                    signature: None,
                });
            }
            Some("reasoning") => reasoning_items.push(item.clone()),
            _ => {}
        }
    }
    Ok(AssistantTurn {
        text,
        tool_calls: calls,
        usage: Usage {
            input_tokens: usage_at(v, "/usage/input_tokens"),
            output_tokens: usage_at(v, "/usage/output_tokens"),
            cache_read_tokens: usage_at(v, "/usage/input_tokens_details/cached_tokens"),
        },
        model,
        reasoning_items,
    })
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

    #[test]
    fn the_gateway_gets_no_more_tools_than_it_takes() {
        let named = |name: &str, size: usize| ToolDef {
            name: name.into(),
            description: "x".repeat(size),
            ..tool()
        };
        let mut tools: Vec<ToolDef> = (0..60).map(|i| named(&format!("t{i}"), 600)).collect();
        tools.push(named("huge", 9000));
        tools.push(named("run_select", 1500));
        tools.push(named("app_state", 100));
        let sent = |kind| {
            let cfg = AiProviderConfig::default().switched_to(kind);
            let request = build_agent_request(&cfg, "S", &convo(), &tools, Some("k")).unwrap();
            request.body["tools"].clone()
        };
        let gateway = sent(AiProviderKind::NexqlFree);
        let list = gateway.as_array().unwrap();
        assert!(list.len() <= GATEWAY_TOOLS && list.len() > 5);
        assert!(gateway.to_string().len() <= GATEWAY_TOOL_BYTES);
        assert_eq!(list[0]["function"]["name"], "run_select");
        assert_eq!(list[1]["function"]["name"], "app_state");
        // Other providers get them all.
        assert_eq!(
            sent(AiProviderKind::DeepSeek).as_array().unwrap().len(),
            tools.len()
        );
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
                reasoning_items: Vec::new(),
            },
            res("a"),
            res("b"),
        ]
    }

    #[test]
    fn openai_roundtrip() {
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        cfg.base_url = "https://api.openai.com/v1/chat/completions".into();
        let b = build_agent_request(&cfg, "S", &convo(), &[tool()], Some("k")).unwrap();
        assert_eq!(b.body["tools"][0]["function"]["name"], "run_select");
        assert_eq!(b.body["messages"][2]["tool_calls"][1]["id"], "b");
        assert_eq!(b.body["messages"][4]["role"], "tool");
        let t = parse_agent_response(
            &cfg,
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"x","function":{"name":"run_select","arguments":"{\"sql\":\"select 2\"}"}}]}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        )
        .unwrap();
        assert_eq!(t.tool_calls[0].input["sql"], "select 2");
        assert_eq!(t.usage.input_tokens, 3);
    }

    #[test]
    fn openai_responses_roundtrip_and_reasoning_replay() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let first = parse_agent_response(
            &cfg,
            r#"{
                "model":"gpt-6.1-sol","status":"completed",
                "output":[
                    {"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"think"}],"encrypted_content":"ENC"},
                    {"type":"function_call","id":"fc_1","call_id":"call_1","name":"run_select","arguments":"{\"sql\":\"select 1\"}"}
                ],
                "usage":{"input_tokens":10,"output_tokens":4,"input_tokens_details":{"cached_tokens":2}}
            }"#,
        )
        .unwrap();
        assert_eq!(first.text, "");
        assert_eq!(first.tool_calls.len(), 1);
        assert_eq!(first.tool_calls[0].id, "call_1");
        assert_eq!(first.tool_calls[0].input["sql"], "select 1");
        assert_eq!(first.usage.input_tokens, 10);
        assert_eq!(first.usage.output_tokens, 4);
        assert_eq!(first.usage.cache_read_tokens, 2);
        assert_eq!(first.reasoning_items.len(), 1);
        assert_eq!(first.reasoning_items[0]["encrypted_content"], "ENC");

        let msgs = vec![
            AgentMessage::User("hi".into()),
            AgentMessage::Assistant {
                text: String::new(),
                tool_calls: first.tool_calls.clone(),
                reasoning_items: first.reasoning_items.clone(),
            },
            AgentMessage::ToolResult {
                call_id: "call_1".into(),
                name: "run_select".into(),
                content: "1".into(),
                is_error: false,
            },
        ];
        let b = build_agent_request(&cfg, "S", &msgs, &[tool()], Some("k")).unwrap();
        assert_eq!(b.url, "https://api.openai.com/v1/responses");
        assert_eq!(b.body["model"], "gpt-6.1-sol");
        assert_eq!(b.body["instructions"], "S");
        assert_eq!(b.body["store"], false);
        assert_eq!(b.body["reasoning"]["summary"], "auto");
        assert_eq!(b.body["include"][0], "reasoning.encrypted_content");
        assert!(b.body.get("temperature").is_none());
        assert_eq!(b.body["tools"][0]["type"], "function");
        assert_eq!(b.body["tools"][0]["name"], "run_select");
        assert_eq!(b.body["tools"][0]["description"], "d");
        assert_eq!(b.body["tools"][0]["parameters"]["type"], "object");
        let input = b.body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"], "hi");
        assert_eq!(input[1], first.reasoning_items[0]);
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_1");
        assert_eq!(input[2]["name"], "run_select");
        assert_eq!(input[2]["arguments"], "{\"sql\":\"select 1\"}");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_1");
        assert_eq!(input[3]["output"], "1");
    }

    #[test]
    fn openai_responses_parses_text_call_and_errors() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let t = parse_agent_response(
            &cfg,
            r#"{
                "model":"gpt-6.1-sol","status":"completed",
                "output":[
                    {"type":"message","content":[{"type":"output_text","text":"Let me look."}]},
                    {"type":"function_call","call_id":"c9","name":"run_select","arguments":"{\"sql\":\"s\"}"}
                ],
                "usage":{"input_tokens":3,"output_tokens":2}
            }"#,
        )
        .unwrap();
        assert_eq!(t.text, "Let me look.");
        assert_eq!(t.tool_calls[0].id, "c9");
        assert_eq!(t.tool_calls[0].input["sql"], "s");
        assert_eq!(t.usage.input_tokens, 3);
        assert_eq!(t.model, "gpt-6.1-sol");

        let e = parse_agent_response(
            &cfg,
            r#"{"error":{"message":"quota gone","type":"insufficient_quota"}}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("quota gone"), "{e}");
        let e = parse_agent_response(
            &cfg,
            r#"{"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("content_filter"), "{e}");
        // Non-reasoning Responses models do not get `reasoning`/`include`.
        let mut plain = cfg.clone();
        plain.model = "chat-model".into();
        let b = build_agent_request(&plain, "S", &convo(), &[], Some("k")).unwrap();
        assert!(b.body.get("reasoning").is_none());
        assert!(b.body.get("include").is_none());
        assert!(b.body.get("temperature").is_none());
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
            &cfg,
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
            &cfg,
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
        let gemini = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let t = parse_agent_response(
            &gemini,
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
                reasoning_items: Vec::new(),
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
        let b = build_agent_request(&gemini, "S", &msgs, &[], Some("k")).unwrap();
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
        let anthropic = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let e = parse_agent_response(
            &anthropic,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("Overloaded"));
        let gemini = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let e = parse_agent_response(&gemini, r#"{"candidates":[{"finishReason":"SAFETY"}]}"#)
            .unwrap_err();
        assert!(e.to_string().contains("SAFETY"));
        // Some local servers send arguments as an object, or as "".
        let ollama = AiProviderConfig {
            kind: AiProviderKind::LocalOllama,
            ..Default::default()
        };
        let t = parse_agent_response(
            &ollama,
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
    fn gemini_schema_edge_shapes() {
        assert_eq!(gemini_schema(&json!("plain")), json!("plain"));
        // A union's description is kept when its chosen branch has none.
        let s = gemini_schema(&json!({"description": "d", "anyOf": [{"type": "string"}]}));
        assert_eq!(s["type"], "string");
        assert_eq!(s["description"], "d");
        // A type that is only null becomes a string; nested items are sanitised.
        let s = gemini_schema(&json!({
            "type": ["null"],
            "items": {"type": "object", "additionalProperties": true,
                      "properties": {"a": {"type": "integer"}}}
        }));
        assert_eq!(s["type"], "string");
        assert_eq!(s["nullable"], true);
        assert_eq!(s["items"]["type"], "object");
        assert_eq!(s["items"]["properties"]["a"]["type"], "integer");
        assert!(s["items"].get("additionalProperties").is_none());
        // Properties that are not an object are dropped, and so is a required
        // list that then has nothing to require.
        let s = gemini_schema(&json!({"type": "object", "properties": "x", "required": ["a"]}));
        assert!(s.get("properties").is_none());
        assert!(s.get("required").is_none());
        // Enums must be strings.
        let s = gemini_schema(&json!({"type": "string", "enum": [1, 2], "minimum": 0}));
        assert!(s.get("enum").is_none());
        assert_eq!(s["minimum"], 0);
    }

    #[test]
    fn a_missing_key_names_the_variable() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let err = need_key(&cfg, None).unwrap_err();
        assert!(err.to_string().contains("GEMINI_API_KEY"), "{err}");
        let mut custom = cfg.clone();
        custom.api_key_env = " MY_KEY ".into();
        assert!(
            need_key(&custom, None)
                .unwrap_err()
                .to_string()
                .contains("MY_KEY")
        );
        assert_eq!(need_key(&cfg, Some("k")).unwrap(), "k");
    }

    #[test]
    fn assistant_text_and_empty_turns_are_replayed_for_every_wire() {
        let text = vec![
            AgentMessage::User("q".into()),
            AgentMessage::Assistant {
                text: "thinking".into(),
                tool_calls: vec![],
                reasoning_items: vec![json!({"type": "reasoning", "id": "rs_r"})],
            },
        ];
        let oa = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let b = build_agent_request(&oa, "S", &text, &[], Some("k")).unwrap();
        assert_eq!(b.body["input"][1]["id"], "rs_r");
        assert_eq!(b.body["input"][2]["content"], "thinking");

        let chat = AiProviderConfig::default().switched_to(AiProviderKind::LocalOllama);
        let b = build_agent_request(&chat, "S", &text, &[], None).unwrap();
        assert_eq!(b.body["messages"][2]["content"], "thinking");

        let ant = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            ..Default::default()
        };
        let b = build_agent_request(&ant, "S", &text, &[], Some("k")).unwrap();
        assert_eq!(b.body["messages"][1]["content"][0]["text"], "thinking");

        let gem = AiProviderConfig {
            kind: AiProviderKind::Gemini,
            ..Default::default()
        };
        let b = build_agent_request(&gem, "S", &text, &[], Some("k")).unwrap();
        assert_eq!(b.body["contents"][1]["parts"][0]["text"], "thinking");

        // A turn with neither text nor calls still needs a part for the API.
        let empty = vec![
            AgentMessage::User("q".into()),
            AgentMessage::Assistant {
                text: "  ".into(),
                tool_calls: vec![],
                reasoning_items: vec![],
            },
        ];
        let b = build_agent_request(&ant, "S", &empty, &[], Some("k")).unwrap();
        assert_eq!(b.body["messages"][1]["content"][0]["text"], "(no reply)");
        let b = build_agent_request(&gem, "S", &empty, &[], Some("k")).unwrap();
        assert_eq!(b.body["contents"][1]["parts"][0]["text"], "(no reply)");

        // A tool call whose arguments are not an object is sent as an empty one.
        let odd = vec![
            AgentMessage::User("q".into()),
            AgentMessage::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "t".into(),
                    name: "run".into(),
                    input: json!("oops"),
                    signature: None,
                }],
                reasoning_items: vec![],
            },
        ];
        let b = build_agent_request(&ant, "S", &odd, &[], Some("k")).unwrap();
        assert_eq!(b.body["messages"][1]["content"][0]["input"], json!({}));
    }

    #[test]
    fn responses_errors_and_arguments_are_read_leniently() {
        assert!(responses_error(&json!({"status": "completed"})).is_ok());
        assert!(
            responses_error(&json!({"status": "failed", "error": {"message": "bad"}}))
                .unwrap_err()
                .to_string()
                .contains("bad")
        );
        assert!(
            responses_error(&json!({"status": "failed"}))
                .unwrap_err()
                .to_string()
                .contains("OpenAI response failed")
        );
        assert!(
            responses_error(&json!({"status": "incomplete"}))
                .unwrap_err()
                .to_string()
                .contains("unknown reason")
        );
        assert!(
            responses_error(&json!({"error": "flat"}))
                .unwrap_err()
                .to_string()
                .contains("flat")
        );
        assert_eq!(provider_error(&json!({"ok": 1})), None);
        assert_eq!(
            provider_error(&json!({"error": {"message": "m"}})).as_deref(),
            Some("m")
        );

        assert_eq!(openai_args(None), json!({}));
        assert_eq!(openai_args(Some(&json!(5))), json!({}));
        assert_eq!(openai_args(Some(&json!("not json"))), json!({}));
        assert_eq!(openai_args(Some(&json!("[1,2]"))), json!({}));
        assert_eq!(openai_args(Some(&json!({"a": 1}))), json!({"a": 1}));
        assert_eq!(openai_args(Some(&json!("{\"a\":1}"))), json!({"a": 1}));
    }

    #[test]
    fn responses_replies_skip_nameless_calls_and_unknown_items() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let t = parse_agent_response(
            &cfg,
            r#"{"output":[
                {"type":"message","content":[{"type":"refusal","text":"no"},{"type":"output_text","text":"A"},{"type":"output_text","text":"B"}]},
                {"type":"function_call","name":"","call_id":"x"},
                {"type":"function_call","name":"run","arguments":"{\"sql\":\"s\"}"},
                {"type":"web_search_call"},
                {"type":"message"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(t.text, "AB");
        assert_eq!(t.tool_calls.len(), 1);
        assert_eq!(t.tool_calls[0].id, "call_0");
        assert_eq!(t.tool_calls[0].input["sql"], "s");
        assert_eq!(t.model, AiProviderKind::OpenAi.default_model());
        assert!(t.reasoning_items.is_empty());
        let err = parse_agent_response(&cfg, r#"{"status":"completed"}"#).unwrap_err();
        assert!(err.to_string().contains("no output"), "{err}");
    }

    #[test]
    fn chat_replies_skip_nameless_calls_and_need_a_choice() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        let t = parse_agent_response(
            &cfg,
            r#"{"choices":[{"message":{"content":null,"tool_calls":[
                {"id":"","function":{"name":"x"}},
                {"id":"keep","function":{"name":""}},
                {"id":"c9","function":{"name":"orient"}}
            ]}}],"usage":{"prompt_tokens":2,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":1}}}"#,
        )
        .unwrap();
        assert_eq!(t.text, "");
        assert_eq!(t.tool_calls.len(), 2);
        assert_eq!(t.tool_calls[0].id, "call_0");
        assert_eq!(t.tool_calls[1].id, "c9");
        assert_eq!(t.tool_calls[0].input, json!({}));
        assert_eq!(t.usage.cache_read_tokens, 1);
        assert_eq!(t.model, AiProviderKind::DeepSeek.default_model());
        assert!(parse_agent_response(&cfg, r#"{"choices":[]}"#).is_err());
    }

    #[test]
    fn anthropic_and_gemini_replies_join_text_and_report_empty_ones() {
        let ant = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let t = parse_agent_response(
            &ant,
            r#"{"content":[{"type":"text","text":"one"},{"type":"text","text":"two"},{"type":"thinking","thinking":"x"},{"type":"tool_use","id":"t","name":"run","input":"oops"}],"model":"claude-m","usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":3}}"#,
        )
        .unwrap();
        assert_eq!(t.text, "one\ntwo");
        assert_eq!(t.tool_calls[0].input, json!({}));
        assert_eq!(t.model, "claude-m");
        assert_eq!(t.usage.cache_read_tokens, 3);
        assert!(parse_agent_response(&ant, r#"{"id":"x"}"#).is_err());

        let gem = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let t = parse_agent_response(
            &gem,
            r#"{"modelVersion":"gemini-m","candidates":[{"content":{"parts":[{"text":"a"},{"functionCall":{"name":"list","args":{"x":1}}},{"functionCall":{"args":{}}},{"text":"b"}]}}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2,"cachedContentTokenCount":1}}"#,
        )
        .unwrap();
        assert_eq!(t.text, "ab");
        assert_eq!(t.tool_calls.len(), 1);
        assert_eq!(t.tool_calls[0].id, "gemini_1");
        assert_eq!(t.tool_calls[0].input["x"], 1);
        assert_eq!(t.model, "gemini-m");
        assert_eq!(t.usage.input_tokens, 4);
        assert_eq!(t.usage.cache_read_tokens, 1);
        let err = parse_agent_response(&gem, r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#)
            .unwrap_err();
        assert!(err.to_string().contains("SAFETY"), "{err}");
        let err =
            parse_agent_response(&gem, r#"{"candidates":[{"content":{"parts":[]}}]}"#).unwrap_err();
        assert!(err.to_string().contains("empty response"), "{err}");

        let offline = AiProviderConfig::default();
        assert!(matches!(
            parse_agent_response(&offline, "{}"),
            Err(AiError::UnsupportedProvider(_))
        ));
    }

    #[test]
    fn offline_and_missing_keys_fail_before_any_request() {
        let offline = AiProviderConfig::default();
        assert!(build_agent_request(&offline, "S", &convo(), &[], None).is_err());
        let openai = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        assert!(build_agent_request(&openai, "S", &convo(), &[], None).is_err());
        let ollama = AiProviderConfig {
            kind: AiProviderKind::LocalOllama,
            ..Default::default()
        };
        let b = build_agent_request(&ollama, "S", &convo(), &[], None).unwrap();
        assert!(!b.headers.iter().any(|(k, _)| k == "authorization"));
    }

    #[test]
    fn recovers_dsml_tool_calls_from_non_streaming_openai_chat() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        let raw = r#"{"choices":[{"message":{"content":"<｜DSML｜calls><｜DSML｜invoke name=\"app_state\"></｜DSML｜invoke></｜DSML｜calls>"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
        let turn = parse_agent_response(&cfg, raw).unwrap();
        assert_eq!(turn.text, "");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "app_state");
        assert_eq!(turn.tool_calls[0].input, json!({}));
    }

    #[test]
    fn serializes_user_images_for_every_wire() {
        let msgs = vec![AgentMessage::UserWithImages {
            text: "What is this error?".into(),
            images: vec![super::super::types::ImageAttachment {
                label: "pasted-image-1.png".into(),
                mime_type: "image/png".into(),
                data_base64: "AAAA".into(),
            }],
        }];
        let oai = build_agent_request(
            &AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek),
            "S",
            &msgs,
            &[],
            Some("k"),
        )
        .unwrap();
        assert_eq!(
            oai.body["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );

        let resp = build_agent_request(
            &AiProviderConfig::default().switched_to(AiProviderKind::OpenAi),
            "S",
            &msgs,
            &[],
            Some("k"),
        )
        .unwrap();
        assert_eq!(resp.body["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(
            resp.body["input"][0]["content"][1]["image_url"],
            "data:image/png;base64,AAAA"
        );

        let ant = build_agent_request(
            &AiProviderConfig::default().switched_to(AiProviderKind::Anthropic),
            "S",
            &msgs,
            &[],
            Some("k"),
        )
        .unwrap();
        assert_eq!(ant.body["messages"][0]["content"][1]["type"], "image");
        assert_eq!(
            ant.body["messages"][0]["content"][1]["source"]["media_type"],
            "image/png"
        );

        let gem = build_agent_request(
            &AiProviderConfig::default().switched_to(AiProviderKind::Gemini),
            "S",
            &msgs,
            &[],
            Some("k"),
        )
        .unwrap();
        assert_eq!(
            gem.body["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
    }
}
