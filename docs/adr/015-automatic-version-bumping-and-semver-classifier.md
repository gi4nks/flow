# ADR 015: Automatic version bumping and evidence-based SemVer classifier

- **Status**: accepted
- **Date**: 2026-12-25

## Context
Version bumps previously depended on the operator remembering `--bump auto`
and on keyword matching over commit messages. Keyword-only classification
misreads long flow-task descriptions (`feat(flow): T<n>`) and cannot see
breaking surface changes that Conventional Commit subjects omit, such as
schema version bumps, removed CLI flags, or deleted config keys.

## Decision
1. **Enqueue injection (ADR 014 compatibility)** — `flow enqueue` passes
   arguments through `with_auto_bump` in `src/cli/queue.rs` before serializing
   `args_json` in `enqueue_in_store`. It appends `--bump auto` unless `--bump`,
   `--bump <LEVEL>`, or `--bump=<LEVEL>` is already present. Non-workflow
   subcommands (`analyze`, `config`, `queue`, `complete`, `history`, `context`,
   `doctor`, `setup`, `init`, `craft`, `archive`, `benchmark`, `help`, `loop`)
   are never modified. `goal_from_args` strips `--bump auto` so goal display
   is unchanged, and `queue retry` copies raw `args_json` without re-injection.
2. **Default complete pipeline bump** — `execute_complete_pipeline_with_cache`
   inserts the `version` step before `push` for every `bump_request` except
   `Some(BumpRequest::Skip)`. Effective request is
   `bump_request.unwrap_or(BumpRequest::Auto)`, so `None`, `Auto`, and
   `Explicit(_)` bump; `--bump skip` remains the sole opt-out. `yes`/`-y`
   semantics (ambiguous → patch, never skip) are preserved.
3. **Evidence-based classifier** — `src/integrations/version.rs` defines
   `ChangeEvidence { commits, changed_files, file_statuses, diff_lines, goal }`.
   `collect_change_evidence(repo_dir)` shares `last_tag_range` (`v*` tag to
   `HEAD`) with `recent_commits_since_last_tag`, falling back to
   `HEAD~15..HEAD` when untagged, and collects `git diff --name-only`,
   `--name-status`, and `--unified=0` over that same range.
   `propose_bump_from_evidence` evaluates deterministic signals in strict
   precedence order (highest wins):
   - **major**: a conventional breaking footer line starting (case-insensitive,
     no leading whitespace/quotes/bullets) with `breaking change:` or
     `breaking-change:`, or an explicit `!:` conventional subject (in commits
     or the goal first line) — never prose mentions of the phrase; in diff lines, a changed
     `SCHEMA_VERSION` / `PRAGMA user_version`, destructive migration
     (`DROP TABLE`, `DROP COLUMN`, `RENAME COLUMN`), removed public CLI
     subcommand/flag, or removed/renamed documented config key.
   - **minor**: conventional `feat` (excluding docs/tests/chore scopes) or
     `feat` goal line; in diff/status, new public CLI subcommand/flag, API
     route, DB table/column/migration, public config key, dependency, or
     public API/application source file.
   - **patch**: `fix|docs|test|chore|style|perf|refactor|build|ci|revert`,
     docs-only, tests-only, UI/CSS-only, or maintenance-only changes.
   - **ambiguous → patch** (`ambiguous: true`), never skip.
   `feat(flow): T<n>` commits are excluded from keyword voting and classified
   solely by their changed files and diff; task-description prose cannot
   inflate a version. `propose_bump_from_commits` and
   `propose_bump_from_commits_with_files` remain delegating wrappers with
   compatible signatures.

## Consequences
- Positive: every queued workflow produces a SemVer tag without manual flags,
  and breaking surface changes are detected from concrete diff evidence rather
  than commit wording.
- Negative: the classifier adds a few `git diff` calls per version step and
  remains heuristic for large refactors; `--bump <level>` or `--bump skip`
  overrides it explicitly.

## Scope / Files
- `src/cli/queue.rs` (`with_auto_bump`, `enqueue_in_store`, unit tests)
- `src/integrations/version.rs` (`ChangeEvidence`, `collect_change_evidence`,
  `propose_bump_from_evidence`, wrappers, unit tests)
- `src/integrations/deploy.rs` (default `version` step, evidence call)
- `tests/queue_cli_test.rs`, `tests/git_workflow_test.rs`
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
