# Spec: Fix CRAFT phase 2 (`prompts/craft_synthesize.md`) so static rules form a cacheable `role: "system"` prefix before the dynamic idea/questions/answers blocks, eliminate redundant tool calls, and target a 200–600 character self-contained goal; extend `split_system_user_prompt` with the `"\nOriginal idea:"` marker and cover the contract with deterministic tests.

- **Date**: 2026-12-26 12:32:44 +0000
- **Branch**: flow/p0-fix-prompts-craft-synthesize-20261226
- **Status**: Completed (2/2 tasks)

## Goal

Fix CRAFT phase 2 (`prompts/craft_synthesize.md`) so static rules form a cacheable `role: "system"` prefix before the dynamic idea/questions/answers blocks, eliminate redundant tool calls, and target a 200–600 character self-contained goal; extend `split_system_user_prompt` with the `"\nOriginal idea:"` marker and cover the contract with deterministic tests.

## Non-Negotiable Constraints

- Use surgical `edit` calls on existing files; do not rewrite unrelated files, add new dependencies, or change any public function signature.
- `make check` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`) remains the `flow complete` verification gate; per-task `Verify:` commands stay fast and targeted (no whole-repo lint or full-suite commands).
- Keep `flow` stack-agnostic, deterministic, and prefix-cache friendly: static instructions in the system prefix, dynamic blocks in the user suffix.
- All documentation and test assertions in English; tests stay isolated in `TempDir` and never touch `~/.local/state/flow/runs.db` or `~/.config/flow`.
- No `#[deprecated]` shims; no changes to `PROGRESS.md` (initialized automatically by `flow`).
- `flow complete --bump patch -y` merges, pushes, and runs `make install` after the gate passes.

## Tasks

- [x] **T1**: Reorder `prompts/craft_synthesize.md` so `Strict output rules:` precedes `Original idea:`, `Context and questions:`, and `User answers:`; add explicit guidance that all needed context is already provided and no tool calls should be made unless a single targeted verification is strictly necessary (never re-read files already read in phase 1); raise the target length to 200–600 characters. In `src/runners/native.rs`, append `"\nOriginal idea:"` to `DYNAMIC_SECTION_MARKERS` and extend `split_prompt_on_new_dynamic_markers` to assert the resulting system prefix and user suffix. | Files: `prompts/craft_synthesize.md`, `src/runners/native.rs` | Verify: `cargo test --lib split_prompt`
- [x] **T2**: Add deterministic integration assertions in `tests/prompt_context_test.rs` for `craft_synthesize`: static `Strict output rules:` index before `Original idea:` < `Context and questions:` < `User answers:`, presence of the tool-waste rule and `200–600 characters`, and `split_system_user_prompt` on the substituted template yielding a system prefix containing the rules (no dynamic blocks) and a user suffix beginning with `Original idea:`. Extend `src/cli/craft.rs` unit tests with a realistic synthesized goal case confirming `sanitize_crafted_goal` still strips fences/quotes/`flow` prefix and collapses lines. | Files: `tests/prompt_context_test.rs`, `src/cli/craft.rs` | Verify: `cargo test --test prompt_context_test && cargo test --lib cli::craft::tests`

## Execution Log

# Progress Log

## Goal
P0 — Fix `prompts/craft_synthesize.md` system/user split, dynamic markers, tool waste and target length (/srv/data/Projects/github/gi4nks/pi-flow). Inspect: `prompts/craft_synthesize.md:1-17`, `src/runners/native.rs:617-627` (`DYNAMIC_SECTION_MARKERS`), `src/cli/craft.rs:66` (`run_readonly_prompt`), `tests/` for split/system-user assertions. 1. Move `Strict output rules:` (static instructions) ABOVE the dynamic blocks `$IDEA`, `$QUESTIONS`, `$ANSWERS` so the static prefix is cacheable and rules are not forgotten after long Q&A blocks. 2. Add `"\nOriginal idea:"` to `DYNAMIC_SECTION_MARKERS` in `src/runners/native.rs:617-627` so `split_system_user_prompt` emits a proper `role: "system"` prefix instead of one single user message. 3. In `prompts/craft_synthesize.md`, explicitly instruct: all needed context is already in the blocks above; do NOT make tool calls unless a single targeted verification is strictly necessary (avoid re-reading files already read in phase 1). 4. Raise the target length from 180–450 to **200–600 characters** so 2–3 real file paths + edge case + verification fit for PLAN. 5. Add/extend deterministic tests asserting section order, marker presence and system/user split behavior, plus `sanitize_crafted_goal` still works. Verify with `make check`. `flow complete --bump patch -y` will merge, push and `make install`.

Next task: done

## T1 — Reorder `prompts/craft_synthesize.md` so `Strict output rules:` precedes `Original idea:`, `Context and questions:`, and `User answers:`; add explicit guidance that all needed context is already provided and no tool calls should be made unless a single targeted verification is strictly necessary (never re-read files already read in phase 1); raise the target length to 200–600 characters. In `src/runners/native.rs`, append `"\nOriginal idea:"` to `DYNAMIC_SECTION_MARKERS` and extend `split_prompt_on_new_dynamic_markers` to assert the resulting system prefix and user suffix. [2026-12-26 12:31:30]
- **Verify**: `cargo test --lib split_prompt` passed (auto-verified by `flow`).

## T2 — Add deterministic integration assertions in `tests/prompt_context_test.rs` for `craft_synthesize`: static `Strict output rules:` index before `Original idea:` < `Context and questions:` < `User answers:`, presence of the tool-waste rule and `200–600 characters`, and `split_system_user_prompt` on the substituted template yielding a system prefix containing the rules (no dynamic blocks) and a user suffix beginning with `Original idea:`. Extend `src/cli/craft.rs` unit tests with a realistic synthesized goal case confirming `sanitize_crafted_goal` still strips fences/quotes/`flow` prefix and collapses lines. [2026-12-26 12:32:29]
- **Verify**: `cargo test --test prompt_context_test && cargo test --lib cli::craft::tests` passed (auto-verified by `flow`).
