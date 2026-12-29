use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::HookConfig;
use crate::error::FlowError;
use crate::hooks::{run_hook_with_context, HookContext};

/// Maximum number of suppressed duplicate `read_file` calls per agent session.
/// Exceeding this limit returns a terminal diagnostic telling the model to stop
/// reading and produce its findings.
pub const MAX_DUPLICATE_READS: usize = 3;

/// Already-read inclusive line ranges per canonical file path.
type ReadRanges = HashMap<String, Vec<(usize, usize)>>;

/// Session-scoped ledger of line ranges already returned by `read_file`, keyed
/// by canonical path, plus the count of suppressed duplicate reads.
#[derive(Clone, Default)]
pub struct ReadLedger {
    ranges: Arc<Mutex<ReadRanges>>,
    duplicate_reads: Arc<AtomicUsize>,
}

impl ReadLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn duplicate_reads(&self) -> usize {
        self.duplicate_reads.load(Ordering::Relaxed)
    }

    /// Record a suppressed duplicate read and return the updated per-session count.
    pub fn record_duplicate_read(&self) -> usize {
        self.duplicate_reads.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Drop recorded ranges for a canonical path after the file is modified.
    pub fn invalidate(&self, canonical_path: &str) {
        let mut guard = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(canonical_path);
    }

    /// Drop all recorded ranges (e.g. after a shell command may have modified files).
    /// The per-session duplicate counter is kept monotonic so the guardrail cannot
    /// be reset by interleaving `run_cmd`.
    pub fn clear(&self) {
        let mut guard = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }
}

/// Sort and merge overlapping (but not merely adjacent) inclusive line ranges.
fn merge_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

fn format_ranges(ranges: &[(usize, usize)]) -> String {
    ranges
        .iter()
        .map(|(start, end)| format!("{start}-{end}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Detect a redundant read: >50% of the requested lines already returned for
/// this path, or a restart at line 1 after higher offsets were already read.
fn is_duplicate_read(ranges: &[(usize, usize)], offset: usize, end_line: usize) -> bool {
    let requested = end_line.saturating_sub(offset).saturating_add(1);
    let mut overlap = 0usize;
    for &(start, end) in ranges {
        let lo = offset.max(start);
        let hi = end_line.min(end);
        if lo <= hi {
            overlap += hi - lo + 1;
        }
    }
    let restart_at_one = offset == 1 && ranges.iter().any(|&(start, _)| start > 1);
    restart_at_one || overlap.saturating_mul(2) > requested
}

/// Return the native tool schemas in a deterministic, stable order.
///
/// Tool schemas are part of the deterministic static prefix sent to the LLM:
/// they never change between runs, so keeping them byte-identical and at a
/// fixed position in the request maximizes KV/prompt cache hits. Do not
/// reorder or make these definitions dynamic (e.g. timestamped or
/// state-dependent) without breaking caching.
///
/// The schema JSON is constructed lazily once via [`OnceLock`].
pub fn tool_definitions_json() -> Value {
    static SCHEMAS: OnceLock<Value> = OnceLock::new();
    SCHEMAS
        .get_or_init(|| {
            json!([
                {
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "description": "Read a file inside the repository with total line count (optionally bounded by 1-based offset, limit, and max_chars)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "offset": { "type": "integer", "description": "1-based starting line number" },
                                "limit": { "type": "integer", "description": "Maximum number of lines to return" },
                                "max_chars": { "type": "integer" }
                            },
                            "required": ["path"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "description": "Write full content to a file inside the repository (prefer edit_file for targeted changes)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "content": { "type": "string" }
                            },
                            "required": ["path", "content"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "edit_file",
                        "description": "Replace an exact, unique text block inside a file in the repository (prefer over write_file for targeted edits)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "old_text": { "type": "string" },
                                "new_text": { "type": "string" }
                            },
                            "required": ["path", "old_text", "new_text"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "append_file",
                        "description": "Append content to a file inside the repository (e.g. PROGRESS.md)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "content": { "type": "string" }
                            },
                            "required": ["path", "content"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "list_files",
                        "description": "List files in a directory inside the repository",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" }
                            }
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "grep",
                        "description": "Search file contents in the repository for a pattern (skips .git, target, node_modules, and binary files; bounded output)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "pattern": { "type": "string" },
                                "path": { "type": "string" },
                                "max_results": { "type": "integer" },
                                "case_insensitive": { "type": "boolean" }
                            },
                            "required": ["pattern"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "find",
                        "description": "Find files by name or path substring inside the repository (skips .git, target, node_modules; bounded output)",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": { "type": "string" },
                                "path": { "type": "string" },
                                "max_results": { "type": "integer" }
                            },
                            "required": ["query"]
                        }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "git_status",
                        "description": "Run git status --short in the repository",
                        "parameters": { "type": "object", "properties": {} }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "git_diff",
                        "description": "Run git diff --stat in the repository",
                        "parameters": { "type": "object", "properties": {} }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "run_cmd",
                        "description": "Run a shell command inside the repository",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string" }
                            },
                            "required": ["command"]
                        }
                    }
                }
            ])
        })
        .clone()
}

pub fn safe_resolve_path(repo_dir: &Path, rel: &str) -> Result<PathBuf, FlowError> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(FlowError::PolicyDenied(format!(
            "absolute path rejected: {rel}"
        )));
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(FlowError::PolicyDenied(format!(
                "path traversal rejected: {rel}"
            )));
        }
    }
    let root = fs::canonicalize(repo_dir)?;

    // Find the deepest existing ancestor so symlinked directories inside the
    // path are resolved before the missing tail is re-appended.
    let mut existing: Vec<Component> = Vec::new();
    let mut missing: Vec<Component> = Vec::new();
    let mut found_existing = false;
    for comp in p.components() {
        if !found_existing {
            let mut candidate = root.clone();
            for done in &existing {
                candidate.push(done.as_os_str());
            }
            candidate.push(comp.as_os_str());
            if candidate.symlink_metadata().is_ok() {
                existing.push(comp);
                continue;
            }
            found_existing = true;
        }
        missing.push(comp);
    }

    let mut resolved = root.clone();
    for comp in &existing {
        resolved.push(comp.as_os_str());
    }
    // Canonicalize the deepest existing ancestor: this collapses any symlink
    // components so the remaining (possibly not yet existing) segments are
    // appended to a fully resolved base.
    let mut resolved = fs::canonicalize(&resolved)?;
    if !resolved.starts_with(&root) {
        return Err(FlowError::PolicyDenied(format!(
            "path escapes repository root: {rel}"
        )));
    }
    for comp in &missing {
        resolved.push(comp.as_os_str());
    }
    // Final containment check also for not-yet-existing paths (symlink escape).
    if !resolved.starts_with(&root) {
        return Err(FlowError::PolicyDenied(format!(
            "path escapes repository root: {rel}"
        )));
    }
    Ok(resolved)
}

/// Synchronous facade preserving the previous public contract of the tool
/// dispatcher (used by sync tests and CLI entry points). `run_cmd` is
/// implemented on `tokio::process::Command`; when no Tokio runtime context
/// is active the future is driven on a private current-thread runtime.
pub fn execute_tool_blocking(
    repo_dir: &Path,
    name: &str,
    args: &Value,
    pre_exec: Option<&HookConfig>,
) -> Result<String, FlowError> {
    let fut = execute_tool_with_pre_exec(repo_dir, name, args, pre_exec);
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.block_on(fut),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| FlowError::Runner(format!("tokio runtime init: {e}")))?
            .block_on(fut),
    }
}

/// Keep the previous 3-argument synchronous `execute_tool` contract for
/// callers and tests that do not need a pre_exec hook.
pub fn execute_tool(repo_dir: &Path, name: &str, args: &Value) -> Result<String, FlowError> {
    execute_tool_blocking(repo_dir, name, args, None)
}

pub async fn execute_tool_with_pre_exec(
    repo_dir: &Path,
    name: &str,
    args: &Value,
    pre_exec: Option<&HookConfig>,
) -> Result<String, FlowError> {
    execute_tool_with_ledger(repo_dir, name, args, pre_exec, None).await
}

/// Dispatch a tool with an optional session-scoped [`ReadLedger`] that suppresses
/// redundant `read_file` calls and reports already-read ranges in the header.
pub async fn execute_tool_with_ledger(
    repo_dir: &Path,
    name: &str,
    args: &Value,
    pre_exec: Option<&HookConfig>,
    ledger: Option<&ReadLedger>,
) -> Result<String, FlowError> {
    match name {
        "read_file" => {
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("read_file requires 'path'".into()))?
                .to_string();
            let max_chars = args
                .get("max_chars")
                .and_then(Value::as_u64)
                .unwrap_or(24_000) as usize;
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).max(1))
                .unwrap_or(1);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            let repo = repo_dir.to_path_buf();
            let ledger = ledger.cloned();
            tokio::task::spawn_blocking(move || {
                let path = safe_resolve_path(&repo, &rel)?;
                let content = fs::read_to_string(&path)?;
                let all_lines: Vec<&str> = content.lines().collect();
                let total_lines = all_lines.len();
                let start_idx = offset.saturating_sub(1);
                let requested_slice: &[&str] = if start_idx >= total_lines {
                    &[]
                } else {
                    let end_idx = match limit {
                        Some(lim) => start_idx.saturating_add(lim).min(total_lines),
                        None => total_lines,
                    };
                    &all_lines[start_idx..end_idx]
                };

                // Bound the returned lines to `max_chars` BEFORE recording in
                // ReadLedger so truncated reads never falsely mark unread tail
                // lines as already-read.
                let mut taken_lines = 0usize;
                let mut acc_chars = 0usize;
                let mut truncated = false;
                for (i, line) in requested_slice.iter().enumerate() {
                    let line_chars = line.chars().count() + usize::from(i > 0);
                    if i > 0 && acc_chars + line_chars > max_chars {
                        truncated = true;
                        break;
                    }
                    acc_chars += line_chars;
                    taken_lines += 1;
                }
                let actual_slice = &requested_slice[..taken_lines];

                let mut recorded_ranges: Option<Vec<(usize, usize)>> = None;
                if let (Some(ledger), false) = (&ledger, actual_slice.is_empty()) {
                    let end_line = start_idx + actual_slice.len();
                    let key = path.display().to_string();
                    let mut guard = ledger.ranges.lock().unwrap_or_else(|e| e.into_inner());
                    let ranges = merge_ranges(guard.get(&key).cloned().unwrap_or_default());
                    if is_duplicate_read(&ranges, offset, end_line) {
                        let highest_end = ranges.last().map(|&(_, e)| e).unwrap_or(0);
                        let stub = format!(
                            "[already read lines {} of {total_lines}; highest read end={highest_end}; next offset={}]",
                            format_ranges(&ranges),
                            highest_end.saturating_add(1)
                        );
                        drop(guard);
                        let dup_count = ledger.record_duplicate_read();
                        return Ok(if dup_count > MAX_DUPLICATE_READS {
                            format!("repeated read of {rel}; stop reading and write findings now")
                        } else {
                            stub
                        });
                    }
                    let entry = guard.entry(key).or_default();
                    entry.push((offset, end_line));
                    *entry = merge_ranges(std::mem::take(entry));
                    recorded_ranges = Some(entry.clone());
                }
                let header = if actual_slice.is_empty() {
                    format!("[lines 0-0 of {total_lines}]\n")
                } else {
                    let end_line = start_idx + actual_slice.len();
                    let ranges = recorded_ranges.unwrap_or_else(|| vec![(offset, end_line)]);
                    format!(
                        "[lines {offset}-{end_line} of {total_lines} · next offset={} · already-read: {}]\n",
                        end_line.saturating_add(1),
                        format_ranges(&ranges)
                    )
                };
                let body = actual_slice.join("\n");
                let mut cutoff = body.len();
                for (char_count, (idx, _)) in body.char_indices().enumerate() {
                    if char_count == max_chars {
                        cutoff = idx;
                        truncated = true;
                        break;
                    }
                }
                let out = if truncated {
                    format!("{header}{}\n...[truncated]", &body[..cutoff])
                } else {
                    format!("{header}{body}")
                };
                Ok(out)
            })
            .await
            .map_err(|e| FlowError::Runner(format!("read_file task join error: {e}")))?
        }
        "write_file" => {
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("write_file requires 'path'".into()))?
                .to_string();
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("write_file requires 'content'".into()))?
                .to_string();
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let path = safe_resolve_path(&repo, &rel)?;
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let len = content.len();
                fs::write(&path, content)?;
                Ok(format!("wrote {len} bytes to {rel}"))
            })
            .await
            .map_err(|e| FlowError::Runner(format!("write_file task join error: {e}")))?
        }
        "edit_file" => {
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("edit_file requires 'path'".into()))?
                .to_string();
            let old_text = args
                .get("old_text")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("edit_file requires 'old_text'".into()))?
                .to_string();
            let new_text = args
                .get("new_text")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("edit_file requires 'new_text'".into()))?
                .to_string();
            if old_text.is_empty() {
                return Err(FlowError::Usage(
                    "edit_file requires non-empty 'old_text'".into(),
                ));
            }
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let path = safe_resolve_path(&repo, &rel)?;
                let content = fs::read_to_string(&path)?;
                let count = content.matches(&old_text).count();
                if count == 0 {
                    return Err(FlowError::Usage(format!(
                        "edit_file: old_text not found in {rel}"
                    )));
                }
                if count > 1 {
                    return Err(FlowError::Usage(format!(
                        "edit_file: old_text matched {count} times in {rel}; provide more context so the match is unique"
                    )));
                }
                let updated = content.replacen(&old_text, &new_text, 1);
                fs::write(&path, updated)?;
                Ok(format!("edited {rel} (replaced 1 occurrence)"))
            })
            .await
            .map_err(|e| FlowError::Runner(format!("edit_file task join error: {e}")))?
        }
        "append_file" => {
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("append_file requires 'path'".into()))?
                .to_string();
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("append_file requires 'content'".into()))?
                .to_string();
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                let path = safe_resolve_path(&repo, &rel)?;
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)?;
                file.write_all(content.as_bytes())?;
                Ok(format!("appended {} bytes to {rel}", content.len()))
            })
            .await
            .map_err(|e| FlowError::Runner(format!("append_file task join error: {e}")))?
        }
        "list_files" => {
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_string();
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let path = safe_resolve_path(&repo, &rel)?;
                let mut entries = Vec::new();
                for entry in fs::read_dir(&path)? {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    let suffix = if entry.path().is_dir() { "/" } else { "" };
                    entries.push(format!("{name}{suffix}"));
                }
                entries.sort();
                Ok(entries.join("\n"))
            })
            .await
            .map_err(|e| FlowError::Runner(format!("list_files task join error: {e}")))?
        }
        "grep" => {
            let pattern = args
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("grep requires 'pattern'".into()))?
                .to_string();
            if pattern.is_empty() {
                return Err(FlowError::Usage("grep requires non-empty 'pattern'".into()));
            }
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_string();
            let max_results = args
                .get("max_results")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 500) as usize;
            let case_insensitive = args
                .get("case_insensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let target = safe_resolve_path(&repo, &rel)?;
                let root = fs::canonicalize(&repo)?;
                run_grep(&root, &target, &pattern, max_results, case_insensitive)
            })
            .await
            .map_err(|e| FlowError::Runner(format!("grep task join error: {e}")))?
        }
        "find" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("find requires 'query'".into()))?
                .to_string();
            if query.is_empty() {
                return Err(FlowError::Usage("find requires non-empty 'query'".into()));
            }
            let rel = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_string();
            let max_results = args
                .get("max_results")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .clamp(1, 500) as usize;
            let repo = repo_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let target = safe_resolve_path(&repo, &rel)?;
                let root = fs::canonicalize(&repo)?;
                run_find(&root, &target, &query, max_results)
            })
            .await
            .map_err(|e| FlowError::Runner(format!("find task join error: {e}")))?
        }
        "git_status" => run_git_async(repo_dir, &["status", "--short"]).await,
        "git_diff" => run_git_async(repo_dir, &["diff", "--stat"]).await,
        "run_cmd" => {
            let cmd = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| FlowError::Usage("run_cmd requires 'command'".into()))?;
            if let Some(hook) = pre_exec {
                let ctx = HookContext {
                    repo_dir: Some(repo_dir),
                    command: Some(cmd),
                    goal: None,
                };
                let outcome = run_hook_with_context(hook, &ctx).await;
                if !outcome.allowed {
                    return Err(FlowError::Runner(format!(
                        "run_cmd blocked by pre_exec hook: {}",
                        outcome.message.as_deref().unwrap_or("hook denied")
                    )));
                }
            }
            run_cmd_bounded(repo_dir, cmd).await
        }
        other => Err(FlowError::Usage(format!("unknown native tool: {other}"))),
    }
}

/// Maximum bytes retained from each of stdout and stderr before truncation.
pub(crate) const RUN_CMD_OUTPUT_CAP: usize = 32 * 1024;

/// Wall-clock timeout for `run_cmd` tool invocations.
pub(crate) const RUN_CMD_TIMEOUT: Duration = Duration::from_secs(120);

/// Run a command with an explicit timeout and capped stdout/stderr output.
///
/// This is the shared bounded async process helper used by the `run_cmd`
/// tool (and available crate-wide for reuse).
///
/// The child is spawned via `tokio::process::Command`; stdout and stderr are
/// drained concurrently with `wait()` on the Tokio runtime (no worker thread
/// blocks on child-process I/O), each capped at [`RUN_CMD_OUTPUT_CAP`] bytes.
/// `kill_on_drop` guarantees the child is killed if we time out or bail out.
///
/// The synchronous contract of `execute_tool` is preserved: the result string
/// keeps the same `exit=`/`stdout:`/`stderr:` shape, with stdout/stderr now
/// truncated to the cap.
pub(crate) async fn run_cmd_bounded(repo_dir: &Path, cmd: &str) -> Result<String, FlowError> {
    let (status, stdout, stderr) = run_cmd_bounded_raw(repo_dir, cmd).await?;
    let exit = status.code().unwrap_or(1);
    Ok(format!(
        "exit={}\nstdout:\n{}\nstderr:\n{}",
        exit,
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    ))
}

pub(crate) async fn drain_limited<R>(mut pipe: Option<R>, cap: usize) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let Some(ref mut p) = pipe else {
        return buf;
    };
    // Drain to EOF even after the cap is reached: dropping the pipe early
    // sends SIGPIPE/BrokenPipe to the child (e.g. `make check` -> `cargo test`),
    // turning a successful command into a spurious failure.
    let mut chunk = [0u8; 8192];
    loop {
        match p.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = cap.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
            // EINTR from signal delivery while spawned test processes run must
            // not close the read end early: dropping the pipe causes
            // SIGPIPE/BrokenPipe in the child (e.g. `make check` -> libtest).
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    buf
}

/// Low-level bounded async process helper: same guarantees as
/// [`run_cmd_bounded`] (timeout, output cap, `kill_on_drop`) but returns the
/// raw exit status plus capped stdout/stderr bytes, so callers can build
/// their own error shapes.
pub(crate) async fn run_cmd_bounded_raw_with_timeout(
    repo_dir: &Path,
    cmd: &str,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), FlowError> {
    let mut child = tokio::process::Command::new("bash")
        .arg("-c")
        .arg(cmd)
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let stdout_fut = drain_limited(child.stdout.take(), RUN_CMD_OUTPUT_CAP);
    let stderr_fut = drain_limited(child.stderr.take(), RUN_CMD_OUTPUT_CAP);
    let wait_fut = child.wait();

    let joined = async { (stdout_fut.await, stderr_fut.await, wait_fut.await) };
    let (stdout, stderr, status) =
        tokio::time::timeout(timeout, joined)
            .await
            .map_err(|_elapsed| {
                FlowError::Runner(format!("run_cmd timed out after {}s", timeout.as_secs()))
            })?;
    let status = status?;

    Ok((status, stdout, stderr))
}

pub(crate) async fn run_cmd_bounded_raw(
    repo_dir: &Path,
    cmd: &str,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), FlowError> {
    run_cmd_bounded_raw_with_timeout(repo_dir, cmd, RUN_CMD_TIMEOUT).await
}

const SEARCH_OUTPUT_CHAR_CAP: usize = 12_000;
const GREP_LINE_CHAR_CAP: usize = 240;
/// Skip files larger than this during grep to avoid pathological reads.
const GREP_FILE_SIZE_CAP: u64 = 2 * 1024 * 1024;

fn should_skip_walk_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | ".next" | "dist" | "build" | ".venv" | "vendor"
    )
}

/// Minimal .gitignore support: collect simple name patterns (comments, blank
/// lines, and negated `!` entries are ignored; a trailing `/` is stripped).
/// Patterns are matched against basenames only, which covers the common case
/// (e.g. `build`, `*.log`, `tmp/`) without pulling in a full gitignore matcher.
fn gitignore_names(dir: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(dir.join(".gitignore")) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let pat = line.trim_matches(|c| c == '/');
        if pat.is_empty() {
            continue;
        }
        names.push(pat.to_string());
    }
    names
}

fn is_gitignored(name: &str, names: &[String]) -> bool {
    names.iter().any(|pat| {
        if let Some(suffix) = pat.strip_prefix('*') {
            name.ends_with(suffix)
        } else {
            name == pat
        }
    })
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

fn collect_walk_files(target: &Path, out: &mut Vec<PathBuf>) {
    if target.is_file() {
        out.push(target.to_path_buf());
        return;
    }
    let mut stack = vec![target.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name();
                let name_str = name.to_string_lossy();
                if e.path().is_dir() {
                    !should_skip_walk_dir(&name_str)
                } else {
                    name_str != ".gitignore"
                }
            })
            .map(|e| e.path())
            .collect();
        let gitignored = gitignore_names(&dir);
        if !gitignored.is_empty() {
            children.retain(|path| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                name.map(|n| !is_gitignored(&n, &gitignored))
                    .unwrap_or(true)
            });
        }
        children.sort();
        for child in children.into_iter().rev() {
            if child.is_dir() {
                stack.push(child);
            } else if child.is_file() {
                out.push(child);
            }
        }
    }
}

/// Case-insensitive substring check without allocating a lowercase copy of
/// `line`. ASCII fast path compares bytes; non-ASCII needles fall back to
/// `to_lowercase()` for correct Unicode semantics.
fn contains_ignore_case(line: &str, needle_lower: &str) -> bool {
    if !needle_lower.is_ascii() {
        return line.to_lowercase().contains(needle_lower);
    }
    let nb = needle_lower.as_bytes();
    if nb.len() > line.len() {
        return false;
    }
    line.as_bytes().windows(nb.len()).any(|window| {
        window
            .iter()
            .enumerate()
            .all(|(i, &b)| b.eq_ignore_ascii_case(&nb[i]))
    })
}

fn run_grep(
    repo_root: &Path,
    target: &Path,
    pattern: &str,
    max_results: usize,
    case_insensitive: bool,
) -> Result<String, FlowError> {
    let needle = if case_insensitive {
        pattern.to_lowercase()
    } else {
        pattern.to_string()
    };
    let mut files = Vec::new();
    collect_walk_files(target, &mut files);
    files.sort();

    let mut matches = Vec::new();
    let mut total_chars = 0usize;
    let mut truncated = false;

    'outer: for file in files {
        let Ok(meta) = fs::metadata(&file) else {
            continue;
        };
        if meta.len() > GREP_FILE_SIZE_CAP {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        if is_binary_bytes(&bytes) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let rel = file
            .strip_prefix(repo_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");

        for (idx, line) in text.lines().enumerate() {
            let hit = if case_insensitive {
                contains_ignore_case(line, &needle)
            } else {
                line.contains(&needle)
            };
            if !hit {
                continue;
            }
            let snippet: String = line.chars().take(GREP_LINE_CHAR_CAP).collect();
            let entry = format!("{rel}:{}: {snippet}", idx + 1);
            if total_chars + entry.len() + 1 > SEARCH_OUTPUT_CHAR_CAP {
                truncated = true;
                break 'outer;
            }
            total_chars += entry.len() + 1;
            matches.push(entry);
            if matches.len() >= max_results {
                truncated = true;
                break 'outer;
            }
        }
    }

    if matches.is_empty() {
        return Ok("no matches".to_string());
    }
    let mut out = matches.join("\n");
    if truncated {
        out.push_str("\n...[truncated]");
    }
    Ok(out)
}

fn run_find(
    repo_root: &Path,
    target: &Path,
    query: &str,
    max_results: usize,
) -> Result<String, FlowError> {
    let needle = query.to_lowercase();
    let mut files = Vec::new();
    collect_walk_files(target, &mut files);
    files.sort();

    let mut matches = Vec::new();
    let mut total_chars = 0usize;
    let mut truncated = false;

    for file in files {
        let rel = file
            .strip_prefix(repo_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if !rel.to_lowercase().contains(&needle) {
            continue;
        }
        if total_chars + rel.len() + 1 > SEARCH_OUTPUT_CHAR_CAP {
            truncated = true;
            break;
        }
        total_chars += rel.len() + 1;
        matches.push(rel);
        if matches.len() >= max_results {
            truncated = true;
            break;
        }
    }

    if matches.is_empty() {
        return Ok("no matches".to_string());
    }
    let mut out = matches.join("\n");
    if truncated {
        out.push_str("\n...[truncated]");
    }
    Ok(out)
}

async fn run_git_async(repo_dir: &Path, args: &[&str]) -> Result<String, FlowError> {
    let mut child = tokio::process::Command::new("git")
        .args(args)
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let stdout_fut = drain_limited(child.stdout.take(), RUN_CMD_OUTPUT_CAP);
    let stderr_fut = drain_limited(child.stderr.take(), RUN_CMD_OUTPUT_CAP);
    let wait_fut = child.wait();

    let joined = async { (stdout_fut.await, stderr_fut.await, wait_fut.await) };
    let (stdout, stderr, status) = tokio::time::timeout(RUN_CMD_TIMEOUT, joined)
        .await
        .map_err(|_| {
            FlowError::Runner(format!(
                "git {:?} timed out after {}s",
                args,
                RUN_CMD_TIMEOUT.as_secs()
            ))
        })?;
    let status = status?;
    let stdout = String::from_utf8_lossy(&stdout).to_string();
    let stderr = String::from_utf8_lossy(&stderr).to_string();
    if status.success() {
        Ok(stdout)
    } else {
        Ok(format!("exit={}: {stderr}", status.code().unwrap_or(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[tokio::test]
    async fn run_cmd_returns_stdout_and_exit_contract() {
        let dir = tempdir().expect("tempdir");
        let out = run_cmd_bounded(dir.path(), "echo hello")
            .await
            .expect("run");
        assert!(out.starts_with("exit=0\nstdout:\n"), "got: {out}");
        assert!(out.contains("hello"));

        let out = run_cmd_bounded(dir.path(), "echo boom >&2; exit 3")
            .await
            .expect("run");
        assert!(out.starts_with("exit=3\n"), "got: {out}");
        assert!(out.contains("boom"));
    }

    #[tokio::test]
    async fn run_cmd_completes_under_async_context() {
        let dir = tempdir().expect("tempdir");
        let out = run_cmd_bounded(dir.path(), "echo hello")
            .await
            .expect("run");
        assert!(out.contains("hello"));
    }

    #[tokio::test]
    async fn run_cmd_caps_large_output() {
        let dir = tempdir().expect("tempdir");
        let out = run_cmd_bounded(dir.path(), "head -c 100000 /dev/zero | tr '\\0' 'a'")
            .await
            .expect("run");
        let stdout_part = out.split("stdout:\n").nth(1).unwrap();
        let stdout_bytes = stdout_part
            .split("stderr:\n")
            .next()
            .unwrap()
            .trim_end()
            .len();
        assert!(stdout_bytes <= RUN_CMD_OUTPUT_CAP);
    }

    #[tokio::test]
    async fn run_cmd_large_output_does_not_break_child_pipe() {
        let dir = tempdir().expect("tempdir");
        let out = run_cmd_bounded(dir.path(), "head -c 100000 /dev/zero | tr '\\0' 'a'")
            .await
            .expect("run");
        assert!(
            out.starts_with("exit=0\nstdout:\n"),
            "got: {:?}",
            &out[..48]
        );
    }

    #[tokio::test]
    async fn drain_limited_retries_interrupted_reads_instead_of_closing_pipe() {
        use tokio::io::AsyncRead;

        struct InterruptedThenData {
            chunks: Vec<Result<Vec<u8>, std::io::Error>>,
        }

        impl AsyncRead for InterruptedThenData {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                match self.chunks.remove(0) {
                    Ok(bytes) => {
                        buf.put_slice(&bytes);
                        std::task::Poll::Ready(Ok(()))
                    }
                    Err(e) => std::task::Poll::Ready(Err(e)),
                }
            }
        }

        let reader = InterruptedThenData {
            chunks: vec![
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
                Ok(b"hello".to_vec()),
                Ok(Vec::new()),
            ],
        };
        let drained = drain_limited(Some(reader), 64).await;
        assert_eq!(drained, b"hello");
    }

    #[test]
    fn resolves_plain_relative_path_inside_root() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        fs::write(dir.path().join("src/a.rs"), "x").expect("write");
        let got = safe_resolve_path(dir.path(), "src/a.rs").expect("resolve");
        assert_eq!(got, fs::canonicalize(dir.path().join("src/a.rs")).unwrap());
    }

    #[test]
    fn rejects_symlink_escape_for_existing_file() {
        let dir = tempdir().expect("tempdir");
        let outside = tempdir().expect("outside tempdir");
        fs::write(outside.path().join("secret.txt"), "secret").expect("write");
        symlink(
            outside.path().join("secret.txt"),
            dir.path().join("link.txt"),
        )
        .expect("symlink");
        let err = safe_resolve_path(dir.path(), "link.txt").expect_err("should reject");
        assert!(matches!(err, FlowError::PolicyDenied(_)), "got: {err:?}");
    }

    #[test]
    fn rejects_symlink_escape_for_missing_file_under_linked_dir() {
        let dir = tempdir().expect("tempdir");
        let outside = tempdir().expect("outside tempdir");
        symlink(outside.path(), dir.path().join("link")).expect("symlink");
        // The final file does not exist, but the ancestor symlink escapes root.
        let err = safe_resolve_path(dir.path(), "link/new/file.txt").expect_err("should reject");
        assert!(matches!(err, FlowError::PolicyDenied(_)), "got: {err:?}");
    }

    #[test]
    fn allows_missing_file_under_real_directory() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
        let got = safe_resolve_path(dir.path(), "sub/new/file.txt").expect("resolve");
        assert!(got.starts_with(fs::canonicalize(dir.path()).unwrap()));
        assert!(got.ends_with("sub/new/file.txt"));
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        let dir = tempdir().expect("tempdir");
        assert!(safe_resolve_path(dir.path(), "../escape").is_err());
        assert!(safe_resolve_path(dir.path(), "/etc/passwd").is_err());
    }

    #[test]
    fn tool_definitions_json_is_cached_and_contains_new_tools() {
        let a = tool_definitions_json();
        let b = tool_definitions_json();
        assert_eq!(a, b);
        let names: Vec<&str> = a
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
            .collect();
        for expected in [
            "read_file",
            "edit_file",
            "grep",
            "find",
            "write_file",
            "run_cmd",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
    }

    #[test]
    fn read_file_supports_offset_limit_and_reports_total_lines() {
        let dir = tempdir().expect("tempdir");
        fs::write(
            dir.path().join("sample.txt"),
            "line1\nline2\nline3\nline4\nline5\n",
        )
        .expect("write");

        let out = execute_tool(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 2, "limit": 2 }),
        )
        .expect("read_file");
        assert!(
            out.starts_with("[lines 2-3 of 5 · next offset=4 · already-read: 2-3]\n"),
            "got: {out}"
        );
        assert!(out.contains("line2\nline3"));
        assert!(!out.contains("line1"));
        assert!(!out.contains("line4"));

        let past_end = execute_tool(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 10 }),
        )
        .expect("read_file past end");
        assert_eq!(past_end, "[lines 0-0 of 5]\n");
    }

    #[tokio::test]
    async fn read_file_overlapping_range_returns_compact_stub() {
        let dir = tempdir().expect("tempdir");
        let content = (1..=20)
            .map(|i| format!("body-line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.path().join("sample.txt"), content).expect("write");
        let ledger = ReadLedger::new();

        let first = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 1, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("first read");
        assert!(
            first.starts_with("[lines 1-10 of 20 · next offset=11 · already-read: 1-10]\n"),
            "got: {first}"
        );
        assert!(first.contains("body-line-10"));
        assert_eq!(ledger.duplicate_reads(), 0);

        // 6 of 10 requested lines already returned (>50% overlap).
        let stub = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 5, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("duplicate read");
        assert_eq!(
            stub,
            "[already read lines 1-10 of 20; highest read end=10; next offset=11]"
        );
        assert!(!stub.contains("body-line-"));
        assert_eq!(ledger.duplicate_reads(), 1);
    }

    #[tokio::test]
    async fn read_file_fresh_non_overlapping_range_returns_body_and_updated_header() {
        let dir = tempdir().expect("tempdir");
        let content = (1..=20)
            .map(|i| format!("body-line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.path().join("sample.txt"), content).expect("write");
        let ledger = ReadLedger::new();

        let first = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 1, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("first read");
        assert!(first.contains("body-line-1\n"));
        assert!(!first.contains("body-line-11"));

        let second = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 11, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("second read");
        assert!(
            second.starts_with("[lines 11-20 of 20 · next offset=21 · already-read: 1-10,11-20]\n"),
            "got: {second}"
        );
        assert!(second.contains("body-line-11\nbody-line-12"));
        assert!(second.contains("body-line-20"));
        assert!(!second.contains("body-line-1\n"));
        assert_eq!(ledger.duplicate_reads(), 0);
    }

    #[tokio::test]
    async fn read_file_offset_one_restart_after_higher_offsets_suppressed() {
        let dir = tempdir().expect("tempdir");
        let content = (1..=50)
            .map(|i| format!("body-line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.path().join("sample.txt"), content).expect("write");
        let ledger = ReadLedger::new();

        let first = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 20, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("first read");
        assert!(
            first.starts_with("[lines 20-29 of 50 · next offset=30 · already-read: 20-29]\n"),
            "got: {first}"
        );

        let stub = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "sample.txt", "offset": 1, "limit": 10 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("restart read");
        assert_eq!(
            stub,
            "[already read lines 20-29 of 50; highest read end=29; next offset=30]"
        );
        assert_eq!(ledger.duplicate_reads(), 1);
    }

    #[tokio::test]
    async fn read_file_max_duplicate_reads_returns_diagnostic() {
        let dir = tempdir().expect("tempdir");
        fs::write(
            dir.path().join("sample.txt"),
            (1..=20)
                .map(|i| format!("body-line-{i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .expect("write");
        let ledger = ReadLedger::new();
        let args = json!({ "path": "sample.txt", "offset": 1, "limit": 10 });

        execute_tool_with_ledger(dir.path(), "read_file", &args, None, Some(&ledger))
            .await
            .expect("first read");

        for expected_dups in 1..=MAX_DUPLICATE_READS {
            let out = execute_tool_with_ledger(dir.path(), "read_file", &args, None, Some(&ledger))
                .await
                .expect("duplicate read");
            assert!(
                out.starts_with("[already read lines"),
                "duplicate {expected_dups} should return stub, got: {out}"
            );
            assert_eq!(ledger.duplicate_reads(), expected_dups);
        }

        let diagnostic =
            execute_tool_with_ledger(dir.path(), "read_file", &args, None, Some(&ledger))
                .await
                .expect("terminal diagnostic");
        assert_eq!(
            diagnostic,
            "repeated read of sample.txt; stop reading and write findings now"
        );
        assert!(!diagnostic.contains("body-line-"));
        assert_eq!(ledger.duplicate_reads(), MAX_DUPLICATE_READS + 1);
    }

    #[test]
    fn edit_file_replaces_unique_match_and_rejects_missing_or_ambiguous() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("a.txt"), "alpha\nbeta\ngamma\ndup\ndup\n").expect("write");

        let ok = execute_tool(
            dir.path(),
            "edit_file",
            &json!({ "path": "a.txt", "old_text": "beta", "new_text": "BETA" }),
        )
        .expect("edit_file ok");
        assert!(ok.contains("replaced 1 occurrence"), "got: {ok}");
        assert!(fs::read_to_string(dir.path().join("a.txt"))
            .unwrap()
            .contains("BETA"));

        let missing = execute_tool(
            dir.path(),
            "edit_file",
            &json!({ "path": "a.txt", "old_text": "nonexistent", "new_text": "x" }),
        )
        .expect_err("missing should fail");
        assert!(missing.to_string().contains("not found"), "got: {missing}");

        let dup = execute_tool(
            dir.path(),
            "edit_file",
            &json!({ "path": "a.txt", "old_text": "dup", "new_text": "x" }),
        )
        .expect_err("duplicate should fail");
        assert!(dup.to_string().contains("matched 2 times"), "got: {dup}");

        let escape = execute_tool(
            dir.path(),
            "edit_file",
            &json!({ "path": "../escape.txt", "old_text": "a", "new_text": "b" }),
        )
        .expect_err("traversal should fail");
        assert!(matches!(escape, FlowError::PolicyDenied(_)));
    }

    #[test]
    fn grep_and_find_skip_ignored_dirs_and_binary_files() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        fs::create_dir_all(dir.path().join(".git")).expect("mkdir .git");
        fs::create_dir_all(dir.path().join("target")).expect("mkdir target");
        fs::create_dir_all(dir.path().join("node_modules")).expect("mkdir node_modules");

        fs::write(dir.path().join("src/main.rs"), "fn hello() {}\n// Needle\n")
            .expect("write main");
        fs::write(dir.path().join("src/bin.dat"), b"Needle\x00binary").expect("write bin");
        fs::write(dir.path().join(".git/config"), "Needle\n").expect("write git");
        fs::write(dir.path().join("target/out.txt"), "Needle\n").expect("write target");
        fs::write(dir.path().join("node_modules/pkg.js"), "Needle\n").expect("write nm");

        let grep_out = execute_tool(
            dir.path(),
            "grep",
            &json!({ "pattern": "needle", "case_insensitive": true }),
        )
        .expect("grep");
        assert_eq!(grep_out, "src/main.rs:2: // Needle");

        let find_out = execute_tool(dir.path(), "find", &json!({ "query": "main" })).expect("find");
        assert_eq!(find_out, "src/main.rs");

        let find_skip =
            execute_tool(dir.path(), "find", &json!({ "query": "pkg" })).expect("find skip");
        assert_eq!(find_skip, "no matches");
    }

    #[test]
    fn grep_and_find_skip_new_build_dirs_gitignore_and_large_files() {
        let dir = tempdir().expect("tempdir");
        for ignored in [".next", "dist", "build", ".venv", "vendor"] {
            fs::create_dir_all(dir.path().join(ignored)).expect("mkdir build dir");
            fs::write(dir.path().join(ignored).join("gen.txt"), "Needle\n").expect("write gen");
        }
        fs::write(dir.path().join("src.rs"), "// NEEDLE here\n").expect("write src");

        // .gitignore in root: ignore `cache.txt` and `*.log`.
        fs::write(
            dir.path().join(".gitignore"),
            "# comment\n/cache.txt\n*.log\n!keep.txt\n",
        )
        .expect("write gitignore");
        fs::write(dir.path().join("cache.txt"), "Needle\n").expect("write cache");
        fs::write(dir.path().join("app.log"), "Needle\n").expect("write log");
        fs::write(dir.path().join("keep.txt"), "Needle\n").expect("write keep");

        let grep_out = execute_tool(
            dir.path(),
            "grep",
            &json!({ "pattern": "needle", "case_insensitive": true }),
        )
        .expect("grep");
        assert_eq!(grep_out, "keep.txt:1: Needle\nsrc.rs:1: // NEEDLE here");

        let find_out = execute_tool(dir.path(), "find", &json!({ "query": "gen" })).expect("find");
        assert_eq!(find_out, "no matches");
    }

    #[test]
    fn grep_skips_files_above_size_cap() {
        let dir = tempdir().expect("tempdir");
        let big = "x".repeat((GREP_FILE_SIZE_CAP + 16) as usize);
        fs::write(dir.path().join("huge.txt"), format!("{big}\nNeedle\n")).expect("write huge");
        fs::write(dir.path().join("small.txt"), "needle\n").expect("write small");

        let grep_out =
            execute_tool(dir.path(), "grep", &json!({ "pattern": "needle" })).expect("grep");
        assert_eq!(grep_out, "small.txt:1: needle");
    }

    #[tokio::test]
    async fn read_file_truncation_records_only_returned_lines_in_ledger() {
        let dir = tempdir().expect("tempdir");
        let lines: Vec<String> = (1..=100)
            .map(|i| format!("line-{i:03}: {}", "x".repeat(40)))
            .collect();
        fs::write(dir.path().join("big.txt"), lines.join("\n")).expect("write big.txt");

        let ledger = ReadLedger::new();
        // Read without limit, small max_chars cap (~20 lines fit in 1000 chars).
        let first = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "big.txt", "max_chars": 1000 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("first read");
        assert!(first.contains("...[truncated]"));
        assert!(
            !first.contains("of 100 · next offset=101"),
            "must NOT falsely claim all 100 lines were read: {first}"
        );

        // Extract next offset from header and verify reading the tail succeeds (not stubbed!).
        let next_offset: usize = first
            .split("next offset=")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .and_then(|s| s.parse().ok())
            .expect("header should report valid next offset");
        assert!(next_offset > 1 && next_offset < 100);

        let second = execute_tool_with_ledger(
            dir.path(),
            "read_file",
            &json!({ "path": "big.txt", "offset": next_offset, "limit": 100, "max_chars": 10_000 }),
            None,
            Some(&ledger),
        )
        .await
        .expect("second read");
        assert!(
            !second.starts_with("[already read lines"),
            "tail read must NOT be blocked as duplicate: {second}"
        );
        assert!(second.contains("line-100:"));
    }
}
