//! Incremental Server-Sent Events (SSE) parser and streaming provider accumulators.

use serde_json::{Map, Value};

use super::types::{AssistantTurn, ToolCall, Usage};
use super::wire::{gemini_call, openai_args, provider_error, responses_error};
use crate::error::AiError;
use crate::provider::{AiProviderConfig, Wire};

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

/// Accumulates streamed chunks for OpenAI-compatible, Responses, Anthropic, or Gemini SSE.
pub struct StreamAccumulator {
    wire: Wire,
    text: String,
    model: String,
    usage: Usage,
    /// Pending tool calls keyed by stream index.
    pending_calls: Vec<PendingCall>,
    /// An error the provider reported inside the stream.
    error: Option<String>,
    /// Thinking the provider streamed since it was last taken.
    reasoning: String,
    /// OpenAI Responses reasoning items, replayed on the next round.
    reasoning_items: Vec<Value>,
    /// True when the provider stopped because of the output token limit.
    truncated: bool,
    /// How much of `text` was handed out (chat wire only).
    shown: usize,
}

impl StreamAccumulator {
    pub fn new(cfg: &AiProviderConfig) -> Self {
        Self {
            wire: cfg.wire(),
            text: String::new(),
            model: cfg.effective_model(),
            usage: Usage::default(),
            pending_calls: Vec::new(),
            error: None,
            reasoning: String::new(),
            reasoning_items: Vec::new(),
            truncated: false,
            shown: 0,
        }
    }

    fn apply_responses_response(&mut self, resp: &Value) {
        if let Err(e) = responses_error(resp) {
            self.error.get_or_insert_with(|| e.to_string());
        }
        if let Some(model) = resp["model"].as_str() {
            self.model = model.to_string();
        }
        if let Some(u) = resp.get("usage").filter(|u| u.is_object()) {
            if let Some(i) = u["input_tokens"].as_u64() {
                self.usage.input_tokens = i as usize;
            }
            if let Some(o) = u["output_tokens"].as_u64() {
                self.usage.output_tokens = o as usize;
            }
            if let Some(c) = u["input_tokens_details"]["cached_tokens"].as_u64() {
                self.usage.cache_read_tokens = c as usize;
            }
        }
        let Some(output) = resp.get("output").and_then(Value::as_array) else {
            return;
        };
        let mut calls = Vec::new();
        let mut reasoning = Vec::new();
        let mut fallback_text = String::new();
        for item in output {
            match item["type"].as_str().unwrap_or_default() {
                "message" => {
                    for part in item["content"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                    {
                        if part["type"].as_str() == Some("output_text")
                            && let Some(t) = part["text"].as_str()
                        {
                            fallback_text.push_str(t);
                        }
                    }
                }
                "function_call" => {
                    let name = item["name"].as_str().unwrap_or_default();
                    if name.is_empty() {
                        continue;
                    }
                    let id = item["call_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| item["id"].as_str().filter(|s| !s.is_empty()))
                        .unwrap_or_default()
                        .to_string();
                    calls.push(PendingCall {
                        id,
                        name: name.to_string(),
                        args: item["arguments"].as_str().unwrap_or_default().to_string(),
                        args_value: None,
                        signature: None,
                    });
                }
                "reasoning" => reasoning.push(item.clone()),
                _ => {}
            }
        }
        if !calls.is_empty() {
            self.pending_calls = calls;
        }
        if !reasoning.is_empty() {
            self.reasoning_items = reasoning;
        }
        if self.text.is_empty() && !fallback_text.is_empty() {
            self.text = fallback_text;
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
        match self.wire {
            Wire::None | Wire::Cli => None,
            Wire::OpenAiResponses => {
                let event = v["type"]
                    .as_str()
                    .or(ev.event.as_deref())
                    .unwrap_or_default();
                match event {
                    "response.output_text.delta" | "response.refusal.delta" => {
                        let text = v["delta"].as_str().unwrap_or_default().to_string();
                        self.take_text(&text)
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        self.reasoning
                            .push_str(v["delta"].as_str().unwrap_or_default());
                        None
                    }
                    "response.reasoning_summary_part.done" => {
                        self.reasoning.push_str("\n\n");
                        None
                    }
                    "response.output_item.added" | "response.output_item.done" => {
                        let item = &v["item"];
                        let idx = v["output_index"].as_u64().map(|i| i as usize);
                        match item["type"].as_str().unwrap_or_default() {
                            "function_call" => {
                                let idx = idx.unwrap_or(self.pending_calls.len());
                                let slot = self.slot(idx);
                                if let Some(id) = item["call_id"]
                                    .as_str()
                                    .or_else(|| item["id"].as_str())
                                    .filter(|s| !s.is_empty())
                                {
                                    slot.id = id.to_string();
                                }
                                if let Some(name) = item["name"].as_str() {
                                    slot.name = name.to_string();
                                }
                                if let Some(args) = item["arguments"].as_str()
                                    && !args.is_empty()
                                {
                                    slot.args = args.to_string();
                                }
                            }
                            "reasoning" if event == "response.output_item.done" => {
                                let id = item["id"].as_str();
                                let exists = id.is_some_and(|id| {
                                    self.reasoning_items
                                        .iter()
                                        .any(|it| it["id"].as_str() == Some(id))
                                });
                                if !exists {
                                    self.reasoning_items.push(item.clone());
                                }
                            }
                            _ => {}
                        }
                        None
                    }
                    "response.function_call_arguments.delta" => {
                        let idx = v["output_index"]
                            .as_u64()
                            .map(|i| i as usize)
                            .unwrap_or(self.pending_calls.len());
                        if let Some(delta) = v["delta"].as_str() {
                            self.slot(idx).args.push_str(delta);
                        }
                        None
                    }
                    "response.function_call_arguments.done" => {
                        let idx = v["output_index"]
                            .as_u64()
                            .map(|i| i as usize)
                            .unwrap_or(self.pending_calls.len());
                        if let Some(args) = v["arguments"].as_str() {
                            self.slot(idx).args = args.to_string();
                        }
                        None
                    }
                    "response.completed" | "response.incomplete" => {
                        if event == "response.incomplete" {
                            self.truncated = true;
                        }
                        if let Some(resp) = v.get("response") {
                            self.apply_responses_response(resp);
                        }
                        None
                    }
                    "response.failed" => {
                        let msg = v
                            .pointer("/response/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("OpenAI response failed");
                        self.error.get_or_insert_with(|| msg.to_string());
                        None
                    }
                    "error" => {
                        let msg = v["message"]
                            .as_str()
                            .or_else(|| v.pointer("/error/message").and_then(Value::as_str))
                            .unwrap_or("OpenAI stream error");
                        self.error.get_or_insert_with(|| msg.to_string());
                        None
                    }
                    _ => None,
                }
            }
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
                if v["choices"][0]["finish_reason"].as_str() == Some("length") {
                    self.truncated = true;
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
                // Markup of a tool call is held back; `into_turn` reads it.
                self.text
                    .push_str(delta["content"].as_str().unwrap_or_default());
                let end = super::dsml::visible_len(&self.text);
                let new = self.text.get(self.shown..end).unwrap_or_default();
                let new = (!new.is_empty()).then(|| new.to_string());
                self.shown = self.shown.max(end);
                new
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
                    if v["delta"]["stop_reason"].as_str() == Some("max_tokens") {
                        self.truncated = true;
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
                if v["candidates"][0]["finishReason"].as_str() == Some("MAX_TOKENS") {
                    self.truncated = true;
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
        let tool_calls: Vec<ToolCall> = self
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
        let turn = AssistantTurn {
            text: self.text,
            tool_calls,
            usage: self.usage,
            model: self.model,
            reasoning_items: self.reasoning_items,
        };
        let turn = if self.wire == Wire::OpenAiChat {
            turn.with_written_calls()?
        } else {
            turn
        };
        if self.truncated && turn.text.trim().is_empty() && turn.tool_calls.is_empty() {
            return Err(AiError::Http(
                "The model hit its output token limit while thinking and produced no reply. Say \"continue\" or switch to a model with a higher limit."
                    .into(),
            ));
        }
        Ok(turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::AiProviderKind;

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
            let cfg = AiProviderConfig::default().switched_to(kind);
            let mut acc = StreamAccumulator::new(&cfg);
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
        let mut cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        cfg.base_url = "https://api.openai.com/v1/chat/completions".into();
        let mut acc = StreamAccumulator::new(&cfg);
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
    fn a_tool_call_written_as_text_becomes_a_call_and_is_never_shown() {
        let mut acc = StreamAccumulator::new(
            &AiProviderConfig::default().switched_to(AiProviderKind::NexqlFree),
        );
        let answer = "One moment: a < b.\n<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"run_select\">\n<｜DSML｜parameter name=\"sql\" string=\"true\">select 1</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>";
        let mut shown = String::new();
        for c in answer.chars() {
            let data = json!({"choices": [{"delta": {"content": c.to_string()}}]}).to_string();
            if let Some(new) = acc.on_event(&SseEvent { event: None, data }) {
                shown.push_str(&new);
            }
        }
        assert_eq!(shown, "One moment: a < b.\n");
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "One moment: a < b.");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "run_select");
        assert_eq!(turn.tool_calls[0].input, json!({"sql": "select 1"}));
    }

    #[test]
    fn accumulates_anthropic_stream() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let mut acc = StreamAccumulator::new(&cfg);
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
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let mut acc = StreamAccumulator::new(&cfg);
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
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let mut acc = StreamAccumulator::new(&cfg);
        acc.on_event(&SseEvent {
            event: Some("error".into()),
            data: r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
                .into(),
        });
        let err = acc.into_turn().unwrap_err();
        assert!(err.to_string().contains("Overloaded"));
    }

    use serde_json::json;

    fn ev(data: &str) -> SseEvent {
        SseEvent {
            event: None,
            data: data.into(),
        }
    }

    fn responses_stream() -> StreamAccumulator {
        StreamAccumulator::new(&AiProviderConfig::default().switched_to(AiProviderKind::OpenAi))
    }

    #[test]
    fn sse_framing_edge_cases() {
        let mut p = SseParser::default();
        // CRLF endings, a comment, an unknown field and a data line without a space.
        let evs = p.push(b": keep-alive\r\nid: 7\r\nevent: ping\r\ndata: a\r\ndata:b\r\n\r\n");
        assert_eq!(
            evs,
            vec![SseEvent {
                event: Some("ping".into()),
                data: "a\nb".into()
            }]
        );
        // An event name with no data is dropped at the blank line.
        assert!(p.push(b"event: orphan\n\n").is_empty());
        let evs = p.push(b"data: next\n\n");
        assert_eq!(evs[0].event, None);
        // A last frame without a blank line is flushed by finish().
        assert!(p.push(b"data: tail").is_empty());
        assert_eq!(p.finish().unwrap().data, "tail");
        assert_eq!(p.finish(), None);
        // Text that is not a data line leaves nothing to flush.
        assert!(p.push(b"junk").is_empty());
        assert_eq!(p.finish(), None);
        // An event name alone yields nothing at the end.
        let mut q = SseParser::default();
        q.push(b"event: x\n");
        assert_eq!(q.finish(), None);
        // A data line without a space after the colon, at the end of input.
        let mut r = SseParser::default();
        r.push(b"event: y\n");
        r.push(b"data:tight");
        assert_eq!(
            r.finish(),
            Some(SseEvent {
                event: Some("y".into()),
                data: "tight".into()
            })
        );
    }

    #[test]
    fn responses_stream_handles_refusals_reasoning_and_noise() {
        let mut acc = responses_stream();
        assert_eq!(acc.on_event(&ev("")), None);
        assert_eq!(acc.on_event(&ev("[DONE]")), None);
        assert_eq!(acc.on_event(&ev("not json")), None);
        assert_eq!(
            acc.on_event(&ev(r#"{"type":"response.output_text.delta","delta":""}"#)),
            None
        );
        assert_eq!(
            acc.on_event(&ev(r#"{"type":"response.refusal.delta","delta":"No."}"#)),
            Some("No.".into())
        );
        // The event name from the SSE line stands in for a missing type.
        let named = SseEvent {
            event: Some("response.output_text.delta".into()),
            data: r#"{"delta":"!"}"#.into(),
        };
        assert_eq!(acc.on_event(&named), Some("!".into()));
        acc.on_event(&ev(
            r#"{"type":"response.reasoning_text.delta","delta":"plan"}"#,
        ));
        acc.on_event(&ev(r#"{"type":"response.reasoning_summary_part.done"}"#));
        assert_eq!(acc.take_reasoning().as_deref(), Some("plan\n\n"));
        assert_eq!(acc.on_event(&ev(r#"{"type":"response.created"}"#)), None);
        // Arguments that stream in before the call's name is known.
        acc.on_event(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call"}}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"sql\":"}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"\"x\"}"}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.function_call_arguments.done","output_index":0}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.function_call_arguments.delta","delta":"{}"}"#,
        ));
        // Without a name the call is not a call.
        assert!(acc.into_turn().unwrap().tool_calls.is_empty());
    }

    #[test]
    fn responses_completed_event_supplies_the_final_turn() {
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.completed","response":{"model":"gpt-x","usage":{"input_tokens":3,"output_tokens":1,"input_tokens_details":{"cached_tokens":1}},"output":[{"type":"message","content":[{"type":"refusal","text":"x"},{"type":"output_text","text":"Final"}]},{"type":"function_call","name":"","call_id":"c0"},{"type":"function_call","name":"run","call_id":"","id":"fc_9","arguments":"{\"sql\":\"select 2\"}"},{"type":"other"}]}}"#,
        ));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "Final");
        assert_eq!(turn.model, "gpt-x");
        assert_eq!(turn.usage.input_tokens, 3);
        assert_eq!(turn.usage.cache_read_tokens, 1);
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "fc_9");
        assert_eq!(turn.tool_calls[0].input["sql"], "select 2");

        // Text already streamed is kept; the closing copy is not added.
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.output_text.delta","delta":"Streamed"}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Other"}]}]}}"#,
        ));
        assert_eq!(acc.into_turn().unwrap().text, "Streamed");

        // A completed event without output still records the model.
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.completed","response":{"model":"m"}}"#,
        ));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.model, "m");
        assert!(turn.text.is_empty());

        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}}"#,
        ));
        let err = acc.into_turn().unwrap_err();
        assert!(err.to_string().contains("max_output_tokens"), "{err}");
    }

    #[test]
    fn responses_errors_are_kept_and_reported() {
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.failed","response":{"error":{"message":"overloaded"}}}"#,
        ));
        acc.on_event(&ev(r#"{"type":"response.failed","response":{}}"#));
        assert_eq!(acc.take_error().as_deref(), Some("overloaded"));
        assert_eq!(acc.take_error(), None);

        let mut acc = responses_stream();
        acc.on_event(&ev(r#"{"type":"response.failed","response":{}}"#));
        assert!(
            acc.into_turn()
                .unwrap_err()
                .to_string()
                .contains("OpenAI response failed")
        );

        let mut acc = responses_stream();
        acc.on_event(&ev(r#"{"type":"error","message":"top level"}"#));
        assert!(
            acc.into_turn()
                .unwrap_err()
                .to_string()
                .contains("top level")
        );

        let mut acc = responses_stream();
        acc.on_event(&ev(r#"{"type":"error","error":{"message":"nested"}}"#));
        assert!(acc.into_turn().unwrap_err().to_string().contains("nested"));

        let mut acc = responses_stream();
        acc.on_event(&ev(r#"{"type":"error"}"#));
        assert!(
            acc.into_turn()
                .unwrap_err()
                .to_string()
                .contains("OpenAI stream error")
        );
    }

    #[test]
    fn responses_calls_take_their_ids_from_either_field() {
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_a","name":"orient","arguments":"{\"q\":1}"}}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"orient","arguments":"{\"q\":2}"}}"#,
        ));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_a");
        assert_eq!(turn.tool_calls[0].input["q"], 2);

        // No id at all: a numbered id is made up, and empty arguments are an empty object.
        let mut acc = responses_stream();
        acc.on_event(&ev(
            r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"orient"}}"#,
        ));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.tool_calls[0].id, "call_0");
        assert_eq!(turn.tool_calls[0].input, json!({}));
    }

    #[test]
    fn reasoning_items_are_kept_once() {
        let mut acc = responses_stream();
        let done = r#"{"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_2","summary":[]}}"#;
        acc.on_event(&ev(done));
        acc.on_event(&ev(done));
        acc.on_event(&ev(
            r#"{"type":"response.output_item.done","item":{"type":"reasoning","summary":[]}}"#,
        ));
        acc.on_event(&ev(
            r#"{"type":"response.output_item.done","item":{"type":"message"}}"#,
        ));
        assert_eq!(acc.into_turn().unwrap().reasoning_items.len(), 2);
    }

    #[test]
    fn chat_stream_reads_model_usage_and_both_argument_shapes() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::LocalOllama);
        let mut acc = StreamAccumulator::new(&cfg);
        acc.on_event(&ev(
            r#"{"model":"qwen-real","usage":{"prompt_tokens":4,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":1}},"choices":[{"delta":{"content":"a"}}]}"#,
        ));
        // Local servers may send the arguments as an object.
        acc.on_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"orient","arguments":{"q":3}}}]}}]}"#,
        ));
        // A second call with no id, its name split across chunks and no arguments.
        acc.on_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"lis"}}]}}]}"#,
        ));
        acc.on_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"t","arguments":null}}]}}]}"#,
        ));
        // A slot that never got a name is not a call.
        acc.on_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":2}]}}]}"#,
        ));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.model, "qwen-real");
        assert_eq!(turn.text, "a");
        assert_eq!(turn.usage.input_tokens, 4);
        assert_eq!(turn.usage.output_tokens, 2);
        assert_eq!(turn.usage.cache_read_tokens, 1);
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.tool_calls[0].input["q"], 3);
        assert_eq!(turn.tool_calls[1].name, "list");
        assert_eq!(turn.tool_calls[1].id, "call_1");
        assert_eq!(turn.tool_calls[1].input, json!({}));

        let mut acc = StreamAccumulator::new(&cfg);
        acc.on_event(&ev(r#"{"error":"rate limit"}"#));
        assert!(
            acc.into_turn()
                .unwrap_err()
                .to_string()
                .contains("rate limit")
        );
    }

    #[test]
    fn anthropic_stream_covers_cache_blocks_and_stray_events() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Anthropic);
        let mut acc = StreamAccumulator::new(&cfg);
        acc.on_event(&SseEvent {
            event: Some("message_start".into()),
            data: r#"{"type":"message_start","message":{"model":"claude-x","usage":{"input_tokens":9,"cache_read_input_tokens":4}}}"#.into(),
        });
        // A text block is not a tool call.
        acc.on_event(&ev(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text"}}"#,
        ));
        assert_eq!(
            acc.on_event(&ev(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta"}}"#
            )),
            None
        );
        assert_eq!(acc.on_event(&ev(r#"{"type":"ping"}"#)), None);
        assert_eq!(
            acc.on_event(&ev(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#
            )),
            Some("Hi".into())
        );
        // Arguments for a block that was never opened are dropped.
        acc.on_event(&ev(
            r#"{"type":"content_block_delta","index":5,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
        ));
        acc.on_event(&ev(r#"{"type":"message_delta","delta":{}}"#));
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.model, "claude-x");
        assert_eq!(turn.usage.input_tokens, 9);
        assert_eq!(turn.usage.cache_read_tokens, 4);
        assert_eq!(turn.text, "Hi");
        assert!(turn.tool_calls.is_empty());
    }

    #[test]
    fn gemini_stream_counts_tokens_and_skips_nameless_calls() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::Gemini);
        let mut acc = StreamAccumulator::new(&cfg);
        let d = acc.on_event(&ev(
            r#"{"modelVersion":"gemini-x","usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":5},"candidates":[{"content":{"parts":[{"text":"a"},{"text":"b"},{"functionCall":{"args":{}}}]}}]}"#,
        ));
        assert_eq!(d.as_deref(), Some("ab"));
        assert_eq!(
            acc.on_event(&ev(r#"{"candidates":[{"content":{"parts":[]}}]}"#)),
            None
        );
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.model, "gemini-x");
        assert_eq!(turn.usage.input_tokens, 11);
        assert_eq!(turn.usage.output_tokens, 5);
        assert!(turn.tool_calls.is_empty());
    }

    #[test]
    fn a_stream_without_a_provider_yields_nothing() {
        let mut acc = StreamAccumulator::new(&AiProviderConfig::default());
        assert_eq!(acc.on_event(&ev(r#"{"x":1}"#)), None);
        assert_eq!(acc.take_error(), None);
        let turn = acc.into_turn().unwrap();
        assert!(turn.text.is_empty() && turn.tool_calls.is_empty());
    }

    #[test]
    fn accumulates_openai_responses_stream() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::OpenAi);
        let mut acc = StreamAccumulator::new(&cfg);
        let d = acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.output_text.delta","delta":"Checking "}"#.into(),
        });
        assert_eq!(d.as_deref(), Some("Checking "));
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.reasoning_summary_text.delta","delta":"think"}"#.into(),
        });
        assert_eq!(acc.take_reasoning().as_deref(), Some("think"));
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"run_select","arguments":""}}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"sql\":"}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.function_call_arguments.done","output_index":1,"arguments":"{\"sql\":\"select 1\"}"}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"ENC"}}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"type":"response.completed","response":{"model":"gpt-6.1-sol","status":"completed","output":[{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"ENC"},{"type":"message","content":[{"type":"output_text","text":"Checking done."}]},{"type":"function_call","call_id":"call_1","name":"run_select","arguments":"{\"sql\":\"select 1\"}"}],"usage":{"input_tokens":12,"output_tokens":5,"input_tokens_details":{"cached_tokens":2}}}}"#.into(),
        });
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "Checking ");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_1");
        assert_eq!(turn.tool_calls[0].input["sql"], "select 1");
        assert_eq!(turn.usage.input_tokens, 12);
        assert_eq!(turn.usage.output_tokens, 5);
        assert_eq!(turn.usage.cache_read_tokens, 2);
        assert_eq!(turn.model, "gpt-6.1-sol");
        assert_eq!(turn.reasoning_items.len(), 1);
        assert_eq!(turn.reasoning_items[0]["encrypted_content"], "ENC");
    }

    #[test]
    fn suppresses_streamed_dsml_and_recovers_tool_calls() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        let mut acc = StreamAccumulator::new(&cfg);
        let chunks = [
            "Running it. ",
            "<｜DSML",
            "｜calls><｜DSML｜invoke name=\"run_select\">",
            "<｜DSML｜parameter name=\"sql\" string=\"true\">SELECT 1;</｜DSML｜parameter>",
            "</｜DSML｜invoke></｜DSML｜calls>",
        ];
        let mut visible = String::new();
        for c in chunks {
            let ev = SseEvent {
                event: None,
                data: serde_json::json!({"choices":[{"delta":{"content": c}}]}).to_string(),
            };
            if let Some(d) = acc.on_event(&ev) {
                visible.push_str(&d);
            }
        }
        assert_eq!(visible, "Running it. ");
        let turn = acc.into_turn().unwrap();
        assert_eq!(turn.text, "Running it.");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "run_select");
        assert_eq!(turn.tool_calls[0].input["sql"], "SELECT 1;");
    }

    #[test]
    fn reports_error_when_truncated_with_empty_output() {
        let cfg = AiProviderConfig::default().switched_to(AiProviderKind::DeepSeek);
        let mut acc = StreamAccumulator::new(&cfg);
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"reasoning":"still thinking..."}}]}"#.into(),
        });
        acc.on_event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#.into(),
        });
        let err = acc.into_turn().unwrap_err();
        assert!(err.to_string().contains("output token limit"), "{err}");
    }
}
