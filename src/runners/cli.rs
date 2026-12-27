use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::FlowError;
use crate::runners::usage::{GenericCliUsageAdapter, UsageAdapter};
use crate::runners::{BoxFuture, PhaseRequest, PhaseResult, PhaseRunner, RunEvent};

#[derive(Debug, Clone)]
pub struct GenericCliAdapter {
    pub label: String,
    pub binary: PathBuf,
    pub args_template: Vec<String>,
    pub model: Option<String>,
    /// Opt-in permission bypass: when `false` (default) the adapter never
    /// passes `--dangerously-skip-permissions` to the child process.
    pub allow_skip_permissions: bool,
}

impl GenericCliAdapter {
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model.filter(|m| !m.trim().is_empty());
        self
    }

    /// Explicit opt-in for `--dangerously-skip-permissions` (agy only).
    pub fn with_allow_skip_permissions(mut self, allow: bool) -> Self {
        self.allow_skip_permissions = allow;
        self
    }

    pub fn opencode() -> Self {
        Self {
            label: "opencode".to_string(),
            binary: PathBuf::from("opencode"),
            args_template: vec![
                "run".to_string(),
                "--format".to_string(),
                "json".to_string(),
                "{prompt}".to_string(),
            ],
            model: None,
            allow_skip_permissions: false,
        }
    }

    pub fn codex() -> Self {
        Self {
            label: "codex".to_string(),
            binary: PathBuf::from("codex"),
            args_template: vec!["exec".to_string(), "{prompt}".to_string()],
            model: None,
            allow_skip_permissions: false,
        }
    }

    pub fn lens() -> Self {
        Self {
            label: "lens".to_string(),
            binary: PathBuf::from("lens"),
            args_template: vec!["ask".to_string(), "{prompt}".to_string()],
            model: None,
            allow_skip_permissions: false,
        }
    }

    pub fn agy() -> Self {
        Self {
            label: "agy".to_string(),
            binary: PathBuf::from("agy"),
            args_template: vec!["-p".to_string(), "{prompt}".to_string()],
            model: None,
            allow_skip_permissions: false,
        }
    }

    /// Emit transparent notices for request parameters this adapter cannot
    /// honor, instead of silently ignoring them.
    fn report_unsupported_params(&self, req: &PhaseRequest, events: &mpsc::Sender<RunEvent>) {
        let mut ignored: Vec<String> = Vec::new();
        if req.max_turns.is_some() {
            ignored.push("max_turns".to_string());
        }
        if req.skills_dir.is_some() {
            ignored.push("skills_dir".to_string());
        }
        if req.thinking.is_some() {
            ignored.push("thinking".to_string());
        }
        if ignored.is_empty() {
            return;
        }
        let _ = events.try_send(RunEvent::Info(format!(
            "{} adapter does not support parameter(s) [{}]; they are ignored",
            self.label,
            ignored.join(", ")
        )));
    }
}

impl GenericCliAdapter {
    pub async fn run_with_timeout(
        &self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
        timeout: Option<Duration>,
    ) -> Result<PhaseResult, FlowError> {
        self.report_unsupported_params(&req, &events);

        let mut cmd = Command::new(&self.binary);
        // In read-only mode (analyze/craft) never grant the child process
        // blanket permission bypass, even when opted in.
        let read_only = req.tool_access.is_read_only();
        for arg in &self.args_template {
            cmd.arg(arg.replace("{prompt}", &req.prompt));
        }
        if self.allow_skip_permissions && !read_only {
            cmd.arg("--dangerously-skip-permissions");
        }
        if let Some(model) = &self.model {
            if matches!(self.label.as_str(), "opencode" | "agy" | "codex") {
                cmd.arg("--model").arg(model);
            }
        }
        cmd.current_dir(&req.repo_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            FlowError::Runner(format!("failed to spawn {}: {e}", self.binary.display()))
        })?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| FlowError::Runner("missing child stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| FlowError::Runner("missing child stderr".into()))?;

        let err_events = events.clone();
        let err_saw_usage = Arc::new(AtomicBool::new(false));
        let err_saw_usage_clone = Arc::clone(&err_saw_usage);
        let stderr_task = tokio::spawn(async move {
            let usage_adapter = GenericCliUsageAdapter;
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(usage) = usage_adapter.parse_usage_line(&line) {
                    err_saw_usage_clone.store(true, Ordering::Relaxed);
                    let _ = err_events.send(usage).await;
                    continue;
                }
                if !line.trim().is_empty() {
                    let _ = err_events.send(RunEvent::Error(line)).await;
                }
            }
        });

        let mut output_text = String::new();
        let mut saw_usage = false;
        let mut lines = BufReader::new(stdout).lines();

        let is_opencode = self.label == "opencode";
        let read_loop = async {
            let usage_adapter = GenericCliUsageAdapter;
            while let Some(line) = lines.next_line().await? {
                if let Some(usage) = usage_adapter.parse_usage_line(&line) {
                    saw_usage = true;
                    let _ = events.send(usage).await;
                    if is_opencode {
                        continue;
                    }
                }
                if is_opencode {
                    if let Some((text, oc_events)) = parse_opencode_json_line(&line) {
                        for ev in oc_events {
                            let _ = events.send(ev).await;
                        }
                        if let Some(t) = text {
                            if !output_text.is_empty() {
                                output_text.push('\n');
                            }
                            output_text.push_str(&t);
                        }
                        continue;
                    }
                }
                if !output_text.is_empty() {
                    output_text.push('\n');
                }
                output_text.push_str(&line);
                let _ = events.send(RunEvent::TextDelta(format!("{line}\n"))).await;
            }
            Ok::<(), std::io::Error>(())
        };

        let wait_fut = async {
            read_loop.await?;
            let status = child.wait().await?;
            let _ = stderr_task.await;
            Ok::<std::process::ExitStatus, std::io::Error>(status)
        };

        let wait_res = match timeout {
            None => Ok(wait_fut.await),
            Some(duration) => tokio::time::timeout(duration, wait_fut).await,
        };

        match wait_res {
            Err(_) => {
                let _ = child.kill().await;
                Err(FlowError::Runner(format!(
                    "{} timed out after {}s",
                    self.label, req.timeout_sec
                )))
            }
            Ok(Err(e)) => Err(FlowError::Runner(format!("{} I/O error: {e}", self.label))),
            Ok(Ok(status)) => {
                if !saw_usage && !err_saw_usage.load(Ordering::Relaxed) {
                    let trimmed = output_text.trim();
                    if trimmed.starts_with('{') {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            if let Some(usage) = GenericCliUsageAdapter.parse_usage_json(&val) {
                                let _ = events.send(usage).await;
                            }
                        }
                    }
                }
                let code = status.code().unwrap_or(1);
                if code != 0 {
                    return Err(FlowError::Runner(format!(
                        "{} exited with code {code}",
                        self.label
                    )));
                }
                Ok(PhaseResult {
                    exit_code: code,
                    output_text,
                })
            }
        }
    }
}

impl PhaseRunner for GenericCliAdapter {
    fn name(&self) -> &str {
        &self.label
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            let timeout = if req.timeout_sec == 0 {
                None
            } else {
                Some(Duration::from_secs(req.timeout_sec))
            };
            self.run_with_timeout(req, events, timeout).await
        })
    }
}

/// Parses a single NDJSON line emitted by `opencode run --format json`.
/// Returns `Some((optional_text, events))` when the line is a recognized OpenCode
/// JSON event, or `None` for non-JSON lines so callers can pass them through.
fn parse_opencode_json_line(line: &str) -> Option<(Option<String>, Vec<RunEvent>)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let ev_type = val.get("type")?.as_str()?;
    let part = val.get("part");
    match ev_type {
        "step_start" => Some((None, vec![RunEvent::TurnStart])),
        "text" => {
            let text = part
                .and_then(|p| p.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            if text.is_empty() {
                Some((None, vec![]))
            } else {
                Some((
                    Some(text.clone()),
                    vec![RunEvent::TextDelta(format!("{text}\n"))],
                ))
            }
        }
        "tool_use" => {
            let tool = part
                .and_then(|p| p.get("tool"))
                .and_then(|t| t.as_str())
                .unwrap_or("tool")
                .to_string();
            let state = part.and_then(|p| p.get("state"));
            let hint = state.and_then(|s| s.get("input")).and_then(|i| {
                let path = i
                    .get("filePath")
                    .or_else(|| i.get("path"))
                    .and_then(|v| v.as_str());
                if tool == "read" {
                    if let Some(path) = path {
                        let offset = i.get("offset").and_then(json_scalar);
                        let limit = i.get("limit").and_then(json_scalar);
                        return Some(match (offset, limit) {
                            (Some(offset), Some(limit)) => format!("{path}:{offset}:{limit}"),
                            (Some(offset), None) => format!("{path}:{offset}"),
                            (None, Some(limit)) => format!("{path}::{limit}"),
                            (None, None) => path.to_string(),
                        });
                    }
                }
                path.or_else(|| i.get("command").and_then(|v| v.as_str()))
                    .or_else(|| i.get("pattern").and_then(|v| v.as_str()))
                    .map(ToString::to_string)
            });
            let mut events = vec![RunEvent::ToolStart {
                tool: tool.clone(),
                hint,
            }];
            if let Some(status) = state.and_then(|s| s.get("status")).and_then(|s| s.as_str()) {
                if status == "completed" || status == "error" {
                    events.push(RunEvent::ToolEnd {
                        tool,
                        is_error: status == "error",
                        message: None,
                    });
                }
            }
            Some((None, events))
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| {
                    e.get("data")
                        .and_then(|d| d.get("message"))
                        .or_else(|| e.get("message"))
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .unwrap_or(trimmed)
                .to_string();
            Some((None, vec![RunEvent::Error(msg)]))
        }
        _ => Some((None, vec![])),
    }
}

fn json_scalar(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(ToString::to_string)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
        .or_else(|| value.as_i64().map(|n| n.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_adapter_uses_json_format() {
        let adapter = GenericCliAdapter::opencode();
        assert_eq!(
            adapter.args_template,
            vec!["run", "--format", "json", "{prompt}"]
        );
    }

    #[test]
    fn parses_opencode_step_start_text_tool_use_and_error() {
        let (t, evs) = parse_opencode_json_line(r#"{"type":"step_start","part":{}}"#).unwrap();
        assert!(t.is_none());
        assert_eq!(evs, vec![RunEvent::TurnStart]);

        let (t, evs) =
            parse_opencode_json_line(r#"{"type":"text","part":{"type":"text","text":"OK"}}"#)
                .unwrap();
        assert_eq!(t.as_deref(), Some("OK"));
        assert_eq!(evs, vec![RunEvent::TextDelta("OK\n".into())]);

        let (t, evs) = parse_opencode_json_line(
            r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed","input":{"filePath":"src/main.rs"}}}}"#,
        )
        .unwrap();
        assert!(t.is_none());
        assert_eq!(
            evs,
            vec![
                RunEvent::ToolStart {
                    tool: "read".into(),
                    hint: Some("src/main.rs".into()),
                },
                RunEvent::ToolEnd {
                    tool: "read".into(),
                    is_error: false,
                    message: None,
                },
            ]
        );

        let (_, evs) =
            parse_opencode_json_line(r#"{"type":"error","error":{"message":"boom"}}"#).unwrap();
        assert_eq!(evs, vec![RunEvent::Error("boom".into())]);

        assert!(parse_opencode_json_line("plain text line").is_none());
    }

    fn tool_use_hint(line: &str) -> Option<String> {
        let (_, evs) = parse_opencode_json_line(line).unwrap();
        evs.into_iter().find_map(|ev| match ev {
            RunEvent::ToolStart { hint, .. } => hint,
            _ => None,
        })
    }

    #[test]
    fn opencode_read_hint_includes_offset_and_limit() {
        let line = |input: &str| {
            r#"{"type":"tool_use","part":{"tool":"read","state":{"input":"#.to_string()
                + input
                + r#"}}}"#
        };

        assert_eq!(
            tool_use_hint(&line(
                r#"{"filePath":"src/db.rs","offset":100,"limit":200}"#
            ))
            .as_deref(),
            Some("src/db.rs:100:200")
        );
        assert_eq!(
            tool_use_hint(&line(r#"{"path":"src/db.rs","offset":42}"#)).as_deref(),
            Some("src/db.rs:42")
        );
        assert_eq!(
            tool_use_hint(&line(r#"{"filePath":"src/db.rs","limit":50}"#)).as_deref(),
            Some("src/db.rs::50")
        );
        assert_eq!(
            tool_use_hint(&line(r#"{"filePath":"src/db.rs"}"#)).as_deref(),
            Some("src/db.rs")
        );
        assert_eq!(
            tool_use_hint(&line(r#"{"filePath":"src/db.rs","offset":0,"limit":0}"#)).as_deref(),
            Some("src/db.rs:0:0")
        );
    }

    #[test]
    fn opencode_non_read_hints_ignore_offset_and_limit() {
        let line = |tool: &str, input: &str| {
            r#"{"type":"tool_use","part":{"tool":""#.to_string()
                + tool
                + r#"","state":{"input":"#
                + input
                + r#"}}}"#
        };

        assert_eq!(
            tool_use_hint(&line("bash", r#"{"command":"cargo test","offset":1}"#)).as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            tool_use_hint(&line("grep", r#"{"pattern":"TODO","limit":10}"#)).as_deref(),
            Some("TODO")
        );
        assert_eq!(
            tool_use_hint(&line(
                "edit",
                r#"{"filePath":"src/db.rs","offset":10,"limit":20}"#
            ))
            .as_deref(),
            Some("src/db.rs")
        );
    }
}
