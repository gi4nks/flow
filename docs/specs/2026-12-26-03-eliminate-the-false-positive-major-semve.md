# Spec: Eliminate the false-positive major SemVer bump triggered by documentation prose mentioning `SCHEMA_VERSION = 5`, so only real numeric schema version changes in application source or migration/schema files yield a major bump.

- **Date**: 2026-12-26 04:42:37 +0000
- **Branch**: flow/fix-a-false-positive-major-semve-20261226
- **Status**: Completed (1/1 tasks)

## Goal

Eliminate the false-positive major SemVer bump triggered by documentation prose mentioning `SCHEMA_VERSION = 5`, so only real numeric schema version changes in application source or migration/schema files yield a major bump.

## Non-Negotiable Constraints

- Surgical `edit` changes only in `src/integrations/version.rs`; do not touch `prompts/*`, `docs/specs/*`, or any application config other than the classifier and its unit tests.
- Keep the other major rules (destructive migration, removed CLI surface, removed config key) and all public signatures/behaviour unchanged.
- Keep code minimal and `cargo fmt`/`cargo clippy --all-targets -- -D warnings` clean; all documentation in English; tests isolated (no writes to real `~/.local/state/flow/runs.db`).
- Leave global lint/format/full-suite checks (`make check`) to `flow complete`; per-task `Verify:` runs targeted tests plus fast type-check.

## Tasks

- [x] **T1**: Harden `schema_version_value` and `major_diff_reason` in `src/integrations/version.rs` and add regression tests. Replace the loose RHS extraction with a strict numeric assignment parser (match `SCHEMA_VERSION` / `PRAGMA user_version` followed by `=` and an integer token only; return `None` for prose or non-numeric RHS, optionally ignoring comment lines). In `major_diff_reason`, gate the `old_schema`/`new_schema` collection on `is_migration_path(&dl.file.to_lowercase()) || is_application_source(&dl.file)`, leaving all other major rules untouched. Add unit tests in the existing `mod tests` covering: prose `SCHEMA_VERSION = 5` added/removed in `.md` docs/specs/ADRs -> not major; `SCHEMA_VERSION = 5` -> `6` in application source and `PRAGMA user_version = 5;` -> `6;` in `schema.sql` -> major; unchanged numeric value in code -> not major; non-numeric RHS -> not major. | Files: `src/integrations/version.rs` | Verify: `cargo test --lib integrations::version::tests && cargo check --all-targets`

## Execution Log

# Progress Log

## Goal
Fix a false-positive major SemVer bump caused by documentation prose in pi-flow's evidence-based classifier (/srv/data/Projects/github/gi4nks/pi-flow). Observed: job #55 on flowstate bumped v0.1.15 -> v1.0.0 with reason "SCHEMA_VERSION / PRAGMA user_version bump detected in diff", although no database schema changed. The diff only removed/added prose lines in `CONTRACTS.md` and an archived spec containing `SCHEMA_VERSION = 5` inside a sentence. Two bugs in `src/integrations/version.rs`: - `schema_version_value` (line ~575) extracts the entire RHS after `=` (prose instead of a numeric token). - `major_diff_reason` (line ~702) compares those values across ALL diff lines including Markdown docs/specs/ADRs, not just application source or migration/schema files. Surgical fix: 1. In `schema_version_value`, match only a strict numeric assignment (`SCHEMA_VERSION` / `PRAGMA user_version` followed by `=` and an integer, e.g. via a small token parser), returning `None` for prose or non-numeric RHS. 2. In `major_diff_reason`, restrict the `old_schema`/`new_schema` comparison to `DiffLine`s whose `file` is a migration/schema path or application source file (`is_migration_path` / `is_application_source`), ignoring docs, specs and ADRs. Keep the other major rules (destructive migration, removed CLI surface, removed config key) unchanged. 3. Add regression tests in the existing version tests covering: prose mentioning `SCHEMA_VERSION = 5` added/removed in `.md` docs -> NOT major; actual `SCHEMA_VERSION = 5` -> `6` in application source or `schema.sql` -> major; unchanged numeric value in code -> NOT major. 4. Verify with `make check`. `flow complete --bump patch -y` will merge, push and run `make install`. Do not touch `prompts/*` or `docs/specs/*`.

Next task: done

## T1 — Harden `schema_version_value` and `major_diff_reason` in `src/integrations/version.rs` and add regression tests. Replace the loose RHS extraction with a strict numeric assignment parser (match `SCHEMA_VERSION` / `PRAGMA user_version` followed by `=` and an integer token only; return `None` for prose or non-numeric RHS, optionally ignoring comment lines). In `major_diff_reason`, gate the `old_schema`/`new_schema` collection on `is_migration_path(&dl.file.to_lowercase()) || is_application_source(&dl.file)`, leaving all other major rules untouched. Add unit tests in the existing `mod tests` covering: prose `SCHEMA_VERSION = 5` added/removed in `.md` docs/specs/ADRs -> not major; `SCHEMA_VERSION = 5` -> `6` in application source and `PRAGMA user_version = 5;` -> `6;` in `schema.sql` -> major; unchanged numeric value in code -> not major; non-numeric RHS -> not major. [2026-12-26 04:42:17]
- **Verify**: `cargo test --lib integrations::version::tests && cargo check --all-targets` passed (auto-verified by `flow`).
