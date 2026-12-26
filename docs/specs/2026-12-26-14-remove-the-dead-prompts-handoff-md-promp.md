# Spec: Remove the dead `prompts/handoff.md` prompt-template code from pi-flow: handoff is deterministic in Rust and no production caller loads a `"handoff"` prompt. Delete the obsolete template, its embedded constant/branch, and the unused `_handoff_runner` parameter, then guard against regressions with a test covering stale references and all active embedded prompts.

- **Date**: 2026-12-26 12:46:43 +0000
- **Branch**: flow/p2-remove-dead-prompts-handoff-m-20261226
- **Status**: Completed (2/2 tasks)

## Goal

Remove the dead `prompts/handoff.md` prompt-template code from pi-flow: handoff is deterministic in Rust and no production caller loads a `"handoff"` prompt. Delete the obsolete template, its embedded constant/branch, and the unused `_handoff_runner` parameter, then guard against regressions with a test covering stale references and all active embedded prompts.

## Non-Negotiable Constraints

- Use surgical `edit` changes; do not rewrite unrelated code or configuration.
- Confirmed by inspection: no production caller invokes `load_prompt("handoff")`; only `src/prompts.rs` defines the dead constant, match arm, and test entry. `load_prompt("handoff")` is not a public compatibility surface worth preserving — remove the dead branch entirely so it returns `FlowError::Usage("unknown prompt template: handoff")` like any other unknown name.
- Do not change `load_prompt` / `load_prompt_from` behavior for active prompts (`plan`, `step`, `analyze`, `analyze_graph`, `craft_questions`, `craft_synthesize`, `complete`, `repair`).
- Keep `PhaseKind::Handoff`, workflow `handoff` runner configuration, deterministic `write_deterministic_handoff`, and historical `docs/specs/` intact; this is strictly dead prompt/parameter removal (internal refactor, no CONTEXT.md/ADR change).
- Keep `flow` stack-agnostic, zero-bloat, deterministic; all documentation in English; never let tests touch `~/.config/flow` or the real `~/.local/state/flow/runs.db`.
- Per-task `Verify:` stays targeted (no whole-repo `make check` / `clippy --all-targets -- -D warnings`); `flow complete` runs `make check`, and `flow context check` verifies the unchanged context layer.

## Tasks

- [x] **T1**: Delete `prompts/handoff.md`; remove `EMBEDDED_HANDOFF`, its `"handoff"` match arm, and `"handoff"` from `loads_embedded_prompts` in `src/prompts.rs`; remove the unused `_handoff_runner: &dyn PhaseRunner` parameter from `run_loop_and_handoff` in `src/engine/mod.rs` and update both call sites (`run_workflow` and `run_workflow_with_router`) so `PhaseKind::Handoff` is no longer passed into the loop. | Files: `prompts/handoff.md`, `src/prompts.rs`, `src/engine/mod.rs`, `tests/engine_test.rs`, `tests/prompt_context_test.rs`, `tests/packer_test.rs` | Verify: `cargo test --lib prompts && cargo test --test engine_test && cargo test --test prompt_context_test && cargo test --test packer_test`
- [x] **T2**: Add `tests/prompts_test.rs` asserting: (a) `prompts/handoff.md` does not exist and `load_prompt_from("handoff", None)` returns `FlowError::Usage`; (b) no stale `handoff.md`, `EMBEDDED_HANDOFF`, or `load_prompt("handoff")` references remain anywhere under `src/` or `tests/` (skip the test file itself and construct the forbidden substrings without literal matches in the file); (c) all active embedded prompts (`plan`, `step`, `complete`, `repair`, `analyze`, `analyze_graph`, `craft_questions`, `craft_synthesize`) load non-empty via `load_prompt_from(name, None)`. | Files: `tests/prompts_test.rs` | Verify: `cargo test --test prompts_test`

## Execution Log

# Progress Log

## Goal
P2 — Remove dead `prompts/handoff.md` code in pi-flow (/srv/data/Projects/github/gi4nks/pi-flow). Inspect: `prompts/handoff.md`, `src/prompts.rs:8` (`EMBEDDED_HANDOFF`), `src/engine/mod.rs:532` (`_handoff_runner` unused), and grep for any `load_prompt("handoff")` / `EMBEDDED_HANDOFF` references across `src/` and `tests/`. 1. Confirm no production caller uses `load_prompt("handoff")` (handoff is deterministic in Rust). Remove `prompts/handoff.md`, `EMBEDDED_HANDOFF` from `src/prompts.rs`, and the unused `_handoff_runner` parameter/field in `src/engine/mod.rs:532` (update call-sites cleanly). 2. If `load_prompt("handoff")` is part of a public compatibility surface worth preserving, return `None`/empty with an explicit comment; otherwise remove the dead branch. Do not change `load_prompt` behavior for active prompts (`plan`, `step`, `analyze`, `craft_questions`, `craft_synthesize`, `complete`, `repair` if added). 3. Add a test asserting no stale `handoff.md` / `EMBEDDED_HANDOFF` references remain and all active embedded prompts load. Verify with `make check` and `flow context check`. `flow complete --bump patch -y` will merge, push and `make install`.

Next task: done

## T1 — Delete `prompts/handoff.md`; remove `EMBEDDED_HANDOFF`, its `"handoff"` match arm, and `"handoff"` from `loads_embedded_prompts` in `src/prompts.rs`; remove the unused `_handoff_runner: &dyn PhaseRunner` parameter from `run_loop_and_handoff` in `src/engine/mod.rs` and update both call sites (`run_workflow` and `run_workflow_with_router`) so `PhaseKind::Handoff` is no longer passed into the loop. [2026-12-26 12:45:44]
- **Verify**: `cargo test --lib prompts && cargo test --test engine_test && cargo test --test prompt_context_test && cargo test --test packer_test` passed (auto-verified by `flow`).

## T2 — Add `tests/prompts_test.rs` asserting: (a) `prompts/handoff.md` does not exist and `load_prompt_from("handoff", None)` returns `FlowError::Usage`; (b) no stale `handoff.md`, `EMBEDDED_HANDOFF`, or `load_prompt("handoff")` references remain anywhere under `src/` or `tests/` (skip the test file itself and construct the forbidden substrings without literal matches in the file); (c) all active embedded prompts (`plan`, `step`, `complete`, `repair`, `analyze`, `analyze_graph`, `craft_questions`, `craft_synthesize`) load non-empty via `load_prompt_from(name, None)`. [2026-12-26 12:46:21]
- **Verify**: `cargo test --test prompts_test` passed (auto-verified by `flow`).
