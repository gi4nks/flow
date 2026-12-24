# Spec: Add a persistent FIFO command queue to `flow` (`enqueue`, `queue`, `queue run`, `queue cancel`) backed by a `queue` table in SQLite (`~/.local/state/flow/runs.db`), using subprocess isolation (`std::process::current_exe()`), per-job log capture (`~/.local/state/flow/queue-logs/<id>.log`), and exclusive kernel locking (`~/.local/state/flow/queue.lock` via `flock`).

- **Date**: 2026-12-24 06:01:32 +0000
- **Branch**: flow/add-a-persistent-fifo-command-qu-20261224
- **Status**: Completed (3/3 tasks)

## Goal

Add a persistent FIFO command queue to `flow` (`enqueue`, `queue`, `queue run`, `queue cancel`) backed by a `queue` table in SQLite (`~/.local/state/flow/runs.db`), using subprocess isolation (`std::process::current_exe()`), per-job log capture (`~/.local/state/flow/queue-logs/<id>.log`), and exclusive kernel locking (`~/.local/state/flow/queue.lock` via `flock`).

## Non-Negotiable Constraints

- Keep `flow` stack-agnostic and minimal; reuse `RunStore`, `expand_tilde`, `write_stdout_line`, and existing `FlowError` variants.
- Do not duplicate `flow`'s CLI option parser in `enqueue`; capture raw trailing args after `--` as `args_json`.
- Derive `queue.lock` and `queue-logs/` from the resolved SQLite `db_path` parent directory so tests using isolated `HOME`/`XDG_STATE_HOME` never touch the user's real `~/.local/state/flow/`.
- Scope `--stop-on-fail` per `repo_path` so a failure in one repository does not block unrelated repositories.
- Prefer surgical `edit` calls over full-file rewrites and keep all docs, comments, and error messages in English.
- Leave global lint/format/full-suite checks (`make check`, `cargo clippy --all-targets -- -D warnings`) to `flow complete`.

## Tasks

- [x] **T1**: Add the `queue` table (`id`, `repo_path`, `args_json`, `status` in `pending|running|done|failed|interrupted|cancelled`, `log_path`, `run_id`, `created_at`, `started_at`, `finished_at`, `last_error`) and idempotent migration (`SCHEMA_VERSION` 2 -> 3) in `src/store/schema.sql`, implement `QueueJob` and FIFO CRUD/state helpers (`enqueue_job`, `list_queue_jobs`, `get_queue_job`, `cancel_queue_job`, `next_pending_job`, `mark_queue_job_running`, `finish_queue_job`, `mark_running_queue_interrupted`, `link_queue_job_run`) in `src/store/mod.rs`, and add unit tests for FIFO ordering, cancellation, run linking, and stale `running` recovery in `tests/store_test.rs` (updating any existing `SCHEMA_VERSION` assertion if present) | Files: `src/store/schema.sql`, `src/store/mod.rs`, `tests/store_test.rs` | Verify: `cargo test --test store_test`
- [x] **T2**: Implement `src/cli/queue.rs` with exclusive Unix kernel `flock` guard on `<state_dir>/queue.lock` (using `libc::flock`, adding `libc = "0.2"` to `Cargo.toml` if needed), `enqueue` (validating repo path and storing raw `args_json`), `list` (displaying id, status, repo, command summary, `log_path`, `run_id`, timestamps), `cancel <id>`, and `run [--watch] [--stop-on-fail]` (reconciling stale `running` rows to `interrupted`, executing pending jobs strictly FIFO via `std::process::current_exe()` with `current_dir(&job.repo_path)`, redirecting stdout+stderr to `<state_dir>/queue-logs/<id>.log`, setting `FLOW_QUEUE_JOB_ID`, recording exit status/error, and scoping `--stop-on-fail` per `repo_path`); register `pub mod queue;` and link `run_id` via `FLOW_QUEUE_JOB_ID` in `src/cli/mod.rs` | Files: `Cargo.toml`, `src/cli/queue.rs`, `src/cli/mod.rs` | Verify: `cargo test --lib cli::queue`
- [x] **T3**: Add `Commands::Enqueue` (accepting raw trailing args via `--` without duplicating flow flags) and `Commands::Queue` (`run`, `cancel`, default list) to `src/main.rs` with parser unit tests, and add isolated CLI integration tests in `tests/queue_cli_test.rs` covering FIFO ordering, `--` arg pass-through, `cancel`, stale `running` recovery, `flock` contention, and per-repo `--stop-on-fail` | Files: `src/main.rs`, `tests/queue_cli_test.rs` | Verify: `cargo test --test queue_cli_test --bin flow`

## Execution Log

# Progress Log

## Goal
Add a persistent FIFO command queue to flow (enqueue, queue, queue run, queue cancel) in SQLite (~/.local/state/flow/runs.db) using subprocess isolation and kernel locking: 1. Inspect the CLI argument parser, SQLite state module (runs.db), and run history linkage. 2. Add a 'queue' table in runs.db with columns: id, repo_path, args_json, status (pending|running|done|failed|interrupted|cancelled), log_path, run_id (nullable), created_at, started_at, finished_at, last_error. 3. Implement CLI commands without duplicating flow's option parser: - 'flow enqueue -- <flow args...>': validates the current repo path, stores raw args_json (no flag duplication so future flow flags work automatically), inserts a 'pending' row, prints the job ID, and exits immediately. - 'flow queue': displays queued and recent jobs (id, status, repo, command summary, log_path, run_id, timestamps). - 'flow queue cancel <id>': marks a 'pending' job as 'cancelled'. - 'flow queue run [--watch] [--stop-on-fail]': acquires an exclusive kernel lock (flock) on ~/.local/state/flow/queue.lock (auto-released on crash/SIGKILL), reconciles any stale 'running' rows to 'interrupted' on startup, and executes 'pending' jobs strictly FIFO one at a time. 4. Execute each job by spawning std::process::current_exe() with current_dir(&job.repo_path) and the stored args, teeing/redirecting stdout+stderr to ~/.local/state/flow/queue-logs/<id>.log, recording exit status/error, and scoping --stop-on-fail per repo_path so a failure on one repo does not unnecessarily block unrelated repos unless requested. 5. Add unit and integration tests for FIFO ordering, '--' arg pass-through, stale 'running' recovery, flock contention, per-repo --stop-on-fail, and cancel. 6. Run 'cargo check --all-targets' and 'cargo test' until green.

Next task: done

## T1 — Add the `queue` table (`id`, `repo_path`, `args_json`, `status` in `pending|running|done|failed|interrupted|cancelled`, `log_path`, `run_id`, `created_at`, `started_at`, `finished_at`, `last_error`) and idempotent migration (`SCHEMA_VERSION` 2 -> 3) in `src/store/schema.sql`, implement `QueueJob` and FIFO CRUD/state helpers (`enqueue_job`, `list_queue_jobs`, `get_queue_job`, `cancel_queue_job`, `next_pending_job`, `mark_queue_job_running`, `finish_queue_job`, `mark_running_queue_interrupted`, `link_queue_job_run`) in `src/store/mod.rs`, and add unit tests for FIFO ordering, cancellation, run linking, and stale `running` recovery in `tests/store_test.rs` (updating any existing `SCHEMA_VERSION` assertion if present) [2026-12-24 05:59:49]
- **Verify**: `cargo test --test store_test` passed (auto-verified by `flow`).

## T2 — Implement `src/cli/queue.rs` with exclusive Unix kernel `flock` guard on `<state_dir>/queue.lock` (using `libc::flock`, adding `libc = "0.2"` to `Cargo.toml` if needed), `enqueue` (validating repo path and storing raw `args_json`), `list` (displaying id, status, repo, command summary, `log_path`, `run_id`, timestamps), `cancel <id>`, and `run [--watch] [--stop-on-fail]` (reconciling stale `running` rows to `interrupted`, executing pending jobs strictly FIFO via `std::process::current_exe()` with `current_dir(&job.repo_path)`, redirecting stdout+stderr to `<state_dir>/queue-logs/<id>.log`, setting `FLOW_QUEUE_JOB_ID`, recording exit status/error, and scoping `--stop-on-fail` per `repo_path`); register `pub mod queue;` and link `run_id` via `FLOW_QUEUE_JOB_ID` in `src/cli/mod.rs` [2026-12-24 06:00:45]
- **Verify**: `cargo test --lib cli::queue` passed (auto-verified by `flow`).

## T3 — Add `Commands::Enqueue` (accepting raw trailing args via `--` without duplicating flow flags) and `Commands::Queue` (`run`, `cancel`, default list) to `src/main.rs` with parser unit tests, and add isolated CLI integration tests in `tests/queue_cli_test.rs` covering FIFO ordering, `--` arg pass-through, `cancel`, stale `running` recovery, `flock` contention, and per-repo `--stop-on-fail` [2026-12-24 06:01:25]
- **Verify**: `cargo test --test queue_cli_test --bin flow` passed (auto-verified by `flow`).
