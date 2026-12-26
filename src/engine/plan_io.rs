use std::io::Write;
use std::path::{Path, PathBuf};

use crate::engine::plan::{parse_plan, PlanDocument, PlanTask};
use crate::error::FlowError;
use crate::ui::now_timestamp;

/// Read and parse a `PLAN.md` file from disk.
pub fn read_plan(plan_path: &Path) -> Result<PlanDocument, FlowError> {
    PlanDocument::from_file(plan_path)
}

/// Ticks the exact `PLAN.md` line of `task` (matching `- [ ] **<id>**` or the task title
/// when no id is available), leaving every other line — including other unchecked
/// tasks — untouched.
pub fn tick_task_line(plan_raw: &str, task: &PlanTask) -> String {
    let trailing_newline = plan_raw.ends_with('\n');
    let mut out: Vec<String> = Vec::with_capacity(plan_raw.lines().count());
    let mut ticked = false;
    for line in plan_raw.lines() {
        if !ticked {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("- [ ] ") {
                let matches = match task.id.as_deref() {
                    Some(id) => {
                        // The parser takes the first token of the bold prefix as `id`
                        // (e.g. "T4" from "**T4 (C — remove shims)**"), so match the
                        // bold prefix token rather than requiring a literal "**T4**".
                        let bold_id = rest
                            .strip_prefix("**")
                            .and_then(|after_open| {
                                after_open.find("**").map(|end| &after_open[..end])
                            })
                            .and_then(|bold| bold.split([' ', '—', ':']).next())
                            .map(str::trim);
                        bold_id == Some(id)
                            || rest.contains(&format!("**{id}**"))
                            || rest.starts_with(&format!("{id}:"))
                            || rest.starts_with(&format!("{id} "))
                    }
                    None => !task.title.is_empty() && rest.contains(&task.title),
                };
                if matches {
                    let indent_len = line.len() - trimmed.len();
                    out.push(format!("{}- [x] {}", &line[..indent_len], rest));
                    ticked = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    joined
}

/// Tick `task` inside `plan_raw`, persist to `plan_path`, and return the updated
/// `(raw, PlanDocument)` so callers do not have to re-read `PLAN.md`.
pub fn tick_task_in_doc(
    plan_path: &Path,
    plan_raw: &str,
    task: Option<&PlanTask>,
) -> Result<(String, PlanDocument), FlowError> {
    let ticked = match task {
        Some(t) => tick_task_line(plan_raw, t),
        None => plan_raw.replacen("- [ ] ", "- [x] ", 1),
    };
    std::fs::write(plan_path, &ticked)?;
    let doc = parse_plan(&ticked);
    Ok((ticked, doc))
}

/// Tick `task` (or the first unchecked task when `task` is `None`) in `plan_path`
/// and return the updated remaining unchecked task count.
pub fn tick_task_in_file(plan_path: &Path, task: Option<&PlanTask>) -> Result<usize, FlowError> {
    let raw = std::fs::read_to_string(plan_path)?;
    let (_, doc) = tick_task_in_doc(plan_path, &raw, task)?;
    Ok(doc.count_remaining())
}

/// Archive `PLAN.md` in `repo_dir` to `dest_path` if it exists.
/// Returns `Ok(Some(dest_path))` when archived, or `Ok(None)` if no `PLAN.md` is present.
pub fn archive_plan(repo_dir: &Path, dest_path: &Path) -> Result<Option<PathBuf>, FlowError> {
    let plan_path = repo_dir.join("PLAN.md");
    if !plan_path.is_file() {
        return Ok(None);
    }
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&plan_path, dest_path)?;
    Ok(Some(dest_path.to_path_buf()))
}

/// Ensure `PROGRESS.md` exists and is non-empty, initializing it from the goal and plan.
pub fn ensure_progress_initialized(repo_dir: &Path, goal: &str, doc: &PlanDocument) {
    let progress_path = repo_dir.join("PROGRESS.md");
    if progress_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&progress_path) {
            if !raw.trim().is_empty() {
                return;
            }
        }
    }
    let next_id = doc
        .next_task()
        .and_then(|t| t.id.as_deref())
        .unwrap_or("T1");
    let clean_goal = goal.split_whitespace().collect::<Vec<_>>().join(" ");
    let body = format!("# Progress Log\n\n## Goal\n{clean_goal}\n\nNext task: {next_id}\n");
    let _ = std::fs::write(&progress_path, body);
}

/// Append an auto-verified task completion entry to `PROGRESS.md` and update `Next task:`
/// using an already-known `next_label`, avoiding a redundant `PLAN.md` read.
pub fn append_progress_entry_with_next(
    repo_dir: &Path,
    task: Option<&PlanTask>,
    verify_cmd: &str,
    next_label: &str,
) {
    let progress_path = repo_dir.join("PROGRESS.md");
    let label = task_label(task);
    let entry = format!(
        "\n## {label} [{}]\n- **Verify**: `{verify_cmd}` passed (auto-verified by `flow`).\n",
        now_timestamp()
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&progress_path)
    {
        let _ = f.write_all(entry.as_bytes());
    }
    if let Ok(progress_raw) = std::fs::read_to_string(&progress_path) {
        let updated: String = progress_raw
            .lines()
            .map(|line| {
                if line.starts_with("Next task:") {
                    format!("Next task: {next_label}")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let _ = std::fs::write(&progress_path, updated);
    }
}

/// Append an auto-verified task completion entry to `PROGRESS.md` and update `Next task:`.
pub fn append_progress_entry(repo_dir: &Path, task: Option<&PlanTask>, verify_cmd: &str) {
    let next_label = std::fs::read_to_string(repo_dir.join("PLAN.md"))
        .ok()
        .and_then(|raw| {
            parse_plan(&raw)
                .next_task()
                .and_then(|t| t.id.as_deref().map(str::to_string))
        })
        .unwrap_or_else(|| "done".to_string());
    append_progress_entry_with_next(repo_dir, task, verify_cmd, &next_label);
}

/// Append a guardrail diagnostic note to `PROGRESS.md`.
pub fn append_progress_diagnostic(repo_dir: &Path, task: Option<&PlanTask>, note: &str) {
    let progress_path = repo_dir.join("PROGRESS.md");
    let label = task_label(task);
    let entry = format!(
        "\n## {label} [{}]\n- **Guardrail**: {note}\n",
        now_timestamp()
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&progress_path)
    {
        let _ = f.write_all(entry.as_bytes());
    }
}

fn task_label(task: Option<&PlanTask>) -> String {
    task.map(|t| match &t.id {
        Some(id) => format!("{id} — {}", t.title),
        None => t.title.clone(),
    })
    .unwrap_or_else(|| "Task".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn tick_task_in_file_updates_matching_task_and_counts_remaining() {
        let dir = tempdir().expect("tempdir");
        let plan_path = dir.path().join("PLAN.md");
        std::fs::write(
            &plan_path,
            "# Plan\n\n- [ ] **T1**: First task\n- [ ] **T2**: Second task\n",
        )
        .expect("write plan");

        let doc = read_plan(&plan_path).expect("read plan");
        let first = doc.next_task().expect("next task");
        let remaining = tick_task_in_file(&plan_path, Some(first)).expect("tick");
        assert_eq!(remaining, 1);

        let updated = std::fs::read_to_string(&plan_path).expect("read updated");
        assert!(updated.contains("- [x] **T1**: First task"));
        assert!(updated.contains("- [ ] **T2**: Second task"));
    }

    #[test]
    fn ensure_progress_and_append_entry_update_next_task() {
        let dir = tempdir().expect("tempdir");
        let plan_path = dir.path().join("PLAN.md");
        std::fs::write(
            &plan_path,
            "- [ ] **T1**: First task\n- [ ] **T2**: Second task\n",
        )
        .expect("write plan");

        let doc = read_plan(&plan_path).expect("read plan");
        ensure_progress_initialized(dir.path(), "Build feature\n  safely", &doc);
        let progress = std::fs::read_to_string(dir.path().join("PROGRESS.md")).expect("progress");
        assert!(progress.contains("Build feature safely"));
        assert!(progress.contains("Next task: T1"));

        let first = doc.next_task().expect("first");
        tick_task_in_file(&plan_path, Some(first)).expect("tick");
        append_progress_entry(dir.path(), Some(first), "cargo test");

        let updated = std::fs::read_to_string(dir.path().join("PROGRESS.md")).expect("updated");
        assert!(updated.contains("T1 — First task"));
        assert!(updated.contains("`cargo test` passed"));
        assert!(updated.contains("Next task: T2"));
    }

    #[test]
    fn append_progress_diagnostic_writes_guardrail_line() {
        let dir = tempdir().expect("tempdir");
        append_progress_diagnostic(dir.path(), None, "turn cap exceeded");
        let content = std::fs::read_to_string(dir.path().join("PROGRESS.md")).expect("progress");
        assert!(content.contains("- **Guardrail**: turn cap exceeded"));
    }

    #[test]
    fn tick_task_line_matches_bold_id_with_parenthetical_qualifier() {
        let raw = "- [x] **T1**: Done\n- [ ] **T4 (C — remove shims)**: Delete shims | Files: `src/ai.rs` | Verify: `cargo check`\n- [ ] **T5**: Next\n";
        let doc = parse_plan(raw);
        let t4 = doc
            .tasks
            .iter()
            .find(|t| t.id.as_deref() == Some("T4"))
            .expect("T4 task");
        let ticked = tick_task_line(raw, t4);
        assert!(
            ticked.contains("- [x] **T4 (C — remove shims)**"),
            "ticked={ticked}"
        );
        assert!(
            ticked.contains("- [ ] **T5**: Next"),
            "other task untouched: {ticked}"
        );
        assert_eq!(parse_plan(&ticked).count_remaining(), 1);
    }

    #[test]
    fn archive_plan_moves_existing_file_and_ignores_missing() {
        let dir = tempdir().expect("tempdir");
        let dest = dir.path().join("archive/PLAN-old.md");
        assert!(archive_plan(dir.path(), &dest).expect("missing").is_none());

        std::fs::write(dir.path().join("PLAN.md"), "- [x] **T1**: Done\n").expect("write plan");
        let archived = archive_plan(dir.path(), &dest).expect("archive");
        assert_eq!(archived.as_deref(), Some(dest.as_path()));
        assert!(!dir.path().join("PLAN.md").exists());
        assert!(dest.is_file());
    }
}
