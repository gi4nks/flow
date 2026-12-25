use std::path::Path;
use std::process::Command;
use std::time::Duration;

use chrono::Local;

use crate::error::FlowError;

pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_OUTPUT_CAP: usize = 256 * 1024;

pub(crate) async fn run_git_async(
    repo_dir: &Path,
    args: &[&str],
) -> Result<(bool, String, String), FlowError> {
    let mut child = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| FlowError::Integration("git", format!("failed to invoke git: {e}")))?;

    let stdout_fut = crate::runners::tools::drain_limited(child.stdout.take(), GIT_OUTPUT_CAP);
    let stderr_fut = crate::runners::tools::drain_limited(child.stderr.take(), GIT_OUTPUT_CAP);
    let wait_fut = child.wait();

    let joined = async { (stdout_fut.await, stderr_fut.await, wait_fut.await) };
    let (stdout, stderr, status) =
        tokio::time::timeout(GIT_TIMEOUT, joined)
            .await
            .map_err(|_| {
                FlowError::Integration(
                    "git",
                    format!("git {:?} timed out after {}s", args, GIT_TIMEOUT.as_secs()),
                )
            })?;
    let status = status
        .map_err(|e| FlowError::Integration("git", format!("failed to wait for git: {e}")))?;

    Ok((
        status.success(),
        String::from_utf8_lossy(&stdout).trim().to_string(),
        String::from_utf8_lossy(&stderr).trim().to_string(),
    ))
}

pub async fn is_git_repo_async(repo_dir: &Path) -> bool {
    run_git_async(repo_dir, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_ok_and(|(ok, out, _)| ok && out == "true")
}

pub async fn current_branch_async(repo_dir: &Path) -> Result<Option<String>, FlowError> {
    if !is_git_repo_async(repo_dir).await {
        return Ok(None);
    }
    let (ok, out, err) = run_git_async(repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    if !ok || out.is_empty() || out == "HEAD" {
        if !ok && !err.is_empty() {
            return Err(FlowError::Integration("git", err));
        }
        return Ok(None);
    }
    Ok(Some(out))
}

pub async fn head_sha_async(repo_dir: &Path) -> Option<String> {
    run_git_async(repo_dir, &["rev-parse", "HEAD"])
        .await
        .ok()
        .filter(|(ok, out, _)| *ok && !out.is_empty())
        .map(|(_, out, _)| out)
}

pub async fn status_snapshot_async(
    repo_dir: &Path,
    is_repo: bool,
) -> Result<GitStatusSnapshot, FlowError> {
    if !is_repo {
        return Ok(GitStatusSnapshot::clean());
    }
    let (ok, out, err) = run_git_async(repo_dir, &["status", "--porcelain"]).await?;
    if !ok {
        return Err(FlowError::Integration("git", err));
    }
    Ok(parse_status_porcelain(&out))
}

pub async fn has_dirty_code_changes_async(repo_dir: &Path) -> Result<bool, FlowError> {
    Ok(
        status_snapshot_async(repo_dir, is_git_repo_async(repo_dir).await)
            .await?
            .has_code_changes,
    )
}

/// Revert accidental working-tree mutations from a PLAN phase that started clean.
/// Call only when the run started with no dirty code changes; user work is never touched.
pub async fn revert_plan_working_tree_async(repo_dir: &Path) -> Result<(), FlowError> {
    if !is_git_repo_async(repo_dir).await {
        return Ok(());
    }
    for args in [&["checkout", "--", "."][..], &["clean", "-fd"][..]] {
        let (ok, _, err) = run_git_async(repo_dir, args).await?;
        if !ok {
            return Err(FlowError::Integration(
                "git",
                format!("git {} failed: {err}", args[0]),
            ));
        }
    }
    Ok(())
}

fn parse_status_porcelain(out: &str) -> GitStatusSnapshot {
    let mut paths = Vec::new();
    let mut has_code_changes = false;
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let path = line.get(3..).unwrap_or("").trim();
        if !path.is_empty() {
            paths.push(path.to_string());
            if path != "PLAN.md" && path != "PROGRESS.md" {
                has_code_changes = true;
            }
        }
    }
    GitStatusSnapshot {
        has_code_changes,
        paths,
    }
}

fn run_git(repo_dir: &Path, args: &[&str]) -> Result<(bool, String, String), FlowError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .output()
        .map_err(|e| FlowError::Integration("git", format!("failed to invoke git: {e}")))?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
        String::from_utf8_lossy(&out.stderr).trim().to_string(),
    ))
}

pub fn is_git_repo(repo_dir: &Path) -> bool {
    run_git(repo_dir, &["rev-parse", "--is-inside-work-tree"])
        .is_ok_and(|(ok, out, _)| ok && out == "true")
}

pub fn current_branch(repo_dir: &Path) -> Result<Option<String>, FlowError> {
    if !is_git_repo(repo_dir) {
        return Ok(None);
    }
    let (ok, out, err) = run_git(repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if !ok || out.is_empty() || out == "HEAD" {
        if !ok && !err.is_empty() {
            return Err(FlowError::Integration("git", err));
        }
        return Ok(None);
    }
    Ok(Some(out))
}

pub fn slugify_goal(goal: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for c in goal.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "task".to_string()
    } else {
        trimmed
    }
}

pub fn ensure_workflow_branch(
    repo_dir: &Path,
    goal: &str,
    base_branch: &str,
    prefix: &str,
) -> Result<Option<String>, FlowError> {
    let Some(cur) = current_branch(repo_dir)? else {
        return Ok(None);
    };
    if cur.starts_with(prefix) {
        return Ok(Some(cur));
    }
    if cur != base_branch {
        return Ok(None);
    }

    let date = Local::now().format("%Y%m%d").to_string();
    let slug = slugify_goal(goal);
    let target = format!("{prefix}{slug}-{date}");

    let (exists, _, _) = run_git(
        repo_dir,
        &["rev-parse", "--verify", &format!("refs/heads/{target}")],
    )?;
    let (ok, _, err) = if exists {
        run_git(repo_dir, &["checkout", &target])?
    } else {
        run_git(repo_dir, &["checkout", "-b", &target])?
    };
    if !ok {
        return Err(FlowError::Integration(
            "git",
            format!("failed to switch to branch {target}: {err}"),
        ));
    }
    Ok(Some(target))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatusSnapshot {
    pub has_code_changes: bool,
    pub paths: Vec<String>,
}

impl GitStatusSnapshot {
    pub fn clean() -> Self {
        Self::default()
    }

    pub fn has_plan_or_progress(&self) -> bool {
        self.paths
            .iter()
            .any(|p| p == "PLAN.md" || p == "PROGRESS.md")
    }
}

pub fn head_sha(repo_dir: &Path) -> Option<String> {
    run_git(repo_dir, &["rev-parse", "HEAD"])
        .ok()
        .filter(|(ok, out, _)| *ok && !out.is_empty())
        .map(|(_, out, _)| out)
}

pub fn status_snapshot(repo_dir: &Path, is_repo: bool) -> Result<GitStatusSnapshot, FlowError> {
    if !is_repo {
        return Ok(GitStatusSnapshot::clean());
    }
    let (ok, out, err) = run_git(repo_dir, &["status", "--porcelain"])?;
    if !ok {
        return Err(FlowError::Integration("git", err));
    }
    Ok(parse_status_porcelain(&out))
}

pub fn has_dirty_code_changes(repo_dir: &Path) -> Result<bool, FlowError> {
    Ok(status_snapshot(repo_dir, is_git_repo(repo_dir))?.has_code_changes)
}

pub fn commit_code_changes(repo_dir: &Path, message: &str) -> Result<Option<String>, FlowError> {
    commit_code_changes_opts(repo_dir, message, false)
}

pub fn commit_code_changes_opts(
    repo_dir: &Path,
    message: &str,
    no_verify: bool,
) -> Result<Option<String>, FlowError> {
    let snapshot = status_snapshot(repo_dir, is_git_repo(repo_dir))?;
    commit_code_changes_with_snapshot(repo_dir, message, no_verify, &snapshot)
}

pub fn commit_code_changes_with_snapshot(
    repo_dir: &Path,
    message: &str,
    no_verify: bool,
    snapshot: &GitStatusSnapshot,
) -> Result<Option<String>, FlowError> {
    if !snapshot.has_code_changes {
        return Ok(None);
    }
    let (ok, _, err) = run_git(repo_dir, &["add", "-A"])?;
    if !ok {
        return Err(FlowError::Integration(
            "git",
            format!("git add failed: {err}"),
        ));
    }
    if snapshot.has_plan_or_progress() {
        let _ = run_git(repo_dir, &["reset", "-q", "--", "PLAN.md", "PROGRESS.md"]);
    }

    let (nothing_staged, _, _) = run_git(repo_dir, &["diff", "--cached", "--quiet"])?;
    if nothing_staged {
        return Ok(None);
    }

    let args: Vec<&str> = if no_verify {
        vec!["commit", "--no-verify", "-m", message]
    } else {
        vec!["commit", "-m", message]
    };
    let (ok, _, err) = run_git(repo_dir, &args)?;
    if !ok {
        return Err(FlowError::Integration(
            "git",
            format!("git commit failed: {err}"),
        ));
    }
    let (_, sha, _) = run_git(repo_dir, &["rev-parse", "--short", "HEAD"])?;
    Ok(Some(sha))
}

pub fn last_commit_subjects(repo_dir: &Path, count: usize) -> Vec<String> {
    if !is_git_repo(repo_dir) {
        return Vec::new();
    }
    let n = format!("-n{count}");
    match run_git(repo_dir, &["log", &n, "--format=%s"]) {
        Ok((true, out, _)) => out
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

pub fn merge_workflow_branch(
    repo_dir: &Path,
    base_branch: &str,
    prefix: &str,
    strategy: &str,
) -> Result<Option<String>, FlowError> {
    let Some(cur) = current_branch(repo_dir)? else {
        return Ok(None);
    };
    if cur == base_branch || !cur.starts_with(prefix) {
        return Ok(None);
    }

    let (ok, _, err) = run_git(repo_dir, &["checkout", base_branch])?;
    if !ok {
        return Err(FlowError::Integration(
            "git",
            format!("failed to checkout {base_branch}: {err}"),
        ));
    }

    match strategy {
        "squash" => {
            let (ok, _, err) = run_git(repo_dir, &["merge", "--squash", &cur])?;
            if !ok {
                return Err(FlowError::Integration(
                    "git",
                    format!("git merge --squash {cur} failed: {err}"),
                ));
            }
            let (nothing_staged, _, _) = run_git(repo_dir, &["diff", "--cached", "--quiet"])?;
            if !nothing_staged {
                let msg = format!("feat(flow): merge {cur}");
                let (ok, _, err) = run_git(repo_dir, &["commit", "-m", &msg])?;
                if !ok {
                    return Err(FlowError::Integration(
                        "git",
                        format!("git commit after squash failed: {err}"),
                    ));
                }
            }
            let _ = run_git(repo_dir, &["branch", "-D", &cur]);
        }
        "ff-only" => {
            let (ok, _, err) = run_git(repo_dir, &["merge", "--ff-only", &cur])?;
            if !ok {
                return Err(FlowError::Integration(
                    "git",
                    format!("git merge --ff-only {cur} failed: {err}"),
                ));
            }
            let _ = run_git(repo_dir, &["branch", "-d", &cur]);
        }
        _ => {
            let msg = format!("Merge branch '{cur}' into {base_branch}");
            let (ok, _, err) = run_git(repo_dir, &["merge", "--no-ff", &cur, "-m", &msg])?;
            if !ok {
                return Err(FlowError::Integration(
                    "git",
                    format!("git merge --no-ff {cur} failed: {err}"),
                ));
            }
            let _ = run_git(repo_dir, &["branch", "-d", &cur]);
        }
    }

    Ok(Some(cur))
}
