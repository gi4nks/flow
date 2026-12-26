# Spec: Improve `prompts/plan.md` readability by splitting the dense micro-task rule into short sub-bullets without losing any rule, adding a `Files:` pre-loading note grounded in `src/context/packer.rs:112-120`, and discouraging trivial ADR proliferation in the conditional docs/ADR sync rule.

- **Date**: 2026-12-26 12:34:49 +0000
- **Branch**: flow/p0-improve-prompts-plan-md-reada-20261226
- **Status**: Completed (1/1 tasks)

## Goal

Improve `prompts/plan.md` readability by splitting the dense micro-task rule into short sub-bullets without losing any rule, adding a `Files:` pre-loading note grounded in `src/context/packer.rs:112-120`, and discouraging trivial ADR proliferation in the conditional docs/ADR sync rule.

## Non-Negotiable Constraints

- Prompt-only change: do not modify application code, config, or `src/prompts.rs` tests.
- Preserve all 5 exact substrings asserted by `embedded_plan_contains_guidance_rules` in `src/prompts.rs:104-114`, plus the `{{MAX_FILES_PER_STEP}}` and `{{PLAN_GRANULARITY}}` template placeholders rendered by `src/engine/mod.rs:312-317`.
- Keep every existing rule intact when splitting line 13; use surgical `edit` on `prompts/plan.md`.
- Leave `make check` and full-suite checks to `flow complete`; requirement-level verification is `make check` and `flow context check`.

## Tasks

- [x] **T1**: Restructure `prompts/plan.md` item 3 into 4-5 short sub-bullets (task format and file cap plus granularity; `Verify:` shell syntax, fast type-check, no prose, no extra verification-only task, leave lint/full suite to `flow complete`; single-backslash regex rule; conditional final CONTEXT.md/docs/adr sync task with its anti-verification-only exception plus "do NOT create a new ADR if an existing ADR already covers the decision — update it or note only CONTEXT.md, avoiding trivial ADR proliferation") preserving all 5 exact substrings from `src/prompts.rs`, and add the one-line `Files:` pre-loading note "List every file to read or edit in `Files:` (including target test files) so the step runner pre-loads them" | Files: `prompts/plan.md` (read reference: `src/prompts.rs`, `src/context/packer.rs`) | Verify: `cargo test prompts::tests && flow context check`

## Execution Log

# Progress Log

## Goal
P0 — Improve `prompts/plan.md` readability, Files: pre-loading note and ADR non-proliferation (/srv/data/Projects/github/gi4nks/pi-flow). Inspect: `prompts/plan.md` (especially the ~1100-char bullet 3. at line 11), `src/context/packer.rs:112-120`, `src/prompts.rs` tests (`embedded_plan_contains_guidance_rules` asserting 5 exact substrings). 1. Split the dense line 11 bullet into 4–5 short sub-bullets (task format, max files, `Verify:` shell syntax + single-backslash regex rule, conditional final CONTEXT.md/docs/adr/ sync task and its exception to the anti-verification-only rule) WITHOUT losing any rule. Preserve the 5 exact substrings asserted by `embedded_plan_contains_guidance_rules`, or update that test in the same task if wording must change. 2. Add one concise line: "List every file to read or edit in `Files:` (including target test files) so the step runner pre-loads them" — grounded in `src/context/packer.rs:112-120`, to reduce step read turns. 3. In the conditional docs/ADR sync rule, add: do NOT create a new ADR if an existing ADR already covers the decision — update it or note only CONTEXT.md, avoiding trivial ADR proliferation. 4. Verify with `make check` (including the embedded prompt tests) and `flow context check`. `flow complete --bump patch -y` will merge, push and `make install`.

Next task: done

## T1 — Restructure `prompts/plan.md` item 3 into 4-5 short sub-bullets (task format and file cap plus granularity; `Verify:` shell syntax, fast type-check, no prose, no extra verification-only task, leave lint/full suite to `flow complete`; single-backslash regex rule; conditional final CONTEXT.md/docs/adr sync task with its anti-verification-only exception plus "do NOT create a new ADR if an existing ADR already covers the decision — update it or note only CONTEXT.md, avoiding trivial ADR proliferation") preserving all 5 exact substrings from `src/prompts.rs`, and add the one-line `Files:` pre-loading note "List every file to read or edit in `Files:` (including target test files) so the step runner pre-loads them" [2026-12-26 12:34:33]
- **Verify**: `cargo test prompts::tests && flow context check` passed (auto-verified by `flow`).
