# Spec: Add a single automatic post-PLAN re-split gate in `flow` so that when `validate_plan` reports warnings and `plan_gate_mode` is not explicitly `"block"`, `flow` re-invokes the plan phase at most once with the exact warnings as feedback to rewrite `PLAN.md` into atomic, verifiable tasks.

- **Date**: 2026-12-28 07:46:42 +0000
- **Branch**: flow/post-plan-automatic-re-split-gat-20261228
- **Status**: In Progress (2/3 tasks)

## Goal

Add a single automatic post-PLAN re-split gate in `flow` so that when `validate_plan` reports warnings and `plan_gate_mode` is not explicitly `"block"`, `flow` re-invokes the plan phase at most once with the exact warnings as feedback to rewrite `PLAN.md` into atomic, verifiable tasks.

## Non-Negotiable Constraints

- Keep changes minimal and surgical; do not modify `src/config/mod.rs` (existing `plan_gate_mode = "warn"|"block"` stays backwards compatible).
- Do NOT add any new user-facing spec-check command, spec template file, or extra documentation file.
- Bound the post-PLAN re-split strictly to at most ONE extra round (no loops).
- If `plan_gate_mode` is `"block"` (case-insensitive), do NOT re-split — fail immediately with `FlowError::PolicyDenied`.
- Avoid Clippy 1.101 lazy-closure `.then(|| ...)` warnings (prefer `then_some`).
- Keep `CONTEXT.md` strictly under 100 lines (replace-don't-append) and pass `flow context check`.
- Keep per-task `Verify:` commands fast and targeted; leave `make check` to `flow complete`.

## Tasks

- [x] **T1**: Add pure helpers `should_resplit_plan(gate_warnings: &[String], plan_gate_mode: Option<&str>) -> bool` and `format_plan_resplit_feedback(gate_warnings: &[String], max_files_per_step: usize) -> String` with deterministic unit tests covering default/`"warn"` + warnings → `true`, `"block"` (case-insensitive) + warnings → `false`, and empty warnings → `false`. | Files: `src/engine/plan.rs` | Verify: `cargo test --lib engine::plan`
- [x] **T2**: Wire the single automatic post-PLAN re-split pass in `run_plan_phase` (deferring `drop(staged_dir)` until after the optional re-split, accumulating timings/usage, re-parsing/re-validating `PLAN.md` once, printing `✓ Plan Gate: re-split resolved N warning(s)` when clean, and honoring `plan_gate_mode` when warnings remain or on initial `"block"`), plus deterministic mock-runner tests covering warnings + default mode (1 re-split), warnings + `"block"` (0 re-splits, immediate `PolicyDenied`), no warnings (0 re-splits), and persistent warnings (bounded to 1 re-split). | Files: `src/engine/mod.rs`, `src/engine/plan.rs` | Verify: `cargo test --lib engine::tests`
- [ ] **T3**: Update `CONTEXT.md` (replace-don't-append, keep <100 lines) and `docs/adr/023-early-inefficiency-guardrails-and-local-turn-budgets.md` to document the post-PLAN automatic re-split gate decision and scope. | Files: `CONTEXT.md`, `docs/adr/023-early-inefficiency-guardrails-and-local-turn-budgets.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Post-PLAN automatic re-split gate (G5) in `flow` (/srv/data/Projects/github/gi4nks/pi-flow), so a local step profile cannot be handed an over-dense PLAN.md produced by its own planner. Keep user goals high-level: do NOT add any spec-check command, spec template file, or extra documentation file for users to maintain. `--bump skip`, `flow complete --bump skip -y` (archive spec, commit, merge, push to `origin` and `github`, `make install`). Scope: `src/engine/mod.rs`, `src/engine/plan.rs`, `src/config/mod.rs` (only if a new mode is needed), `CONTEXT.md` (<100 lines, `flow context check`) and tests. Clippy 1.101 on GitHub CI: avoid `.then(|| ...)` lazy-closure warnings (prefer `then_some`). Evidence / root cause: - `src/context/packer.rs:88-93` only pushes a warning `task references N files, exceeding max_files_per_step (M)`; it never forces PLAN to split. - `src/engine/plan.rs:250` `validate_plan(&doc, max_files_per_step)` already detects (a) missing `Verify:`, (b) `task.files.len() > max_files_per_step`, (c) wildcard/unsafe paths, (d) whole-repo strict `Verify:` (`make check`, `-d warnings`). - `src/engine/mod.rs:449-470` prints `Plan Gate warning:` for each and only blocks when `plan_gate_mode = "block"` (`src/config/mod.rs:293,842,859`). There is **no automatic re-split round**. - Observed in job #167: a cross-cutting goal planned by `local-native` produced a single 40-turn / 33-minute T1 referencing too many files and broke three things. With `[workflows.hybrid-native]` (`plan = "agy"`, `step = "local-native"`) the planner is strong, but profile limits still must be enforced after PLAN. Implement: 1. Immediately after `validate_plan(&doc, ctx_opts.max_files_per_step)` in `src/engine/mod.rs`, if warnings are non-empty and `plan_gate_mode` is not explicitly `"block"`, perform **at most ONE** extra PLAN round: re-invoke the same plan phase with the exact `gate_warnings` injected as feedback (e.g. via `dynamic_extra` / `HookContext` prompt section) asking the planner to rewrite `PLAN.md` into atomic tasks respecting `max_files_per_step`, concrete paths and fast module-targeted `Verify:` commands. Then re-parse `PLAN.md` and re-run `validate_plan` exactly once. No loops, no extra files, no new user-facing command. 2. If the second pass is clean, emit a concise `✓ Plan Gate: re-split resolved N warning(s)` line and enter the step loop; if warnings remain, honor `plan_gate_mode` exactly as today (`"block"` → `PolicyDenied`, default → print warnings and proceed). Preserve backwards compatibility for `plan_gate_mode = "warn"|"block"`. 3. Extract the re-split decision into a pure testable helper (e.g. `should_resplit_plan(gate_warnings, plan_gate_mode)`), and add deterministic unit tests in `src/engine/plan.rs` or `tests/` covering: warnings + default mode → one re-split; warnings + `"block"` → no re-split (immediate block); no warnings → no re-split; re-split is bounded to one round. 4. Update `CONTEXT.md` (replace-don't-append, <100 lines) and the relevant existing ADR (023 early inefficiency guardrails) with the post-PLAN gate decision; `flow context check` must pass. Verify `make check` (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`) and `flow context check`. Report files changed, exact test count, and confirm no new user-facing spec files were added.

Next task: T3

## T1 — Add pure helpers `should_resplit_plan(gate_warnings: &[String], plan_gate_mode: Option<&str>) -> bool` and `format_plan_resplit_feedback(gate_warnings: &[String], max_files_per_step: usize) -> String` with deterministic unit tests covering default/`"warn"` + warnings → `true`, `"block"` (case-insensitive) + warnings → `false`, and empty warnings → `false`. [2026-12-28 06:29:31]
- **Verify**: `cargo test --lib engine::plan` passed (auto-verified by `flow`).

## T2 — Wire the single automatic post-PLAN re-split pass in `run_plan_phase` (deferring `drop(staged_dir)` until after the optional re-split, accumulating timings/usage, re-parsing/re-validating `PLAN.md` once, printing `✓ Plan Gate: re-split resolved N warning(s)` when clean, and honoring `plan_gate_mode` when warnings remain or on initial `"block"`), plus deterministic mock-runner tests covering warnings + default mode (1 re-split), warnings + `"block"` (0 re-splits, immediate `PolicyDenied`), no warnings (0 re-splits), and persistent warnings (bounded to 1 re-split). [2026-12-28 06:54:04]
- **Verify**: `cargo test --lib engine::tests` passed (auto-verified by `flow`).
