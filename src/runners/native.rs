use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::config::{HookConfig, ProviderConfig};
use crate::context::packer::chars_to_tokens;
use crate::engine::state::RunControlState;
use crate::error::FlowError;
use crate::runners::tools::{
    execute_tool_with_ledger, safe_resolve_path, tool_definitions_json, ReadLedger,
    MAX_DUPLICATE_READS,
};
use crate::runners::usage::{OpenAiUsageAdapter, UsageAdapter};
use crate::runners::{
    BoxFuture, PhaseKind, PhaseRequest, PhaseResult, PhaseRunner, RunEvent, ToolAccess,
};
use crate::ui::console::truncate_display_hint;

/// Default tool-turn cap applied when no explicit cap is configured.
pub const DEFAULT_MAX_TOOL_TURNS: usize = 25;
/// Hard safety cap: configured turn limits are clamped to this maximum.
pub const MAX_TOOL_TURNS_SAFETY_CAP: usize = 100;
/// Number of most-recent assistant tool-call turns kept verbatim before pruning older outputs.
pub const KEEP_RECENT_TOOL_TURNS: usize = 6;
/// Older tool results exceeding this character threshold are replaced with a compact stub.
pub const PRUNE_TOOL_OUTPUT_CHARS: usize = 400;
/// Cap applied to `run_cmd` output injected into kept-recent tool messages (`PERF-V2-02`).
pub const RUN_CMD_RECENT_OUTPUT_CHARS: usize = 4000;
/// Repetition guard: minimum repeated substring length (in characters).
pub const REPETITION_GUARD_MIN_CHARS: usize = 32;
/// Repetition guard: consecutive identical tail repeats that trigger early-stop.
pub const REPETITION_GUARD_MAX_REPEATS: usize = 5;
/// Floor for the SSE read-idle timeout so short bursts between tokens are never fatal.
const SSE_READ_IDLE_FLOOR: Duration = Duration::from_secs(5);
/// Maximum tail window scanned by the repetition guard (in characters).
const REPETITION_GUARD_WINDOW_CHARS: usize = 4096;

/// Shared pool of `reqwest::Client` instances keyed by request timeout (seconds)
/// so keep-alive connections are reused across turns and steps (`PERF-18`).
static HTTP_CLIENT_POOL: OnceLock<Mutex<HashMap<u64, reqwest::Client>>> = OnceLock::new();

/// Returns a pooled `reqwest::Client` configured for the given timeout (seconds).
pub fn pooled_http_client(timeout_sec: u64) -> Result<reqwest::Client, FlowError> {
    let pool = HTTP_CLIENT_POOL.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = guard.get(&timeout_sec) {
            return Ok(client.clone());
        }
    }
    let mut builder = reqwest::Client::builder()
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(60));
    if timeout_sec > 0 {
        builder = builder.timeout(Duration::from_secs(timeout_sec));
    }
    let client = builder
        .build()
        .map_err(|e| FlowError::Runner(format!("http client init: {e}")))?;
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(timeout_sec).or_insert_with(|| client.clone());
    Ok(entry.clone())
}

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

fn error_mentions_stream_options(status: reqwest::StatusCode, body: &str) -> bool {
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

fn error_rejects_streaming(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("stream") && !lower.contains("stream_options")
}

fn parse_non_stream_json_turn(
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

async fn consume_sse_stream_bytes(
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

const READ_ONLY_TOOL_NAMES: &[&str] = &[
    "read_file",
    "list_files",
    "grep",
    "find",
    "git_status",
    "git_diff",
];

/// Dynamic section headings emitted at the tail of packed prompts.
/// Everything before the earliest match is sent as `role: "system"` so
/// OpenAI-compatible servers can maximize prefix/KV cache reuse.
const DYNAMIC_SECTION_MARKERS: &[&str] = &[
    "\n## Active Task",
    "\n## PROGRESS.md",
    "\n## Verify Feedback",
    "\n## Last Verify Failure",
    "\n## Error Output",
    "\n## Goal",
    "\n## Task",
    "\nRequirement:",
    "\nUser request:",
    "\nUser idea:",
    "\nOriginal idea:",
];

/// Splits a prompt into an optional static `system` prefix and a dynamic `user` suffix.
/// When no dynamic marker is found (or the prefix is empty), returns `(None, prompt)`.
pub fn split_system_user_prompt(prompt: &str) -> (Option<&str>, &str) {
    let mut earliest: Option<usize> = None;
    for marker in DYNAMIC_SECTION_MARKERS {
        if let Some(pos) = prompt.find(marker) {
            if earliest.is_none_or(|cur| pos < cur) {
                earliest = Some(pos);
            }
        }
    }
    if let Some(pos) = earliest {
        let sys = prompt[..pos].trim_end();
        let user = prompt[pos + 1..].trim_start();
        if !sys.is_empty() && !user.is_empty() {
            return (Some(sys), user);
        }
    }
    (None, prompt)
}

/// Resolves the effective `reasoning_effort` value for a request.
///
/// Honors `req_thinking` explicitly:
/// - `"off"` / `"none"` -> `None` (field omitted so reasoning tokens are not spent)
/// - `"minimal"` -> `Some("low")`
/// - other explicit values -> forwarded verbatim
/// - `None` or empty -> falls back to `provider_default` (applying the same normalization)
pub fn resolve_reasoning_effort<'a>(
    req_thinking: Option<&'a str>,
    provider_default: &'a str,
) -> Option<&'a str> {
    let normalize = |raw: &'a str| -> Option<&'a str> {
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("none") {
            None
        } else if t.eq_ignore_ascii_case("minimal") {
            Some("low")
        } else {
            Some(t)
        }
    };
    match req_thinking.map(str::trim) {
        Some(t) if !t.is_empty() => normalize(t),
        _ => normalize(provider_default),
    }
}

fn tool_call_label(tc: &Value) -> String {
    let func = tc.get("function").unwrap_or(&Value::Null);
    let name = func.get("name").and_then(Value::as_str).unwrap_or("tool");
    let raw_args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
    if let Ok(args) = serde_json::from_str::<Value>(raw_args) {
        if let Some(detail) = ["path", "command", "pattern"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
        {
            let compact: String = detail.replace('\n', " ").chars().take(60).collect();
            return format!("{name}:{compact}");
        }
    }
    name.to_string()
}

/// Estimates the token count of a message list by summing stringified content
/// and `tool_calls` function-argument characters, then converting via
/// `chars_to_tokens` (chars / 4, rounded up).
pub fn estimate_messages_tokens(messages: &[Value]) -> usize {
    let mut chars = 0usize;
    for msg in messages {
        if let Some(content) = msg.get("content") {
            match content {
                Value::String(text) => chars += text.chars().count(),
                Value::Array(parts) => {
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            chars += text.chars().count();
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                if let Some(args) = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    chars += args.chars().count();
                }
            }
        }
    }
    chars_to_tokens(chars)
}

/// Turn-count trigger: once a step has accumulated at least this many
/// assistant tool-call turns, pruning is enabled even below the token
/// threshold (long-step compaction).
pub const ASSISTANT_TOOL_TURN_PRUNE_THRESHOLD: usize = 12;

/// Returns `true` when pruning old tool results is warranted: the estimated
/// prompt size exceeds 40% of `max_prompt_tokens` (bounded absolute floor of
/// 3000 tokens), or the step has accumulated at least
/// `ASSISTANT_TOOL_TURN_PRUNE_THRESHOLD` assistant tool-call turns. Below
/// both thresholds the message list stays append-only to preserve KV prefix
/// cache hits in short steps.
pub fn should_prune_tool_results_with_turns(
    messages: &[Value],
    max_prompt_tokens: usize,
    assistant_tool_turns: usize,
) -> bool {
    if assistant_tool_turns >= ASSISTANT_TOOL_TURN_PRUNE_THRESHOLD {
        return true;
    }
    let threshold = (max_prompt_tokens * 40 / 100).max(3000);
    estimate_messages_tokens(messages) > threshold
}

/// Backwards-compatible wrapper: pruning decision based on the token
/// threshold only (turn count 0).
pub fn should_prune_tool_results(messages: &[Value], max_prompt_tokens: usize) -> bool {
    should_prune_tool_results_with_turns(messages, max_prompt_tokens, 0)
}

/// Compacts older tool result payloads beyond the rolling window while preserving
/// every OpenAI `tool_call` / `tool_result` pair (`role: "tool"` + `tool_call_id`).
/// Returns the set of `tool_call_id`s whose contents are truncated.
pub fn prune_old_tool_results(
    messages: &mut [Value],
    keep_recent_turns: usize,
    max_chars: usize,
) -> HashSet<String> {
    let assistant_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let is_assistant = m.get("role").and_then(Value::as_str) == Some("assistant");
            let has_calls = m
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if is_assistant && has_calls {
                Some(i)
            } else {
                None
            }
        })
        .collect();

    if assistant_indices.len() <= keep_recent_turns {
        return HashSet::new();
    }

    let cutoff = assistant_indices.len() - keep_recent_turns;
    let mut old_calls: HashMap<String, String> = HashMap::new();
    for &idx in &assistant_indices[..cutoff] {
        if let Some(calls) = messages[idx].get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    old_calls.insert(id.to_string(), tool_call_label(tc));
                }
            }
        }
    }

    let mut pruned_ids = HashSet::new();
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let id = match msg.get("tool_call_id").and_then(Value::as_str) {
            Some(id) if old_calls.contains_key(id) => id.to_string(),
            _ => continue,
        };
        let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
        if content.starts_with("[output truncated:") {
            pruned_ids.insert(id);
            continue;
        }
        // Never hide error strings or existing policy/guardrail stubs: only
        // genuine tool output payloads are compacted into truncation stubs.
        if content.starts_with("ERROR:")
            || content.starts_with("[read_file deduplicated:")
            || content.starts_with("[tool rejected:")
        {
            continue;
        }
        let char_len = content.chars().count();
        if char_len > max_chars {
            let label = &old_calls[&id];
            msg["content"] =
                Value::String(format!("[output truncated: {label}, {char_len} chars]"));
            pruned_ids.insert(id);
        }
    }
    pruned_ids
}

/// Caps `run_cmd` output injected into recent tool messages, keeping a head slice
/// and appending a compact truncation stub (`PERF-V2-02`).
pub fn cap_run_cmd_output(output: &str, max_chars: usize) -> String {
    let char_len = output.chars().count();
    if char_len <= max_chars {
        return output.to_string();
    }
    let head: String = output.chars().take(max_chars).collect();
    format!("{head}\n[output truncated: run_cmd, {char_len} chars]")
}

/// Per-turn chat-completions request body serialized by reference (`PERF-V2-03`),
/// avoiding deep clones of the full `messages`/`tools` vectors on every turn.
#[derive(serde::Serialize)]
struct TurnRequestBody<'a> {
    model: &'a str,
    messages: &'a [Value],
    temperature: f64,
    top_p: f64,
    max_tokens: usize,
    tools: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_prompt: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

/// `stream_options` payload (`include_usage: true`).
#[derive(serde::Serialize)]
struct StreamOptions {
    include_usage: bool,
}

fn normalize_cache_path(path: &str) -> String {
    let trimmed = path.trim();
    trimmed.strip_prefix("./").unwrap_or(trimmed).to_string()
}

type ReadFileCacheKey = (String, Option<u64>, Option<u64>);

struct ReadCacheEntry {
    turn: usize,
    tool_call_id: String,
}

fn read_file_cache_key(args: &Value) -> Option<ReadFileCacheKey> {
    let path = args.get("path").and_then(Value::as_str)?;
    let offset = args.get("offset").and_then(Value::as_u64);
    let limit = args.get("limit").and_then(Value::as_u64);
    Some((normalize_cache_path(path), offset, limit))
}

enum PlannedCall {
    Immediate {
        id: String,
        name: String,
        hint: Option<String>,
        output: String,
        is_err: bool,
    },
    Execute {
        id: String,
        name: String,
        parsed_args: Value,
        hint: Option<String>,
        is_read_only: bool,
        read_key: Option<ReadFileCacheKey>,
    },
}

/// Resolves the effective tool-turn cap from an optional configured value:
/// `None` falls back to [`DEFAULT_MAX_TOOL_TURNS`], and any provided value is
/// clamped to [`MAX_TOOL_TURNS_SAFETY_CAP`].
pub fn resolve_max_tool_turns(cap: Option<usize>) -> usize {
    cap.unwrap_or(DEFAULT_MAX_TOOL_TURNS)
        .min(MAX_TOOL_TURNS_SAFETY_CAP)
}

/// Runner-level streaming negotiation state, cached across steps and turns
/// (`PERF-V2-06`) so a provider that rejects streaming/stream_options does not
/// have to re-probe on every subsequent step.
#[derive(Debug, Default, Clone, Copy)]
pub struct StreamingFlags {
    pub use_streaming: bool,
    pub send_stream_options: bool,
}

impl StreamingFlags {
    fn enabled() -> Self {
        Self {
            use_streaming: true,
            send_stream_options: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NativeOpenAiRunner {
    pub name_label: String,
    pub provider: ProviderConfig,
    pub max_tool_turns: usize,
    pub api_key: Option<String>,
    /// Generic `pre_exec` hook gating command execution (`run_cmd` tool).
    pub pre_exec: HookConfig,
    /// Cached streaming negotiation flags, shared across steps (`PERF-V2-06`).
    pub streaming_flags: Arc<Mutex<StreamingFlags>>,
}

impl NativeOpenAiRunner {
    pub fn new(name_label: impl Into<String>, provider: ProviderConfig) -> Self {
        let api_key = provider
            .api_key_env
            .as_deref()
            .and_then(|k| std::env::var(k).ok())
            .filter(|v| !v.is_empty());
        Self {
            name_label: name_label.into(),
            provider,
            max_tool_turns: DEFAULT_MAX_TOOL_TURNS,
            api_key,
            pre_exec: HookConfig::default(),
            streaming_flags: Arc::new(Mutex::new(StreamingFlags::enabled())),
        }
    }

    /// Overrides the tool-turn cap. The value is clamped to
    /// [`MAX_TOOL_TURNS_SAFETY_CAP`]; `None` restores the default.
    pub fn with_max_turns(mut self, cap: Option<usize>) -> Self {
        self.max_tool_turns = resolve_max_tool_turns(cap);
        self
    }

    pub fn with_pre_exec(mut self, pre_exec: HookConfig) -> Self {
        self.pre_exec = pre_exec;
        self
    }

    /// Persists streaming negotiation results into the runner-level cache.
    fn set_streaming_flags(&self, use_streaming: bool, send_stream_options: bool) {
        let mut flags = self
            .streaming_flags
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        flags.use_streaming = use_streaming;
        flags.send_stream_options = send_stream_options;
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_turn_with_fallback(
        &self,
        client: &reqwest::Client,
        url: &str,
        body: &mut TurnRequestBody<'_>,
        turn_timeout: Option<Duration>,
        events: &mpsc::Sender<RunEvent>,
    ) -> Result<TurnCompletion, FlowError> {
        let mut attempt = 0u32;
        loop {
            // Snapshot the runner-level streaming negotiation state; fallback
            // decisions taken below are written back before retrying.
            let (use_streaming, send_stream_options) = {
                let flags = self
                    .streaming_flags
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                (flags.use_streaming, flags.send_stream_options)
            };
            let start = Instant::now();
            body.stream = use_streaming.then_some(true);
            body.stream_options = (use_streaming && send_stream_options).then_some(StreamOptions {
                include_usage: true,
            });

            let mut req = client.post(url).json(body);
            if use_streaming {
                req = req.header(reqwest::header::ACCEPT, "text/event-stream");
            }
            if let Some(key) = &self.api_key {
                req = req.bearer_auth(key);
            }
            let res = req.send().await;
            match res {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        let content_type = resp
                            .headers()
                            .get(reqwest::header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if content_type.contains("text/event-stream") {
                            return consume_sse_stream_bytes(resp, start, turn_timeout, events)
                                .await;
                        }
                        let raw_text = resp.text().await.map_err(|e| {
                            FlowError::Runner(format!("failed reading provider body: {e}"))
                        })?;
                        let trimmed = raw_text.trim_start();
                        if trimmed.starts_with("data:") || trimmed.starts_with("event:") {
                            return Ok(parse_sse_payload_str(&raw_text, start, events).await);
                        }
                        let val: Value = serde_json::from_str(&raw_text).map_err(|e| {
                            FlowError::Runner(format!("invalid JSON from provider: {e}"))
                        })?;
                        let ttft = Some(start.elapsed().as_millis() as u64);
                        return parse_non_stream_json_turn(&val, ttft);
                    }
                    let txt = resp.text().await.unwrap_or_default();
                    if use_streaming
                        && send_stream_options
                        && error_mentions_stream_options(status, &txt)
                    {
                        // Keep streaming enabled; only drop the stream_options
                        // extension on retry (PERF-V2-06 cache semantics).
                        self.set_streaming_flags(use_streaming, false);
                        continue;
                    }
                    if use_streaming && error_rejects_streaming(status, &txt) {
                        self.set_streaming_flags(false, false);
                        continue;
                    }
                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    if retryable && attempt < 2 {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                        continue;
                    }
                    return Err(FlowError::Runner(format!(
                        "provider HTTP {}: {}",
                        status.as_u16(),
                        txt
                    )));
                }
                Err(e) => {
                    if attempt < 2 {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                        continue;
                    }
                    return Err(FlowError::Runner(format!("provider request failed: {e}")));
                }
            }
        }
    }
}

impl PhaseRunner for NativeOpenAiRunner {
    fn name(&self) -> &str {
        &self.name_label
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            let raw_timeout = self.provider.timeout_sec.max(req.timeout_sec);
            let client = pooled_http_client(raw_timeout)?;
            // `PERF-V2-07`: canonicalize the repo directory once per run so the
            // tool dispatch paths never repeat `fs::canonicalize` syscalls.
            let canonical_repo_dir = std::path::Path::new(&req.repo_dir)
                .canonicalize()
                .unwrap_or_else(|_| req.repo_dir.clone());
            // `PERF-V2-10`: treat the configured timeout as a read-idle bound
            // for streaming (floored so short inter-token gaps are safe), not
            // as a hard wall-clock budget for the whole SSE stream.
            let turn_timeout = (raw_timeout > 0)
                .then_some(Duration::from_secs(raw_timeout).max(SSE_READ_IDLE_FLOOR));

            let url = format!(
                "{}/chat/completions",
                self.provider.base_url.trim_end_matches('/')
            );

            let mut messages = match split_system_user_prompt(&req.prompt) {
                (Some(sys), user) => vec![
                    json!({ "role": "system", "content": sys }),
                    json!({ "role": "user", "content": user }),
                ],
                (None, user) => vec![json!({ "role": "user", "content": user })],
            };
            let tools = filter_tool_definitions(tool_definitions_json(), req.tool_access);
            let mut final_text = String::new();
            let mut read_cache: HashMap<ReadFileCacheKey, ReadCacheEntry> = HashMap::new();
            let read_ledger = ReadLedger::new();
            let mut guardrail_hint_emitted = false;
            // P1a: per-step failed tool-call signature set (tool name + canonical
            // args -> turn of first failure). Local to `run`, so it resets on
            // every new step/session.
            let mut failed_calls: HashMap<String, usize> = HashMap::new();
            let mut repeat_failed_hint_emitted = false;
            // G3: one run-scoped control state, updated through the local emit
            // helper below for every runner-level event.
            let mut control = RunControlState::default();
            async fn emit(
                events: &mpsc::Sender<RunEvent>,
                control: &mut RunControlState,
                ev: RunEvent,
            ) {
                control.on_event(&ev);
                let _ = events.send(ev).await;
            }
            let reasoning_effort =
                resolve_reasoning_effort(req.thinking.as_deref(), &self.provider.reasoning_effort);

            let max_turns = req.max_turns.unwrap_or(self.max_tool_turns);
            for turn in 0..max_turns {
                if turn > 0 {
                    // Prune when the prompt exceeds 40% of the configured
                    // budget (floor 3000 tokens) or the step has accumulated
                    // >= 12 assistant tool-call turns; otherwise keep messages
                    // append-only to preserve KV prefix cache hits.
                    let assistant_tool_turns = messages
                        .iter()
                        .filter(|m| {
                            m.get("role").and_then(Value::as_str) == Some("assistant")
                                && m.get("tool_calls")
                                    .and_then(Value::as_array)
                                    .map(|a| !a.is_empty())
                                    .unwrap_or(false)
                        })
                        .count();
                    if should_prune_tool_results_with_turns(
                        &messages,
                        self.provider.max_prompt_tokens,
                        assistant_tool_turns,
                    ) {
                        let pruned = prune_old_tool_results(
                            &mut messages,
                            KEEP_RECENT_TOOL_TURNS,
                            PRUNE_TOOL_OUTPUT_CHARS,
                        );
                        if !pruned.is_empty() {
                            read_cache.retain(|_, entry| !pruned.contains(&entry.tool_call_id));
                        }
                    }
                }

                emit(&events, &mut control, RunEvent::TurnStart).await;
                // G3: one-shot early diagnostic as an append-only user message
                // (KV-cache friendly), before the turn request is built.
                if let Some(diagnostic) = control.check_early_guardrail(max_turns) {
                    messages.push(json!({ "role": "user", "content": diagnostic }));
                    emit(
                        &events,
                        &mut control,
                        RunEvent::Info(format!("early guardrail: {diagnostic}")),
                    )
                    .await;
                }
                // `PERF-V2-03`: serialize messages/tools by reference instead of
                // deep-cloning the full vectors into a fresh body every turn.
                let mut body = TurnRequestBody {
                    model: &self.provider.model,
                    messages: &messages,
                    temperature: self.provider.temperature,
                    top_p: self.provider.top_p,
                    max_tokens: self.provider.max_tokens,
                    tools: &tools,
                    reasoning_effort,
                    cache_prompt: self.provider.cache_prompt,
                    stream: None,
                    stream_options: None,
                };

                let completion = self
                    .post_turn_with_fallback(&client, &url, &mut body, turn_timeout, &events)
                    .await?;
                if let Some(ttft_ms) = completion.ttft_ms {
                    emit(
                        &events,
                        &mut control,
                        RunEvent::Info(format!("llm_ttft_ms={ttft_ms}")),
                    )
                    .await;
                }
                if let Some(usage) = completion.usage {
                    emit(&events, &mut control, usage).await;
                }
                let finish_reason = completion.finish_reason.as_str();
                let msg = &completion.message;

                if let Some(content) = msg.get("content").and_then(Value::as_str) {
                    if !content.is_empty() {
                        final_text.push_str(content);
                        if !completion.streamed {
                            emit(
                                &events,
                                &mut control,
                                RunEvent::TextDelta(content.to_string()),
                            )
                            .await;
                        }
                    }
                }
                if !completion.streamed {
                    if let Some(rc) = msg.get("reasoning_content").and_then(Value::as_str) {
                        if !rc.is_empty() {
                            emit(&events, &mut control, RunEvent::Thinking).await;
                        }
                    }
                }

                let tool_calls = msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();

                if tool_calls.is_empty() {
                    return Ok(PhaseResult {
                        exit_code: 0,
                        output_text: final_text,
                    });
                }

                messages.push(msg.clone());

                // Pre-validate each tool call (access check, JSON parsing, finish_reason=length).
                let mut planned: Vec<PlannedCall> = Vec::with_capacity(tool_calls.len());
                for tc in &tool_calls {
                    let id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    let func = tc.get("function").unwrap_or(&Value::Null);
                    let name = func
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !tool_allowed(req.tool_access, &name) {
                        let reason = if req.tool_access.is_read_only() {
                            "read-only access"
                        } else {
                            "allowlist"
                        };
                        planned.push(PlannedCall::Immediate {
                            id,
                            name: name.clone(),
                            hint: None,
                            output: format!("ERROR: tool '{name}' is not allowed by {reason}"),
                            is_err: true,
                        });
                        continue;
                    }

                    let raw_args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
                    let parsed_args = if raw_args.trim().is_empty() {
                        if finish_reason == "length" {
                            planned.push(PlannedCall::Immediate {
                                id,
                                name: name.clone(),
                                hint: None,
                                output: format!(
                                    "ERROR: tool '{name}' arguments were truncated (finish_reason=length / max_tokens reached). Re-issue with smaller arguments or split the edit."
                                ),
                                is_err: true,
                            });
                            continue;
                        }
                        json!({})
                    } else {
                        match serde_json::from_str::<Value>(raw_args) {
                            Ok(v) => v,
                            Err(e) => {
                                let output = if finish_reason == "length" {
                                    format!(
                                        "ERROR: tool '{name}' arguments were truncated (finish_reason=length / max_tokens reached): {e}. Re-issue with smaller arguments or split the edit."
                                    )
                                } else {
                                    format!("ERROR: invalid JSON arguments for tool '{name}': {e}")
                                };
                                planned.push(PlannedCall::Immediate {
                                    id,
                                    name,
                                    hint: None,
                                    output,
                                    is_err: true,
                                });
                                continue;
                            }
                        }
                    };

                    if req.tool_access.is_plan_only() && name == "write_file" {
                        let target = parsed_args
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .trim_start_matches("./");
                        if target != "PLAN.md" {
                            planned.push(PlannedCall::Immediate {
                                id,
                                name,
                                hint: Some(target.to_string()),
                                output: format!(
                                    "ERROR: in plan mode write_file is restricted to PLAN.md (attempted '{target}')"
                                ),
                                is_err: true,
                            });
                            continue;
                        }
                    }

                    // Preserve full untruncated command/path hint for verify matching (PERF-11);
                    // read_file/grep hints include pagination/pattern details so distinct calls
                    // are not confused by the circuit breaker.
                    let hint = format_tool_hint(&name, &parsed_args);

                    let is_read_only = read_only_tool_names().contains(&name.as_str());
                    let read_key = if name == "read_file" {
                        read_file_cache_key(&parsed_args)
                    } else {
                        None
                    };

                    planned.push(PlannedCall::Execute {
                        id,
                        name,
                        parsed_args,
                        hint,
                        is_read_only,
                        read_key,
                    });
                }

                // Execute consecutive read-only calls in parallel preserving order;
                // mutating/shell calls run sequentially and flush preceding batches.
                let mut results: Vec<(String, String, bool)> = Vec::with_capacity(planned.len());
                let mut i = 0;
                while i < planned.len() {
                    match &planned[i] {
                        PlannedCall::Immediate {
                            id,
                            name,
                            hint,
                            output,
                            is_err,
                        } => {
                            emit(
                                &events,
                                &mut control,
                                RunEvent::ToolStart {
                                    tool: name.clone(),
                                    hint: hint.clone(),
                                },
                            )
                            .await;
                            emit(
                                &events,
                                &mut control,
                                RunEvent::ToolEnd {
                                    tool: name.clone(),
                                    is_error: *is_err,
                                    message: if *is_err {
                                        format_tool_error_message(output)
                                    } else {
                                        None
                                    },
                                },
                            )
                            .await;
                            results.push((id.clone(), output.clone(), false));
                            i += 1;
                        }
                        PlannedCall::Execute {
                            is_read_only: true, ..
                        } => {
                            let batch_start = i;
                            while i < planned.len() {
                                if matches!(
                                    &planned[i],
                                    PlannedCall::Execute {
                                        is_read_only: true,
                                        ..
                                    }
                                ) {
                                    i += 1;
                                } else {
                                    break;
                                }
                            }
                            let batch = &mut planned[batch_start..i];
                            type BatchOutput =
                                Option<(String, String, bool, Option<ReadFileCacheKey>)>;
                            let mut batch_outputs: Vec<BatchOutput> = vec![None; batch.len()];
                            let mut join_set = JoinSet::new();
                            // `PERF-V2-09`: hoist shared dispatch data out of the
                            // per-call loop; spawned tasks clone cheap `Arc` refs.
                            let repo_dir = Arc::new(canonical_repo_dir.clone());
                            let pre_exec = Arc::new(self.pre_exec.clone());

                            for (offset, call) in batch.iter_mut().enumerate() {
                                let PlannedCall::Execute {
                                    id,
                                    name,
                                    parsed_args,
                                    hint,
                                    read_key,
                                    ..
                                } = call
                                else {
                                    continue;
                                };
                                emit(
                                    &events,
                                    &mut control,
                                    RunEvent::ToolStart {
                                        tool: name.clone(),
                                        hint: hint.clone(),
                                    },
                                )
                                .await;

                                // Deduplicate identical read_file calls within a step when unmodified.
                                if let Some(key) = &*read_key {
                                    if let Some(prev) = read_cache.get(key) {
                                        let range_desc = match (key.1, key.2) {
                                            (Some(off), Some(lim)) => {
                                                format!(" (offset={off}, limit={lim})")
                                            }
                                            (Some(off), None) => format!(" (offset={off})"),
                                            (None, Some(lim)) => format!(" (limit={lim})"),
                                            (None, None) => String::new(),
                                        };
                                        let stub = format!(
                                            "[read_file deduplicated: {}{range_desc} unchanged since turn {}; refer to earlier result]",
                                            key.0,
                                            prev.turn + 1
                                        );
                                        read_ledger.record_duplicate_read();
                                        batch_outputs[offset] =
                                            Some((id.clone(), stub, false, None));
                                        continue;
                                    }
                                }

                                let sig = failed_call_signature(name, parsed_args);
                                // P1a: reject identical failed calls within this step.
                                if let Some(failed_turn) = failed_calls.get(&sig).copied() {
                                    let stub = format!(
                                        "[tool rejected: identical failed call already attempted at turn {}; change arguments or strategy]",
                                        failed_turn + 1
                                    );
                                    if !repeat_failed_hint_emitted {
                                        repeat_failed_hint_emitted = true;
                                        emit(
                                            &events,
                                            &mut control,
                                            RunEvent::Info(format!(
                                                "Repeated failed tool call '{name}'; stop retrying identical arguments and change approach."
                                            )),
                                        )
                                        .await;
                                    }
                                    // ToolEnd is emitted by the shared post-join loop below.
                                    batch_outputs[offset] = Some((id.clone(), stub, true, None));
                                    continue;
                                }

                                let tool_name = name.clone();
                                // `PERF-V2-09`: move the parsed args out instead of
                                // cloning them for the spawned task.
                                let args = std::mem::take(parsed_args);
                                let call_id = id.clone();
                                let rk = read_key.clone();
                                let task_repo = Arc::clone(&repo_dir);
                                let task_pre_exec = Arc::clone(&pre_exec);
                                let task_ledger = read_ledger.clone();
                                join_set.spawn(async move {
                                    let (out, is_err) = match execute_tool_with_ledger(
                                        &task_repo,
                                        &tool_name,
                                        &args,
                                        Some(&task_pre_exec),
                                        Some(&task_ledger),
                                    )
                                    .await
                                    {
                                        Ok(out) => (out, false),
                                        Err(e) => (format!("ERROR: {e}"), true),
                                    };
                                    (offset, call_id, tool_name, out, is_err, rk, sig)
                                });
                            }

                            while let Some(joined) = join_set.join_next().await {
                                match joined {
                                    Ok((offset, call_id, _tool_name, out, is_err, rk, sig)) => {
                                        if is_err {
                                            failed_calls.insert(sig, turn);
                                        }
                                        batch_outputs[offset] = Some((call_id, out, is_err, rk));
                                    }
                                    Err(e) => {
                                        return Err(FlowError::Runner(format!(
                                            "parallel tool task panicked: {e}"
                                        )));
                                    }
                                }
                            }

                            for (offset, item) in batch_outputs.into_iter().enumerate() {
                                let (call_id, out, is_err, rk) = item.expect("batch output filled");
                                let tool_name = match &batch[offset] {
                                    PlannedCall::Execute { name, .. } => name.clone(),
                                    PlannedCall::Immediate { name, .. } => name.clone(),
                                };
                                emit(
                                    &events,
                                    &mut control,
                                    RunEvent::ToolEnd {
                                        tool: tool_name,
                                        is_error: is_err,
                                        message: if is_err {
                                            format_tool_error_message(&out)
                                        } else {
                                            None
                                        },
                                    },
                                )
                                .await;
                                if !is_err {
                                    if let Some(key) = rk {
                                        read_cache.insert(
                                            key,
                                            ReadCacheEntry {
                                                turn,
                                                tool_call_id: call_id.clone(),
                                            },
                                        );
                                    }
                                }
                                results.push((call_id, out, false));
                            }
                        }
                        PlannedCall::Execute {
                            id,
                            name,
                            parsed_args,
                            hint,
                            is_read_only: false,
                            ..
                        } => {
                            emit(
                                &events,
                                &mut control,
                                RunEvent::ToolStart {
                                    tool: name.clone(),
                                    hint: hint.clone(),
                                },
                            )
                            .await;

                            // P1a: reject identical failed calls within this step.
                            let sig = failed_call_signature(name, parsed_args);
                            if let Some(failed_turn) = failed_calls.get(&sig).copied() {
                                let stub = format!(
                                    "[tool rejected: identical failed call already attempted at turn {}; change arguments or strategy]",
                                    failed_turn + 1
                                );
                                if !repeat_failed_hint_emitted {
                                    repeat_failed_hint_emitted = true;
                                    emit(
                                        &events,
                                        &mut control,
                                        RunEvent::Info(format!(
                                            "Repeated failed tool call '{name}'; stop retrying identical arguments and change approach."
                                        )),
                                    )
                                    .await;
                                }
                                emit(
                                    &events,
                                    &mut control,
                                    RunEvent::ToolEnd {
                                        tool: name.clone(),
                                        is_error: true,
                                        message: format_tool_error_message(&stub),
                                    },
                                )
                                .await;
                                results.push((id.clone(), stub, false));
                                i += 1;
                                continue;
                            }

                            let (tool_out, is_err) = match execute_tool_with_ledger(
                                &canonical_repo_dir,
                                name,
                                parsed_args,
                                Some(&self.pre_exec),
                                Some(&read_ledger),
                            )
                            .await
                            {
                                Ok(out) => (out, false),
                                Err(e) => (format!("ERROR: {e}"), true),
                            };
                            if is_err {
                                failed_calls.insert(sig, turn);
                            }

                            // Invalidate read_file cache and ledger in lockstep on
                            // mutating/shell tool calls so post-edit reads see fresh content.
                            if name == "run_cmd" {
                                read_cache.clear();
                                read_ledger.clear();
                            } else if let Some(p) = parsed_args.get("path").and_then(Value::as_str)
                            {
                                let norm = normalize_cache_path(p);
                                read_cache.retain(|(cached_path, _, _), _| cached_path != &norm);
                                if let Ok(canonical) = safe_resolve_path(&canonical_repo_dir, p) {
                                    read_ledger.invalidate(&canonical.display().to_string());
                                }
                            } else {
                                read_cache.clear();
                                read_ledger.clear();
                            }

                            emit(
                                &events,
                                &mut control,
                                RunEvent::ToolEnd {
                                    tool: name.clone(),
                                    is_error: is_err,
                                    message: if is_err {
                                        format_tool_error_message(&tool_out)
                                    } else {
                                        None
                                    },
                                },
                            )
                            .await;

                            results.push((id.clone(), tool_out, name == "run_cmd"));
                            i += 1;
                        }
                    }
                }

                // Emit a single guardrail hint once duplicate reads exceed the cap,
                // without touching stdout or hook protocols.
                if !guardrail_hint_emitted && read_ledger.duplicate_reads() > MAX_DUPLICATE_READS {
                    guardrail_hint_emitted = true;
                    emit(
                        &events,
                        &mut control,
                        RunEvent::Info(
                            "repeated read_file calls detected; stop reading and write findings now"
                                .into(),
                        ),
                    )
                    .await;
                }

                for (call_id, tool_out, is_run_cmd) in results {
                    // `PERF-V2-02`: cap run_cmd output even for kept-recent messages.
                    let content = if is_run_cmd {
                        cap_run_cmd_output(&tool_out, RUN_CMD_RECENT_OUTPUT_CHARS)
                    } else {
                        tool_out
                    };
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": content
                    }));
                }
            }

            // `T2`: when the tool-turn cap is exhausted during a STEP, report
            // it as a structured outcome (with a `MaxTurnsReached` event) so
            // the engine can still run the task's Verify: command. All other
            // phases keep the fail-closed error behavior.
            if req.phase == PhaseKind::Step {
                emit(
                    &events,
                    &mut control,
                    RunEvent::MaxTurnsReached { max_turns },
                )
                .await;
                return Ok(PhaseResult {
                    exit_code: 0,
                    output_text: format!("native runner exceeded max_tool_turns ({max_turns})"),
                });
            }

            Err(FlowError::Runner(format!(
                "native runner exceeded max_tool_turns ({})",
                max_turns
            )))
        })
    }
}

/// Returns the set of read-only tool names for the current native tool set.
fn read_only_tool_names() -> &'static [&'static str] {
    READ_ONLY_TOOL_NAMES
}

/// Returns true when `name` is permitted by the given [`ToolAccess`] contract.
pub fn tool_allowed(access: ToolAccess, name: &str) -> bool {
    match access {
        ToolAccess::Full => true,
        ToolAccess::ReadOnly => read_only_tool_names().contains(&name),
        ToolAccess::PlanOnly => read_only_tool_names().contains(&name) || name == "write_file",
    }
}

/// Filters a tool schema array down to the tool names permitted by [`ToolAccess`].
pub fn filter_tool_definitions(defs: Value, access: ToolAccess) -> Value {
    if matches!(access, ToolAccess::Full) {
        return defs;
    }
    let items = defs.as_array().cloned().unwrap_or_default();
    Value::Array(
        items
            .into_iter()
            .filter(|tool| {
                tool.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(|n| tool_allowed(access, n))
                    .unwrap_or(true)
            })
            .collect(),
    )
}

/// Builds a compact hint for a planned tool call, used by the tool-call loop
/// circuit breaker to distinguish similar calls.
///
/// - `read_file`: includes `offset`/`limit` when present (e.g.
///   `path (offset=101, limit=100)`) so paginated reads of different line
///   ranges are distinct while identical re-reads still match.
/// - `grep`: includes `pattern` alongside `path` (e.g. `pattern @ path`) so
///   different queries on the same directory do not look identical.
/// - All other tools (including `run_cmd`): preserves the full untruncated
///   `command` or `path` hint (newlines replaced by spaces).
pub fn format_tool_hint(name: &str, args: &Value) -> Option<String> {
    match name {
        "read_file" => {
            let path = args.get("path").and_then(Value::as_str)?;
            if path.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if let Some(offset) = args.get("offset").and_then(Value::as_u64) {
                parts.push(format!("offset={offset}"));
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                parts.push(format!("limit={limit}"));
            }
            if parts.is_empty() {
                Some(path.to_string())
            } else {
                Some(format!("{} ({})", path, parts.join(", ")))
            }
        }
        "grep" => {
            let pattern = args.get("pattern").and_then(Value::as_str);
            let path = args.get("path").and_then(Value::as_str);
            match (pattern, path) {
                (Some(p), Some(d)) => Some(format!("{} @ {}", p, d)),
                (Some(p), None) => Some(p.to_string()),
                (None, Some(d)) => Some(d.to_string()),
                (None, None) => None,
            }
        }
        _ => ["command", "path"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .map(|s| s.replace('\n', " "))
            .filter(|s| !s.is_empty()),
    }
}

/// Recursively sorts object keys in place so argument JSON canonicalizes
/// independently of key insertion order.
fn sort_json_keys(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(sort_json_keys),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            *map = entries.into_iter().collect();
        }
        _ => {}
    }
}

/// Builds a bounded canonical signature for a tool call: the tool name plus
/// sorted-JSON arguments (capped at 2048 chars) so the per-step failed-call
/// set is robust to key order and cannot grow unbounded.
pub fn failed_call_signature(name: &str, args: &Value) -> String {
    let mut value = args.clone();
    sort_json_keys(&mut value);
    let canonical = serde_json::to_string(&value).unwrap_or_default();
    let bounded: String = canonical.chars().take(2048).collect();
    format!("{name}\u{1}{bounded}")
}

/// Extracts a short, single-line console message from tool error output:
/// first non-empty line, trimmed, with the `ERROR: ` prefix removed and capped
/// at 160 characters so raw file content or secrets cannot flood the console.
pub fn format_tool_error_message(output: &str) -> Option<String> {
    let first = output.lines().find(|line| !line.trim().is_empty())?;
    let cleaned = first
        .trim()
        .strip_prefix("ERROR:")
        .unwrap_or(first.trim())
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    Some(truncate_display_hint(cleaned, 160).into_owned())
}

#[cfg(test)]
mod native_runner_test {
    use super::*;

    fn runner() -> NativeOpenAiRunner {
        NativeOpenAiRunner::new("test", ProviderConfig::default())
    }

    #[test]
    fn defaults_to_25_turns() {
        assert_eq!(runner().max_tool_turns, 25);
        assert_eq!(resolve_max_tool_turns(None), 25);
    }

    #[test]
    fn clamps_cap_below_safety_max() {
        assert_eq!(resolve_max_tool_turns(Some(10)), 10);
        assert_eq!(resolve_max_tool_turns(Some(25)), 25);
        assert_eq!(runner().with_max_turns(Some(7)).max_tool_turns, 7);
    }

    #[test]
    fn clamps_cap_above_safety_max() {
        assert_eq!(
            resolve_max_tool_turns(Some(usize::MAX)),
            MAX_TOOL_TURNS_SAFETY_CAP
        );
        assert_eq!(
            runner().with_max_turns(Some(usize::MAX)).max_tool_turns,
            MAX_TOOL_TURNS_SAFETY_CAP
        );
    }

    #[test]
    fn full_access_allows_all_tools() {
        assert!(tool_allowed(ToolAccess::Full, "read_file"));
        assert!(tool_allowed(ToolAccess::Full, "write_file"));
        assert!(tool_allowed(ToolAccess::Full, "edit_file"));
        assert!(tool_allowed(ToolAccess::Full, "grep"));
        assert!(tool_allowed(ToolAccess::Full, "find"));
        assert!(tool_allowed(ToolAccess::Full, "run_cmd"));
        assert!(tool_allowed(ToolAccess::Full, "git_status"));
    }

    #[test]
    fn read_only_access_allows_only_readonly_tools() {
        // Read-only tools
        assert!(tool_allowed(ToolAccess::ReadOnly, "read_file"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "list_files"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "grep"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "find"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "git_status"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "git_diff"));

        // Non-read-only tools are rejected
        assert!(!tool_allowed(ToolAccess::ReadOnly, "write_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "edit_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "append_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "run_cmd"));
    }

    #[test]
    fn plan_only_access_allows_readonly_and_write_file_only() {
        assert!(tool_allowed(ToolAccess::PlanOnly, "read_file"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "list_files"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "grep"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "find"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "git_status"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "git_diff"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "write_file"));

        assert!(!tool_allowed(ToolAccess::PlanOnly, "edit_file"));
        assert!(!tool_allowed(ToolAccess::PlanOnly, "append_file"));
        assert!(!tool_allowed(ToolAccess::PlanOnly, "run_cmd"));

        let filtered = filter_tool_definitions(tool_definitions_json(), ToolAccess::PlanOnly);
        assert_eq!(filtered.as_array().unwrap().len(), 7);
    }

    #[test]
    fn filter_tool_definitions_full_access_keeps_all() {
        let defs = tool_definitions_json();
        let filtered = filter_tool_definitions(defs, ToolAccess::Full);
        assert_eq!(filtered.as_array().unwrap().len(), 10);
    }

    #[test]
    fn filter_tool_definitions_read_only_keeps_only_readonly() {
        let defs = tool_definitions_json();
        let filtered = filter_tool_definitions(defs, ToolAccess::ReadOnly);
        let names: Vec<String> = filtered
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(names.len(), 6);
        assert!(names.contains(&"read_file".to_string()));
        assert!(names.contains(&"list_files".to_string()));
        assert!(names.contains(&"grep".to_string()));
        assert!(names.contains(&"find".to_string()));
        assert!(names.contains(&"git_status".to_string()));
        assert!(names.contains(&"git_diff".to_string()));
    }

    #[test]
    fn read_only_set_matches_tool_definitions_subset() {
        let expected = read_only_tool_names();
        assert_eq!(expected.len(), 6);
        assert!(expected.contains(&"read_file"));
        assert!(expected.contains(&"list_files"));
        assert!(expected.contains(&"grep"));
        assert!(expected.contains(&"find"));
        assert!(expected.contains(&"git_status"));
        assert!(expected.contains(&"git_diff"));
    }

    #[test]
    fn streaming_flags_default_enabled_and_updated() {
        let flags = StreamingFlags::enabled();
        assert!(flags.use_streaming && flags.send_stream_options);

        // Runner-level cache persists negotiation results across steps.
        let r = NativeOpenAiRunner::new("test", ProviderConfig::default());
        r.set_streaming_flags(true, false);
        {
            let cached = r.streaming_flags.lock().unwrap_or_else(|e| e.into_inner());
            assert!(cached.use_streaming);
            assert!(!cached.send_stream_options);
        }

        // Cloned runners share the same cache (Arc-shared state).
        let clone = r.clone();
        clone.set_streaming_flags(false, false);
        let cached = r.streaming_flags.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!cached.use_streaming);
    }

    #[test]
    fn failed_call_signature_is_key_order_independent() {
        let a = json!({"path": "src/main.rs", "content": "x"});
        let b = json!({"content": "x", "path": "src/main.rs"});
        assert_eq!(
            failed_call_signature("write_file", &a),
            failed_call_signature("write_file", &b)
        );
        let c = json!({"path": "src/other.rs", "content": "x"});
        assert_ne!(
            failed_call_signature("write_file", &a),
            failed_call_signature("write_file", &c)
        );
        assert_ne!(
            failed_call_signature("edit_file", &a),
            failed_call_signature("write_file", &a)
        );
    }

    #[test]
    fn failed_call_signature_is_length_bounded() {
        let big = json!({"content": "z".repeat(10_000)});
        assert!(failed_call_signature("write_file", &big).chars().count() < 2100);
    }

    #[test]
    fn failed_call_set_resets_per_step() {
        // The failed-call set is local to `run`, so a fresh map allows retries.
        let mut failed: HashMap<String, usize> = HashMap::new();
        let sig = failed_call_signature("write_file", &json!({"path": "a.txt"}));
        failed.insert(sig.clone(), 3);
        assert!(failed.contains_key(&sig));
        failed.clear(); // simulates a new step
        assert!(!failed.contains_key(&sig));
    }

    #[test]
    fn split_prompt_on_active_task_marker() {
        let prompt = "Static rules here.\n\n## Active Task\nFix bug X.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static rules here."));
        assert_eq!(user, "## Active Task\nFix bug X.");
    }

    #[test]
    fn split_prompt_on_new_dynamic_markers() {
        let prompt = "Static rules here.\nRequirement: implement T1.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static rules here."));
        assert_eq!(user, "Requirement: implement T1.");

        let prompt = "Static rules here.\nUser request: add a flag.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static rules here."));
        assert_eq!(user, "User request: add a flag.");

        let prompt = "Static rules here.\nUser idea: a small CLI.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static rules here."));
        assert_eq!(user, "User idea: a small CLI.");

        let prompt =
            "Static rules here.\nOriginal idea:\n$IDEA\n\nContext and questions:\n$QUESTIONS";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static rules here."));
        assert_eq!(
            user,
            "Original idea:\n$IDEA\n\nContext and questions:\n$QUESTIONS"
        );

        // Craft's real prompt keeps static rules in the system prefix and all
        // dynamic blocks in the user suffix for prefix/KV cache reuse.
        let craft = include_str!("../../prompts/craft_synthesize.md");
        let (sys, user) = split_system_user_prompt(craft);
        let sys = sys.expect("craft prompt must have a static system prefix");
        assert!(sys.contains("Strict output rules:"));
        assert!(sys.contains("200–600 characters"));
        assert!(sys.contains("never re-read files already read in phase 1"));
        assert!(user.starts_with("Original idea:\n$IDEA"));
        assert!(user.contains("Context and questions:\n$QUESTIONS"));
        assert!(user.contains("User answers:\n$ANSWERS"));
        assert!(
            craft.find("Strict output rules:").unwrap() < craft.find("Original idea:").unwrap()
        );
    }

    #[test]
    fn split_prompt_on_error_output_marker() {
        let prompt = "Static repair rules.\n\n## Error Output\n```\nerror: failed\n```\n";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static repair rules."));
        assert_eq!(user, "## Error Output\n```\nerror: failed\n```\n");
    }

    #[test]
    fn split_prompt_earliest_marker_wins() {
        let prompt = "Static.\nRequirement: r.\n\n## Active Task\nt.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, Some("Static."));
        assert_eq!(user, "Requirement: r.\n\n## Active Task\nt.");
    }

    #[test]
    fn split_prompt_without_markers_returns_whole_prompt() {
        let prompt = "Just a plain prompt with no dynamic sections.";
        let (sys, user) = split_system_user_prompt(prompt);
        assert_eq!(sys, None);
        assert_eq!(user, prompt);
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn parses_usage_with_cached_and_reasoning_details() {
        let resp = json!({
            "usage": {
                "prompt_tokens": 23474,
                "completion_tokens": 1203,
                "prompt_tokens_details": {"cached_tokens": 512},
                "completion_tokens_details": {"reasoning_tokens": 857}
            }
        });
        assert_eq!(
            OpenAiUsageAdapter.parse_usage_json(&resp),
            Some(RunEvent::Usage {
                prompt_tokens: 23474,
                cached_tokens: 512,
                completion_tokens: 1203,
                reasoning_tokens: 857
            })
        );
    }

    #[test]
    fn tolerates_missing_or_empty_usage() {
        assert_eq!(OpenAiUsageAdapter.parse_usage_json(&json!({})), None);
        assert_eq!(
            OpenAiUsageAdapter
                .parse_usage_json(&json!({"usage": {"prompt_tokens": 10, "completion_tokens": 2}})),
            Some(RunEvent::Usage {
                prompt_tokens: 10,
                cached_tokens: 0,
                completion_tokens: 2,
                reasoning_tokens: 0
            })
        );
        assert_eq!(
            OpenAiUsageAdapter.parse_usage_json(&json!({"usage": {}})),
            None
        );
    }

    #[test]
    fn estimate_messages_tokens_empty_is_zero() {
        assert_eq!(estimate_messages_tokens(&[]), 0);
    }

    #[test]
    fn estimate_messages_tokens_counts_content_and_tool_call_args() {
        let messages = vec![
            json!({"role": "user", "content": "a".repeat(40)}),
            json!({
                "role": "assistant",
                "content": "b".repeat(20),
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "run_cmd", "arguments": "c".repeat(40)}
                }]
            }),
        ];
        // 40 + 20 + 40 = 100 chars -> 25 tokens.
        assert_eq!(estimate_messages_tokens(&messages), 25);
    }

    #[test]
    fn should_prune_respects_threshold_and_floor() {
        // Floor of 3000 tokens: even a large max_prompt_tokens keeps the floor.
        let small = vec![json!({"role": "user", "content": "x".repeat(100)})];
        assert!(!should_prune_tool_results(&small, 1_000_000));

        // Below 40% of budget (and below the 3000-token floor) -> no prune.
        // 10_000 tokens budget -> threshold max(4000, 3000) = 4000 tokens
        // -> 16_000 chars; 12_000 chars = 3000 tokens stays below.
        let below = vec![json!({"role": "user", "content": "x".repeat(12_000)})];
        assert!(!should_prune_tool_results(&below, 10_000));

        // Above 40% of budget -> prune.
        let above = vec![json!({"role": "user", "content": "x".repeat(20_000)})];
        assert!(should_prune_tool_results(&above, 10_000));

        // Floor respected: 1000-token budget -> threshold max(400, 3000) = 3000
        // tokens -> 12_000 chars.
        let floor_below = vec![json!({"role": "user", "content": "x".repeat(12_000)})];
        assert!(!should_prune_tool_results(&floor_below, 1_000));
        let floor_above = vec![json!({"role": "user", "content": "x".repeat(20_000)})];
        assert!(should_prune_tool_results(&floor_above, 1_000));
    }

    #[test]
    fn should_prune_turn_count_trigger_enables_pruning_below_token_threshold() {
        // 15 assistant tool-call turns with modest outputs: well under the
        // 40% token threshold, but the turn-count rule must trigger pruning.
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        for i in 0..15 {
            messages.push(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{i}"),
                    "type": "function",
                    "function": {"name": "run_cmd", "arguments": "{\"cmd\": \"ls\"}"}
                }]
            }));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": "file_a.txt\nfile_b.txt"
            }));
        }
        // Sanity: below the token threshold (10_000-token budget -> 4000
        // tokens -> 16_000 chars).
        assert!(estimate_messages_tokens(&messages) < 4000);
        assert!(!should_prune_tool_results(&messages, 10_000));
        assert!(should_prune_tool_results_with_turns(&messages, 10_000, 15));

        // Exactly at the threshold boundary: 11 turns -> no trigger.
        assert!(!should_prune_tool_results_with_turns(&messages, 10_000, 11));
        assert!(should_prune_tool_results_with_turns(&messages, 10_000, 12));

        // Every tool_call / tool_result pair stays balanced after pruning.
        let mut pruned = messages.clone();
        let ids =
            prune_old_tool_results(&mut pruned, KEEP_RECENT_TOOL_TURNS, PRUNE_TOOL_OUTPUT_CHARS);
        let call_ids: HashSet<String> = pruned
            .iter()
            .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
            .flatten()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        let result_ids: HashSet<String> = pruned
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
            .filter_map(|m| m.get("tool_call_id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        assert_eq!(call_ids, result_ids);
        assert!(
            ids.is_empty(),
            "modest outputs are under max_chars, nothing to truncate"
        );
    }

    #[test]
    fn prune_leaves_short_steps_byte_identical_for_cache_hits() {
        // Short step: 5 assistant tool-call turns (< 12) with low token usage.
        // Even oversized individual outputs must stay untouched so the KV
        // prefix cache is preserved (messages remain byte-identical).
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        for i in 0..5 {
            messages.push(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{i}"),
                    "type": "function",
                    "function": {"name": "read_file", "arguments": format!("{{\"path\": \"f{i}.txt\"}}")}
                }]
            }));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": "x".repeat(PRUNE_TOOL_OUTPUT_CHARS * 2)
            }));
        }
        let before = messages.clone();
        let ids = prune_old_tool_results(
            &mut messages,
            KEEP_RECENT_TOOL_TURNS,
            PRUNE_TOOL_OUTPUT_CHARS,
        );
        assert!(ids.is_empty(), "short step must not truncate anything");
        assert_eq!(messages, before, "short step messages must stay untouched");
        assert!(
            !should_prune_tool_results_with_turns(&messages, 10_000, 5),
            "short step stays below both prune triggers"
        );
    }

    #[test]
    fn prune_truncates_oversized_non_run_cmd_outputs_but_never_errors() {
        // 10 turns with keep_recent_turns = 6 -> cutoff = 4, so the first
        // four tool results are eligible for truncation.
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        let names = ["read_file", "run_cmd", "read_file", "run_cmd"];
        for i in 0..10 {
            let name = names.get(i).copied().unwrap_or("read_file");
            messages.push(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{i}"),
                    "type": "function",
                    "function": {"name": name, "arguments": "{\"path\": \"a.txt\", \"command\": \"ls\"}"}
                }]
            }));
            let content = if i == 1 {
                // Old ERROR payload: must never be hidden by truncation.
                format!("ERROR: {}", "boom ".repeat(300))
            } else {
                "y".repeat(PRUNE_TOOL_OUTPUT_CHARS * 3)
            };
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": content
            }));
        }
        let ids = prune_old_tool_results(
            &mut messages,
            KEEP_RECENT_TOOL_TURNS,
            PRUNE_TOOL_OUTPUT_CHARS,
        );

        let content_of = |id: &str| {
            messages
                .iter()
                .find(|m| m.get("tool_call_id").and_then(Value::as_str) == Some(id))
                .and_then(|m| m.get("content").and_then(Value::as_str))
                .unwrap_or("")
                .to_string()
        };

        // Oversized non-run_cmd outputs (read_file) are truncated with a stub.
        assert!(ids.contains("call_0") && ids.contains("call_2"));
        assert!(content_of("call_0").starts_with("[output truncated: read_file:a.txt, "));
        assert!(content_of("call_2").starts_with("[output truncated: read_file:a.txt, "));
        // Oversized run_cmd outputs are truncated too.
        assert!(ids.contains("call_3"));
        assert!(content_of("call_3").starts_with("[output truncated: run_cmd:a.txt, "));
        // ERROR content is never truncated, even when old.
        assert!(!ids.contains("call_1"));
        assert!(content_of("call_1").starts_with("ERROR: "));
        // Recent window (last 6 turns) stays untouched.
        for i in 4..10 {
            assert!(!ids.contains(&format!("call_{i}")));
        }
        // Every tool_call / tool_result pair remains balanced after pruning.
        let call_ids: HashSet<String> = messages
            .iter()
            .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
            .flatten()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        let result_ids: HashSet<String> = messages
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
            .filter_map(|m| m.get("tool_call_id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        assert_eq!(call_ids, result_ids);
    }

    #[test]
    fn format_tool_hint_read_file_pagination_is_distinct() {
        let a = format_tool_hint(
            "read_file",
            &json!({"path": "src/main.rs", "offset": 101, "limit": 100}),
        );
        let b = format_tool_hint(
            "read_file",
            &json!({"path": "src/main.rs", "offset": 201, "limit": 100}),
        );
        assert_eq!(a.as_deref(), Some("src/main.rs (offset=101, limit=100)"));
        assert_eq!(b.as_deref(), Some("src/main.rs (offset=201, limit=100)"));
        assert_ne!(a, b);
    }

    #[test]
    fn format_tool_hint_read_file_identical_reads_match() {
        let args = json!({"path": "src/main.rs", "offset": 101, "limit": 100});
        let a = format_tool_hint("read_file", &args);
        let b = format_tool_hint("read_file", &args);
        assert_eq!(a, b);
        assert_eq!(a.as_deref(), Some("src/main.rs (offset=101, limit=100)"));
    }

    #[test]
    fn format_tool_hint_read_file_partial_pagination() {
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs", "offset": 101})).as_deref(),
            Some("p.rs (offset=101)")
        );
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs", "limit": 100})).as_deref(),
            Some("p.rs (limit=100)")
        );
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs"})).as_deref(),
            Some("p.rs")
        );
    }

    #[test]
    fn format_tool_hint_grep_distinguishes_patterns() {
        let a = format_tool_hint("grep", &json!({"pattern": "foo", "path": "src"}));
        let b = format_tool_hint("grep", &json!({"pattern": "bar", "path": "src"}));
        assert_eq!(a.as_deref(), Some("foo @ src"));
        assert_eq!(b.as_deref(), Some("bar @ src"));
        assert_ne!(a, b);
        assert_eq!(
            format_tool_hint("grep", &json!({"pattern": "only"})).as_deref(),
            Some("only")
        );
    }

    #[test]
    fn format_tool_hint_run_cmd_preserves_full_command() {
        let hint = format_tool_hint("run_cmd", &json!({"command": "cargo test\n cargo check"}));
        assert_eq!(hint.as_deref(), Some("cargo test  cargo check"));
        assert_eq!(
            format_tool_hint("write_file", &json!({"path": "a/b.md"})).as_deref(),
            Some("a/b.md")
        );
        assert_eq!(format_tool_hint("run_cmd", &json!({})), None);
    }

    #[test]
    fn formats_first_line_of_tool_error_output() {
        assert_eq!(
            format_tool_error_message(
                "ERROR: invalid JSON arguments for tool 'write_file': bad\nmore details"
            ),
            Some("invalid JSON arguments for tool 'write_file': bad".into())
        );
        assert_eq!(
            format_tool_error_message("\n   \nERROR:   boom \n"),
            Some("boom".into())
        );
        assert_eq!(format_tool_error_message("ERROR:"), None);
        assert_eq!(format_tool_error_message(""), None);
        let long = format!("ERROR: {}", "x".repeat(300));
        let short = format_tool_error_message(&long).expect("message");
        assert_eq!(short.chars().count(), 160);
        assert!(short.ends_with("..."));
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
