# Spec: Fix `flow queue graph` (and `flow enqueue --graph`) so cross-repo DAG plans from any nested repository inside the monorepo can be submitted without manual root overrides, while preserving strict canonicalized allowed-root enforcement and adding an explicit repeatable `--allow-root <DIR>` escape hatch.

- **Date**: 2026-12-26 14:11:07 +0000
- **Branch**: flow/fix-flow-queue-graph-allowed-roo-20261226
- **Status**: Completed (4/4 tasks)

## Goal

Fix `flow queue graph` (and `flow enqueue --graph`) so cross-repo DAG plans from any nested repository inside the monorepo can be submitted without manual root overrides, while preserving strict canonicalized allowed-root enforcement and adding an explicit repeatable `--allow-root <DIR>` escape hatch.

## Non-Negotiable Constraints

- Do NOT modify application code, configuration, prompts, `SCHEMA_VERSION` (stays 6), or ADR-018/019 dependency semantics in this planning step.
- Surgical `edit` preference: minimal, targeted changes consistent with existing `src/cli/queue.rs` and `src/main.rs` style.
- Keep `fs::canonicalize` validation on both allowed roots and node `repo` paths (`starts_with` check); reject `..` and symlink escapes; never allow arbitrary absolute paths.
- Default allowed roots must be bounded and deterministic: canonical `cwd` plus the nearest ancestor matching monorepo root markers (`commons/` directory, `AGENTS.md`, or the known `/srv/data/Projects/github/gi4nks`); no global unrestricted default.
- Explicit `--allow-root <DIR>` (repeatable) replaces the default root set; invalid/non-directory roots still fail with `invalid allowed root`.
- Tests must isolate state in `TempDir` (`FLOW_CONFIG`, `HOME`, `XDG_CONFIG_HOME`) and never touch `~/.local/state/flow/runs.db`.
- Use single backslashes in single-quoted shell regexes inside `Verify:`. Leave `lint`, `fmt`, and full-suite checks to `flow complete`; per-task `Verify` uses targeted tests that also type-check the changed crate target.

## Tasks

- [x] **T1**: Add a deterministic `default_allowed_roots(cwd: &Path) -> Vec<PathBuf>` helper in `src/cli/queue.rs` that canonicalizes `cwd` and walks up to the nearest ancestor containing monorepo root markers (`commons/` dir, `AGENTS.md`, or `/srv/data/Projects/github/gi4nks`), deduplicating canonical roots; update `submit_graph_plan` to use `default_allowed_roots(cwd)` when `allowed_roots.is_empty()` instead of only `[cwd]`, keeping explicit `allowed_roots` as an override. Add unit tests in the existing `src/cli/queue.rs` test module for nested-repo ancestor discovery, deduplication, and non-monorepo cwd falling back to `cwd` only. | Files: `src/cli/queue.rs` | Verify: `cargo test --lib default_allowed_roots`
- [x] **T2**: Add repeatable `--allow-root <DIR>` (clap `#[arg(long = "allow-root")] allow_root: Vec<PathBuf>`) to `Commands::Enqueue` and `QueueAction::Graph` in `src/main.rs`, pass `&allow_root` to `submit_graph_plan` at both dispatch call sites, and extend `cli_parses_enqueue_dependency_flags_and_graph_submission` to assert the new field/default and repeatable `--allow-root` parsing on both commands. | Files: `src/main.rs` | Verify: `cargo test --bin flow cli_parses_enqueue_dependency_flags_and_graph_submission`
- [x] **T3**: Add deterministic CLI integration tests in `tests/queue_cli_test.rs` using a synthetic monorepo in `TempDir` (`commons/ant`, `flowstate` nested repo with `AGENTS.md`, isolated config/state): (a) `flow queue graph <plan>` and `flow enqueue --graph <plan>` from the nested `flowstate` directory succeed for a `commons/ant` + `flowstate` plan and persist both jobs with correct canonical `repo_path`; (b) a node pointing at `/etc` is still rejected with `outside allowed roots`; (c) explicit `--allow-root` restricts to supplied roots and a second `--allow-root` admits an otherwise-rejected sibling repo. | Files: `tests/queue_cli_test.rs` | Verify: `cargo test --test queue_cli_test`
- [x] **T4**: Context sync: update `CONTEXT.md` (replace-don't-append, keep under 100 lines) and update ADR-018 (`docs/adr/018-deterministic-job-dependencies.md`, existing ADR — no new ADR) to document monorepo-ancestor default allowed roots and repeatable `--allow-root` while keeping schema 6 and dependency semantics unchanged. | Files: `CONTEXT.md`, `docs/adr/018-deterministic-job-dependencies.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Fix `flow queue graph` allowed roots so cross-repo DAG plans can be submitted from any repository inside the monorepo (/srv/data/Projects/github/gi4nks/pi-flow). Observed in E2E job #102: `flow analyze --graph` generated a valid 2-node plan with `commons/ant` and `flowstate`; submitting `flow queue graph /tmp/opencode/e2e-graph-plan.json` from `/srv/data/Projects/github/gi4nks/flowstate` failed with "outside allowed roots" because `queue graph` defaulted allowed roots to `cwd`. Submitting from the monorepo root succeeded. Surgical fix: 1. In `src/cli/queue.rs` `queue graph` (and `enqueue --graph` if applicable), derive the default allowed root from the monorepo ancestor: walk up from `cwd` and accept the nearest ancestor containing the monorepo root markers (e.g. `commons/`, `AGENTS.md`, or the known `/srv/data/Projects/github/gi4nks`), OR add `--allow-root <DIR>` (repeatable) and default to that ancestor plus `cwd`/`/tmp`. Keep strict path canonicalization (`fs::canonicalize`) and reject `..` / symlink escapes outside allowed roots. Do NOT allow arbitrary absolute paths. 2. Add deterministic tests: submitting a cross-repo plan (`commons/ant` + `flowstate`) from a nested repo directory succeeds; a path outside the monorepo (e.g. `/etc`) is still rejected; `--allow-root` works when provided. 3. Verify with `make check`. `flow complete --bump patch -y` will merge, push and `make install`. Do not change `prompts/*`, `SCHEMA_VERSION` (stays 6), or dependency semantics from ADR-018/019.

Next task: done

## T1 — Add a deterministic `default_allowed_roots(cwd: &Path) -> Vec<PathBuf>` helper in `src/cli/queue.rs` that canonicalizes `cwd` and walks up to the nearest ancestor containing monorepo root markers (`commons/` dir, `AGENTS.md`, or `/srv/data/Projects/github/gi4nks`), deduplicating canonical roots; update `submit_graph_plan` to use `default_allowed_roots(cwd)` when `allowed_roots.is_empty()` instead of only `[cwd]`, keeping explicit `allowed_roots` as an override. Add unit tests in the existing `src/cli/queue.rs` test module for nested-repo ancestor discovery, deduplication, and non-monorepo cwd falling back to `cwd` only. [2026-12-26 14:06:00]
- **Verify**: `cargo test --lib default_allowed_roots` passed (auto-verified by `flow`).

## T2 — Add repeatable `--allow-root <DIR>` (clap `#[arg(long = "allow-root")] allow_root: Vec<PathBuf>`) to `Commands::Enqueue` and `QueueAction::Graph` in `src/main.rs`, pass `&allow_root` to `submit_graph_plan` at both dispatch call sites, and extend `cli_parses_enqueue_dependency_flags_and_graph_submission` to assert the new field/default and repeatable `--allow-root` parsing on both commands. [2026-12-26 14:07:10]
- **Verify**: `cargo test --bin flow cli_parses_enqueue_dependency_flags_and_graph_submission` passed (auto-verified by `flow`).

## T3 — Add deterministic CLI integration tests in `tests/queue_cli_test.rs` using a synthetic monorepo in `TempDir` (`commons/ant`, `flowstate` nested repo with `AGENTS.md`, isolated config/state): (a) `flow queue graph <plan>` and `flow enqueue --graph <plan>` from the nested `flowstate` directory succeed for a `commons/ant` + `flowstate` plan and persist both jobs with correct canonical `repo_path`; (b) a node pointing at `/etc` is still rejected with `outside allowed roots`; (c) explicit `--allow-root` restricts to supplied roots and a second `--allow-root` admits an otherwise-rejected sibling repo. [2026-12-26 14:08:27]
- **Verify**: `cargo test --test queue_cli_test` passed (auto-verified by `flow`).

## T4 — Context sync: update `CONTEXT.md` (replace-don't-append, keep under 100 lines) and update ADR-018 (`docs/adr/018-deterministic-job-dependencies.md`, existing ADR — no new ADR) to document monorepo-ancestor default allowed roots and repeatable `--allow-root` while keeping schema 6 and dependency semantics unchanged. [2026-12-26 14:10:13]
- **Verify**: `flow context check` passed (auto-verified by `flow`).
