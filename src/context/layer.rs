use crate::config::ContextConfig;
use crate::error::FlowError;
use std::path::{Path, PathBuf};
use std::time::Duration;

type FlowResult<T> = std::result::Result<T, FlowError>;

#[derive(Debug, Clone, Default)]
pub struct ContextCheckReport {
    pub context_exists: bool,
    pub lines: usize,
    pub approx_tokens: usize,
    pub adr_count: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ContextCheckReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

pub fn approx_tokens(text: &str) -> usize {
    crate::context::packer::estimate_tokens(text)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n... (truncated by context budget)");
    out
}

#[inline]
fn norm_byte(b: u8) -> u8 {
    if b == b'\\' {
        b'/'
    } else {
        b
    }
}

/// Simple, stack-agnostic glob matcher supporting `*`, `**`, and `?`.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    glob_match_bytes(pattern.as_bytes(), path.as_bytes())
}

fn glob_match_bytes(pat: &[u8], text: &[u8]) -> bool {
    let n = text.len();
    let mut curr = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    curr[0] = true;

    let mut pi = 0usize;
    while pi < pat.len() {
        let mut any_match = false;
        if pat[pi] == b'*' {
            // Check for `**` (matches across path separators)
            if pi + 1 < pat.len() && pat[pi + 1] == b'*' {
                pi += 2;
                if pi < pat.len() && norm_byte(pat[pi]) == b'/' {
                    pi += 1;
                }
                let mut seen = false;
                for j in 0..=n {
                    if curr[j] {
                        seen = true;
                    }
                    next[j] = seen;
                    if seen {
                        any_match = true;
                    }
                }
            } else {
                pi += 1;
                next[0] = curr[0];
                any_match = next[0];
                for j in 1..=n {
                    let m = curr[j] || (norm_byte(text[j - 1]) != b'/' && next[j - 1]);
                    next[j] = m;
                    if m {
                        any_match = true;
                    }
                }
            }
        } else if pat[pi] == b'?' {
            pi += 1;
            next[0] = false;
            for j in 1..=n {
                let m = curr[j - 1];
                next[j] = m;
                if m {
                    any_match = true;
                }
            }
        } else {
            let pb = norm_byte(pat[pi]);
            pi += 1;
            next[0] = false;
            for j in 1..=n {
                let m = curr[j - 1] && norm_byte(text[j - 1]) == pb;
                next[j] = m;
                if m {
                    any_match = true;
                }
            }
        }

        if !any_match {
            return false;
        }
        std::mem::swap(&mut curr, &mut next);
    }

    curr[n]
}

pub fn list_adr_titles(repo_dir: &Path, cfg: &ContextConfig) -> Vec<String> {
    let adr_path = repo_dir.join(&cfg.adr_dir);
    let Ok(entries) = std::fs::read_dir(adr_path) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    files.sort();

    let mut titles = Vec::new();
    for path in files {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let heading = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| {
                raw.lines()
                    .find(|l| l.trim_start().starts_with('#'))
                    .map(|l| l.trim_start_matches('#').trim().to_string())
            })
            .filter(|h| !h.is_empty());
        match heading {
            Some(h) => titles.push(format!("- `{name}` — {h}")),
            None => titles.push(format!("- `{name}`")),
        }
    }
    titles
}

/// Loads `CONTEXT.md` (capped to `max_tokens`) plus 1-line ADR titles for `plan`.
pub fn load_context_index(repo_dir: &Path, cfg: &ContextConfig) -> Option<String> {
    let mut sections = Vec::new();
    let ctx_path = repo_dir.join(&cfg.file);
    if ctx_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&ctx_path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let capped = truncate_chars(trimmed, cfg.max_tokens.saturating_mul(4));
                sections.push(format!("### Repository Context (`{}`)\n{capped}", cfg.file));
            }
        }
    }
    let adrs = list_adr_titles(repo_dir, cfg);
    if !adrs.is_empty() {
        sections.push(format!(
            "### Architecture Decision Records (`{}`)\n{}",
            cfg.adr_dir,
            adrs.join("\n")
        ));
    }
    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

/// Resolves `[context.rules]` matching any of `files` (inline text or `.md` file pointer).
pub fn match_rules_for_files(
    repo_dir: &Path,
    cfg: &ContextConfig,
    files: &[String],
) -> Vec<(String, String)> {
    if cfg.rules.is_empty() || files.is_empty() {
        return Vec::new();
    }
    let max_chars = cfg.max_rule_tokens.saturating_mul(4);
    let mut out = Vec::new();
    for (pattern, spec) in &cfg.rules {
        let matched = files.iter().any(|f| glob_matches(pattern, f));
        if !matched {
            continue;
        }
        let body = if spec.ends_with(".md") && !spec.contains('\n') {
            let rule_path = repo_dir.join(spec);
            std::fs::read_to_string(&rule_path)
                .map(|s| truncate_chars(s.trim(), max_chars))
                .unwrap_or_else(|_| format!("(missing rule file: `{spec}`)"))
        } else {
            truncate_chars(spec.trim(), max_chars)
        };
        if !body.is_empty() {
            out.push((pattern.clone(), body));
        }
    }
    out
}

pub fn format_step_rules(repo_dir: &Path, cfg: &ContextConfig, files: &[String]) -> Option<String> {
    let matched = match_rules_for_files(repo_dir, cfg, files);
    if matched.is_empty() {
        return None;
    }
    let mut lines = vec!["### Context Invariants for Task Files".to_string()];
    for (pattern, rule) in matched {
        lines.push(format!("- **`{pattern}`**: {rule}"));
    }
    Some(lines.join("\n"))
}

pub fn check_context_layer(
    repo_dir: &Path,
    cfg: &ContextConfig,
    repo_files: &[String],
) -> ContextCheckReport {
    let mut report = ContextCheckReport::default();
    let ctx_path = repo_dir.join(&cfg.file);
    if ctx_path.is_file() {
        report.context_exists = true;
        if let Ok(raw) = std::fs::read_to_string(&ctx_path) {
            report.lines = raw.lines().count();
            report.approx_tokens = approx_tokens(&raw);
            let line_hard_limit = cfg.max_lines.saturating_mul(120) / 100;
            let token_hard_limit = cfg.max_tokens.saturating_mul(120) / 100;
            if report.lines > line_hard_limit {
                report.errors.push(format!(
                    "`{}` has {} lines (max_lines = {}, hard limit = {}). Move details to rule files or ADRs.",
                    cfg.file, report.lines, cfg.max_lines, line_hard_limit
                ));
            } else if report.lines > cfg.max_lines {
                report.warnings.push(format!(
                    "`{}` has {} lines (max_lines = {}, soft warning up to {}). Consider moving details to ADRs.",
                    cfg.file, report.lines, cfg.max_lines, line_hard_limit
                ));
            }
            if report.approx_tokens > token_hard_limit {
                report.errors.push(format!(
                    "`{}` is ~{} tokens (max_tokens = {}, hard limit = {}). Compact it to keep prompts fast.",
                    cfg.file, report.approx_tokens, cfg.max_tokens, token_hard_limit
                ));
            } else if report.approx_tokens > cfg.max_tokens {
                report.warnings.push(format!(
                    "`{}` is ~{} tokens (max_tokens = {}, soft warning up to {}). Consider compacting or moving details to ADRs.",
                    cfg.file, report.approx_tokens, cfg.max_tokens, token_hard_limit
                ));
            }
        }
    } else {
        report.warnings.push(format!(
            "`{}` not found (run `flow context init` to create one).",
            cfg.file
        ));
    }

    report.adr_count = list_adr_titles(repo_dir, cfg).len();

    for (pattern, spec) in &cfg.rules {
        if spec.ends_with(".md") && !spec.contains('\n') && !repo_dir.join(spec).is_file() {
            report
                .errors
                .push(format!("Rule `{pattern}` points to missing file `{spec}`."));
        }
        if !repo_files.is_empty() && !repo_files.iter().any(|f| glob_matches(pattern, f)) {
            report.warnings.push(format!(
                "Rule glob `{pattern}` matches 0 tracked files in repository."
            ));
        }
    }

    report
}

pub fn init_context_skeleton(
    repo_dir: &Path,
    cfg: &ContextConfig,
    force: bool,
) -> FlowResult<PathBuf> {
    let path = repo_dir.join(&cfg.file);
    if path.exists() && !force {
        return Err(FlowError::Config(format!(
            "{} already exists (use --force to overwrite)",
            cfg.file
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = "\
# Repository Context

> Keep this file short (under 100 lines). Link detailed rules from `.flow.toml` `[context.rules]`.

## Architecture
- Describe the top-level modules/directories and how they interact.

## Shared Helpers (Reuse First)
- List reusable utilities, error helpers, UI primitives, and test helpers.

## Domain Invariants
- List 3–7 rules that every change must respect.
";
    std::fs::write(&path, body)?;
    Ok(path)
}

pub fn create_adr_file(repo_dir: &Path, cfg: &ContextConfig, title: &str) -> FlowResult<PathBuf> {
    let adr_dir = repo_dir.join(&cfg.adr_dir);
    std::fs::create_dir_all(&adr_dir)?;
    let mut max_num = 0u32;
    if let Ok(entries) = std::fs::read_dir(&adr_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Some(prefix) = name.split('-').next() {
                    if let Ok(n) = prefix.parse::<u32>() {
                        max_num = max_num.max(n);
                    }
                }
            }
        }
    }
    let slug: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let next_num = max_num + 1;
    let num_str = format!("{next_num:03}");
    let date_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let filename = format!("{num_str}-{slug}.md");
    let path = adr_dir.join(filename);
    let body = if let Some(tpl_rel) = &cfg.adr_template {
        let tpl_path = repo_dir.join(tpl_rel);
        if tpl_path.is_file() {
            let tpl = std::fs::read_to_string(&tpl_path)?;
            tpl.replace("{{NUMBER}}", &num_str)
                .replace("{{TITLE}}", title)
                .replace("{{DATE}}", &date_str)
        } else {
            return Err(FlowError::Config(format!(
                "ADR template file not found: {tpl_rel}"
            )));
        }
    } else {
        format!(
            "# ADR {num_str}: {title}\n\n- **Status**: accepted\n- **Date**: {date_str}\n\n## Context\nDescribe the problem or constraint.\n\n## Decision\nDescribe the chosen approach.\n\n## Consequences\nTrade-offs and follow-up invariants.\n\n## Scope / Files\n- List affected paths or globs.\n"
        )
    };
    std::fs::write(&path, body)?;
    Ok(path)
}

/// Builds a compact, diff-driven prompt to update `CONTEXT.md` using replace-don't-append rules.
pub fn build_context_sync_prompt(
    repo_dir: &Path,
    cfg: &ContextConfig,
    diff_stat: &str,
    recent_commits: &str,
) -> String {
    let current = std::fs::read_to_string(repo_dir.join(&cfg.file)).unwrap_or_default();
    let adrs = list_adr_titles(repo_dir, cfg);
    let adr_block = if adrs.is_empty() {
        "(none)".to_string()
    } else {
        adrs.join("\n")
    };
    format!(
        "Update `{}` surgically to reflect recent architectural or helper changes.\n\
         Rules:\n\
         - REPLACE or UPDATE existing bullets in-place; do NOT append chronological logs.\n\
         - Remove stale file paths or obsolete rules.\n\
         - Keep `{}` <= {} lines and <= ~{} tokens.\n\
         - Write documentation in English.\n\n\
         ## Recent Commits\n{}\n\n\
         ## Git Diff Stat\n{}\n\n\
         ## Current ADRs\n{}\n\n\
         ## Current `{}`\n```markdown\n{}\n```\n",
        cfg.file,
        cfg.file,
        cfg.max_lines,
        cfg.max_tokens,
        recent_commits.trim(),
        diff_stat.trim(),
        adr_block,
        cfg.file,
        current.trim()
    )
}

/// Deterministic, bounded listing of git-tracked files, capped to `limit` lines.
/// Returns `None` outside a git repo, on timeout, or when no tracked files remain.
pub async fn repo_file_map(repo_dir: &Path, limit: usize) -> Option<String> {
    let mut child = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["ls-files"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let stdout_fut = crate::runners::tools::drain_limited(child.stdout.take(), 256 * 1024);
    let wait_fut = child.wait();
    let (stdout, status) = tokio::time::timeout(Duration::from_secs(15), async {
        (stdout_fut.await, wait_fut.await)
    })
    .await
    .ok()?;
    if !status.ok()?.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&stdout);
    let files: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "PLAN.md" && *l != "PROGRESS.md")
        .collect();
    if files.is_empty() {
        return None;
    }
    // Deterministic alphabetical order (no goal-based ranking) so prompts keep
    // a stable prefix for KV cache reuse across runs.
    let total = files.len();
    let mut sorted: Vec<&str> = files;
    sorted.sort_unstable();
    let shown: Vec<&str> = sorted.iter().copied().take(limit).collect();
    let mut text = shown.join("\n");
    if total > limit {
        text.push_str(&format!("\n... ({} more files)", total - limit));
    }
    Some(text)
}

/// Renders a prompt template with the bounded Context Layer injected into the
/// static prefix, keeping the dynamic value at the tail for prefix-cache reuse.
///
/// `$@` marks the dynamic value position (typically on the last line, e.g.
/// `Requirement:\n$@`). `## Context Layer`, `## Repository Files`, and an
/// optional `extra_prefix` (e.g. `## Historical Context`) are appended to the
/// static prefix before the dynamic suffix. When `$@` is absent, a
/// `Requirement:\n<dynamic_value>` suffix is appended instead.
pub async fn render_prompt_with_context(
    repo_dir: &Path,
    cfg: &ContextConfig,
    template: &str,
    extra_prefix: Option<&str>,
    dynamic_value: &str,
) -> String {
    let (static_prefix, dynamic_suffix) = match template.split_once("$@") {
        Some((head, tail)) => {
            let head = head.trim_end();
            // Keep a trailing label line (e.g. `Requirement:`) adjacent to the
            // dynamic value so injected context stays in the static prefix.
            let (prefix, label) = match head.rsplit_once("\n\n") {
                Some((prefix, label))
                    if !label.contains('\n') && label.trim_end().ends_with(':') =>
                {
                    (prefix, format!("{}\n", label.trim_end()))
                }
                _ => (head, String::new()),
            };
            (
                prefix.trim_end().to_string(),
                Some(format!("{label}$@{tail}").replace("$@", dynamic_value)),
            )
        }
        None => (template.trim_end().to_string(), None),
    };

    let mut prompt = static_prefix;
    if let Some(ctx_layer) = load_context_index(repo_dir, cfg) {
        prompt.push_str(&format!("\n\n## Context Layer\n{ctx_layer}"));
    }
    if let Some(file_map) = repo_file_map(repo_dir, 120).await {
        prompt.push_str(&format!("\n\n## Repository Files\n{file_map}"));
    }
    if let Some(extra) = extra_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\n\n{extra}"));
    }
    match dynamic_suffix {
        Some(suffix) => prompt.push_str(&format!(
            "\n\n{}",
            suffix.trim_start_matches('\n').trim_end()
        )),
        None => prompt.push_str(&format!("\n\nRequirement:\n{dynamic_value}")),
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git_repo(repo_dir: &Path) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["init", "-q"])
            .status()
            .expect("run git init");
        assert!(status.success());
    }

    fn stage_files(repo_dir: &Path) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["add", "-A"])
            .status()
            .expect("run git add");
        assert!(status.success());
    }

    #[tokio::test]
    async fn repo_file_map_is_deterministic_bounded_and_graceful() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(repo_file_map(dir.path(), 10).await, None);

        init_git_repo(dir.path());
        std::fs::write(dir.path().join("PLAN.md"), "plan").unwrap();
        std::fs::write(dir.path().join("PROGRESS.md"), "progress").unwrap();
        for name in ["src/c.rs", "src/a.rs", "src/b.rs"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "content").unwrap();
        }
        stage_files(dir.path());

        assert_eq!(
            repo_file_map(dir.path(), 2).await,
            Some("src/a.rs\nsrc/b.rs\n... (1 more files)".to_string())
        );
        assert_eq!(
            repo_file_map(dir.path(), 10).await,
            Some("src/a.rs\nsrc/b.rs\nsrc/c.rs".to_string())
        );
    }

    #[tokio::test]
    async fn render_prompt_with_context_injects_context_before_dynamic_value() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let cfg = ContextConfig::default();
        std::fs::write(repo.join("CONTEXT.md"), "# Repo Context\nKeep it lean.").unwrap();
        std::fs::create_dir_all(repo.join("docs/adr")).unwrap();
        std::fs::write(
            repo.join("docs/adr/001-example.md"),
            "# ADR 001: Example\n\nAccepted.",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn go() {}").unwrap();
        init_git_repo(repo);
        stage_files(repo);

        let template = "Static instructions.\n\nRequirement:\n$@";
        let prompt = render_prompt_with_context(
            repo,
            &cfg,
            template,
            Some("## Historical Context\nPast notes"),
            "Build feature X",
        )
        .await;

        assert!(!prompt.contains("$@"));
        assert!(prompt.starts_with("Static instructions."));
        let pos_ctx = prompt.find("## Context Layer").unwrap();
        let pos_files = prompt.find("## Repository Files").unwrap();
        let pos_extra = prompt.find("## Historical Context\nPast notes").unwrap();
        let pos_req = prompt.find("Requirement:\nBuild feature X").unwrap();
        assert!(pos_ctx < pos_files);
        assert!(pos_files < pos_extra);
        assert!(pos_extra < pos_req);
        assert!(prompt[pos_ctx..pos_files].contains("Keep it lean."));
        assert!(prompt[pos_ctx..pos_files].contains("001-example.md"));
        assert!(prompt[pos_files..pos_extra].contains("src/lib.rs"));
        assert!(prompt.ends_with("Requirement:\nBuild feature X"));
    }

    #[tokio::test]
    async fn render_prompt_with_context_falls_back_when_placeholder_absent() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = render_prompt_with_context(
            dir.path(),
            &ContextConfig::default(),
            "Static instructions.",
            None,
            "Goal Y",
        )
        .await;
        assert_eq!(prompt, "Static instructions.\n\nRequirement:\nGoal Y");
    }

    #[tokio::test]
    async fn render_prompt_with_context_prefix_is_byte_identical_across_requests() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let cfg = ContextConfig::default();
        std::fs::write(repo.join("CONTEXT.md"), "# Repo Context\nStable.").unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}").unwrap();
        init_git_repo(repo);
        stage_files(repo);

        let template = "Static instructions.\n\nRequirement:\n$@";
        let extra = Some("## Extra\nStable block");
        let first =
            render_prompt_with_context(repo, &cfg, template, extra, "First dynamic goal").await;
        let second = render_prompt_with_context(
            repo,
            &cfg,
            template,
            extra,
            "Second completely different goal",
        )
        .await;

        let marker = "Requirement:\n";
        let p1 = first.split_once(marker).expect("marker in first").0;
        let p2 = second.split_once(marker).expect("marker in second").0;
        assert_eq!(
            p1, p2,
            "prompt prefix must stay byte-identical across requests"
        );
        assert!(first.ends_with("First dynamic goal"));
        assert!(second.ends_with("Second completely different goal"));
    }

    #[test]
    fn check_context_layer_uses_twenty_percent_soft_warning_band() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let cfg = ContextConfig {
            max_lines: 10,
            max_tokens: 100,
            ..ContextConfig::default()
        };

        // 11 lines (<= 12 hard limit) and ~110 tokens (<= 120 hard limit) -> warnings only.
        let warn_body = (0..11)
            .map(|i| format!("line-{i:02} {}", "x".repeat(31)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(repo.join("CONTEXT.md"), warn_body).unwrap();
        let warn_report = check_context_layer(repo, &cfg, &[]);
        assert!(warn_report.is_ok(), "soft band should not fail check");
        assert!(
            warn_report.warnings.len() >= 2,
            "expected line and token warnings"
        );

        // 13 lines (> 12) and > 120 tokens -> hard errors.
        let err_body = (0..13)
            .map(|i| format!("line-{i:02} {}", "x".repeat(35)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(repo.join("CONTEXT.md"), err_body).unwrap();
        let err_report = check_context_layer(repo, &cfg, &[]);
        assert!(!err_report.is_ok(), "exceeding +20% hard limit must fail");
        assert!(
            err_report.errors.len() >= 2,
            "expected line and token errors"
        );
    }

    #[test]
    fn load_context_index_respects_profile_max_context_tokens_override() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let content = "a".repeat(800);
        std::fs::write(repo.join("CONTEXT.md"), &content).unwrap();

        let base = ContextConfig {
            max_tokens: 50,
            ..ContextConfig::default()
        };
        let base_rendered = load_context_index(repo, &base).unwrap();
        let widened = base.with_profile_cap(Some(200));
        let widened_rendered = load_context_index(repo, &widened).unwrap();
        assert!(widened_rendered.len() > base_rendered.len());

        let tightened = base.with_profile_cap(Some(20));
        let tightened_rendered = load_context_index(repo, &tightened).unwrap();
        assert!(tightened_rendered.len() < base_rendered.len());
    }
}
