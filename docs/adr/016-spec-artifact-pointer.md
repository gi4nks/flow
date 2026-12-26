# ADR 016: Deterministic spec artifact pointer on `flow complete`

- **Status**: accepted
- **Date**: 2026-12-26

## Context
`flow complete` archives the plan to `docs/specs/` via `archive_plan_to_spec`,
but the SQLite `artifacts` table had no pointer linking a completed run to that
archived spec. Recovering the spec for a past run required scanning the repo
and guessing from timestamps. Persisting a pointer in the existing `artifacts`
table avoids both a schema migration and duplication of plan text.

## Decision
1. **No schema change** — `SCHEMA_VERSION` stays 5 and `src/store/schema.sql`
   is unchanged. `RunStore::latest_run_for_repo` selects the most recent run
   whose `repo_path` matches via `ORDER BY created_at DESC, rowid DESC LIMIT 1`.
2. **Deterministic run resolution** — `record_spec_artifact` in
   `src/integrations/deploy.rs` resolves `run_id` in strict order:
   - `FLOW_QUEUE_JOB_ID` → `RunStore::get_queue_job` → `job.run_id`, accepted
     only if the run exists;
   - `RunStore::latest_run_for_repo(repo_dir)` on the repo path;
   - fallback to `latest_run_for_repo` on the canonicalized repo path when it
     differs from the display path.
   If no run exists, the function returns `Ok(())` silently (no error, no row).
3. **Relative path, single row** — `spec_path` is stripped of the `repo_dir`
   prefix when possible (`\` normalized to `/`), giving portable pointers such
   as `docs/specs/2026-12-26-01-....md`; if stripping fails, the absolute path
   is kept. `kind = "spec"`, `sha256 = None`, and `list_artifacts` is checked
   first so repeated completes on the same run never insert duplicates.
4. **Fail-soft integration** — in `execute_complete_pipeline_with_cache`'s
   `"archive"` step (reached through `execute_complete_pipeline_with_bump`),
   `record_archived_spec_artifact` resolves the state DB from
   `default_global_config_path` + `load_resolved_config` + `expand_tilde` and
   opens `RunStore` inside the existing `spawn_blocking` closure. Any error is
   reported only as a dim stderr warning; the archive step and complete
   pipeline still succeed.

## Consequences
- Positive: every completed run has a stable, deduplicated pointer to its
  archived spec without schema migration or copying plan content.
- Negative: the pointer is path-based, so moving specs outside the repo breaks
  the relative path; the fail-soft warning can be missed in quiet logs.

## Scope / Files
- `src/store/mod.rs` (`latest_run_for_repo`, unit tests)
- `src/integrations/deploy.rs` (`resolve_spec_run_id`, `record_spec_artifact`,
  `record_archived_spec_artifact`, `"archive"` step)
- `tests/store_test.rs`, `tests/spec_artifact_test.rs`
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
