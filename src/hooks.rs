//! Generic shell hook runner.
//!
//! Hooks are declarative shell commands declared in `[hooks]` config. The
//! runner executes them via `tokio::process::Command`, honoring timeout,
//! output cap, observe/enforce mode and fail-open/fail-closed semantics.
//! Unconfigured hooks (empty command) are completely silent no-ops.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::config::{HookConfig, HookMode};

/// Result of executing a single hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// `true` when the workflow may proceed.
    pub allowed: bool,
    /// Combined (stdout + stderr) hook output, truncated to `max_output_bytes`.
    pub output: String,
    /// Process exit code, if the hook ran to completion.
    pub exit_code: Option<i32>,
    /// Whether the hook was killed due to exceeding its timeout.
    pub timed_out: bool,
    /// Human-readable explanation when the hook is not allowed.
    pub message: Option<String>,
}

impl HookOutcome {
    fn silent_allow() -> Self {
        Self {
            allowed: true,
            output: String::new(),
            exit_code: None,
            timed_out: false,
            message: None,
        }
    }
}

/// Optional context injected into the hook environment and process directory.
pub struct HookContext<'a> {
    /// Working directory for the hook process (sets `current_dir`).
    pub repo_dir: Option<&'a Path>,
    /// Value for `FLOW_HOOK_CMD` (e.g. the command being verified).
    pub command: Option<&'a str>,
    /// Value for `FLOW_HOOK_GOAL` (the workflow goal).
    pub goal: Option<&'a str>,
}

/// Execute a hook, returning whether the workflow is allowed to proceed.
///
/// Semantics:
/// - Unconfigured hook (empty command): silent allow, no side effects.
/// - Exit code 0: allow.
/// - Non-zero exit (or spawn/timeout failure):
///   - `observe` mode: allow (hook output is captured for logging).
///   - `enforce` mode with `fail_open = false`: block.
///   - `enforce` mode with `fail_open = true`: allow.
pub async fn run_hook(hook: &HookConfig) -> HookOutcome {
    run_hook_with_context(
        hook,
        &HookContext {
            repo_dir: None,
            command: None,
            goal: None,
        },
    )
    .await
}

/// Execute a hook with optional context (`repo_dir`, `command`, `goal`).
///
/// When `repo_dir` is `Some`, the hook process runs with that working directory.
/// When `command` or `goal` are `Some`, the corresponding `FLOW_HOOK_CMD` or
/// `FLOW_HOOK_GOAL` environment variable is injected into the child process.
pub async fn run_hook_with_context(hook: &HookConfig, ctx: &HookContext<'_>) -> HookOutcome {
    let timeout = if hook.timeout_sec == 0 {
        None
    } else {
        Some(Duration::from_secs(hook.timeout_sec))
    };
    run_hook_with_timeout(hook, timeout, ctx).await
}

async fn run_hook_with_timeout(
    hook: &HookConfig,
    timeout: Option<Duration>,
    ctx: &HookContext<'_>,
) -> HookOutcome {
    if !hook.is_configured() {
        return HookOutcome::silent_allow();
    }

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&hook.command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(repo_dir) = ctx.repo_dir {
        cmd.current_dir(repo_dir);
    }
    if let Some(command) = ctx.command {
        cmd.env("FLOW_HOOK_CMD", command);
    }
    if let Some(goal) = ctx.goal {
        cmd.env("FLOW_HOOK_GOAL", goal);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return failure_outcome(
                hook,
                None,
                false,
                format!("spawn failed: {e}"),
                String::new(),
            )
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let wait_fut = async {
        let stdout: String = match stdout {
            Some(r) => read_capped(r, hook.max_output_bytes).await,
            None => String::new(),
        };
        let stderr: String = match stderr {
            Some(r) => read_capped(r, hook.max_output_bytes).await,
            None => String::new(),
        };
        let status = child.wait().await;
        (stdout, stderr, status)
    };

    let (stdout, stderr, status) = match timeout {
        None => wait_fut.await,
        Some(duration) => match tokio::time::timeout(duration, wait_fut).await {
            Ok(res) => res,
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return failure_outcome(
                    hook,
                    None,
                    true,
                    format!("hook timed out after {}s", hook.timeout_sec),
                    String::new(),
                );
            }
        },
    };

    let status = match status {
        Ok(status) => status,
        Err(e) => {
            return failure_outcome(
                hook,
                None,
                false,
                format!("wait failed: {e}"),
                String::new(),
            )
        }
    };

    let exit_code = status.code();
    let mut output = stdout;
    if !stderr.is_empty() {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&stderr);
    }

    if status.success() {
        HookOutcome {
            allowed: true,
            output,
            exit_code,
            timed_out: false,
            message: None,
        }
    } else {
        failure_outcome(
            hook,
            exit_code,
            false,
            format!("hook exited with code {exit_code:?}"),
            output,
        )
    }
}

/// Build the outcome for a hook failure, applying mode and fail-open rules.
fn failure_outcome(
    hook: &HookConfig,
    exit_code: Option<i32>,
    timed_out: bool,
    reason: String,
    output: String,
) -> HookOutcome {
    if hook.mode == HookMode::Observe || hook.fail_open {
        return HookOutcome {
            allowed: true,
            output,
            exit_code,
            timed_out,
            message: Some(reason),
        };
    }
    HookOutcome {
        allowed: false,
        output,
        exit_code,
        timed_out,
        message: Some(reason),
    }
}

/// Read a stream up to `cap` bytes; excess bytes are drained but discarded.
async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                if room > 0 {
                    let take = n.min(room);
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
            // Interrupted syscalls must not close the pipe early: dropping the
            // read end sends SIGPIPE/BrokenPipe to the child (same failure mode
            // as `drain_limited` in `src/runners/tools.rs`).
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    // Cut at a char boundary to guarantee valid UTF-8.
    let mut end = kept.len();
    while end > 0 && !is_char_boundary(&kept, end) {
        end -= 1;
    }
    String::from_utf8_lossy(&kept[..end]).into_owned()
}

fn is_char_boundary(bytes: &[u8], mut i: usize) -> bool {
    while i > 0 && i < bytes.len() {
        // UTF-8 continuation bytes end with 0b10xxxxxx.
        if bytes[i] & 0xC0 != 0x80 {
            return true;
        }
        i -= 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_script(dir: &tempfile::TempDir, body: &str) -> String {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = dir.path().join(format!("hook-{n}.sh"));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).expect("chmod");
        }
        path.to_string_lossy().into_owned()
    }

    fn hook(
        command: &str,
        mode: HookMode,
        timeout_sec: u64,
        cap: usize,
        fail_open: bool,
    ) -> HookConfig {
        HookConfig {
            command: command.to_string(),
            mode,
            timeout_sec,
            max_output_bytes: cap,
            fail_open,
        }
    }

    #[tokio::test]
    async fn unconfigured_hook_is_silent_allow() {
        let h = hook("", HookMode::Enforce, 5, 1024, false);
        let out = run_hook(&h).await;
        assert!(out.allowed);
        assert_eq!(out.exit_code, None);
        assert!(out.message.is_none());
        assert!(out.output.is_empty());
    }

    #[tokio::test]
    async fn exit_zero_allows() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "exit 0");
        let out = run_hook(&hook(&script, HookMode::Enforce, 5, 1024, false)).await;
        assert!(out.allowed);
        assert_eq!(out.exit_code, Some(0));
    }

    #[tokio::test]
    async fn non_zero_blocks_fail_closed_enforce() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "echo denied >&2; exit 3");
        let out = run_hook(&hook(&script, HookMode::Enforce, 5, 1024, false)).await;
        assert!(!out.allowed);
        assert_eq!(out.exit_code, Some(3));
        assert!(out.message.unwrap().contains("code"));
        assert!(out.output.contains("denied"));
    }

    #[tokio::test]
    async fn non_zero_allows_fail_open_enforce() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "exit 3");
        let out = run_hook(&hook(&script, HookMode::Enforce, 5, 1024, true)).await;
        assert!(out.allowed);
        assert_eq!(out.exit_code, Some(3));
        assert!(out.message.is_some());
    }

    #[tokio::test]
    async fn observe_mode_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "exit 1");
        let out = run_hook(&hook(&script, HookMode::Observe, 5, 1024, false)).await;
        assert!(out.allowed);
        assert_eq!(out.exit_code, Some(1));
    }

    #[tokio::test]
    async fn timeout_kills_hook_and_blocks_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "sleep 1");
        let ctx = HookContext {
            repo_dir: None,
            command: None,
            goal: None,
        };
        let out = run_hook_with_timeout(
            &hook(&script, HookMode::Enforce, 1, 1024, false),
            Some(Duration::from_millis(200)),
            &ctx,
        )
        .await;
        assert!(!out.allowed);
        assert!(out.timed_out);
    }

    #[tokio::test]
    async fn timeout_allows_fail_open() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "sleep 1");
        let ctx = HookContext {
            repo_dir: None,
            command: None,
            goal: None,
        };
        let out = run_hook_with_timeout(
            &hook(&script, HookMode::Enforce, 1, 1024, true),
            Some(Duration::from_millis(200)),
            &ctx,
        )
        .await;
        assert!(out.allowed);
        assert!(out.timed_out);
    }

    #[tokio::test]
    async fn output_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "yes hello | head -c 100000");
        let out = run_hook(&hook(&script, HookMode::Observe, 5, 32, true)).await;
        assert!(out.output.len() <= 32);
        assert!(!out.output.is_empty());
    }

    #[tokio::test]
    async fn captures_stdout_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(&dir, "echo out; echo err >&2");
        let out = run_hook(&hook(&script, HookMode::Observe, 5, 1024, false)).await;
        assert!(out.output.contains("out"));
        assert!(out.output.contains("err"));
    }

    #[tokio::test]
    async fn context_injects_env_vars() {
        let dir = tempfile::tempdir().unwrap();
        // Script echoes the env vars and pwd; we check output contains them.
        let script = write_script(
            &dir,
            "echo repo=$FLOW_HOOK_REPO; echo cmd=$FLOW_HOOK_CMD; echo goal=$FLOW_HOOK_GOAL; pwd",
        );
        // Use canonicalized path to handle potential symlink resolution (e.g., /tmp on macOS).
        let expected_path = dir.path().canonicalize().unwrap();
        let ctx = HookContext {
            repo_dir: Some(dir.path()),
            command: Some("cargo test"),
            goal: Some("pass tests"),
        };
        let out =
            run_hook_with_context(&hook(&script, HookMode::Observe, 5, 1024, false), &ctx).await;
        // Check env vars
        assert!(out.output.contains("repo="));
        assert!(out.output.contains("cmd=cargo test"));
        assert!(out.output.contains("goal=pass tests"));
        // current_dir should be set (pwd output should match expected_path)
        assert!(out.output.contains(&expected_path.display().to_string()));
    }

    #[tokio::test]
    async fn context_empty_no_env_vars() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(
            &dir,
            "echo repo=$FLOW_HOOK_REPO; echo cmd=$FLOW_HOOK_CMD; echo goal=$FLOW_HOOK_GOAL",
        );
        let ctx = HookContext {
            repo_dir: None,
            command: None,
            goal: None,
        };
        let out =
            run_hook_with_context(&hook(&script, HookMode::Observe, 5, 1024, false), &ctx).await;
        // Env vars should not be present (empty expansion)
        // We check that they are exactly "repo=" or "cmd=" or "goal=" (not "repo=/some/path")
        let lines: Vec<&str> = out.output.lines().collect();
        assert!(lines.contains(&"repo="));
        assert!(lines.contains(&"cmd="));
        assert!(lines.contains(&"goal="));
    }
}
