use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::FlowError;
use crate::runners::{BoxFuture, PhaseRequest, PhaseResult, PhaseRunner, RunEvent};

/// Build the full argument list for a `pi -p` invocation.
///
/// Always passes `--no-skills`, `--no-context-files`, `--no-prompt-templates`, and `--no-session`
/// because flow already packs CONTEXT.md/AGENTS.md/ADRs and explicitly staged skills into the prompt,
/// while `pi -p` spawns a fresh process per phase and would otherwise re-discover context/prompt templates
/// and leave throwaway `.jsonl` session files in `~/.pi/agent/sessions/`.
pub fn build_phase_args(model: Option<&str>, req: &PhaseRequest) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        req.prompt.clone(),
        "--mode".to_string(),
        "json".to_string(),
    ];

    if let Some(m) = model {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    if let Some(skills_dir) = &req.skills_dir {
        args.push("--no-skills".to_string());
        args.push("--skill".to_string());
        args.push(skills_dir.display().to_string());
    } else if req.disable_default_skills {
        args.push("--no-skills".to_string());
    }

    // Always disable context files, prompt templates, and sessions for orchestrated runs.
    args.push("--no-context-files".to_string());
    args.push("--no-prompt-templates".to_string());
    args.push("--no-session".to_string());

    if req.disable_extensions {
        args.push("--no-extensions".to_string());
    }
    if req.disable_mcp {
        args.push("--no-mcp".to_string());
    }

    match req.tool_access {
        crate::runners::ToolAccess::ReadOnly => {
            args.push("--tools".to_string());
            args.push("read".to_string());
        }
        crate::runners::ToolAccess::PlanOnly => {
            args.push("--tools".to_string());
            args.push("read,write".to_string());
        }
        crate::runners::ToolAccess::Full => {}
    }

    if let Some(thinking) = &req.thinking {
        args.push("--thinking".to_string());
        args.push(thinking.clone());
    }

    args
}

#[derive(Debug, Clone)]
pub struct PiDevAdapter {
    pub binary: PathBuf,
    pub model: Option<String>,
}

impl Default for PiDevAdapter {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("pi"),
            model: None,
        }
    }
}

impl PiDevAdapter {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            model: None,
        }
    }

    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model.filter(|m| !m.trim().is_empty());
        self
    }
}

impl PhaseRunner for PiDevAdapter {
    fn name(&self) -> &str {
        "pi-dev"
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            let mut cmd = Command::new(&self.binary);
            cmd.args(build_phase_args(self.model.as_deref(), &req))
                .current_dir(&req.repo_dir)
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
            let stderr_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let _ = err_events.send(RunEvent::Error(trimmed.to_string())).await;
                    }
                }
            });

            let mut output_text = String::new();
            let mut lines = BufReader::new(stdout).lines();

            let repo_prefixes = RepoPrefixes::new(&req.repo_dir);
            let usage_adapter =
                std::sync::Arc::new(crate::runners::usage::PiDevUsageAdapter::default());
            let read_loop = async {
                while let Some(line) = lines.next_line().await? {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(ev) = parse_ndjson_line_with_prefixes(
                        trimmed,
                        Some(&repo_prefixes),
                        &usage_adapter,
                    ) {
                        if let RunEvent::TextDelta(ref delta) = ev {
                            output_text.push_str(delta);
                        }
                        let _ = events.send(ev).await;
                    }
                }
                Ok::<(), std::io::Error>(())
            };

            let wait_fut = async {
                read_loop.await?;
                let status = child.wait().await?;
                let _ = stderr_task.await;
                Ok::<std::process::ExitStatus, std::io::Error>(status)
            };

            let wait_res = if req.timeout_sec == 0 {
                Ok(wait_fut.await)
            } else {
                let timeout = Duration::from_secs(req.timeout_sec);
                tokio::time::timeout(timeout, wait_fut).await
            };

            match wait_res {
                Err(_) => {
                    let _ = child.kill().await;
                    Err(FlowError::Runner(format!(
                        "pi-dev timed out after {}s",
                        req.timeout_sec
                    )))
                }
                Ok(Err(io_err)) => Err(FlowError::Runner(format!("pi-dev I/O error: {io_err}"))),
                Ok(Ok(status)) => {
                    let code = status.code().unwrap_or(1);
                    if code != 0 {
                        return Err(FlowError::Runner(format!("pi-dev exited with code {code}")));
                    }
                    Ok(PhaseResult {
                        exit_code: code,
                        output_text,
                    })
                }
            }
        })
    }
}

pub fn parse_ndjson_line(line: &str) -> Option<RunEvent> {
    parse_ndjson_line_with_repo(line, None)
}

pub fn parse_ndjson_line_with_repo(
    line: &str,
    repo_dir: Option<&std::path::Path>,
) -> Option<RunEvent> {
    parse_ndjson_line_with_adapter(
        line,
        repo_dir,
        &crate::runners::usage::PiDevUsageAdapter::default(),
    )
}

struct RepoPrefixes {
    repo_prefix: String,
    cd_prefix: String,
}

impl RepoPrefixes {
    fn new(repo_dir: &std::path::Path) -> Self {
        let s = repo_dir.display().to_string();
        let trimmed = s.trim_end_matches('/');
        Self {
            repo_prefix: format!("{trimmed}/"),
            cd_prefix: format!("cd {trimmed} && "),
        }
    }
}

/// Parse one NDJSON line using a per-run [`PiDevUsageAdapter`] so cumulative
/// usage snapshots (`message_end`) can be de-duplicated across lines without
/// double counting against the final `agent_end` snapshot.
pub fn parse_ndjson_line_with_adapter(
    line: &str,
    repo_dir: Option<&std::path::Path>,
    usage_adapter: &crate::runners::usage::PiDevUsageAdapter,
) -> Option<RunEvent> {
    let prefixes = repo_dir.map(RepoPrefixes::new);
    parse_ndjson_line_with_prefixes(line, prefixes.as_ref(), usage_adapter)
}

fn parse_ndjson_line_with_prefixes(
    line: &str,
    repo_prefixes: Option<&RepoPrefixes>,
    usage_adapter: &crate::runners::usage::PiDevUsageAdapter,
) -> Option<RunEvent> {
    let val: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Some(RunEvent::Info(line.to_string())),
    };

    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    match ev_type {
        "turn_start" => Some(RunEvent::TurnStart),
        "message_update" => {
            let ame = val.get("assistantMessageEvent")?;
            let sub = ame.get("type").and_then(Value::as_str).unwrap_or("");
            match sub {
                "thinking_start" | "thinking_delta" => Some(RunEvent::Thinking),
                "text_delta" => {
                    let delta = ame.get("delta").and_then(Value::as_str).unwrap_or("");
                    if delta.is_empty() {
                        None
                    } else {
                        Some(RunEvent::TextDelta(delta.to_string()))
                    }
                }
                "error" => {
                    let msg = ame
                        .get("error")
                        .or_else(|| ame.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown assistant error");
                    Some(RunEvent::Error(msg.to_string()))
                }
                _ => None,
            }
        }
        "tool_execution_start" => {
            let tool = val
                .get("toolName")
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let hint = extract_tool_hint(val.get("args"), repo_prefixes);
            Some(RunEvent::ToolStart { tool, hint })
        }
        "tool_execution_end" => {
            let tool = val
                .get("toolName")
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let is_error = val.get("isError").and_then(Value::as_bool).unwrap_or(false);
            Some(RunEvent::ToolEnd {
                tool,
                is_error,
                message: None,
            })
        }
        "error" => {
            let msg = val
                .get("message")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| val.to_string());
            Some(RunEvent::Error(msg))
        }
        _ => {
            use crate::runners::usage::UsageAdapter;
            usage_adapter.parse_usage_json(&val)
        }
    }
}

fn extract_tool_hint(args: Option<&Value>, repo_prefixes: Option<&RepoPrefixes>) -> Option<String> {
    let obj = args?.as_object()?;

    for key in [
        "path",
        "file_path",
        "target_file",
        "Path",
        "file",
        "command",
        "pattern",
        "query",
    ] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str() {
                let mut cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some(prefixes) = repo_prefixes {
                    if let Some(rest) = cleaned.strip_prefix(prefixes.cd_prefix.as_str()) {
                        cleaned = rest.to_string();
                    }
                    if cleaned.contains(prefixes.repo_prefix.as_str()) {
                        cleaned = cleaned.replace(prefixes.repo_prefix.as_str(), "");
                    }
                }
                if cleaned.is_empty() {
                    continue;
                }
                return Some(cleaned);
            }
        }
    }
    None
}
