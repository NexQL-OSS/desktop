//! Incremental Server-Sent Events (SSE) parser and streaming provider accumulators.

use serde_json::{Map, Value};

use super::types::{AssistantTurn, ToolCall, Usage};
use super::wire::{gemini_call, openai_args, provider_error};
use crate::error::AiError;
use crate::provider::{AiProviderKind, Wire};

/// Splits an arbitrary byte stream into SSE `(event_type, data)` frames.
#[derive(Default)]
pub struct SseParser {
    buf: String,
    event: Option<String>,
    data: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

impl SseParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.push_str(&String::from_utf8_lossy(chunk));
        let mut out = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_string();
            self.buf.drain(..=pos);
            if line.is_empty() {
                if !self.data.is_empty() {
                    out.push(SseEvent {
                        event: self.event.take(),
                        data: self.data.join("\n"),
                    });
                    self.data.clear();
                } else {
                    self.event = None;
                }
            } else if let Some(rest) = line.strip_prefix("event:") {
                self.event = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("data:") {
                let d = rest.strip_prefix(' ').unwrap_or(rest);
                self.data.push(d.to_string());
            }
        }
        out
    }

    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.buf.is_empty() {
            let tail = std::mem::take(&mut self.buf);
            let line = tail.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("data:") {
                self.data
                    .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
        if self.data.is_empty() {
            None
        } else {
            Some(SseEvent {
                event: self.event.take(),
                data: std::mem::take(&mut self.data).join("\n"),
            })
        }
    }
}

/// A tool call being assembled from stream chunks.
#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    /// JSON text of the arguments, as it arrives.
    args: String,
    /// Arguments that arrived whole (Gemini), used instead of `args`.
    args_value: Option<Value>,
    signature: Option<String>,
}

/// Accumulates streamed chunks for OpenAI-compatible, Anthropic, or Gemini SSE.
pub struct StreamAccumulator {
    kind: AiProviderKind,
    text: String,
    model: String,
    usage: Usage,
    /// Pending tool calls keyed by stream index.
    pending_calls: Vec<PendingCall>,
    /// An error the provider reported inside the stream.
    error: Option<String>,
    /// Thinking the provider streamed since it was last taken.
    reasoning: String,
}

impl StreamAccumulator {
    pub fn new(kind: AiProviderKind) -> Self {
        Self {
            kind,
            text: String::new(),
            model: kind.default_model().to_string(),
            usage: Usage::default(),
            pending_calls: Vec::new(),
            error: None,
            reasoning: String::new(),
        }
    }

    /// Thinking that arrived since the last call. It is shown to the person,
    /// never part of the answer or of what is sent back to the model.
    pub fn take_reasoning(&mut self) -> Option<String> {
        (!self.reasoning.is_empty()).then(|| std::mem::take(&mut self.reasoning))
    }

    fn slot(&mut self, idx: usize) -> &mut PendingCall {
        if self.pending_calls.len() <= idx {
            self.pending_calls
                .resize_with(idx + 1, PendingCall::default);
        }
        &mut self.pending_calls[idx]
    }

    fn take_text(&mut self, s: &str) -> Option<String> {
        (!s.is_empty()).then(|| {
            self.text.push_str(s);
            s.to_string()
        })
    }

    /// The error the provider reported mid-stream, if any.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// Feeds one SSE event; returns any newly arrived visible text delta.
    pub fn on_event(&mut self, ev: &SseEvent) -> Option<String> {
        if ev.data == "[DONE]" || ev.data.trim().is_empty() {
            return None;
        }
        let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
            return None;
        };
        if let Some(err) = provider_error(&v) {
            self.error.get_or_insert(err);
            return None;
        }
        match self.kind.wire() {
            Wire::None | Wire::Cli => None,
            Wire::OpenAiChat => {
                if let Some(m) = v["model"].as_str() {
                    self.model = m.to_string();
                }
                if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                    if let Some(i) = u["prompt_tokens"].as_u64() {
                        self.usage.input_tokens = i as usize;
                    }
                    if let Some(o) = u["completion_tokens"].as_u64() {
                        self.usage.output_tokens = o as usize;
                    }
                    if let Some(c) = u["prompt_tokens_details"]["cached_tokens"].as_u64() {
                        self.usage.cache_read_tokens = c as usize;
                    }
                }
                let delta = &v["choices"][0]["delta"];
                if let Some(tcs) = delta["tool_calls"].as_array() {
                    for tc in tcs {
                        let idx = tc["index"].as_u64().unwrap_or(0) as usize;
                        let slot = self.slot(idx);
                        if let Some(id) = tc["id"].as_str() {
                            slot.id = id.to_string();
                        }
                        if let Some(name) = tc["function"]["name"].as_str() {
                            slot.name.push_str(name);
                        }
                        match &tc["function"]["arguments"] {
                            Value::String(args) => slot.args.push_str(args),
                            obj @ Value::Object(_) => slot.args_value = Some(obj.clone()),
                            _ => {}
                        }
                    }
                }
                // DeepSeek, Moonshot and LM Studio use the first name, OpenRouter
                // and Ollama the second.
                if let Some(thought) = delta["reasoning_content"]
                    .as_str()
                    .or_else(|| delta["reasoning"].as_str())
                {
                    self.reasoning.push_str(thought);
                }
                let text = delta["content"].as_str().unwrap_or_default().to_string();
                self.take_text(&text)
            }
            Wire::Anthropic => match v["type"].as_str().unwrap_or_default() {
                "message_start" => {
                    if let Some(m) = v["message"]["model"].as_str() {
                        self.model = m.to_string();
                    }
                    if let Some(i) = v["message"]["usage"]["input_tokens"].as_u64() {
                        self.usage.input_tokens = i as usize;
                    }
                    if let Some(c) = v["message"]["usage"]["cache_read_input_tokens"].as_u64() {
                        self.usage.cache_read_tokens = c as usize;
                    }
                    None
                }
                "content_block_start" => {
                    let idx = v["index"].as_u64().unwrap_or(0) as usize;
                    let block = &v["content_block"];
                    if block["type"].as_str() == Some("tool_use") {
                        let slot = self.slot(idx);
                        slot.id = block["id"].as_str().unwrap_or_default().into();
                        slot.name = block["name"].as_str().unwrap_or_default().into();
                    }
                    None
                }
                "content_block_delta" => {
                    let idx = v["index"].as_u64().unwrap_or(0) as usize;
                    let delta = &v["delta"];
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            let text = delta["text"].as_str().unwrap_or_default().to_string();
                            self.take_text(&text)
                        }
                        Some("thinking_delta") => {
                            self.reasoning
                                .push_str(delta["thinking"].as_str().unwrap_or_default());
                            None
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta["partial_json"].as_str()
                                && let Some(slot) = self.pending_calls.get_mut(idx)
                            {
                                slot.args.push_str(part);
                            }
                            None
                        }
                        _ => None,
                    }
                }
                "message_delta" => {
                    if let Some(o) = v["usage"]["output_tokens"].as_u64() {
                        self.usage.output_tokens = o as usize;
                    }
                    None
                }
                _ => None,
            },
            Wire::Gemini => {
                if let Some(i) = v["usageMetadata"]["promptTokenCount"].as_u64() {
                    self.usage.input_tokens = i as usize;
                }
                if let Some(o) = v["usageMetadata"]["candidatesTokenCount"].as_u64() {
                    self.usage.output_tokens = o as usize;
                }
                if let Some(m) = v["modelVersion"].as_str() {
                    self.model = m.to_string();
                }
                let mut delta_text = String::new();
                for p in v["candidates"][0]["content"]["parts"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    if let Some(t) = p["text"].as_str() {
                        if p["thought"].as_bool() == Some(true) {
                            self.reasoning.push_str(t);
                        } else {
                            delta_text.push_str(t);
                        }
                    }
                    if let Some(call) = gemini_call(p, self.pending_calls.len()) {
                        self.pending_calls.push(PendingCall {
                            id: call.id,
                            name: call.name,
                            args: String::new(),
                            args_value: Some(call.input),
                            signature: call.signature,
                        });
                    }
                }
                self.take_text(&delta_text)
            }
        }
    }

    /// The finished turn, or the error the provider sent in the stream.
    pub fn into_turn(self) -> Result<AssistantTurn, AiError> {
        if let Some(err) = self.error {
            return Err(AiError::Http(err));
        }
        let tool_calls = self
            .pending_calls
            .into_iter()
            .enumerate()
            .filter(|(_, c)| !c.name.is_empty())
            .map(|(i, c)| ToolCall {
                id: if c.id.is_empty() {
                    format!("call_{i}")
                } else {
                    c.id
                },
                name: c.name,
                input: match c.args_value {
                    Some(v) if v.is_object() => v,
                    Some(_) => Value::Object(Map::new()),
                    None => openai_args(Some(&Value::String(c.args))),
                },
                signature: c.signature,
            })
            .collect();
        Ok(AssistantTurn {
            text: self.text,
            tool_calls,
            usage: self.usage,
            model: self.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunked_sse_frames() {
        let mut p = SseParser::default();
        assert!(p.push(b"event: content_block_delta\nda").is_empty());
        let evs = p.push(b"ta: {\"type\":\"text\"}\n\ndata: [DONE]\n\n");
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].event.as_deref(), Some("content_block_delta"));
        assert_eq!(evs[0].data, r#"{"type":"text"}"#);
        assert_eq!(evs[1].data, "[DONE]");
    }

    #[test]
    fn reasoning_is_kept_apart_from_the_answer() {
        for (kind, data) in [
            (
                AiProviderKind::DeepSeek,
                r#"{"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#,
            ),
            (
                AiProviderKind::OpenRouter,
                r#"{"choices":[{"delta":{"reasoning":"hmm","content":""}}]}"#,
            ),
            (
                AiProviderKind::Anthropic,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#,
            ),
            (
                AiProviderKind::Gemini,
                r#"{"candidates":[{"content":{"parts":[{"text":"hmm","thought":true}]}}]}"#,
            ),
        ] {
            let mut acc = StreamAccumulator::new(kind);
            let text = acc.on_event(&SseEvent {
                event: None,
                data: data.into(),
            });
            assert_eq!(text, None, "{kind:?}");
            assert_eq!(acc.take_reasoning().as_deref(), Some("hmm"), "{kind:?}");
            assert_eq!(acc.take_reasoning(), None);
            assert_eq!(acc.into_turn().unwrap().text, "");
        }
    }

    #[test]
    fn accumulates_openai_stream_text_and_tool_call() {
        let mut acc = StreamAccumulator::new(AiProviderKind::OpenAi);
        let d = acc.on_event(&SseEvent {
            event: None,
            data: r#"{"model":"gpt-4o","choices":[{"delta":{"content":"Hi "}}]}"#.into(),
        });
        assert_eq!(d.as_deref(), Some("Hi "));
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"run_select","arguments":"{\"sql\":"}}]}}]}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"select 1\"}"}}]}}],"usage":{"prompt_tokens":9,"completion_tokens":4}}"#.into(),
        });
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "Hi ");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].input["sql"], "select 1");
        assert_eq!(turn.usage.input_tokens, 9);
    }

    #[test]
    fn accumulates_anthropic_stream() {
        let mut acc = StreamAccumulator::new(AiProviderKind::Anthropic);
        acc.on_event(&SseEvent {
            event: Some("message_start".into()),
            data: r#"{"type":"message_start","message":{"model":"claude","usage":{"input_tokens":5}}}"#.into(),
        });
        let d = acc.on_event(&SseEvent {
            event: Some("content_block_delta".into()),
            data: r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Ok"}}"#.into(),
        });
        assert_eq!(d.as_deref(), Some("Ok"));
        acc.on_event(&SseEvent {
            event: Some("content_block_start".into()),
            data: r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"explain_query"}}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: Some("content_block_delta".into()),
            data: r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"sql\":\"select 1\"}"}}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: Some("message_delta".into()),
            data: r#"{"type":"message_delta","usage":{"output_tokens":3}}"#.into(),
        });
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "Ok");
        assert_eq!(turn.tool_calls[0].name, "explain_query");
        assert_eq!(turn.usage.input_tokens, 5);
        assert_eq!(turn.usage.output_tokens, 3);
    }

    #[test]
    fn gemini_stream_keeps_call_ids_and_signatures() {
        let mut acc = StreamAccumulator::new(AiProviderKind::Gemini);
        let d = acc.on_event(&SseEvent {
            event: None,
            data: r#"{"candidates":[{"content":{"parts":[{"text":"Let me look."}]}}]}"#.into(),
        });
        assert_eq!(d.as_deref(), Some("Let me look."));
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"fc1","name":"get_ddl","args":{"object":"t"}},"thoughtSignature":"s1"}]}}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":2}}"#.into(),
        });
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.tool_calls[0].id, "fc1");
        assert_eq!(turn.tool_calls[0].input["object"], "t");
        assert_eq!(turn.tool_calls[0].signature.as_deref(), Some("s1"));
        assert_eq!(turn.usage.input_tokens, 7);
    }

    #[test]
    fn errors_inside_the_stream_fail_the_turn() {
        let mut acc = StreamAccumulator::new(AiProviderKind::Anthropic);
        acc.on_event(&SseEvent {
            event: Some("error".into()),
            data: r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
                .into(),
        });
        let err = acc.into_turn().unwrap_err();
        assert!(err.to_string().contains("Overloaded"));
    }
}
