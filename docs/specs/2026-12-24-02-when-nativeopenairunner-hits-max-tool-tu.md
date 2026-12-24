# Spec: When `NativeOpenAiRunner` hits `max_tool_turns` during a `STEP` phase, avoid aborting immediately before checking the task's `Verify:` command. Signal turn-cap exhaustion with an explicit `max_turns_reached` flag (via `RunEvent::MaxTurnsReached` onto `RunControlState`, preserving usage/timing stats and leaving `cli`/`pidev` adapters untouched), run `Verify:` once in the `STEP` loop, tick and commit the task if `Verify:` passes, and otherwise fail closed with the original `native runner exceeded max_tool_turns (...)` error (including the verify output tail when available). Preserve the exact existing error behavior for non-`Step` phases (`Plan`, `Triage`, `Handoff`, `Complete`).

- **Date**: 2026-12-24 07:37:56 +0000
- **Branch**: flow/when-the-native-runner-hits-max-20261224
- **Status**: Completed (4/4 tasks)

## Goal

When `NativeOpenAiRunner` hits `max_tool_turns` during a `STEP` phase, avoid aborting immediately before checking the task's `Verify:` command. Signal turn-cap exhaustion with an explicit `max_turns_reached` flag (via `RunEvent::MaxTurnsReached` onto `RunControlState`, preserving usage/timing stats and leaving `cli`/`pidev` adapters untouched), run `Verify:` once in the `STEP` loop, tick and commit the task if `Verify:` passes, and otherwise fail closed with the original `native runner exceeded max_tool_turns (...)` error (including the verify output tail when available). Preserve the exact existing error behavior for non-`Step` phases (`Plan`, `Triage`, `Handoff`, `Complete`).

## Non-Negotiable Constraints

- Keep `flow` stack-agnostic, minimal, and zero-bloat; prefer surgical `edit` over full rewrites.
- Do not break `src/runners/cli.rs`, `src/runners/pidev.rs`, or unrelated tests; avoid `#[deprecated]` shims.
- Preserve exact `FlowError::Runner("native runner exceeded max_tool_turns (...)")` error behavior for non-`Step` phases and for `Step` when `Verify:` fails or is absent.
- When `max_turns_reached` is true in a `Step`, run `Verify:` at most once (no retry loop on verify failure) and never lose accumulated usage/timing stats.
- Never let tests write to the user's real `~/.local/state/flow/runs.db`.
- Run only targeted `cargo test` commands per task; leave `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and the full suite to `flow complete`.
- Do not create or modify `PROGRESS.md` during planning.

## Tasks

- [x] **T1**: Add `RunEvent::MaxTurnsReached { max_turns: usize }` and track `max_turns_reached: bool` (default `false`) plus `max_turns_limit: Option<usize>` on `RunControlState` (handling the new variant as a no-op/info log in `src/ui/console.rs`) | Files: `src/runners/mod.rs`, `src/engine/state.rs`, `src/ui/console.rs` | Verify: `cargo test --lib engine::state`
- [x] **T2**: In `NativeOpenAiRunner::run`, when the tool-turn loop exhausts `max_turns`, emit `RunEvent::MaxTurnsReached { max_turns }` and return `Ok(PhaseResult { exit_code: 0, output_text: format!("native runner exceeded max_tool_turns ({max_turns})") })` for `PhaseKind::Step` while keeping `Err(FlowError::Runner(...))` for all other phases; update the existing `PhaseKind::Step` turn-cap assertions in `tests/native_runner_test.rs` and add coverage asserting `RunEvent::MaxTurnsReached` is emitted without losing usage events and that `PhaseKind::Plan` still returns `Err` | Files: `src/runners/native.rs`, `tests/native_runner_test.rs` | Verify: `cargo test --test native_runner_test`
- [x] **T3**: In `run_loop_and_handoff` of `src/engine/mod.rs`, handle `stats.max_turns_reached` (when `after >= before` and `stats.abort_reason.is_none()`): if the task has a `Verify:` command, run it once; on pass, log a clear notice, tick `[x]` in `PLAN.md` and `PROGRESS.md`, commit normally, and continue; on failure (including the verify output tail) or when no `Verify:` command exists, record the failed phase row and return `Err(FlowError::Runner(...))` with the original `native runner exceeded max_tool_turns (<limit>)` error | Files: `src/engine/mod.rs` | Verify: `cargo test --test engine_test`
- [x] **T4**: Add focused integration tests in `tests/engine_test.rs` covering (a) `STEP` loop succeeding and ticking `[x]` when `max_turns_reached=true` and `Verify:` passes, (b) failing closed with `FlowError::Runner` containing `max_tool_turns` and the verify output tail when `Verify:` fails, and (c) failing closed with `FlowError::Runner` containing `max_tool_turns` when `Verify:` is absent | Files: `tests/engine_test.rs` | Verify: `cargo test --test engine_test`

## Execution Log

# Progress Log

## Goal
When the native runner hits max_tool_turns during a STEP, do not abort immediately before running the task's Verify: command: 1. Inspect src/runners/native.rs (around line 1510 where 'native runner exceeded max_tool_turns' is returned), src/runners/mod.rs (PhaseOutcome/RunResult struct), and src/engine/mod.rs (the STEP loop where phase execution is awaited and the task's Verify: command runs). 2. Add a small explicit flag (e.g., max_turns_reached: bool, default false) or return a structured outcome from native.rs when the tool-turn loop exhausts max_turns instead of returning Err(FlowError::Runner(...)) immediately. Preserve the exact existing error behavior for PLAN/ANALYZE/CRAFT phases (and when no Verify: command exists or Verify: fails). 3. In the STEP loop of src/engine/mod.rs: - If the runner reports max_turns_reached = true and the task has a Verify: command, run that Verify: command once. - If Verify: passes, log a clear notice, tick the task [x], commit the step normally, and continue to the next task. - If Verify: fails (or there is no Verify: command), return the original max_tool_turns error (including the verify tail when available) so the failure remains fail-closed. 4. Add focused unit/integration tests covering: - native runner setting max_turns_reached when the loop cap is hit (without losing usage/timing stats). - STEP loop succeeding and ticking [x] when max_turns_reached=true and Verify: passes. - STEP loop failing closed with the max_tool_turns error when max_turns_reached=true and Verify: fails or is absent. 5. Run only the targeted tests for the modified modules during steps; leave full check/clippy to 'flow complete'.

Next task: done

## T1 — Add `RunEvent::MaxTurnsReached { max_turns: usize }` and track `max_turns_reached: bool` (default `false`) plus `max_turns_limit: Option<usize>` on `RunControlState` (handling the new variant as a no-op/info log in `src/ui/console.rs`) [2026-12-24 07:09:23]
- **Verify**: `cargo test --lib engine::state` passed (auto-verified by `flow`).

## T3 — In `run_loop_and_handoff` of `src/engine/mod.rs`, handle `stats.max_turns_reached` (when `after >= before` and `stats.abort_reason.is_none()`): if the task has a `Verify:` command, run it once; on pass, log a clear notice, tick `[x]` in `PLAN.md` and `PROGRESS.md`, commit normally, and continue; on failure (including the verify output tail) or when no `Verify:` command exists, record the failed phase row and return `Err(FlowError::Runner(...))` with the original `native runner exceeded max_tool_turns (<limit>)` error [2026-12-24 07:35:49]
- **Verify**: `cargo test --test engine_test` passed (auto-verified by `flow`).

## T4 — Add focused integration tests in `tests/engine_test.rs` covering (a) `STEP` loop succeeding and ticking `[x]` when `max_turns_reached=true` and `Verify:` passes, (b) failing closed with `FlowError::Runner` containing `max_tool_turns` and the verify output tail when `Verify:` fails, and (c) failing closed with `FlowError::Runner` containing `max_tool_turns` when `Verify:` is absent [2026-12-24 07:37:19]
- **Verify**: `cargo test --test engine_test` passed (auto-verified by `flow`).
