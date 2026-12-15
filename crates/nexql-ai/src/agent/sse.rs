//! Incremental Server-Sent Events (SSE) parser and streaming provider accumulators.

use serde_json::{Map, Value};

use super::types::{AssistantTurn, ToolCall, Usage};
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

/// An error object in a stream event (`{"error": …}`, or Anthropic's `error` event).
fn stream_error(v: &Value) -> Option<String> {
    let err = v.get("error").filter(|e| !e.is_null())?;
    let msg = err["message"]
        .as_str()
        .or_else(|| err.as_str())
        .unwrap_or("the provider reported an error");
    Some(msg.chars().take(300).collect())
}

/// Accumulates streamed chunks for OpenAI-compatible, Anthropic, or Gemini SSE.
pub struct StreamAccumulator {
    kind: AiProviderKind,
    text: String,
    model: String,
    usage: Usage,
    // Pending tool calls keyed by stream index: (id, name, json_args_buf)
    pending_calls: Vec<(String, String, String)>,
    /// An error the provider reported inside the stream.
    error: Option<String>,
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
        }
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
        if let Some(msg) = stream_error(&v) {
            self.error.get_or_insert(msg);
            return None;
        }
        match self.kind.wire() {
            Wire::None => None,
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
                        while self.pending_calls.len() <= idx {
                            self.pending_calls
                                .push((String::new(), String::new(), String::new()));
                        }
                        if let Some(id) = tc["id"].as_str() {
                            self.pending_calls[idx].0 = id.to_string();
                        }
                        if let Some(name) = tc["function"]["name"].as_str() {
                            self.pending_calls[idx].1.push_str(name);
                        }
                        if let Some(args) = tc["function"]["arguments"].as_str() {
                            self.pending_calls[idx].2.push_str(args);
                        }
                    }
                }
                delta["content"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        self.text.push_str(s);
                        s.to_string()
                    })
            }
            Wire::Anthropic => {
                let kind = v["type"].as_str().unwrap_or_default();
                match kind {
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
                            while self.pending_calls.len() <= idx {
                                self.pending_calls.push((
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                ));
                            }
                            self.pending_calls[idx].0 =
                                block["id"].as_str().unwrap_or_default().into();
                            self.pending_calls[idx].1 =
                                block["name"].as_str().unwrap_or_default().into();
                        }
                        None
                    }
                    "content_block_delta" => {
                        let idx = v["index"].as_u64().unwrap_or(0) as usize;
                        let delta = &v["delta"];
                        match delta["type"].as_str() {
                            Some("text_delta") => {
                                delta["text"].as_str().filter(|s| !s.is_empty()).map(|s| {
                                    self.text.push_str(s);
                                    s.to_string()
                                })
                            }
                            Some("input_json_delta") => {
                                if let Some(part) = delta["partial_json"].as_str()
                                    && let Some(slot) = self.pending_calls.get_mut(idx)
                                {
                                    slot.2.push_str(part);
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
                }
            }
            Wire::Gemini => {
                if let Some(i) = v["usageMetadata"]["promptTokenCount"].as_u64() {
                    self.usage.input_tokens = i as usize;
                }
                if let Some(o) = v["usageMetadata"]["candidatesTokenCount"].as_u64() {
                    self.usage.output_tokens = o as usize;
                }
                let mut delta_text = String::new();
                for p in v["candidates"][0]["content"]["parts"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    if let Some(t) = p["text"].as_str() {
                        self.text.push_str(t);
                        delta_text.push_str(t);
                    } else if let Some(name) = p["functionCall"]["name"].as_str() {
                        let id = format!("call_{}", self.pending_calls.len());
                        self.pending_calls.push((
                            id,
                            name.to_string(),
                            p["functionCall"]["args"].to_string(),
                        ));
                    }
                }
                (!delta_text.is_empty()).then_some(delta_text)
            }
        }
    }

    pub fn into_turn(self) -> AssistantTurn {
        let tool_calls = self
            .pending_calls
            .into_iter()
            .enumerate()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(i, (id, name, raw_args))| {
                let parsed = serde_json::from_str::<Value>(&raw_args).unwrap_or(Value::Null);
                let input = if parsed.is_object() {
                    parsed
                } else {
                    Value::Object(Map::new())
                };
                ToolCall {
                    id: if id.is_empty() {
                        format!("call_{i}")
                    } else {
                        id
                    },
                    name,
                    input,
                }
            })
            .collect();
        AssistantTurn {
            text: self.text,
            tool_calls,
            usage: self.usage,
            model: self.model,
        }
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
        let turn = acc.into_turn();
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
        let turn = acc.into_turn();
        assert_eq!(turn.text, "Ok");
        assert_eq!(turn.tool_calls[0].name, "explain_query");
        assert_eq!(turn.usage.input_tokens, 5);
        assert_eq!(turn.usage.output_tokens, 3);
    }
}
