# ADR 021: Prompt architecture invariants

- **Status**: accepted
- **Date**: 2026-12-26

## Context
Prompt templates are embedded in the binary (`src/prompts.rs`), packed with repository
context (`src/context/packer.rs`, `src/context/layer.rs`), and sent to OpenAI-compatible
native providers through `split_system_user_prompt` (`src/runners/native.rs`). When
dynamic task, progress, or error text is mixed into the static prefix, the system
prompt changes on every turn and defeats KV-cache reuse; duplicated context discovery
and ad-hoc phase instructions cause drift and wasteful read-only tool exploration.
ADR 020 established the shared `render_prompt_with_context` injection boundary for
read-only prompts; this ADR consolidates the accompanying prompt architecture
invariants without repeating ADR 020's details.

## Decision
1. **KV-cache static prefix + dynamic markers** — `src/runners/native.rs` owns
   `DYNAMIC_SECTION_MARKERS` (`\n## Active Task`, `\n## PROGRESS.md`,
   `\n## Verify Feedback`, `\n## Last Verify Failure`, `\n## Error Output`,
   `\n## Goal`, `\n## Task`, `\nRequirement:`, `\nUser request:`,
   `\nUser idea:`, `\nOriginal idea:`) and `split_system_user_prompt`. Everything
   before the earliest marker is sent as `role: "system"`; the remainder becomes
   `role: "user"` (no marker or empty half -> `(None, prompt)`). Static rules and
   injected context stay above the earliest marker. In `prompts/craft_synthesize.md`,
   `Strict output rules:` precedes `$IDEA/$QUESTIONS/$ANSWERS` and
   `\nOriginal idea:` is the dynamic marker.
2. **Shared context injection for read-only phases** — PLAN, ANALYZE (standard and
   `--graph`), and CRAFT phase 1 call `render_prompt_with_context` (ADR 020) with
   the fixed `## Context Layer` -> `## Repository Files` -> optional `extra_prefix`
   -> dynamic tail order; no call site duplicates `repo_file_map` or builds its own
   prefix.
3. **Deterministic handoff/complete boundaries** — `PLAN.md` and `PROGRESS.md` remain
   the deterministic state machine (ADR 003). `prompts/step.md` consumes the
   pre-loaded `Active Task`, `PROGRESS.md (recent)`, and `File:` sections instead of
   re-reading `PLAN.md`/`PROGRESS.md`, requires >=400-line chunks and surgical edits,
   runs `Verify` once, and leaves `PLAN.md`/`PROGRESS.md` updates to `flow` when
   `Verify` exists. `prompts/complete.md` is stack-agnostic: discover the project's
   verify gate, commit if needed, push only when an upstream exists, and run a deploy
   target if present (no hardcoded `PROGRESS.md` post-commit step). No dead
   `handoff.md`/`EMBEDDED_HANDOFF`/`_handoff_runner` path remains.
4. **Minimal step prompt + repair user-turn split** — keep `step.md` short and
   scope-guarded, addressing any `Previous attempt ...` feedback first.
   `build_repair_prompt` (`src/engine/mod.rs`) loads `prompts/repair.md`, packs up to
   6 compact snippets (<=2,000 chars each) of files referenced in the diagnostics,
   and appends an `## Error Output` section holding the fenced diagnostic, so the
   error text lands in the dynamic `user` turn. `repair.md` fixes only the root
   cause with surgical edits, never weakens tests to make verification pass, and
   re-runs at least the targeted failing check before stopping.

## Consequences
- Positive: stable static prefixes maximize KV-cache reuse; one bounded context
  helper and short, deterministic phase prompts reduce drift, redundant exploration,
  and ad-hoc phase behavior.
- Negative: templates must keep dynamic markers in the tail and `CONTEXT.md` /
  `git ls-files` fresh; misplaced markers move dynamic text into the cached system
  prefix, which is guarded by `tests/prompt_context_test.rs`,
  `tests/prompts_test.rs`, and `src/runners/native.rs` split tests.

## Scope / Files
- `src/prompts.rs`, `src/runners/native.rs`, `src/context/layer.rs`, `src/engine/mod.rs`
- `prompts/*.md` (embedded templates for all phases)
- `tests/prompt_context_test.rs`, `tests/prompts_test.rs`, `tests/analyze_graph_test.rs`,
  `tests/engine_test.rs`
- `CONTEXT.md` (prompt-architecture invariant and ADR Index)
