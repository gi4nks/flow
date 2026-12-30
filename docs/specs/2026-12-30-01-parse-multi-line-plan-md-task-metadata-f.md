# Spec: Parse multi-line `PLAN.md` task metadata (`Files:`/`Verify:`) reliably and harden step completion so only genuinely changed, Verify-passing work can auto-complete an unchecked task.

- **Date**: 2026-12-30 07:47:19 +0000
- **Branch**: flow/fix-multi-line-plan-md-task-pars-20261230
- **Status**: Completed (3/3 tasks)

## Goal

Parse multi-line `PLAN.md` task metadata (`Files:`/`Verify:`) reliably and harden step completion so only genuinely changed, Verify-passing work can auto-complete an unchecked task.

## Non-Negotiable Constraints

- Surgical `edit` on existing files; keep code minimal and clean under `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` (leave global lint/full suite/build to `flow complete`).
- Preserve single-line task parsing, `run_step_verify` signature, and fail-closed stall semantics; do NOT modify `PROGRESS.md`, unrelated runners, `~/.config/flow`, or `~/.local/state/flow/runs.db` in tests (use `tempfile::tempdir()`).
- Docs/ADRs/commits in English; per-task `Verify:` commands stay fast and module-targeted.

## Tasks

- [x] **T1**: In `src/engine/plan.rs`, extend `parse_plan` so continuation lines of a `- [ ] **T1**: ...` task block (indented sub-bullets and a trailing `| Files: ... | Verify: ...` line) are folded when extracting files and verify commands, stopping before the next task bullet or heading; keep existing single-line task parsing identical and never emit `missing executable Verify command` when Verify is on a continuation line. | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`
- [x] **T2**: Add focused unit tests in `src/engine/plan.rs` covering multi-line tasks with indented sub-bullets and trailing `| Files: ... | Verify: <shell command>` lines, single-line tasks (regression), and `validate_plan` producing zero missing-Verify warnings for both forms. | Files: `src/engine/plan.rs` | Verify: `cargo test engine::plan`
- [x] **T3**: In `src/engine/mod.rs`, capture the pre-step git status snapshot before step execution; when `after >= before` and `stats.abort_reason.is_none()`, use a small helper requiring an executable Verify command plus code changes relative to that snapshot, run Verify once deterministically, and mark the task checkbox done in `PLAN.md` only if it exits 0 (log a clear message); if Verify is missing or fails, preserve the existing fail-closed stall behavior; add a targeted unit test for the helper logic. | Files: `src/engine/mod.rs` | Verify: `cargo test engine`

## Execution Log

# Progress Log

## Goal
Fix multi-line PLAN.md task parsing for Files/Verify metadata and harden step completion against unchecked tasks: Keep code minimal, clean under cargo fmt and clippy (-D warnings). Do NOT modify PROGRESS.md, unrelated runners, or ~/.config/flow / ~/.local/state/flow/runs.db in tests. Micro-tasks: - T1: In src/engine/plan.rs, extend PLAN.md task parsing so continuation lines (indented sub-bullets or a trailing '| Files: ... | Verify: ...' line belonging to a '- [ ] **T1**: ...' task block) are folded when extracting files and verify commands, stopping before the next task bullet or heading. Keep existing single-line task parsing identical and do not emit 'missing executable Verify command' when Verify is present on a continuation line. | Files: src/engine/plan.rs | Verify: cargo test engine::plan - T2: Add focused unit tests in src/engine/plan.rs (or tests/ matching repo conventions) covering multi-line tasks with indented sub-bullets and trailing '| Files: ... | Verify: `...`' lines, single-line tasks (regression), and validate_plan producing zero missing-Verify warnings for both forms. | Files: src/engine/plan.rs | Verify: cargo test engine::plan - T3: In src/engine/mod.rs, when a step finishes without decreasing the unchecked task count (after >= before and stats.abort_reason.is_none()), if the target task has an executable Verify command AND the working tree has code changes relative to the pre-step snapshot, run the Verify command once deterministically and — only if it exits 0 — mark the task checkbox done in PLAN.md before proceeding (log a clear message). If Verify is missing or fails, preserve the existing fail-closed stall behavior. Add a targeted unit test for the helper logic. | Files: src/engine/mod.rs | Verify: cargo test engine

Next task: done

## T1 — In `src/engine/plan.rs`, extend `parse_plan` so continuation lines of a `- [ ] **T1**: ...` task block (indented sub-bullets and a trailing ` [2026-12-30 07:42:26]
- **Verify**: `cargo test engine::plan` passed (auto-verified by `flow`).

## T2 — Add focused unit tests in `src/engine/plan.rs` covering multi-line tasks with indented sub-bullets and trailing ` [2026-12-30 07:42:58]
- **Verify**: `cargo test engine::plan` passed (auto-verified by `flow`).

## T3 — In `src/engine/mod.rs`, capture the pre-step git status snapshot before step execution; when `after >= before` and `stats.abort_reason.is_none()`, use a small helper requiring an executable Verify command plus code changes relative to that snapshot, run Verify once deterministically, and mark the task checkbox done in `PLAN.md` only if it exits 0 (log a clear message); if Verify is missing or fails, preserve the existing fail-closed stall behavior; add a targeted unit test for the helper logic. [2026-12-30 07:47:07]
- **Verify**: `cargo test engine` passed (auto-verified by `flow`).
