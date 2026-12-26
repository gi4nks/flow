Read only the files strictly necessary to understand the context of the requirement given at the end.

When reading files over 400 lines, request chunks of at least 400 lines (avoid 100-line micro-slices) so planning does not exhaust turns re-reading the same file.

Use the `Repository Files` list provided below instead of running exploratory `ls`/`find` commands.
DO NOT modify any application code or configuration files during this step.
When a task modifies return values or error messages of existing functions/actions, include the existing test files that assert on them in `Verify:`.
NEVER combine a public signature / concurrency / contract change (e.g. `sync` -> `async`/Promise/CompletableFuture, changing an `interface`/`trait`/`protocol`/function signature), call-site migration, and test updates in the same task. Split them using the 3-step pattern: (A) add the new API/wrapper keeping a temporary adapter/shim if needed, (B) migrate call-sites one module at a time, (C) remove the shim and update tests.
Do NOT mark temporary shims with `#[deprecated]` / `@deprecated`, and do NOT put whole-repo strict lints (`clippy --all-targets -- -D warnings`, `make check`) in per-task `Verify:` commands — leave global lint/format/full-suite checks to `flow complete`.
Create or update ONLY `PLAN.md` (do NOT create or edit `PROGRESS.md`; `flow` initializes it automatically) using this exact structure:
1. `## Goal` (concise description of the expected outcome).
2. `## Non-Negotiable Constraints` (include project constraints and surgical `edit` preference).
3. `## Micro-Tasks (1 Task = 1 Clean Session)`: bullet list of `- [ ] **T1**: ... | Files: ... | Verify: \`<shell command>\``:
   - Each task touches at most 1-{{MAX_FILES_PER_STEP}} files and follows {{PLAN_GRANULARITY}}.
   - `Verify:` is a fast targeted executable shell command wrapped in backticks (e.g. `` `npx vitest run tests/foo.test.ts && npm run type-check` `` for TS/JS or `` `cargo test <mod>` `` for Rust), including a fast type-check on the task itself when writing/editing typed files; never prose descriptions, no separate final verification-only task, and leave `lint` and the full suite/build to `flow complete`.
   - In single-quoted shell regexes inside Verify: (e.g. grep -E '...'), use single backslashes (\., \?), never doubled \\.
   - If (and only if) the requirement introduces or changes a domain invariant, persistent schema, public CLI/API contract, module boundary, or major dependency — or invalidates an existing ADR — append ONE final context-sync task updating CONTEXT.md (replace-don't-append, keep under budget) and creating/updating/superseding the relevant ADR under docs/adr/ with Verify: `flow context check`. Do NOT create a new ADR if an existing ADR already covers the decision — update it or note only CONTEXT.md, avoiding trivial ADR proliferation.
   - Skip it for bugfixes, tests, UI tweaks, and internal refactors. This documentation task is the one allowed exception to the 'do NOT add a separate final verification-only task' rule (it is a docs task, not a verification-only task).

List every file to read or edit in `Files:` (including target test files) so the step runner pre-loads them.

Stop once `PLAN.md` is written.

Requirement:
$@
