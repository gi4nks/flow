# Spec: Make `prompts/complete.md` stack-agnostic and safe as an LLM-only fallback (no hardcoded npm gate, no blind push of `flow/*` branches, no post-commit `PROGRESS.md` edit), and fix `build_repair_prompt` so error output lands in the dynamic `role: "user"` turn and every auto-repair is required to re-run the targeted failing check before stopping.

- **Date**: 2026-12-26 12:42:57 +0000
- **Branch**: flow/p1-rewrite-prompts-complete-md-s-20261226
- **Status**: Completed (2/2 tasks)

## Goal

Make `prompts/complete.md` stack-agnostic and safe as an LLM-only fallback (no hardcoded npm gate, no blind push of `flow/*` branches, no post-commit `PROGRESS.md` edit), and fix `build_repair_prompt` so error output lands in the dynamic `role: "user"` turn and every auto-repair is required to re-run the targeted failing check before stopping.

## Non-Negotiable Constraints

- Surgical `edit` only; keep changes minimal, stack-agnostic, and consistent with existing prompt/packer conventions.
- `prompts/complete.md` is used ONLY when no declarative `[complete]` pipeline exists in `.flow.toml`.
- Static prompt prefix (system) must remain stable for KV prefix caching; dynamic error output and task context belong after the earliest `DYNAMIC_SECTION_MARKERS` match (user turn).
- Never push a temporary `flow/*` workflow branch blindly; push only when the current branch has an upstream configured.
- Do not add `#[deprecated]` shims or whole-repo lint/full-suite commands to per-task `Verify:`; leave `make check` and `flow complete --bump patch -y` to `flow complete`.

## Tasks

- [x] **T1**: Rewrite `prompts/complete.md` as a short stack-agnostic LLM fallback (discover verification gate from `Makefile` / `Cargo.toml` / `package.json` / `AGENTS.md`, no `npm run`, conditional push only when current branch has an upstream and never blindly pushing `flow/*`, drop the PROGRESS.md append step). Extract `prompts/repair.md` as the customizable static repair template with the targeted re-run requirement, register `"repair"` in `src/prompts.rs`, add `"\n## Error Output"` to `DYNAMIC_SECTION_MARKERS` in `src/runners/native.rs`, and update `build_repair_prompt` in `src/engine/mod.rs` to load `prompts::load_prompt("repair")?`, keep the static rules + packed file snippets in the prefix, and append `## Error Output` with the diagnostic as the final dynamic tail (call site `?`). | Files: `prompts/complete.md`, `prompts/repair.md`, `src/prompts.rs`, `src/runners/native.rs`, `src/engine/mod.rs`, `.flow.toml`, `Makefile` | Verify: `cargo test --lib`
- [x] **T2**: Add deterministic tests for the complete/repair prompt contracts: in `tests/prompt_context_test.rs` assert `complete.md` has no `npm run`, no `PROGRESS.md` step after commit, conditional upstream push and `flow/*` protection, plus `repair.md` targeted verification rule and `split_system_user_prompt` behavior for `## Error Output`; in `src/engine/mod.rs` add a `#[cfg(test)]` module exercising `build_repair_prompt` (with and without file refs) to assert `Error Output` and diagnostic land in the `user` turn, static instructions land in `system`, and the prompt requires re-running the targeted failing check before stopping. | Files: `tests/prompt_context_test.rs`, `src/engine/mod.rs`, `prompts/complete.md`, `prompts/repair.md`, `src/runners/native.rs` | Verify: `cargo test --lib engine::tests && cargo test --test prompt_context_test`

## Execution Log

# Progress Log

## Goal
P1 — Rewrite `prompts/complete.md` stack-agnostic + fix `build_repair_prompt` ordering and verification (/srv/data/Projects/github/gi4nks/pi-flow). Inspect: `prompts/complete.md:1-11`, `src/engine/mod.rs:1224-1324` (declarative complete fast path) and `src/engine/mod.rs:1412` (`build_repair_prompt`), `src/runners/native.rs:617-627` (`DYNAMIC_SECTION_MARKERS`), `src/prompts.rs`, `tests/` for prompt split assertions. 1. `prompts/complete.md` (LLM fallback ONLY when no declarative pipeline exists in `.flow.toml`): make it stack-agnostic — inspect `Makefile`, `Cargo.toml`, `package.json`, `AGENTS.md` instead of hardcoding `package.json`/`npm run type-check && npm run lint && npm run test`. Make `git push` conditional on the current branch having an upstream configured and never push a temporary `flow/*` workflow branch blindly. **Remove step 5 ("Append a short entry to PROGRESS.md")** because it runs after commit/push and leaves the working tree dirty at the end of `flow complete`. Keep the prompt short. 2. `build_repair_prompt` (`src/engine/mod.rs:1412`): require re-running at least the targeted test/check that failed BEFORE stopping (so a first incomplete fix does not burn one of `MAX_COMPLETE_REPAIRS` blindly). Move `Error output:` from the static `base` (before `## File:` / `## Active Task`) into the dynamic user section, OR extract a dedicated `prompts/repair.md` with `## Error Output` among `DYNAMIC_SECTION_MARKERS` (preferred for customizability via `~/.config/flow/prompts/`); update `src/prompts.rs` and `DYNAMIC_SECTION_MARKERS` accordingly so error output lands in `role: "user"`, not `role: "system"`. 3. Add/extend deterministic tests for: complete.md no longer contains `npm run`, no PROGRESS.md step after commit, conditional push; repair prompt system/user split places `Error output` in user turn and asks for targeted verification. Verify with `make check`. `flow complete --bump patch -y` will merge, push and `make install`.

Next task: done

## T1 — Rewrite `prompts/complete.md` as a short stack-agnostic LLM fallback (discover verification gate from `Makefile` / `Cargo.toml` / `package.json` / `AGENTS.md`, no `npm run`, conditional push only when current branch has an upstream and never blindly pushing `flow/*`, drop the PROGRESS.md append step). Extract `prompts/repair.md` as the customizable static repair template with the targeted re-run requirement, register `"repair"` in `src/prompts.rs`, add `"\n## Error Output"` to `DYNAMIC_SECTION_MARKERS` in `src/runners/native.rs`, and update `build_repair_prompt` in `src/engine/mod.rs` to load `prompts::load_prompt("repair")?`, keep the static rules + packed file snippets in the prefix, and append `## Error Output` with the diagnostic as the final dynamic tail (call site `?`). [2026-12-26 12:40:42]
- **Verify**: `cargo test --lib` passed (auto-verified by `flow`).

## T2 — Add deterministic tests for the complete/repair prompt contracts: in `tests/prompt_context_test.rs` assert `complete.md` has no `npm run`, no `PROGRESS.md` step after commit, conditional upstream push and `flow/*` protection, plus `repair.md` targeted verification rule and `split_system_user_prompt` behavior for `## Error Output`; in `src/engine/mod.rs` add a `#[cfg(test)]` module exercising `build_repair_prompt` (with and without file refs) to assert `Error Output` and diagnostic land in the `user` turn, static instructions land in `system`, and the prompt requires re-running the targeted failing check before stopping. [2026-12-26 12:42:39]
- **Verify**: `cargo test --lib engine::tests && cargo test --test prompt_context_test` passed (auto-verified by `flow`).
