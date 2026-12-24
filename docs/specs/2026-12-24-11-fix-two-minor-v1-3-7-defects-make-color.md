# Spec: Fix two minor v1.3.7 defects: make color handling and queue unit tests TTY-safe (explicit disable env vars win even on a real TTY, ANSI is stripped in queue assertions), and remove the dead `global_config_path` field from `ContextOptions` plus its dead test.

- **Date**: 2026-12-24 17:23:21 +0000
- **Branch**: flow/fix-the-false-positive-tool-call-20261224
- **Status**: Completed (2/2 tasks)

## Goal

Fix two minor v1.3.7 defects: make color handling and queue unit tests TTY-safe (explicit disable env vars win even on a real TTY, ANSI is stripped in queue assertions), and remove the dead `global_config_path` field from `ContextOptions` plus its dead test.

## Non-Negotiable Constraints

- Surgical `edit` changes only; do not reformat or refactor unrelated code.
- Do NOT modify `src/runners/*`, `src/engine/state.rs`, `~/.config/flow/config.toml`, `docs/specs/*`, or `CHANGELOG.md`.
- Only `src/ui/color.rs`, `src/cli/queue.rs`, `src/engine/mod.rs`, `src/cli/mod.rs` (and their in-file test modules) may be touched; confirm with `git diff --name-only main...HEAD` and `git status --short` after implementation.
- Keep `NO_COLOR` precedence, `CLICOLOR_FORCE=1`/`FORCE_COLOR=1` enabling color, and plain TTY behavior unchanged.
- Keep the meaningful custom-workflow config resolution test in `src/cli/mod.rs`; remove only the test that asserts on the dead `global_config_path` field and any imports left unused.
- Write all documentation, ADRs, and commit messages in English; leave global lint/format/full-suite checks (`make check`, whole-repo clippy) to `flow complete`.

## Tasks

- [x] **T1**: Make color handling and queue unit tests TTY-safe: in `src/ui/color.rs` `use_color`, treat explicit `CLICOLOR_FORCE=0` or `FORCE_COLOR=0` as a hard disable before falling back to `std::io::stdout().is_terminal()` (preserving `NO_COLOR` precedence and `=1` force-enable), add a `FORCE_COLOR=0` disable test; in `src/cli/queue.rs`, strip ANSI with `strip_ansi` in `compact_row_aligns_with_table_header_and_uses_basename` before comparing header/column offsets and in `format_summary_uses_global_counts` before asserting the exact summary string. | Files: `src/ui/color.rs`, `src/cli/queue.rs` | Verify: `cargo test --lib ui:: && cargo test --lib cli::queue::tests && CLICOLOR_FORCE=1 cargo test --lib ui:: && CLICOLOR_FORCE=1 cargo test --lib cli::queue::tests && (command -v script >/dev/null && script -q -c "cargo test --lib ui:: && cargo test --lib cli::queue::tests" /dev/null || true)`
- [x] **T2**: Remove the dead `global_config_path: Option<PathBuf>` field and its `Default` initializer from `ContextOptions` in `src/engine/mod.rs`, its assignment in `context_options_from` in `src/cli/mod.rs`, and the `context_options_carry_global_config_path` test that only asserts on that field; keep `custom_workflow_requires_non_none_global_config_path` and remove any imports left unused. | Files: `src/engine/mod.rs`, `src/cli/mod.rs` | Verify: `cargo test --lib cli:: && cargo test --test config_test && cargo run --quiet -- context check`

## Execution Log

# Progress Log

## Goal
Fix the false-positive `tool-call loop detected: read repeated 4x without edits` guardrail on opencode paginated file reads strictly from the current codebase (do NOT modify src/engine/mod.rs, src/runners/native.rs, ~/.config/flow/config.toml, docs/specs/*, or CHANGELOG.md; do NOT edit PLAN.md/PROGRESS.md; leave "make check" to "flow complete"; prefer surgical edits): 1. Inspect src/runners/cli.rs (`parse_opencode_json_line` around lines 302-332 and its unit tests) and src/engine/state.rs (`on_tool_start`, `detect_tool_loop`, `SINGLE_TOOL_LOOP_REPEATS` and its unit tests). Root cause: `parse_opencode_json_line` builds the `ToolStart` hint from `filePath`/`path`/`command`/`pattern` only, ignoring `offset`/`limit`, so 4 legitimate paginated reads of the same large file (e.g. `src/db.rs` or `src/main.rs` in the `ph` jobs #14/#15) all collapse to `("read", "src/db.rs")` and trip `SINGLE_TOOL_LOOP_REPEATS = 4` in `detect_tool_loop`, exhausting both retries and stalling the workflow. 2. In src/runners/cli.rs, when `state.input` contains `offset` and/or `limit` alongside a file path, include them in the `read` hint deterministically: `filePath:offset:limit` when both are present, `filePath:offset` when only offset is present, `filePath::limit` when only limit is present. Leave hints unchanged when neither field is present (so `src/main.rs` stays `src/main.rs`), and leave `command`/`pattern` hints unchanged. Add unit tests for the offset/limit hint shapes and for no-offset behavior. 3. In src/engine/state.rs, make the period-1 check of `detect_tool_loop` use a higher threshold for `read` tools (`READ_TOOL_LOOP_REPEATS = 6`, vs `SINGLE_TOOL_LOOP_REPEATS = 4` for other non-edit tools), keeping cycle detection (period 2..=6) unchanged. Add unit tests asserting 4 identical `("read", "src/db.rs")` calls do NOT trip the breaker, 6 DO, and 4 identical `("grep", "pattern")` still DO. 4. Verify with `cargo test --lib runners::cli::tests && cargo test --lib engine::state::tests && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo run --quiet -- context check`, then confirm with `git diff --name-only main...HEAD` and `git status --short` that only src/runners/cli.rs, src/engine/state.rs, and their test modules were touched.

Next task: done

## T1 — In `src/runners/cli.rs`, extend `parse_opencode_json_line`'s `tool_use` hint construction so a `read` hint built from `filePath`/`path` appends `offset` and/or `limit` from `state.input` as `filePath:offset:limit`, `filePath:offset`, or `filePath::limit`, leaving hints unchanged when neither field is present and leaving `command`/`pattern` hints unchanged; add unit tests for all offset/limit hint shapes and for no-offset behavior. [2026-12-24 17:19:31]
- **Verify**: `cargo test --lib runners::cli::tests && cargo check --lib` passed (auto-verified by `flow`).

## T2 — In `src/engine/state.rs`, add `READ_TOOL_LOOP_REPEATS = 6` and use it for the period-1 check when `tool == "read"` (keeping `SINGLE_TOOL_LOOP_REPEATS = 4` for other non-edit tools and cycle detection unchanged); update the existing period-1 assertion in `detects_repeated_single_tool_and_multi_tool_cycles_and_resets_on_edit` and add unit tests asserting 4 identical `("read", "src/db.rs")` calls do NOT trip the breaker, 6 DO, and 4 identical `("grep", "pattern")` still DO. [2026-12-24 17:20:04]
- **Verify**: `cargo test --lib engine::state::tests && cargo check --lib` passed (auto-verified by `flow`).

## T1 — Make color handling and queue unit tests TTY-safe: in `src/ui/color.rs` `use_color`, treat explicit `CLICOLOR_FORCE=0` or `FORCE_COLOR=0` as a hard disable before falling back to `std::io::stdout().is_terminal()` (preserving `NO_COLOR` precedence and `=1` force-enable), add a `FORCE_COLOR=0` disable test; in `src/cli/queue.rs`, strip ANSI with `strip_ansi` in `compact_row_aligns_with_table_header_and_uses_basename` before comparing header/column offsets and in `format_summary_uses_global_counts` before asserting the exact summary string. [2026-12-24 17:22:07]
- **Verify**: `cargo test --lib ui:: && cargo test --lib cli::queue::tests && CLICOLOR_FORCE=1 cargo test --lib ui:: && CLICOLOR_FORCE=1 cargo test --lib cli::queue::tests && (command -v script >/dev/null && script -q -c "cargo test --lib ui:: && cargo test --lib cli::queue::tests" /dev/null || true)` passed (auto-verified by `flow`).

## T2 — Remove the dead `global_config_path: Option<PathBuf>` field and its `Default` initializer from `ContextOptions` in `src/engine/mod.rs`, its assignment in `context_options_from` in `src/cli/mod.rs`, and the `context_options_carry_global_config_path` test that only asserts on that field; keep `custom_workflow_requires_non_none_global_config_path` and remove any imports left unused. [2026-12-24 17:23:01]
- **Verify**: `cargo test --lib cli:: && cargo test --test config_test && cargo run --quiet -- context check` passed (auto-verified by `flow`).
