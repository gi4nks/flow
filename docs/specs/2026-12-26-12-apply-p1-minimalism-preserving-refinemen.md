# Spec: Apply P1 minimalism-preserving refinements to `prompts/step.md`: align truncated-file tool naming and chunk sizing, add one scope-guard sentence and one `Previous attempt ...` retry hint, and cover them with embedded step prompt assertions so `make check` (run by `flow complete`) passes.

- **Date**: 2026-12-26 12:36:59 +0000
- **Branch**: flow/p1-small-focused-refinements-to-20261226
- **Status**: Completed (1/1 tasks)

## Goal

Apply P1 minimalism-preserving refinements to `prompts/step.md`: align truncated-file tool naming and chunk sizing, add one scope-guard sentence and one `Previous attempt ...` retry hint, and cover them with embedded step prompt assertions so `make check` (run by `flow complete`) passes.

## Non-Negotiable Constraints

- Keep `prompts/step.md` extremely minimal (no wall of rules); add only the three requested refinements without extra prose or new numbered procedure steps.
- Use surgical `edit` calls; do not rewrite whole files.
- Do not modify `src/context/packer.rs`, `src/engine/mod.rs`, application behavior, or configuration; this is a prompt-content refinement only.
- Existing embedded prompt tests and `make check` must stay green; `flow complete --bump patch -y` handles merge, push, and `make install`.

## Tasks

- [x] **T1**: Refine `prompts/step.md` and add embedded step prompt assertions | Files: `prompts/step.md`, `src/prompts.rs` | Verify: `cargo test --lib prompts::tests`

## Execution Log

# Progress Log

## Goal
P1 — Small focused refinements to `prompts/step.md` (/srv/data/Projects/github/gi4nks/pi-flow). Keep its extreme minimalism (do NOT bloat it into a wall of rules). Inspect: `prompts/step.md`, `src/context/packer.rs:163-171` (`use read for rest`), `src/engine/mod.rs:669-680` (`Previous attempt ...` feedback injection), `src/prompts.rs` tests. 1. For truncated target files, align tool naming to `read_file` (or `read`) and add "requesting chunks of at least 400 lines" so step retries do not waste turns on 80–100-line micro-slices. 2. Add ONE explicit scope-guard sentence: "Keep edits strictly within the Active Task scope; do not modify unrelated files or weaken existing tests to make Verify pass." 3. Add ONE short retry hint: "If `Previous attempt ...` feedback is present below, address that exact failure first." 4. Verify with `make check` (including embedded step prompt assertions). `flow complete --bump patch -y` will merge, push and `make install`.

Next task: done

## T1 — Refine `prompts/step.md` and add embedded step prompt assertions [2026-12-26 12:36:30]
- **Verify**: `cargo test --lib prompts::tests` passed (auto-verified by `flow`).
