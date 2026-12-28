//! SSE transport for the native OpenAI-compatible runner.
//!
//! Deep module behind a small interface: streaming consumption, line parsing,
//! repetition guarding, and turn assembly. The runner adapter (`native.rs`)
//! drives `consume_sse_stream_bytes` / `parse_sse_payload_str` and maps
//! HTTP-level errors onto [`TurnCompletion`].

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::error::FlowError;
use crate::runners::usage::{OpenAiUsageAdapter, UsageAdapter};
use crate::runners::RunEvent;

/// Repetition guard: minimum repeated substring length (in characters).
pub const REPETITION_GUARD_MIN_CHARS: usize = 32;
/// Repetition guard: consecutive identical tail repeats that trigger early-stop.
pub const REPETITION_GUARD_MAX_REPEATS: usize = 5;
/// Floor for the SSE read-idle timeout so short bursts between tokens are never fatal.
pub(crate) const SSE_READ_IDLE_FLOOR: Duration = Duration::from_secs(5);
/// Maximum tail window scanned by the repetition guard (in characters).
const REPETITION_GUARD_WINDOW_CHARS: usize = 4096;

/// Incremental repetition-loop detector for streamed text.
///
/// Keeps a bounded tail window of characters (`REPETITION_GUARD_WINDOW_CHARS`)
/// and checks candidate periods against that tail only, so per-chunk invocation
/// never allocates a char-offset table nor rescans the full buffer from scratch.
pub struct RepetitionGuard {
    min_pattern_chars: usize,
    min_repeats: usize,
    tail: Vec<char>,
}

impl RepetitionGuard {
    pub fn new(min_pattern_chars: usize, min_repeats: usize) -> Self {
        Self {
            min_pattern_chars,
            min_repeats,
            tail: Vec::new(),
        }
    }

    /// Appends streamed text, trimming the buffer to the bounded tail window.
    pub fn push_str(&mut self, text: &str) {
        if self.min_pattern_chars == 0 || self.min_repeats < 2 {
            return;
        }
        self.tail.extend(text.chars());
        if self.tail.len() > REPETITION_GUARD_WINDOW_CHARS {
            let excess = self.tail.len() - REPETITION_GUARD_WINDOW_CHARS;
            self.tail.drain(..excess);
        }
    }

    /// Returns `true` when the tail ends with a pattern of at least
    /// `min_pattern_chars` characters repeated `min_repeats` consecutive times.
    pub fn detected(&self) -> bool {
        if self.min_pattern_chars == 0 || self.min_repeats < 2 {
            return false;
        }
        let n = self.tail.len();
        let max_period = n / self.min_repeats;
        if max_period < self.min_pattern_chars {
            return false;
        }
        // Cheap early exit: candidate periods must fit the observed tail.
        // Each candidate fails fast on the first non-matching repeat slice.
        for period in self.min_pattern_chars..=max_period {
            let last = &self.tail[n - period..];
            let mut all_match = true;
            for r in 1..self.min_repeats {
                let start = n - period * (r + 1);
                if self.tail[start..start + period] != *last {
                    all_match = false;
                    break;
                }
            }
            if all_match {
                return true;
            }
        }
        false
    }

    /// Clears the buffered tail window.
    pub fn reset(&mut self) {
        self.tail.clear();
    }
}

/// Detects obvious consecutive repetition loops at the tail of streamed text.
/// Returns `true` when any substring of length `>= min_pattern_chars` repeats
/// at least `min_repeats` consecutive times at the end of `text`.
pub fn detect_repetition_loop(text: &str, min_pattern_chars: usize, min_repeats: usize) -> bool {
    let mut guard = RepetitionGuard::new(min_pattern_chars, min_repeats);
    guard.push_str(text);
    guard.detected()
}

#[derive(Default)]
struct AssembledToolCall {
    id: String,
    kind: String,
    name: String,
    arguments: String,
}

/// Result of one chat completion call (either SSE stream or non-stream JSON fallback).
#[derive(Debug, Clone)]
pub struct TurnCompletion {
    pub message: Value,
    pub finish_reason: String,
    pub usage: Option<RunEvent>,
    pub ttft_ms: Option<u64>,
    pub streamed: bool,
    pub early_stopped: bool,
}

pub(crate) fn error_mentions_stream_options(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("stream_options") || lower.contains("include_usage")
}

/// Strips a single trailing CR from an SSE line (newline already excluded by slicing).
fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

pub(crate) fn error_rejects_streaming(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("stream") && !lower.contains("stream_options")
}

pub(crate) fn parse_non_stream_json_turn(
    resp: &Value,
    ttft_ms: Option<u64>,
) -> Result<TurnCompletion, FlowError> {
    let usage = OpenAiUsageAdapter.parse_usage_json(resp);
    let choice = resp
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| FlowError::Runner("provider response missing choices".into()))?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let msg = choice
        .get("message")
        .cloned()
        .ok_or_else(|| FlowError::Runner("provider choice missing message".into()))?;
    Ok(TurnCompletion {
        message: msg,
        finish_reason,
        usage,
        ttft_ms,
        streamed: false,
        early_stopped: false,
    })
}

pub(crate) async fn consume_sse_stream_bytes(
    mut resp: reqwest::Response,
    start: Instant,
    read_idle_timeout: Option<Duration>,
    events: &mpsc::Sender<RunEvent>,
) -> Result<TurnCompletion, FlowError> {
    let mut byte_buf: Vec<u8> = Vec::with_capacity(8 * 1024);
    let mut content_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut reasoning_guard =
        RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS);
    let mut content_guard =
        RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS);
    let mut tool_calls_by_index: BTreeMap<usize, AssembledToolCall> = BTreeMap::new();
    let mut finish_reason = String::new();
    let mut usage: Option<RunEvent> = None;
    let mut ttft_ms: Option<u64> = None;
    let mut emitted_thinking = false;
    let mut early_stopped = false;
    let mut done = false;

    while !done {
        // `PERF-V2-10`: read-idle timeout — a slow-but-active stream (chunks
        // keep arriving) is never killed; only a silent socket times out.
        let next_chunk = if let Some(limit) = read_idle_timeout {
            match tokio::time::timeout(limit, resp.chunk()).await {
                Ok(res) => res,
                Err(_) => {
                    return Err(FlowError::Runner(format!(
                        "provider stream idle for over {}s",
                        limit.as_secs()
                    )));
                }
            }
        } else {
            resp.chunk().await
        };

        let chunk = match next_chunk {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(e) => {
                return Err(FlowError::Runner(format!(
                    "provider stream read error: {e}"
                )))
            }
        };

        byte_buf.extend_from_slice(&chunk);

        // `PERF-V2-11`: slice-based line scanning — no per-line Vec drain;
        // the unprocessed remainder is copied once when the buffer is compacted.
        let mut line_start = 0usize;
        for (i, &b) in byte_buf.iter().enumerate() {
            if b == b'\n' {
                let line = &byte_buf[line_start..i];
                let line = String::from_utf8_lossy(strip_cr(line));
                if process_sse_line(
                    &line,
                    start,
                    &mut content_buf,
                    &mut reasoning_buf,
                    &mut reasoning_guard,
                    &mut content_guard,
                    &mut tool_calls_by_index,
                    &mut finish_reason,
                    &mut usage,
                    &mut ttft_ms,
                    &mut emitted_thinking,
                    &mut early_stopped,
                    &mut done,
                    events,
                )
                .await
                {
                    break;
                }
                line_start = i + 1;
            }
        }
        if done || early_stopped {
            break;
        }
        if line_start > 0 {
            byte_buf.drain(..line_start);
        }
    }

    // Flush any trailing line without a final newline.
    if !done && !early_stopped && !byte_buf.is_empty() {
        let line = String::from_utf8_lossy(&byte_buf);
        let _ = process_sse_line(
            line.trim_end_matches(&['\r', '\n'][..]),
            start,
            &mut content_buf,
            &mut reasoning_buf,
            &mut reasoning_guard,
            &mut content_guard,
            &mut tool_calls_by_index,
            &mut finish_reason,
            &mut usage,
            &mut ttft_ms,
            &mut emitted_thinking,
            &mut early_stopped,
            &mut done,
            events,
        )
        .await;
    }

    let mut msg = json!({
        "role": "assistant",
        "content": content_buf,
    });
    if !reasoning_buf.is_empty() {
        msg["reasoning_content"] = Value::String(reasoning_buf);
    }
    if !tool_calls_by_index.is_empty() && !early_stopped {
        let calls: Vec<Value> = tool_calls_by_index
            .into_iter()
            .map(|(idx, tc)| {
                let id = if tc.id.is_empty() {
                    format!("call_{idx}")
                } else {
                    tc.id
                };
                let kind = if tc.kind.is_empty() {
                    "function".to_string()
                } else {
                    tc.kind
                };
                json!({
                    "id": id,
                    "type": kind,
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        msg["tool_calls"] = Value::Array(calls);
    }

    Ok(TurnCompletion {
        message: msg,
        finish_reason,
        usage,
        ttft_ms,
        streamed: true,
        early_stopped,
    })
}

/// Parses a single SSE line and updates assembled deltas. Returns `true` when the
/// stream should terminate early (`[DONE]` or repetition guard triggered).
#[allow(clippy::too_many_arguments)]
async fn process_sse_line(
    line: &str,
    start: Instant,
    content_buf: &mut String,
    reasoning_buf: &mut String,
    reasoning_guard: &mut RepetitionGuard,
    content_guard: &mut RepetitionGuard,
    tool_calls_by_index: &mut BTreeMap<usize, AssembledToolCall>,
    finish_reason: &mut String,
    usage: &mut Option<RunEvent>,
    ttft_ms: &mut Option<u64>,
    emitted_thinking: &mut bool,
    early_stopped: &mut bool,
    done: &mut bool,
    events: &mpsc::Sender<RunEvent>,
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("data:") else {
        return false;
    };
    let payload = rest.strip_prefix(' ').unwrap_or(rest).trim();
    if payload.is_empty() {
        return false;
    }
    if payload == "[DONE]" {
        *done = true;
        return true;
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return false;
    };
    if let Some(u) = OpenAiUsageAdapter.parse_usage_json(&val) {
        *usage = Some(u);
    }
    let Some(choice) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return false;
    };
    if let Some(fr) = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        *finish_reason = fr.to_string();
    }
    let Some(delta) = choice.get("delta").or_else(|| choice.get("message")) else {
        return false;
    };

    if let Some(rc) = delta
        .get("reasoning_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_millis() as u64);
        }
        if !*emitted_thinking {
            *emitted_thinking = true;
            let _ = events.send(RunEvent::Thinking).await;
        }
        reasoning_buf.push_str(rc);
        reasoning_guard.push_str(rc);
        if reasoning_guard.detected() {
            *early_stopped = true;
            *finish_reason = "repetition_guard".to_string();
            *done = true;
            let _ = events
                .send(RunEvent::Info(
                    "repetition guard triggered in reasoning; stopping turn early".into(),
                ))
                .await;
            return true;
        }
    }

    if let Some(content) = delta
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_millis() as u64);
        }
        content_buf.push_str(content);
        content_guard.push_str(content);
        let _ = events.send(RunEvent::TextDelta(content.to_string())).await;
        if content_guard.detected() {
            *early_stopped = true;
            *finish_reason = "repetition_guard".to_string();
            *done = true;
            let _ = events
                .send(RunEvent::Info(
                    "repetition guard triggered in output; stopping turn early".into(),
                ))
                .await;
            return true;
        }
    }

    if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
        if !tcs.is_empty() && ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_millis() as u64);
        }
        for (pos, tc_delta) in tcs.iter().enumerate() {
            let idx = tc_delta
                .get("index")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(pos);
            let entry = tool_calls_by_index.entry(idx).or_default();
            if let Some(id) = tc_delta
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                entry.id = id.to_string();
            }
            if let Some(kind) = tc_delta
                .get("type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                entry.kind = kind.to_string();
            }
            if let Some(func) = tc_delta.get("function") {
                if let Some(name) = func
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if entry.name.is_empty() {
                        entry.name = name.to_string();
                    } else if entry.name != name {
                        entry.name.push_str(name);
                    }
                }
                if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(args);
                }
            }
        }
    }

    false
}

/// Parses a complete buffered SSE payload string (used when a server omits the
/// `text/event-stream` content-type header or in unit tests).
pub async fn parse_sse_payload_str(
    payload: &str,
    start: Instant,
    events: &mpsc::Sender<RunEvent>,
) -> TurnCompletion {
    let mut content_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut reasoning_guard =
        RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS);
    let mut content_guard =
        RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS);
    let mut tool_calls_by_index: BTreeMap<usize, AssembledToolCall> = BTreeMap::new();
    let mut finish_reason = String::new();
    let mut usage: Option<RunEvent> = None;
    let mut ttft_ms: Option<u64> = None;
    let mut emitted_thinking = false;
    let mut early_stopped = false;
    let mut done = false;

    for line in payload.lines() {
        if process_sse_line(
            line,
            start,
            &mut content_buf,
            &mut reasoning_buf,
            &mut reasoning_guard,
            &mut content_guard,
            &mut tool_calls_by_index,
            &mut finish_reason,
            &mut usage,
            &mut ttft_ms,
            &mut emitted_thinking,
            &mut early_stopped,
            &mut done,
            events,
        )
        .await
        {
            break;
        }
    }

    let mut msg = json!({
        "role": "assistant",
        "content": content_buf,
    });
    if !reasoning_buf.is_empty() {
        msg["reasoning_content"] = Value::String(reasoning_buf);
    }
    if !tool_calls_by_index.is_empty() && !early_stopped {
        let calls: Vec<Value> = tool_calls_by_index
            .into_iter()
            .map(|(idx, tc)| {
                let id = if tc.id.is_empty() {
                    format!("call_{idx}")
                } else {
                    tc.id
                };
                let kind = if tc.kind.is_empty() {
                    "function".to_string()
                } else {
                    tc.kind
                };
                json!({
                    "id": id,
                    "type": kind,
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        msg["tool_calls"] = Value::Array(calls);
    }

    TurnCompletion {
        message: msg,
        finish_reason,
        usage,
        ttft_ms,
        streamed: true,
        early_stopped,
    }
}

#[cfg(test)]
mod sse_parser_test {
    use super::*;

    async fn parse_line(line: &str) -> BTreeMap<usize, AssembledToolCall> {
        let (events_tx, _events_rx) = mpsc::channel(8);
        let mut tool_calls_by_index = BTreeMap::new();
        let _ = process_sse_line(
            line,
            Instant::now(),
            &mut String::new(),
            &mut String::new(),
            &mut RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS),
            &mut RepetitionGuard::new(REPETITION_GUARD_MIN_CHARS, REPETITION_GUARD_MAX_REPEATS),
            &mut tool_calls_by_index,
            &mut String::new(),
            &mut None,
            &mut None,
            &mut false,
            &mut false,
            &mut false,
            &events_tx,
        )
        .await;
        tool_calls_by_index
    }

    #[tokio::test]
    async fn missing_index_falls_back_to_array_position() {
        let args_a = r#"{"path":"a.txt","content":"hello"}"#;
        let args_b = r#"{"path":"b.txt","content":"world"}"#;
        let delta = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [
                        {"id": "call_a", "type": "function", "function": {"name": "write_file", "arguments": args_a}},
                        {"id": "call_b", "type": "function", "function": {"name": "write_file", "arguments": args_b}}
                    ]
                }
            }]
        });
        let line = format!("data: {delta}");

        let by_index = parse_line(&line).await;
        assert_eq!(by_index.len(), 2);
        assert_eq!(by_index[&0].id, "call_a");
        assert_eq!(by_index[&0].name, "write_file");
        assert_eq!(by_index[&0].arguments, args_a);
        assert_eq!(by_index[&1].id, "call_b");
        assert_eq!(by_index[&1].name, "write_file");
        assert_eq!(by_index[&1].arguments, args_b);

        let (events_tx, _events_rx) = mpsc::channel(8);
        let completion = parse_sse_payload_str(&line, Instant::now(), &events_tx).await;
        let calls = completion.message["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["function"]["name"], "write_file");
        assert_eq!(calls[0]["function"]["arguments"].as_str().unwrap(), args_a);
        assert_eq!(calls[1]["function"]["name"], "write_file");
        assert_eq!(calls[1]["function"]["arguments"].as_str().unwrap(), args_b);
    }

    #[tokio::test]
    async fn explicit_indices_are_preserved_verbatim() {
        let first = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [
                        {"index": 3, "id": "call_three", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\":"}},
                        {"index": 7, "id": "call_seven", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\":"}}
                    ]
                }
            }]
        });
        let second = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [
                        {"index": 3, "function": {"arguments": "\"a.txt\"}"}},
                        {"index": 7, "function": {"arguments": "\"b.txt\"}"}}
                    ]
                }
            }]
        });
        let payload = format!("data: {first}\ndata: {second}\ndata: [DONE]");

        let by_index = parse_line(&format!("data: {first}")).await;
        assert_eq!(by_index.len(), 2);
        assert!(by_index.contains_key(&3));
        assert!(by_index.contains_key(&7));

        let (events_tx, _events_rx) = mpsc::channel(8);
        let completion = parse_sse_payload_str(&payload, Instant::now(), &events_tx).await;
        let calls = completion.message["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], "call_three");
        assert_eq!(calls[0]["function"]["arguments"], r#"{"path":"a.txt"}"#);
        assert_eq!(calls[1]["id"], "call_seven");
        assert_eq!(calls[1]["function"]["arguments"], r#"{"path":"b.txt"}"#);
    }
}
