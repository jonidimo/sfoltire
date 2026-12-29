//! SSE tee + telemetry parsing.
//!
//! The response body is forwarded byte-for-byte to the client. A clone of every
//! chunk goes to a bounded channel consumed by a telemetry task; if the client
//! disconnects, the sender is dropped and the task flushes what it has, so even
//! aborted streams leave a usable message row.

use std::time::Instant;

use serde_json::{json, Value};

use crate::service::{elapsed_tokens_per_second, usage_from_json, UsageReport};

#[derive(Debug, Default)]
pub struct SseTelemetry {
    started: Option<Instant>,
    first_token_at: Option<Instant>,
    buffer: Vec<u8>,
    content: String,
    reasoning: String,
    usage: Option<Value>,
    timings: Option<Value>,
    model: Option<String>,
    saw_tool_calls: bool,
    tool_calls: Vec<(String, String)>,
    finish_reason: Option<String>,
    saw_done: bool,
    bytes: usize,
    chunks: usize,
    /// Incremental reasoning length: avoids an O(n) `chars().count()` on every
    /// chunk in the runaway-reasoning ceiling check.
    reasoning_chars: usize,
    content_chars: usize,
    tool_args_chars: usize,
    live_phase: Option<&'static str>,
    in_inline_think_tag: bool,
    estimated_prompt_tokens: usize,
    /// The upstream actually reported prompt tokens; a character estimate must
    /// never override real telemetry.
    saw_usage: bool,
}

#[derive(Debug, Clone)]
pub struct SseSummary {
    pub content: String,
    pub reasoning: String,
    pub usage: UsageReport,
    pub model: Option<String>,
    pub saw_done: bool,
    pub bytes: usize,
    pub chunks: usize,
    /// `usage.prompt_tokens` came from the local estimate, not the upstream.
    pub usage_estimated: bool,
}

impl SseTelemetry {
    pub fn new() -> Self {
        Self {
            started: Some(Instant::now()),
            ..Default::default()
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if self.started.is_none() {
            self.started = Some(Instant::now());
        }
        self.bytes += chunk.len();
        self.chunks += 1;
        self.buffer.extend_from_slice(chunk);

        // Consume complete lines; keep the trailing partial line buffered.
        let mut consumed = 0usize;
        while let Some(pos) = self.buffer[consumed..].iter().position(|b| *b == b'\n') {
            let end = consumed + pos;
            let line = self.buffer[consumed..end].to_vec();
            self.handle_line(&line);
            consumed = end + 1;
        }
        if consumed > 0 {
            self.buffer.drain(..consumed);
        }

        // Guard against a pathological stream with no newlines.
        if self.buffer.len() > 1 << 20 {
            let tail = std::mem::take(&mut self.buffer);
            self.handle_line(&tail);
        }
    }

    /// Whether the stream already forwarded its `[DONE]` sentinel.
    pub fn saw_done(&self) -> bool {
        self.saw_done
    }

    /// Drop any partial line so a second upstream stream does not get spliced
    /// onto the tail of the aborted one.
    pub fn reset_line_buffer(&mut self) {
        self.buffer.clear();
    }

    pub fn has_visible_or_tool_output(&self) -> bool {
        !self.content.trim().is_empty() || self.saw_tool_calls
    }

    pub fn reasoning_text(&self) -> &str {
        &self.reasoning
    }

    pub fn reasoning_chars(&self) -> usize {
        self.reasoning_chars
    }

    /// Current live generation phase (`"prefill"`, `"thinking"`, `"content"`, or `"tool_call"`).
    pub fn live_phase(&self) -> &'static str {
        self.live_phase.unwrap_or("prefill")
    }

    /// Live received completion token count (upstream `usage.completion_tokens`
    /// when reported mid-stream, else deterministic `chars / 4` live counter).
    pub fn live_received_tokens(&self) -> u64 {
        if let Some(reported) = self
            .usage
            .as_ref()
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
        {
            return reported;
        }
        let total_chars = self.content_chars + self.reasoning_chars + self.tool_args_chars;
        if total_chars == 0 {
            0
        } else {
            total_chars.div_ceil(4) as u64
        }
    }

    /// Anchor TTFT to the proxy request start rather than to the telemetry task.
    pub fn set_request_start(&mut self, started: Instant) {
        self.started = Some(started);
    }

    /// Fallback prompt token estimate for backends that omit streaming `usage`.
    pub fn set_estimated_prompt_tokens(&mut self, tokens: usize) {
        self.estimated_prompt_tokens = tokens;
    }

    pub fn finish_reason(&self) -> Option<&str> {
        self.finish_reason.as_deref()
    }

    pub fn clear_finish_for_continuation(&mut self) {
        self.saw_done = false;
        self.finish_reason = None;
        self.buffer.clear();
    }

    fn handle_line(&mut self, raw: &[u8]) {
        let line = String::from_utf8_lossy(raw);
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() {
            return;
        }
        let payload = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
        if payload == "[DONE]" {
            self.saw_done = true;
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            return;
        };

        if let Some(usage) = value.get("usage") {
            if !usage.is_null() {
                if usage
                    .get("prompt_tokens")
                    .and_then(|v| v.as_i64())
                    .is_some_and(|n| n > 0)
                {
                    self.saw_usage = true;
                }
                match self.usage.take() {
                    None => self.usage = Some(usage.clone()),
                    Some(mut previous) => {
                        accumulate_usage(&mut previous, usage);
                        self.usage = Some(previous);
                    }
                }
            }
        }
        if let Some(timings) = value.get("timings") {
            if !timings.is_null() {
                self.timings = Some(timings.clone());
            }
        }
        if let Some(model) = value
            .get("model")
            .and_then(|m| m.as_str())
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            self.model = Some(model.to_string());
        }

        let Some(choices) = value.get("choices").and_then(|c| c.as_array()) else {
            return;
        };
        for choice in choices {
            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                self.finish_reason = Some(fr.to_string());
            }
            let source = choice
                .get("delta")
                .or_else(|| choice.get("message"))
                .unwrap_or(choice);
            if let Some(text) = source.get("content").and_then(|c| c.as_str()) {
                if !text.is_empty() {
                    self.mark_first_token();
                    self.content_chars += text.chars().count();
                    self.content.push_str(text);
                    if self.content.contains("<think>") && !self.content.contains("</think>") {
                        self.in_inline_think_tag = true;
                        self.live_phase = Some("thinking");
                    } else {
                        self.in_inline_think_tag = false;
                        self.live_phase = Some("content");
                    }
                }
            }
            if let Some(arr) = source.get("tool_calls").and_then(|t| t.as_array()) {
                if !arr.is_empty() {
                    self.mark_first_token();
                    self.saw_tool_calls = true;
                    self.live_phase = Some("tool_call");
                    for tc in arr {
                        let idx = tc
                            .get("index")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0)
                            .min(15) as usize;
                        if self.tool_calls.len() <= idx {
                            self.tool_calls
                                .resize_with(idx + 1, || (String::new(), String::new()));
                        }
                        if let Some(name) = tc.pointer("/function/name").and_then(|v| v.as_str()) {
                            if !name.is_empty() {
                                self.tool_calls[idx].0 = name.to_string();
                            }
                        }
                        if let Some(args_piece) =
                            tc.pointer("/function/arguments").and_then(|v| v.as_str())
                        {
                            self.tool_args_chars += args_piece.chars().count();
                            let buf = &mut self.tool_calls[idx].1;
                            if buf.len() < 220 && !args_piece.is_empty() {
                                let rem = 220usize.saturating_sub(buf.len());
                                buf.push_str(sfoltire_core::truncate_chars(args_piece, rem));
                            }
                        }
                    }
                }
            }
            for field in ["reasoning_content", "reasoning"] {
                if let Some(text) = source.get(field).and_then(|c| c.as_str()) {
                    if !text.is_empty() {
                        self.mark_first_token();
                        self.reasoning_chars += text.chars().count();
                        self.reasoning.push_str(text);
                        self.live_phase = Some("thinking");
                    }
                }
            }
        }
    }

    fn mark_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
        }
    }

    pub fn finish(mut self) -> SseSummary {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.handle_line(&tail);
        }

        let mut combined = serde_json::Map::new();
        if let Some(usage) = self.usage.take() {
            combined.insert("usage".into(), usage);
        }
        if let Some(timings) = self.timings.take() {
            combined.insert("timings".into(), timings);
        }
        let mut usage = usage_from_json(&Value::Object(combined));

        // Ollama / LM Studio frequently omit `usage` on streamed replies. Keep
        // the live-context and tok/s widgets populated with a deterministic
        // estimate instead of showing `—` for the whole turn. Real telemetry
        // always wins, and the flag keeps the estimate out of session state.
        let mut usage_estimated = false;
        if !self.saw_usage
            && usage.prompt_tokens.unwrap_or(0) == 0
            && self.estimated_prompt_tokens > 0
        {
            usage.prompt_tokens = Some(self.estimated_prompt_tokens.min(i32::MAX as usize) as i32);
            usage_estimated = true;
        }
        usage.estimated = usage_estimated;
        if usage.completion_tokens.unwrap_or(0) == 0 {
            let chars = self.content.chars().count() + self.reasoning_chars;
            if chars > 0 {
                usage.completion_tokens = Some((chars / 4).max(1).min(i32::MAX as usize) as i32);
            }
        }

        if let (Some(started), Some(first)) = (self.started, self.first_token_at) {
            usage.ttft_ms = Some(first.duration_since(started).as_millis() as i32);
            if usage.tok_s.is_none() {
                usage.tok_s = elapsed_tokens_per_second(usage.completion_tokens, first.elapsed());
            }
        }

        let content = if self.content.trim().is_empty() && !self.tool_calls.is_empty() {
            format_tool_calls_preview(&self.tool_calls)
        } else {
            self.content
        };

        SseSummary {
            content,
            reasoning: self.reasoning,
            usage,
            model: self.model,
            saw_done: self.saw_done,
            bytes: self.bytes,
            chunks: self.chunks,
            usage_estimated,
        }
    }
}

/// Build a concise human-readable `[tool_call: name(args)]` preview for
/// tool-only assistant turns (stored strictly for DB/UI observability).
pub fn format_tool_calls_preview(calls: &[(String, String)]) -> String {
    let valid: Vec<(&str, &str)> = calls
        .iter()
        .filter(|(name, args)| !name.trim().is_empty() || !args.trim().is_empty())
        .map(|(n, a)| {
            (
                if n.trim().is_empty() {
                    "tool"
                } else {
                    n.trim()
                },
                a.as_str(),
            )
        })
        .collect();
    if valid.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    for (name, args) in valid.iter().take(3) {
        let compact: String = args.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview = sfoltire_core::truncate_chars(&compact, 120);
        if preview.is_empty() {
            lines.push(format!("[tool_call: {name}()]"));
        } else {
            lines.push(format!("[tool_call: {name}({preview})]"));
        }
    }
    if valid.len() > 3 {
        lines.push(format!("[+{} more tool_calls]", valid.len() - 3));
    }
    lines.join("\n")
}

/// Merge a second upstream stream's `usage` onto the first one.
///
/// The loop-break path may consume tokens from two generations: the aborted
/// reasoning stream and the continuation. Completion counters add up, prompt
/// counters keep the larger value (same conversation, longer prompt), and any
/// field the first stream did not report is copied over.
fn accumulate_usage(into: &mut Value, next: &Value) {
    use serde_json::map::Entry;

    let (Some(into_map), Some(next_map)) = (into.as_object(), next.as_object()) else {
        return;
    };
    let mut merged = into_map.clone();
    for (key, value) in next_map {
        match merged.entry(key.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(value.clone());
            }
            Entry::Occupied(mut slot) => match key.as_str() {
                "completion_tokens" | "total_tokens" => {
                    let a = slot.get().as_i64().unwrap_or(0);
                    let b = value.as_i64().unwrap_or(0);
                    *slot.get_mut() = json!(a + b);
                }
                "prompt_tokens" => {
                    let a = slot.get().as_i64().unwrap_or(0);
                    let b = value.as_i64().unwrap_or(0);
                    *slot.get_mut() = json!(a.max(b));
                }
                _ => merge_object(slot.get_mut(), value),
            },
        }
    }
    *into = Value::Object(merged);
}

fn merge_object(slot: &mut Value, value: &Value) {
    use serde_json::map::Entry;

    if slot.is_null() {
        *slot = value.clone();
        return;
    }
    let (Some(map), Some(other)) = (slot.as_object_mut(), value.as_object()) else {
        return;
    };
    for (key, value) in other {
        match map.entry(key.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(value.clone());
            }
            Entry::Occupied(mut slot) => {
                if slot.get().is_null() {
                    *slot.get_mut() = value.clone();
                } else if key == "cached_tokens" {
                    let a = slot.get().as_i64().unwrap_or(0);
                    let b = value.as_i64().unwrap_or(0);
                    *slot.get_mut() = json!(a.max(b));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembles_content_split_across_chunks() {
        let mut tel = SseTelemetry::new();
        let a = br#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#;
        let mut first = a.to_vec();
        first.push(b'\n');
        tel.feed(&first);
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n");
        tel.feed(b"data: [DONE]\n");
        let summary = tel.finish();
        assert_eq!(summary.content, "Hello");
        assert!(summary.saw_done);
        assert!(summary.usage.ttft_ms.is_some());
    }

    #[test]
    fn parses_reasoning_and_usage() {
        let mut tel = SseTelemetry::new();
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n");
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":64}},\"timings\":{\"predicted_per_second\":44.5}}\n");
        let summary = tel.finish();
        assert_eq!(summary.reasoning, "think");
        assert_eq!(summary.content, "answer");
        assert_eq!(summary.usage.prompt_tokens, Some(120));
        assert_eq!(summary.usage.cached_tokens, Some(64));
        assert_eq!(summary.usage.completion_tokens, Some(12));
        assert!((summary.usage.tok_s.unwrap() - 44.5).abs() < 0.01);
    }

    #[test]
    fn keeps_partial_json_line_for_next_chunk() {
        let mut tel = SseTelemetry::new();
        tel.feed(b"data: {\"choices\":[{\"delta\":");
        tel.feed(b"{\"content\":\"x\"}}]}\n");
        let summary = tel.finish();
        assert_eq!(summary.content, "x");
    }

    #[test]
    fn synthesizes_tool_call_preview_when_stream_content_is_empty() {
        let mut tel = SseTelemetry::new();
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"comm\"}}]}}]}\n");
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"and\\\":\\\"ls -la\\\"}\"}}]}}],\"finish_reason\":\"tool_calls\"}\n");
        tel.feed(b"data: [DONE]\n");
        assert!(tel.has_visible_or_tool_output());
        let summary = tel.finish();
        assert!(
            summary.content.starts_with("[tool_call: bash("),
            "{}",
            summary.content
        );
        assert!(summary.content.contains("ls -la"), "{}", summary.content);
    }

    #[test]
    fn ignores_comments_and_invalid_lines() {
        let mut tel = SseTelemetry::new();
        tel.feed(b": keep-alive\n\nnot json\n");
        let summary = tel.finish();
        assert_eq!(summary.content, "");
        assert!(!summary.saw_done);
    }

    #[test]
    fn crlf_lines_are_accepted() {
        let mut tel = SseTelemetry::new();
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\n");
        let summary = tel.finish();
        assert_eq!(summary.content, "ok");
    }

    #[test]
    fn captures_the_upstream_model_from_stream_chunks() {
        let mut tel = SseTelemetry::new();
        tel.feed(
            b"data: {\"model\":\"qwen4-served\",\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n",
        );
        let summary = tel.finish();
        assert_eq!(summary.model.as_deref(), Some("qwen4-served"));
    }

    #[test]
    fn estimate_only_when_upstream_omits_usage() {
        let mut tel = SseTelemetry::new();
        tel.set_estimated_prompt_tokens(900);
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n");
        let summary = tel.finish();
        assert!(summary.usage_estimated);
        assert_eq!(summary.usage.prompt_tokens, Some(900));

        let mut tel = SseTelemetry::new();
        tel.set_estimated_prompt_tokens(900);
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}],\"usage\":{\"prompt_tokens\":321,\"completion_tokens\":2}}\n");
        let summary = tel.finish();
        assert!(!summary.usage_estimated);
        assert_eq!(summary.usage.prompt_tokens, Some(321));
    }

    #[test]
    fn accumulates_usage_across_two_streams() {
        let mut tel = SseTelemetry::new();
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}\n");
        tel.feed(b"data: {\"partial\":");
        tel.reset_line_buffer();
        tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}],\"usage\":{\"prompt_tokens\":400,\"completion_tokens\":7,\"total_tokens\":407}}\n");
        assert!(!tel.saw_done());
        let summary = tel.finish();
        assert_eq!(summary.content, "ab");
        assert_eq!(summary.usage.prompt_tokens, Some(400));
        assert_eq!(summary.usage.completion_tokens, Some(17));
    }
}
