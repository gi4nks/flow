# Spec: Fix the generated `.flow.toml` and global `config.toml` templates so root-level guardrail comments are placed before the first `[table]` header (and misleading project-level keys are removed from the global template), allowing users to uncomment `max_turns_per_step = 60` and `plan_gate_mode = "block"` without TOML type errors, with deterministic regression coverage.

- **Date**: 2026-12-24 12:54:00 +0000
- **Branch**: flow/fix-the-flow-toml-and-global-con-20261224
- **Status**: Completed (2/2 tasks)

## Goal

Fix the generated `.flow.toml` and global `config.toml` templates so root-level guardrail comments are placed before the first `[table]` header (and misleading project-level keys are removed from the global template), allowing users to uncomment `max_turns_per_step = 60` and `plan_gate_mode = "block"` without TOML type errors, with deterministic regression coverage.

## Non-Negotiable Constraints

- Work strictly from the current codebase; do NOT modify `src/engine/*`, `src/runners/*`, `src/ui/*`, `~/.config/flow/config.toml`, `docs/specs/*`, or `CHANGELOG.md`.
- Only `src/config/mod.rs` and `tests/config_test.rs` should be touched in the working tree; confirm with `git diff --name-only main...HEAD` and `git status --short`.
- Prefer surgical `edit` changes over full-file rewrites; keep templates valid TOML and unambiguous about root vs `[verify]` keys.
- Fast targeted verification only (`cargo test --test config_test`, `cargo run --quiet -- context check`); leave `make check` and the full suite to `flow complete`.
- Write all documentation in English; no `PROGRESS.md` creation or editing (initialized automatically by `flow`).
- Never let tests write to the user's real `~/.local/state/flow/runs.db`.

## Tasks

- [x] **T1**: In `src/config/mod.rs`, add a small `insert_root_comments` helper that inserts a comment block immediately before the first line starting with `[` (with a blank line separating root keys from tables), use it in `init_project_config` so `# max_turns_per_step = 25` and `# plan_gate_mode = "warn"` precede every `[table]` while clearly marking the `# error_profile = "auto"` note as belonging to `[verify]`, and remove the misleading project-level guardrail keys from `setup_global_config` so the generated global config stays valid and unambiguous. | Files: `src/config/mod.rs`, `tests/config_test.rs` | Verify: `cargo test --test config_test && cargo run --quiet -- context check`
- [x] **T2**: In `tests/config_test.rs`, add deterministic regression tests: generate `.flow.toml` via `init_project_config`, uncomment `max_turns_per_step = 60` and `plan_gate_mode = "block"` on the emitted lines, assert `load_resolved_config` returns `project.max_turns_per_step == Some(60)` and `plan_gate_mode == Some("block".into())` with `[context.rules]` intact; also assert the generated global config template has no misleading project-level guardrail keys and parses cleanly. | Files: `tests/config_test.rs` | Verify: `cargo test --test config_test && cargo run --quiet -- context check`

## Execution Log

# Progress Log

## Goal
Fix the `.flow.toml` and global `config.toml` generated template bug where root-level guardrail comments are appended after `[context.rules]` (or after other `[table]` sections), so uncommenting `max_turns_per_step = 60` lands inside a `HashMap<String, String>` and fails with `invalid type: integer 60, expected a string` (strictly from the current codebase; do NOT modify src/engine/*, src/runners/*, src/ui/*, ~/.config/flow/config.toml, docs/specs/*, or CHANGELOG.md; do NOT edit PLAN.md/PROGRESS.md; leave "make check" to "flow complete"; prefer surgical edits): 1. Inspect src/config/mod.rs (`init_project_config` around line 729, `setup_global_config` around line 770) and tests/config_test.rs (`init_project_config_is_idempotent_unless_forced` and `setup_global_config_creates_valid_default_and_respects_force`). Note that `toml::to_string_pretty(&cfg)` serializes root scalar fields first and then all `[table]` sections, so any root key appended at the end of the file belongs to the last opened table, not to `ProjectConfig`. 2. Add a small shared helper in src/config/mod.rs that inserts a comment block into `serialized` immediately BEFORE the first line starting with `[` (the first table header), with a blank line separating the root keys from the tables. Use it in `init_project_config` so the `# max_turns_per_step = 25` and `# plan_gate_mode = "warn"` comments precede every `[table]`; keep the `# [verify]` / `# error_profile = "auto"` note clearly marked as belonging to the `[verify]` section (or move it under `[verify]`). In `setup_global_config`, either apply the same helper with explicit wording that these are project-level guardrails to copy into `.flow.toml` root before any `[table]`, or remove the misleading project-level keys from the global template — choose the minimal option that keeps the generated global config valid and unambiguous. 3. Extend tests/config_test.rs with deterministic regression tests: generate a `.flow.toml` via `init_project_config`, uncomment `max_turns_per_step = 60` and `plan_gate_mode = "block"` on the emitted lines, and assert `load_resolved_config` returns `project.max_turns_per_step == Some(60)` and `plan_gate_mode == Some("block".into())` with `context.rules` intact; also assert the generated global config template places its guardrail comments before the first `[table]` (or contains no misleading project-level keys). Verify with `cargo test --test config_test && cargo run --quiet -- context check`, then confirm with `git diff --name-only main...HEAD` and `git status --short` that only src/config/mod.rs and tests/config_test.rs were touched.

Next task: done

## T1 — In `src/config/mod.rs`, add a small `insert_root_comments` helper that inserts a comment block immediately before the first line starting with `[` (with a blank line separating root keys from tables), use it in `init_project_config` so `# max_turns_per_step = 25` and `# plan_gate_mode = "warn"` precede every `[table]` while clearly marking the `# error_profile = "auto"` note as belonging to `[verify]`, and remove the misleading project-level guardrail keys from `setup_global_config` so the generated global config stays valid and unambiguous. [2026-12-24 12:53:17]
- **Verify**: `cargo test --test config_test && cargo run --quiet -- context check` passed (auto-verified by `flow`).

## T2 — In `tests/config_test.rs`, add deterministic regression tests: generate `.flow.toml` via `init_project_config`, uncomment `max_turns_per_step = 60` and `plan_gate_mode = "block"` on the emitted lines, assert `load_resolved_config` returns `project.max_turns_per_step == Some(60)` and `plan_gate_mode == Some("block".into())` with `[context.rules]` intact; also assert the generated global config template has no misleading project-level guardrail keys and parses cleanly. [2026-12-24 12:53:38]
- **Verify**: `cargo test --test config_test && cargo run --quiet -- context check` passed (auto-verified by `flow`).
