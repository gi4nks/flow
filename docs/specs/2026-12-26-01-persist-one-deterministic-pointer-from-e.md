# Spec: Persist one deterministic pointer from each completed `flow complete` run to its archived spec (`docs/specs/<date>-<seq>-<slug>.md`) in the existing `artifacts` table (`kind='spec'`, `sha256=NULL`, relative `url_or_path`), without schema migration, duplication, plan-text duplication, or failing the complete pipeline on artifact errors.

- **Date**: 2026-12-26 03:42:17 +0000
- **Branch**: flow/persist-a-deterministic-pointer-20261226
- **Status**: Completed (3/3 tasks)

## Goal

Persist one deterministic pointer from each completed `flow complete` run to its archived spec (`docs/specs/<date>-<seq>-<slug>.md`) in the existing `artifacts` table (`kind='spec'`, `sha256=NULL`, relative `url_or_path`), without schema migration, duplication, plan-text duplication, or failing the complete pipeline on artifact errors.

## Non-Negotiable Constraints

- Use surgical `edit` on existing files; do not rewrite whole files.
- No schema migration: `src/store/schema.sql` unchanged, `SCHEMA_VERSION` stays `5`; reuse `RunStore::add_artifact` / `list_artifacts` / `get_queue_job`.
- `archive_plan_to_spec` returns an absolute `PathBuf` (`repo_dir/docs/specs/...`); store the **relative** repo path (e.g. `docs/specs/2026-12-26-01-....md`) via `strip_prefix(repo_dir)`, matching the existing `✓ archived spec -> {rel}` line, and document that choice in `CONTEXT.md` and the ADR.
- Deterministic `run_id` resolution: `FLOW_QUEUE_JOB_ID` → `RunStore::get_queue_job(id).run_id` → latest run whose `repo_path` matches `repo_dir` (`ORDER BY created_at DESC, rowid DESC LIMIT 1`); if no run exists, skip silently.
- Duplicate-safe for repeated completes on the same run (same `run_id` + `kind='spec'` + `url_or_path` → no second insert).
- Never fail the complete pipeline if artifact recording fails: print a dim warning to stderr and continue.
- Never write to the real `~/.local/state/flow/runs.db` in tests; use `tempfile::tempdir()` stores.
- Do not touch `prompts/*` or `docs/specs/*`. Documentation and ADRs in English. Keep `CONTEXT.md` under 100 lines.
- Global `make check` (fmt, clippy -D warnings, full test suite) and `make install` belong to `flow complete`, not per-task `Verify:` commands.

## Tasks

- [x] **T1**: In `src/store/mod.rs`, add `pub fn latest_run_for_repo(&self, repo_path: &str) -> Result<Option<RunRecord>, FlowError>` using `ORDER BY created_at DESC, rowid DESC LIMIT 1` (no schema change, `SCHEMA_VERSION` stays 5), and add a deterministic test in `tests/store_test.rs` asserting the most recent run for a repo is returned while other repos are ignored. | Files: `src/store/mod.rs`, `tests/store_test.rs` | Verify: `cargo check && cargo test --lib store::tests && cargo test --test store_test`
- [x] **T2**: In `src/integrations/deploy.rs`, add a testable `pub fn record_spec_artifact(store: &RunStore, repo_dir: &Path, spec_path: &Path) -> Result<(), FlowError>` that resolves `run_id` (`FLOW_QUEUE_JOB_ID` → job run → `latest_run_for_repo`), computes the relative spec path, dedupes via `list_artifacts`, and inserts via `store.add_artifact(run_id, "spec", rel, None)`; add a private `record_archived_spec_artifact(repo_dir, spec_path)` helper that resolves the configured db path (`default_global_config_path` + `load_resolved_config` + `expand_tilde`) and opens `RunStore`. In `execute_complete_pipeline_with_cache`'s `"archive"` step (reached via `execute_complete_pipeline_with_bump`), call it after `archive_plan_to_spec` returns `Some(spec_path)` inside the existing `spawn_blocking` closure and emit only a dim stderr warning on error. Add deterministic integration tests in `tests/spec_artifact_test.rs` covering `kind='spec'` with relative path and `sha256=None`, `FLOW_QUEUE_JOB_ID` precedence, no duplicate on second call, and graceful skip when no run exists. | Files: `src/integrations/deploy.rs`, `tests/spec_artifact_test.rs` | Verify: `cargo check && cargo test --test spec_artifact_test`
- [x] **T3**: Context sync: concisely update `CONTEXT.md` (Architecture + Domain Invariants: `flow complete` records one `artifacts` pointer `kind='spec'` with relative archived spec path, no `SCHEMA_VERSION` change, stays 5; add ADR index line) and create `docs/adr/016-spec-artifact-pointer.md` documenting the deterministic run resolution, dedupe, relative-path choice, and fail-soft behavior. | Files: `CONTEXT.md`, `docs/adr/016-spec-artifact-pointer.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Persist a deterministic pointer from each completed flow run to its archived spec in pi-flow (/srv/data/Projects/github/gi4nks/pi-flow), using the existing `artifacts` table — no schema migration and no duplication of plan text. Inspect first: `src/integrations/deploy.rs` (`"archive"` step ~line 218 where `archive_plan_to_spec(&repo, false)` returns `Some(spec_path)`), `src/store/mod.rs` (`add_artifact` ~line 443, `list_artifacts`, queue/run helpers), `src/store/schema.sql` (`artifacts`), `src/cli/queue.rs` (`FLOW_QUEUE_JOB_ID`), `tests/queue_cli_test.rs`, `CONTEXT.md`. Requirements: 1. In `execute_complete_pipeline_with_bump`'s `"archive"` step, after `archive_plan_to_spec` returns `Some(spec_path)`, record one artifact row via `store.add_artifact(run_id, "spec", rel_or_abs_path, None)` where: - `run_id` is resolved deterministically: prefer `FLOW_QUEUE_JOB_ID` → `store.get_queue_job(...)` → `job.run_id` (or the run linked to that job), else the most recent run whose `repo_path` matches `repo_dir` (add a small `latest_run_for_repo` helper if needed). If no run exists yet, skip silently (no error). - `url_or_path` is the spec path returned by `archive_plan_to_spec` (relative to repo preferred, e.g. `docs/specs/2026-12-26-01-....md`, or absolute if that is what it returns — document which). - `kind = "spec"`, `sha256 = None`. - Never fail the complete pipeline if artifact recording fails (log a dim warning to stderr), and avoid inserting duplicates for repeated completes on the same run. 2. Add deterministic tests for the artifact pointer (unit/integration in `tests/` or `src/store/mod.rs` tests) covering: pointer created with `kind='spec'` and correct path, no duplicate on second call, graceful skip when no run exists. 3. Update `CONTEXT.md` concisely (document that `flow complete` records an `artifacts` pointer `kind='spec'` to the archived spec; no `SCHEMA_VERSION` change, `SCHEMA_VERSION` stays 5). Do not touch `prompts/*` or `docs/specs/*`. 4. Verify with `make check` (cargo fmt --check, clippy -D warnings, cargo test). `flow complete` will run `make install` to embed the change. Do not modify flowstate in this job.

Next task: done

## T1 — In `src/store/mod.rs`, add `pub fn latest_run_for_repo(&self, repo_path: &str) -> Result<Option<RunRecord>, FlowError>` using `ORDER BY created_at DESC, rowid DESC LIMIT 1` (no schema change, `SCHEMA_VERSION` stays 5), and add a deterministic test in `tests/store_test.rs` asserting the most recent run for a repo is returned while other repos are ignored. [2026-12-26 03:39:11]
- **Verify**: `cargo check && cargo test --lib store::tests && cargo test --test store_test` passed (auto-verified by `flow`).

## T2 — In `src/integrations/deploy.rs`, add a testable `pub fn record_spec_artifact(store: &RunStore, repo_dir: &Path, spec_path: &Path) -> Result<(), FlowError>` that resolves `run_id` (`FLOW_QUEUE_JOB_ID` → job run → `latest_run_for_repo`), computes the relative spec path, dedupes via `list_artifacts`, and inserts via `store.add_artifact(run_id, "spec", rel, None)`; add a private `record_archived_spec_artifact(repo_dir, spec_path)` helper that resolves the configured db path (`default_global_config_path` + `load_resolved_config` + `expand_tilde`) and opens `RunStore`. In `execute_complete_pipeline_with_cache`'s `"archive"` step (reached via `execute_complete_pipeline_with_bump`), call it after `archive_plan_to_spec` returns `Some(spec_path)` inside the existing `spawn_blocking` closure and emit only a dim stderr warning on error. Add deterministic integration tests in `tests/spec_artifact_test.rs` covering `kind='spec'` with relative path and `sha256=None`, `FLOW_QUEUE_JOB_ID` precedence, no duplicate on second call, and graceful skip when no run exists. [2026-12-26 03:41:21]
- **Verify**: `cargo check && cargo test --test spec_artifact_test` passed (auto-verified by `flow`).

## T3 — Context sync: concisely update `CONTEXT.md` (Architecture + Domain Invariants: `flow complete` records one `artifacts` pointer `kind='spec'` with relative archived spec path, no `SCHEMA_VERSION` change, stays 5; add ADR index line) and create `docs/adr/016-spec-artifact-pointer.md` documenting the deterministic run resolution, dedupe, relative-path choice, and fail-soft behavior. [2026-12-26 03:42:02]
- **Verify**: `flow context check` passed (auto-verified by `flow`).
