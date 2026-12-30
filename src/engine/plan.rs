use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;

use crate::error::FlowError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanTask {
    pub done: bool,
    pub id: Option<String>,
    pub title: String,
    pub files: Vec<String>,
    pub verify: Option<String>,
    pub raw_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDocument {
    pub goal: Option<String>,
    pub tasks: Vec<PlanTask>,
    pub raw: String,
}

impl PlanDocument {
    pub fn from_file(path: &Path) -> Result<Self, FlowError> {
        let raw = fs::read_to_string(path)?;
        Ok(parse_plan(&raw))
    }

    pub fn count_remaining(&self) -> usize {
        self.tasks.iter().filter(|t| !t.done).count()
    }

    pub fn count_done(&self) -> usize {
        self.tasks.iter().filter(|t| t.done).count()
    }

    pub fn next_task(&self) -> Option<&PlanTask> {
        self.tasks.iter().find(|t| !t.done)
    }
}

pub fn parse_plan(md: &str) -> PlanDocument {
    let mut goal: Option<String> = None;
    let mut in_goal = false;
    let mut tasks = Vec::new();

    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim();
            in_goal = heading.eq_ignore_ascii_case("Goal");
            i += 1;
            continue;
        }
        if is_task_start(line) {
            let first_line = line.trim_end();
            let mut continuations = Vec::new();
            let mut j = i + 1;
            while j < lines.len() && !is_task_block_boundary(lines[j]) {
                let trimmed = lines[j].trim();
                if trimmed.is_empty() {
                    // Skip blank lines only when more continuation lines follow.
                    let mut k = j + 1;
                    while k < lines.len() && lines[k].trim().is_empty() {
                        k += 1;
                    }
                    if k < lines.len()
                        && !is_task_block_boundary(lines[k])
                        && is_task_continuation_line(lines[k])
                    {
                        j = k;
                        continue;
                    }
                    break;
                }
                if !is_task_continuation_line(lines[j]) {
                    break;
                }
                continuations.push(trimmed);
                j += 1;
            }
            if append_task_from_block(&mut tasks, first_line, &continuations) {
                in_goal = false;
            }
            i = j;
            continue;
        }
        if in_goal && !trimmed.is_empty() && goal.is_none() {
            goal = Some(trimmed.trim_start_matches(['-', '*']).trim().to_string());
        }
        i += 1;
    }

    PlanDocument {
        goal,
        tasks,
        raw: md.to_string(),
    }
}

fn is_task_start(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("- [ ] ") || t.starts_with("- [x] ") || t.starts_with("- [X] ")
}

fn is_continuation_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('#')
        || is_task_start(line)
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("```")
        || trimmed.starts_with("---")
    {
        return false;
    }
    if let Some((num, _)) = trimmed.split_once(". ") {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    true
}

fn is_task_block_boundary(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('#') || is_task_start(line)
}

fn is_task_continuation_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with('|') {
        return true;
    }
    let indented = line.starts_with(' ') || line.starts_with('\t');
    if indented && (trimmed.starts_with("- ") || trimmed.starts_with("* ")) {
        return true;
    }
    is_continuation_line(line)
}

fn append_task_from_block(
    tasks: &mut Vec<PlanTask>,
    first_line: &str,
    continuations: &[&str],
) -> bool {
    let Some(mut task) = parse_task_line(first_line) else {
        return false;
    };
    let mut folded = first_line.to_string();
    let mut in_metadata = false;
    for line in continuations {
        let trimmed = line.trim();
        let is_sub_bullet = trimmed.starts_with("- ") || trimmed.starts_with("* ");
        if is_sub_bullet {
            in_metadata = false;
            continue;
        }
        if trimmed.starts_with('|')
            || trimmed.starts_with("Files:")
            || trimmed.starts_with("Verify:")
            || trimmed.contains("| Files:")
            || trimmed.contains("| Verify:")
        {
            in_metadata = true;
        } else if !in_metadata {
            continue;
        }
        folded.push(' ');
        folded.push_str(trimmed);
    }
    if folded != first_line {
        if let Some(meta) = parse_task_line(&folded) {
            task.files = meta.files;
            task.verify = meta.verify;
        }
    }
    tasks.push(task);
    true
}

fn parse_task_line(line: &str) -> Option<PlanTask> {
    let trimmed = line.trim_start();
    let (done, rest) = if let Some(r) = trimmed.strip_prefix("- [ ] ") {
        (false, r)
    } else if let Some(r) = trimmed.strip_prefix("- [x] ") {
        (true, r)
    } else {
        (true, trimmed.strip_prefix("- [X] ")?)
    };

    let parts = split_task_sections(rest);
    let head = parts.first().copied().unwrap_or(rest.trim());
    let (id, title) = extract_task_id(head);

    let mut files = Vec::new();
    let mut verify = None;
    for part in parts.iter().skip(1) {
        if let Some(f) = part.strip_prefix("Files:") {
            for item in f.split(',') {
                let cleaned = item.trim().trim_matches('`').trim();
                let lower = cleaned.to_lowercase();
                let is_empty_sentinel = cleaned.is_empty()
                    || cleaned.starts_with('(')
                    || lower == "none"
                    || lower.starts_with("none ")
                    || lower.starts_with("none(")
                    || lower == "nessuno"
                    || lower.starts_with("nessuno ")
                    || lower == "n/a"
                    || lower == "-";
                if !is_empty_sentinel {
                    files.push(cleaned.to_string());
                }
            }
        } else if let Some(v) = part.strip_prefix("Verify:") {
            let trimmed_v = v.trim();
            let extracted = if let Some(start) = trimmed_v.find('`') {
                let rest_v = &trimmed_v[start + 1..];
                if let Some(end) = rest_v.find('`') {
                    Some(rest_v[..end].trim())
                } else {
                    let cand = trimmed_v.trim_matches('`').trim();
                    looks_like_shell_command(cand).then_some(cand)
                }
            } else {
                let cand = trimmed_v.trim_matches('`').trim();
                looks_like_shell_command(cand).then_some(cand)
            };
            if let Some(cmd) = extracted.filter(|s| !s.is_empty()) {
                verify = Some(cmd.to_string());
            }
        }
    }

    Some(PlanTask {
        done,
        id,
        title,
        files,
        verify,
        raw_line: line.to_string(),
    })
}

fn looks_like_shell_command(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.ends_with('.') {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(mut first) = parts.next() else {
        return false;
    };
    while first.contains('=') && !first.starts_with('=') {
        let Some(next) = parts.next() else {
            return false;
        };
        first = next;
    }
    if first.contains('/') {
        return true;
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let full = dir.join(first);
                full.is_file()
            })
        })
        .unwrap_or(false)
}

fn split_task_sections(rest: &str) -> Vec<&str> {
    let mut sections = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in rest.char_indices() {
        if ch == '|' {
            let after = rest[idx + 1..].trim_start();
            if after.starts_with("Files:") || after.starts_with("Verify:") {
                sections.push(rest[start..idx].trim());
                start = idx + 1;
            }
        }
    }
    sections.push(rest[start..].trim());
    sections
}

fn extract_task_id(head: &str) -> (Option<String>, String) {
    if let Some(after_open) = head.strip_prefix("**") {
        if let Some(end_bold) = after_open.find("**") {
            let bold = after_open[..end_bold].trim();
            let after_bold = after_open[end_bold + 2..].trim();
            let title = after_bold
                .strip_prefix(':')
                .or_else(|| after_bold.strip_prefix('—'))
                .map(str::trim)
                .unwrap_or(after_bold);
            let id = bold
                .split([' ', '—', ':'])
                .next()
                .unwrap_or(bold)
                .to_string();
            return (
                Some(id),
                if title.is_empty() {
                    bold.to_string()
                } else {
                    title.to_string()
                },
            );
        }
    }
    (None, head.to_string())
}

pub fn validate_plan(doc: &PlanDocument, max_files_per_step: usize) -> Vec<String> {
    let mut warnings = Vec::new();
    for task in doc.tasks.iter().filter(|t| !t.done) {
        let label = task.id.as_deref().unwrap_or("task");
        if task.verify.is_none() {
            warnings.push(format!("{label}: missing executable Verify command"));
        }
        if task.files.len() > max_files_per_step {
            warnings.push(format!(
                "{label}: lists {} files (max_files_per_step = {max_files_per_step})",
                task.files.len()
            ));
        }
        for f in &task.files {
            if f.contains('*') || f.contains('?') {
                warnings.push(format!("{label}: wildcard path '{f}' should be concrete"));
            }
            if f.contains("..") || Path::new(f).is_absolute() {
                warnings.push(format!("{label}: unsafe path '{f}'"));
            }
        }
        if let Some(verify_cmd) = task.verify.as_deref() {
            let lower_v = verify_cmd.to_lowercase();
            if lower_v.contains("-d warnings") || lower_v.contains("make check") {
                warnings.push(format!(
                    "{label}: Verify command '{verify_cmd}' runs whole-repo strict lint/check; prefer a fast module-targeted command and leave global lint to `flow complete`"
                ));
            }
        }
        if looks_like_combined_signature_migration(task) {
            warnings.push(format!(
                "{label}: combines signature/sync-contract change with call-site migration and/or tests in one step; split into (A) new API/shim, (B) migrate call-sites per module, (C) remove shim & update tests"
            ));
        }
    }
    warnings
}

/// Decide whether the PLAN should be rewritten once (post-PLAN re-split gate).
///
/// Returns `true` only when there are gate warnings and the mode does not
/// explicitly request `"block"` (case-insensitive). In `"block"` mode the
/// caller must deny immediately instead of re-splitting.
/// Warnings that a single automatic PLAN re-split can actually resolve:
/// profile file-budget violations and whole-repo strict `Verify:` commands.
/// Per-task details such as a missing `Verify:` stay as ordinary gate warnings.
pub fn resplit_warnings(gate_warnings: &[String]) -> Vec<String> {
    gate_warnings
        .iter()
        .filter(|w| w.contains("max_files_per_step") || w.contains("whole-repo strict"))
        .cloned()
        .collect()
}

/// Decide whether to run the single automatic post-PLAN re-split round.
/// Always retry once on actionable density warnings, including under
/// `plan_gate_mode = "block"`: block is applied only if warnings persist
/// after that one re-split attempt.
pub fn should_resplit_plan(gate_warnings: &[String], _plan_gate_mode: Option<&str>) -> bool {
    !resplit_warnings(gate_warnings).is_empty()
}

/// Build the deterministic feedback prompt injected into the single extra
/// PLAN round, asking the planner to rewrite `PLAN.md` into atomic tasks.
pub fn format_plan_resplit_feedback(gate_warnings: &[String], max_files_per_step: usize) -> String {
    let mut out = String::new();
    out.push_str("PLAN GATE FEEDBACK: the current PLAN.md failed the automatic re-split gate. Rewrite PLAN.md so every task is atomic and respects the profile limits. Do not add new files, commands, or documentation.\n\n");
    out.push_str(&format!(
        "Constraints:\n- At most {max_files_per_step} concrete files per task\n- Concrete paths only (no wildcards, no '..', no absolute paths)\n- Each task must carry a fast, module-targeted `Verify:` command in backticks (no whole-repo `make check` or `-D warnings`)\n\nGate warnings to fix:\n"
    ));
    for w in gate_warnings {
        out.push_str("- ");
        out.push_str(w);
        out.push('\n');
    }
    out
}

/// Language-agnostic heuristic detecting tasks that mix a public contract/concurrency
/// change with call-site migration and test updates in the same micro-task.
fn looks_like_combined_signature_migration(task: &PlanTask) -> bool {
    let lower = task.title.to_lowercase();
    let changes_contract = [
        "sync -> async",
        "sync to async",
        "make async",
        "to async",
        "completablefuture",
        "promise<",
        "signature",
        "interface ",
        "trait ",
        "protocol ",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    let migrates_callers = [
        "call-site",
        "call site",
        "caller",
        "callers",
        "all call",
        "update all",
        "migrate",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    let touches_tests = lower.contains("test")
        || task
            .files
            .iter()
            .any(|f| f.contains("test") || f.contains("spec"));
    changes_contract && (migrates_callers && touches_tests)
}

pub fn archive_plan_to_spec(
    repo_dir: &Path,
    keep_ephemeral: bool,
) -> Result<Option<PathBuf>, FlowError> {
    let plan_path = repo_dir.join("PLAN.md");
    if !plan_path.is_file() {
        return Ok(None);
    }
    let doc = PlanDocument::from_file(&plan_path)?;
    let progress_path = repo_dir.join("PROGRESS.md");
    let progress_raw = if progress_path.is_file() {
        Some(fs::read_to_string(&progress_path)?)
    } else {
        None
    };

    let goal = doc
        .goal
        .clone()
        .filter(|g| !g.trim().is_empty())
        .unwrap_or_else(|| "Completed Plan".to_string());
    let now = Local::now();
    let date = now.format("%Y-%m-%d").to_string();
    let timestamp = now.format("%Y-%m-%d %H:%M:%S %z").to_string();
    let slug = slugify_spec(&goal);

    let specs_dir = repo_dir.join("docs").join("specs");
    fs::create_dir_all(&specs_dir)?;
    let mut seq = next_daily_spec_seq(&specs_dir, &date);
    let mut candidate = specs_dir.join(format!("{date}-{seq:02}-{slug}.md"));
    while candidate.exists() {
        seq += 1;
        candidate = specs_dir.join(format!("{date}-{seq:02}-{slug}.md"));
    }

    let branch = detect_branch_name(repo_dir);
    let done = doc.count_done();
    let total = doc.tasks.len();
    let status = if total > 0 && done == total {
        format!("Completed ({done}/{total} tasks)")
    } else {
        format!("In Progress ({done}/{total} tasks)")
    };

    let mut out = String::new();
    out.push_str(&format!("# Spec: {goal}\n\n"));
    out.push_str(&format!("- **Date**: {timestamp}\n"));
    out.push_str(&format!("- **Branch**: {branch}\n"));
    out.push_str(&format!("- **Status**: {status}\n\n"));
    out.push_str(&format!("## Goal\n\n{goal}\n\n"));

    if let Some(constraints) = extract_constraints_section(&doc.raw) {
        out.push_str(&format!(
            "## Non-Negotiable Constraints\n\n{constraints}\n\n"
        ));
    }

    out.push_str("## Tasks\n\n");
    if doc.tasks.is_empty() {
        out.push_str("_No structured tasks found._\n\n");
    } else {
        for t in &doc.tasks {
            out.push_str(&format!("{}\n", t.raw_line.trim_end()));
        }
        out.push('\n');
    }

    if let Some(prog) = progress_raw {
        let trimmed = prog.trim();
        if !trimmed.is_empty() {
            out.push_str(&format!("## Execution Log\n\n{trimmed}\n"));
        }
    }

    fs::write(&candidate, out)?;

    if !keep_ephemeral {
        let _ = fs::remove_file(&plan_path);
        if progress_path.is_file() {
            let _ = fs::remove_file(&progress_path);
        }
    }

    Ok(Some(candidate))
}

fn slugify_spec(goal: &str) -> String {
    let mut s = String::new();
    let mut prev_dash = false;
    for ch in goal.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !s.is_empty() {
            s.push('-');
            prev_dash = true;
        }
        if s.len() >= 40 {
            break;
        }
    }
    let trimmed = s.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "spec".to_string()
    } else {
        trimmed
    }
}

fn detect_branch_name(repo_dir: &Path) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string())
}

fn next_daily_spec_seq(specs_dir: &Path, date: &str) -> usize {
    let prefix = format!("{date}-");
    let Ok(entries) = fs::read_dir(specs_dir) else {
        return 1;
    };
    let mut max_seq = 0usize;
    let mut same_day_count = 0usize;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with(".md") {
            continue;
        }
        same_day_count += 1;
        let rest = &name[prefix.len()..];
        if let Some((num_part, _)) = rest.split_once('-') {
            if !num_part.is_empty() && num_part.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = num_part.parse::<usize>() {
                    max_seq = max_seq.max(n);
                }
            }
        }
    }
    max_seq.max(same_day_count) + 1
}

fn extract_constraints_section(raw: &str) -> Option<String> {
    let mut in_section = false;
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            if in_section {
                break;
            }
            if heading.to_ascii_lowercase().contains("constraint") {
                in_section = true;
            }
            continue;
        }
        if in_section {
            lines.push(line);
        }
    }
    let joined = lines.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_goal_and_tasks_with_files_and_verify() {
        let md = r#"
## Goal
Implement modular runner

## Tasks
- [x] **T1**: Scaffold crate | Files: `Cargo.toml`, `src/main.rs` | Verify: `cargo test`
- [ ] **T2**: Add parser | Files: `src/engine/plan.rs` | Verify: `cargo clippy`
"#;
        let doc = parse_plan(md);
        assert_eq!(doc.goal.as_deref(), Some("Implement modular runner"));
        assert_eq!(doc.tasks.len(), 2);
        assert_eq!(doc.count_done(), 1);
        assert_eq!(doc.count_remaining(), 1);
        let next = doc.next_task().expect("next task");
        assert_eq!(next.id.as_deref(), Some("T2"));
        assert_eq!(next.files, vec!["src/engine/plan.rs"]);
        assert_eq!(next.verify.as_deref(), Some("cargo clippy"));
    }

    #[test]
    fn parses_multiline_wrapped_task_with_files_and_verify() {
        let md = r#"
## Micro-Tasks
- [ ] **T1**: Aggiungere parametro opzionale `hour12` a `localTime()` e
  `evaluateTimezones()` in `src/lib/timezone-widget.ts` (formattazione 12h con AM/PM,
  compatibile con i test). | Files: `src/lib/timezone-widget.ts` | Verify: `npx vitest run tests/timezone-widget.test.ts && npm run type-check`
- [ ] **T2**: Aggiungere test | Files: `tests/timezone-widget.test.ts` | Verify: `npm test`
"#;
        let doc = parse_plan(md);
        assert_eq!(doc.tasks.len(), 2);
        let t1 = &doc.tasks[0];
        assert_eq!(t1.id.as_deref(), Some("T1"));
        assert_eq!(t1.files, vec!["src/lib/timezone-widget.ts"]);
        assert_eq!(
            t1.verify.as_deref(),
            Some("npx vitest run tests/timezone-widget.test.ts && npm run type-check")
        );
    }

    #[test]
    fn parses_multiline_task_with_indented_sub_bullets_and_trailing_metadata() {
        let md = r#"
## Active Task
- [ ] **T1**: Extend parser
  - Fold indented sub-bullets into the task block
  - Stop before the next task bullet or heading
  | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`
- [ ] **T2**: Update runner | Files: `src/engine/mod.rs` | Verify: `cargo test engine`

## Next Section
- Unchecked prose that must not become a task
"#;
        let doc = parse_plan(md);
        assert_eq!(doc.tasks.len(), 2);
        let t1 = &doc.tasks[0];
        assert!(!t1.done);
        assert_eq!(t1.id.as_deref(), Some("T1"));
        assert_eq!(t1.files, vec!["src/engine/plan.rs"]);
        assert_eq!(t1.verify.as_deref(), Some("cargo test engine::plan"));
        let t2 = &doc.tasks[1];
        assert!(!t2.done);
        assert_eq!(t2.id.as_deref(), Some("T2"));
        assert_eq!(t2.files, vec!["src/engine/mod.rs"]);
        assert_eq!(t2.verify.as_deref(), Some("cargo test engine"));
    }

    #[test]
    fn single_line_and_multiline_tasks_extract_identical_metadata() {
        let single = "- [ ] **T1**: Add tests | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`\n";
        let multiline = "\
- [ ] **T1**: Add tests
  - Cover indented sub-bullets
  | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`
";
        let doc_single = parse_plan(single);
        let doc_multiline = parse_plan(multiline);
        assert_eq!(doc_single.tasks.len(), 1);
        assert_eq!(doc_multiline.tasks.len(), 1);
        let s = &doc_single.tasks[0];
        let m = &doc_multiline.tasks[0];
        assert_eq!(s.done, m.done);
        assert_eq!(s.id, m.id);
        assert_eq!(s.files, m.files);
        assert_eq!(s.verify, m.verify);
        assert!(validate_plan(&doc_single, 3).is_empty());
        assert!(validate_plan(&doc_multiline, 3).is_empty());
    }

    #[test]
    fn validate_plan_has_no_missing_verify_warnings_for_multiline_and_single_line_forms() {
        let md = "\
- [ ] **T1**: Multi-line task
  - First sub-bullet
  - Second sub-bullet
  | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`
- [ ] **T2**: Single-line task | Files: `src/engine/mod.rs` | Verify: `cargo test engine`
";
        let doc = parse_plan(md);
        assert_eq!(doc.tasks.len(), 2);
        let warnings = validate_plan(&doc, 3);
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("missing executable Verify")),
            "unexpected missing Verify warning: {warnings:?}"
        );
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    }

    #[test]
    fn parses_verify_only_task_and_first_backtick_command() {
        let md = "- [ ] **T3**: Final verification | Files: none (verification only) | Verify: `npm run test && npm run lint` (or `flow complete`)\n";
        let doc = parse_plan(md);
        let t3 = doc.next_task().expect("t3");
        assert!(t3.files.is_empty());
        assert_eq!(t3.verify.as_deref(), Some("npm run test && npm run lint"));
    }

    #[test]
    fn ignores_prose_verify_without_backticks() {
        let md = "- [ ] **T1**: Diagnose | Files: `src/lib/rassegna.ts` | Verify: diagnostic output documented in commit message or scratch note; baseline tests pass.\n";
        let doc = parse_plan(md);
        let t1 = doc.next_task().expect("t1");
        assert_eq!(t1.verify, None);
    }

    #[test]
    fn validate_plan_reports_missing_verify_wildcards_and_excess_files() {
        let md = "\
- [ ] **T1**: Edit | Files: `src/*.rs`, `a.rs`, `b.rs`, `c.rs` | Verify: prose without backticks
- [x] **T2**: Done | Files: `x.rs` | Verify: `cargo test`
";
        let doc = parse_plan(md);
        let warnings = validate_plan(&doc, 3);
        assert!(warnings
            .iter()
            .any(|w| w.contains("T1: missing executable Verify")));
        assert!(warnings.iter().any(|w| w.contains("T1: lists 4 files")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("wildcard path 'src/*.rs'")));
    }

    #[test]
    fn validate_plan_warns_on_whole_repo_strict_lint_commands() {
        let md_make = "- [ ] **T1**: Edit | Files: `a.rs` | Verify: `make check`\n";
        let doc_make = parse_plan(md_make);
        let warnings_make = validate_plan(&doc_make, 3);
        assert!(warnings_make
            .iter()
            .any(|w| w.contains("whole-repo strict lint/check")
                && w.contains("make check")
                && w.contains("flow complete")));

        let md_clippy =
            "- [ ] **T2**: Edit | Files: `a.rs` | Verify: `cargo clippy -- -D warnings`\n";
        let doc_clippy = parse_plan(md_clippy);
        let warnings_clippy = validate_plan(&doc_clippy, 3);
        assert!(warnings_clippy
            .iter()
            .any(|w| w.contains("whole-repo strict lint/check")
                && w.contains("-D warnings")
                && w.contains("flow complete")));

        let md_clean = "- [ ] **T3**: Edit | Files: `a.rs` | Verify: `cargo test engine::plan`\n";
        let doc_clean = parse_plan(md_clean);
        let warnings_clean = validate_plan(&doc_clean, 3);
        assert!(
            !warnings_clean
                .iter()
                .any(|w| w.contains("whole-repo strict lint/check")),
            "unexpected whole-repo lint warning for clean command: {warnings_clean:?}"
        );
    }

    #[test]
    fn validate_plan_warns_on_unsafe_paths() {
        let md = "\
- [ ] **T1**: Edit | Files: `src/../secret.rs`, `/etc/passwd`, `src/clean.rs` | Verify: `cargo test`
";
        let doc = parse_plan(md);
        let warnings = validate_plan(&doc, 5);
        assert!(warnings
            .iter()
            .any(|w| w.contains("unsafe path 'src/../secret.rs'")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("unsafe path '/etc/passwd'")));
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("unsafe path 'src/clean.rs'")),
            "clean relative path should not warn: {warnings:?}"
        );
    }

    #[test]
    fn archives_plan_and_progress_to_docs_specs_and_cleans_ephemeral_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("PLAN.md"),
            "## Goal\nAdd monthly leaderboard\n\n## Non-Negotiable Constraints\n- Strict TypeScript\n\n## Micro-Tasks\n- [x] **T1**: Add tool | Files: `src/tools.ts` | Verify: `npm test`\n",
        )
        .expect("write plan");
        fs::write(
            dir.path().join("PROGRESS.md"),
            "# Progress Log\n- T1 done\n",
        )
        .expect("write progress");

        let spec_path = archive_plan_to_spec(dir.path(), false)
            .expect("archive ok")
            .expect("some spec");
        assert!(spec_path.is_file());
        let name = spec_path.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.ends_with("-01-add-monthly-leaderboard.md"),
            "got {name}"
        );
        let content = fs::read_to_string(&spec_path).expect("read spec");
        assert!(content.contains("# Spec: Add monthly leaderboard"));
        assert!(content.contains("- Strict TypeScript"));
        assert!(content.contains("- [x] **T1**: Add tool"));
        assert!(content.contains("## Execution Log"));
        assert!(content.contains("- T1 done"));
        assert!(!dir.path().join("PLAN.md").exists());
        assert!(!dir.path().join("PROGRESS.md").exists());

        // Second spec on the same day increments daily sequence to -02-
        fs::write(
            dir.path().join("PLAN.md"),
            "## Goal\nFix navbar\n\n## Micro-Tasks\n- [x] **T1**: Fix | Files: `src/nav.tsx` | Verify: `npm test`\n",
        )
        .expect("write second plan");
        let spec_path_2 = archive_plan_to_spec(dir.path(), false)
            .expect("archive 2 ok")
            .expect("some spec 2");
        let name2 = spec_path_2
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name2.ends_with("-02-fix-navbar.md"), "got {name2}");
    }
}

#[cfg(test)]
mod resplit_gate_tests {
    use super::{format_plan_resplit_feedback, should_resplit_plan};

    fn warnings() -> Vec<String> {
        vec!["T1: lists 9 files (max_files_per_step = 3)".to_string()]
    }

    #[test]
    fn resplits_with_warnings_and_default_mode() {
        assert!(should_resplit_plan(&warnings(), None));
    }

    #[test]
    fn resplits_with_warnings_and_warn_mode() {
        assert!(should_resplit_plan(&warnings(), Some("warn")));
    }

    #[test]
    fn resplits_with_warnings_even_in_block_mode() {
        assert!(should_resplit_plan(&warnings(), Some("block")));
        assert!(should_resplit_plan(&warnings(), Some("BLOCK")));
        assert!(should_resplit_plan(&warnings(), Some("Block")));
    }

    #[test]
    fn does_not_resplit_without_warnings() {
        assert!(!should_resplit_plan(&[], None));
        assert!(!should_resplit_plan(&[], Some("warn")));
        assert!(!should_resplit_plan(&[], Some("block")));
    }

    #[test]
    fn feedback_lists_warnings_and_limit_deterministically() {
        let ws = warnings();
        let fb = format_plan_resplit_feedback(&ws, 3);
        assert!(fb.contains("PLAN GATE FEEDBACK"));
        assert!(fb.contains("At most 3 concrete files per task"));
        assert!(fb.contains(&ws[0]));
        assert_eq!(fb, format_plan_resplit_feedback(&ws, 3));
    }
}
