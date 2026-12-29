use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::config::{HookConfig, ProviderConfig};
use crate::engine::state::RunControlState;
use crate::error::FlowError;
pub use crate::runners::budget::{
    cap_run_cmd_output, estimate_messages_tokens, prune_old_tool_results, resolve_max_tool_turns,
    should_prune_tool_results, should_prune_tool_results_with_turns, warm_session_reset_threshold,
    DEFAULT_MAX_TOOL_TURNS, KEEP_RECENT_TOOL_TURNS, MAX_TOOL_TURNS_SAFETY_CAP,
    PRUNE_TOOL_OUTPUT_CHARS, RUN_CMD_RECENT_OUTPUT_CHARS,
};
pub(crate) use crate::runners::sse::{
    consume_sse_stream_bytes, error_mentions_stream_options, error_rejects_streaming,
    parse_non_stream_json_turn, parse_sse_payload_str, TurnCompletion, SSE_READ_IDLE_FLOOR,
};
pub use crate::runners::sse::{
    detect_repetition_loop, REPETITION_GUARD_MAX_REPEATS, REPETITION_GUARD_MIN_CHARS,
};
pub(crate) use crate::runners::tool_policy::read_only_tool_names;
pub use crate::runners::tool_policy::{
    failed_call_signature, filter_tool_definitions, format_tool_error_message, format_tool_hint,
    tool_allowed,
};
use crate::runners::tools::{
    execute_tool_with_ledger, safe_resolve_path, tool_definitions_json, ReadLedger,
    MAX_DUPLICATE_READS,
};
use crate::runners::{BoxFuture, PhaseKind, PhaseRequest, PhaseResult, PhaseRunner, RunEvent};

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

/// Extracts the task-specific continuation turn for a warm cross-step session
/// (ADR 024): strips only the repeated static `step.md` prefix while retaining
/// pre-loaded `## File:` blocks and dynamic sections (`## PROGRESS.md`,
/// `## Active Task`, etc.) so the next step gets fresh files without mutating
/// the earlier KV prefix.
pub fn warm_continuation_user_prompt(prompt: &str) -> &str {
    let mut earliest: Option<usize> = prompt.find("\n## File:");
    for marker in DYNAMIC_SECTION_MARKERS {
        if let Some(pos) = prompt.find(marker) {
            if earliest.is_none_or(|cur| pos < cur) {
                earliest = Some(pos);
            }
        }
    }
    if let Some(pos) = earliest {
        let tail = prompt[pos + 1..].trim_start();
        if !tail.is_empty() {
            return tail;
        }
    }
    prompt
}

/// Parses repo-relative paths of complete `## File: <path> (complete, ...)`
/// blocks packed into a prompt so warm continuations avoid re-injecting them.
pub fn extract_complete_preloaded_files(prompt: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for line in prompt.lines() {
        if let Some(rest) = line.strip_prefix("## File: ") {
            if let Some((path, meta)) = rest.split_once(" (") {
                if meta.starts_with("complete,") {
                    out.insert(normalize_cache_path(path));
                }
            }
        }
    }
    out
}

/// Builds the warm continuation user turn, replacing any `## File: <path>`
/// block already present in `known_files` with a one-line pointer to avoid
/// redundant cold prefill tokens across steps.
pub fn warm_continuation_user_prompt_dedup(prompt: &str, known_files: &HashSet<String>) -> String {
    let tail = warm_continuation_user_prompt(prompt);
    if known_files.is_empty() || !tail.contains("## File: ") {
        return tail.to_string();
    }
    let mut result = String::with_capacity(tail.len());
    let mut skipping_file_section = false;
    for line in tail.split_inclusive('\n') {
        if line.starts_with("## ") {
            if let Some(rest) = line.strip_prefix("## File: ") {
                if let Some((path, _)) = rest.split_once(" (") {
                    let norm = normalize_cache_path(path);
                    if known_files.contains(&norm) {
                        result.push_str(&format!(
                            "## File: {path} (already in warm session above — do not re-read unless modified externally)\n\n"
                        ));
                        skipping_file_section = true;
                        continue;
                    }
                }
            }
            skipping_file_section = false;
        }
        if !skipping_file_section {
            result.push_str(line);
        }
    }
    result.trim_end().to_string()
}

/// Resolves the effective `reasoning_effort` value for a request.
///
/// Honors `req_thinking` explicitly:
/// - `"off"` / `"none"` -> `Some("none")` (sent explicitly so servers whose
///   default is `low`/`high`, such as Strata/llama.cpp/OpenAI, actually disable
///   reasoning instead of falling back to their server default)
/// - `"minimal"` -> `Some("low")`
/// - other explicit values -> forwarded verbatim
/// - `None` or empty -> falls back to `provider_default` (empty string omits the field)
pub fn resolve_reasoning_effort<'a>(
    req_thinking: Option<&'a str>,
    provider_default: &'a str,
) -> Option<&'a str> {
    let normalize = |raw: &'a str| -> Option<&'a str> {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else if t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("none") {
            Some("none")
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

/// Retained warm cross-step session state (ADR 024): keeps messages,
/// server-reported `prompt_tokens` for accurate reset-ceiling checks, and the
/// set of files already fresh in the KV-cached thread.
#[derive(Debug, Default, Clone)]
pub struct WarmSessionState {
    pub messages: Vec<Value>,
    pub last_prompt_tokens: Option<usize>,
    pub known_files: HashSet<String>,
}

impl WarmSessionState {
    pub fn clear(&mut self) {
        self.messages.clear();
        self.last_prompt_tokens = None;
        self.known_files.clear();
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
    /// Whether consecutive `Step` executions reuse a warm conversation thread
    /// to preserve KV prefix cache hits (ADR 024).
    pub warm_session: bool,
    /// Retained conversation state for warm step continuity.
    pub warm_state: Arc<Mutex<WarmSessionState>>,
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
            warm_session: false,
            warm_state: Arc::new(Mutex::new(WarmSessionState::default())),
        }
    }

    pub fn with_warm_session(mut self, enabled: bool) -> Self {
        self.warm_session = enabled;
        self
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

    fn reset_session(&self) {
        if let Ok(mut guard) = self.warm_state.lock() {
            guard.clear();
        }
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

            let mut warm_status_info: Option<String> = None;
            let mut known_files = extract_complete_preloaded_files(&req.prompt);
            let mut last_prompt_tokens: Option<usize> = None;
            let mut messages = if self.warm_session && req.phase == PhaseKind::Step {
                let retained = self
                    .warm_state
                    .lock()
                    .ok()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                if !retained.messages.is_empty() {
                    let (used_tokens, exact_label) = match retained.last_prompt_tokens {
                        Some(real) if real > 0 => (real, ""),
                        _ => (estimate_messages_tokens(&retained.messages), "~"),
                    };
                    let ceiling = warm_session_reset_threshold(self.provider.max_prompt_tokens);
                    if used_tokens <= ceiling {
                        let mut thread = retained.messages;
                        let continuation =
                            warm_continuation_user_prompt_dedup(&req.prompt, &retained.known_files);
                        let skipped_count = known_files
                            .iter()
                            .filter(|f| retained.known_files.contains(*f))
                            .count();
                        known_files.extend(retained.known_files);
                        last_prompt_tokens = retained.last_prompt_tokens;
                        thread.push(json!({ "role": "user", "content": continuation }));
                        let dedup_note = if skipped_count > 0 {
                            format!(", deduped {skipped_count} file(s)")
                        } else {
                            String::new()
                        };
                        warm_status_info = Some(format!(
                            "warm session: continuing KV thread ({exact_label}{:.1}k / {:.1}k tokens{dedup_note})",
                            used_tokens as f64 / 1000.0,
                            ceiling as f64 / 1000.0
                        ));
                        thread
                    } else {
                        warm_status_info = Some(format!(
                            "warm session: reset to fresh thread ({exact_label}{:.1}k > {:.1}k ceiling)",
                            used_tokens as f64 / 1000.0,
                            ceiling as f64 / 1000.0
                        ));
                        match split_system_user_prompt(&req.prompt) {
                            (Some(sys), user) => vec![
                                json!({ "role": "system", "content": sys }),
                                json!({ "role": "user", "content": user }),
                            ],
                            (None, user) => vec![json!({ "role": "user", "content": user })],
                        }
                    }
                } else {
                    match split_system_user_prompt(&req.prompt) {
                        (Some(sys), user) => vec![
                            json!({ "role": "system", "content": sys }),
                            json!({ "role": "user", "content": user }),
                        ],
                        (None, user) => vec![json!({ "role": "user", "content": user })],
                    }
                }
            } else {
                match split_system_user_prompt(&req.prompt) {
                    (Some(sys), user) => vec![
                        json!({ "role": "system", "content": sys }),
                        json!({ "role": "user", "content": user }),
                    ],
                    (None, user) => vec![json!({ "role": "user", "content": user })],
                }
            };
            if let Some(info) = warm_status_info {
                let _ = events.send(RunEvent::Info(info)).await;
            }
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
                    if let RunEvent::Usage { prompt_tokens, .. } = &usage {
                        if *prompt_tokens > 0 {
                            last_prompt_tokens = Some(*prompt_tokens as usize);
                        }
                    }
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
                    if self.warm_session && req.phase == PhaseKind::Step {
                        messages.push(msg.clone());
                        if let Ok(mut guard) = self.warm_state.lock() {
                            guard.messages = messages;
                            guard.last_prompt_tokens = last_prompt_tokens;
                            guard.known_files = known_files;
                        }
                    }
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
                let mut plan_md_written = false;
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
                                // Shell commands may mutate files outside tool visibility;
                                // clear warm known_files so next step reloads fresh files.
                                known_files.clear();
                            } else if let Some(p) = parsed_args.get("path").and_then(Value::as_str)
                            {
                                let norm = normalize_cache_path(p);
                                read_cache.retain(|(cached_path, _, _), _| cached_path != &norm);
                                if let Ok(canonical) = safe_resolve_path(&canonical_repo_dir, p) {
                                    read_ledger.invalidate(&canonical.display().to_string());
                                }
                                if !is_err && matches!(name.as_str(), "edit_file" | "write_file") {
                                    if req.phase == PhaseKind::Plan
                                        && req.tool_access.is_plan_only()
                                        && norm == "PLAN.md"
                                    {
                                        plan_md_written = true;
                                    }
                                    known_files.insert(norm);
                                }
                            } else {
                                read_cache.clear();
                                read_ledger.clear();
                                known_files.clear();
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

                // In PLAN mode, once PLAN.md has been written cleanly, stop
                // immediately instead of burning an extra closing LLM turn
                // (and risking post-write compaction re-prefill).
                if plan_md_written {
                    return Ok(PhaseResult {
                        exit_code: 0,
                        output_text: final_text,
                    });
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
                self.reset_session();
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
    use crate::runners::usage::{OpenAiUsageAdapter, UsageAdapter};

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
    fn step_session_mode_resolves_hardware_adaptively() {
        use crate::config::StepSessionMode;

        assert!(!StepSessionMode::Fresh.resolve_warm(Some(524_288), true));
        assert!(StepSessionMode::Warm.resolve_warm(Some(32_768), false));
        assert!(!StepSessionMode::Auto.resolve_warm(Some(65_536), true));
        assert!(!StepSessionMode::Auto.resolve_warm(Some(524_288), false));
        assert!(StepSessionMode::Auto.resolve_warm(Some(131_072), true));
        assert!(StepSessionMode::Auto.resolve_warm(Some(524_288), true));
    }

    #[test]
    fn warm_continuation_prompt_strips_static_step_prefix_and_keeps_files() {
        let prompt = "Execute ONLY the current task.\n\n## File: src/a.rs (complete)\n```rs\nfn a() {}\n```\n\n## PROGRESS.md (recent)\nok\n\n## Active Task\n- [ ] T2";
        let cont = warm_continuation_user_prompt(prompt);
        assert!(cont.starts_with("## File: src/a.rs"));
        assert!(cont.contains("## Active Task"));
        assert!(!cont.contains("Execute ONLY the current task."));
    }

    #[test]
    fn warm_session_reset_threshold_and_reset_clears_state() {
        assert_eq!(warm_session_reset_threshold(65_000), 32_500);
        assert_eq!(warm_session_reset_threshold(10_000), 12_000);

        let r = NativeOpenAiRunner::new("test", ProviderConfig::default()).with_warm_session(true);
        {
            let mut st = r.warm_state.lock().unwrap();
            st.messages.push(json!({"role": "user", "content": "hi"}));
            st.last_prompt_tokens = Some(42_100);
            st.known_files.insert("src/a.rs".to_string());
        }
        assert_eq!(r.warm_state.lock().unwrap().messages.len(), 1);
        r.reset_session();
        let st = r.warm_state.lock().unwrap();
        assert!(st.messages.is_empty());
        assert_eq!(st.last_prompt_tokens, None);
        assert!(st.known_files.is_empty());
    }

    #[test]
    fn warm_continuation_dedups_known_files_and_keeps_new_files() {
        let step1 = "Execute ONLY the current task.\n\n## File: src/a.rs (complete, 10 lines — do not re-read)\n```rs\nfn a() {}\n```\n\n## Active Task\n- [ ] T1";
        let known = extract_complete_preloaded_files(step1);
        assert!(known.contains("src/a.rs"));

        let step2 = "Execute ONLY the current task.\n\n## File: src/a.rs (complete, 10 lines — do not re-read)\n```rs\nfn a() {}\n```\n\n## File: src/b.rs (complete, 5 lines — do not re-read)\n```rs\nfn b() {}\n```\n\n## Active Task\n- [ ] T2";
        let cont = warm_continuation_user_prompt_dedup(step2, &known);
        assert!(cont.contains("## File: src/a.rs (already in warm session above"));
        assert!(!cont.contains("fn a() {}"));
        assert!(cont.contains("## File: src/b.rs (complete, 5 lines"));
        assert!(cont.contains("fn b() {}"));
        assert!(cont.contains("## Active Task\n- [ ] T2"));
    }
}
