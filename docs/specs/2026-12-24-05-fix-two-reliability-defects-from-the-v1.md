# Spec: Fix two reliability defects from the v1.3.2 review of the persistent FIFO queue:

- **Date**: 2026-12-24 10:53:49 +0000
- **Branch**: flow/fix-two-reliability-defects-foun-20261224
- **Status**: Completed (2/2 tasks)

## Goal

Fix two reliability defects from the v1.3.2 review of the persistent FIFO queue:

## Non-Negotiable Constraints

- Only `src/cli/queue.rs` and `tests/queue_cli_test.rs` may be touched (confirmed via `git diff --name-only` / `git status --short` at the end).
- Do NOT modify `src/engine/*`, `src/runners/*`, `~/.config/flow/config.toml`, historical `docs/specs/*`, or `CHANGELOG.md`.
- Do NOT edit `PLAN.md`/`PROGRESS.md` during execution; leave `make check` (fmt/clippy/full suite) to `flow complete`.
- Prefer surgical `edit` operations over full-file rewrites; do not re-read unrelated files.
- Keep the existing public API and test semantics unchanged; never write to the real `~/.local/state/flow/runs.db`.

## Tasks

- [x] **T1**: In `src/cli/queue.rs` make three surgical edits: (a) in `wait_for_child` evaluate `started.elapsed() >= limit` (timeout kill + `timed out after Ns`) BEFORE the `if shutdown_requested()` branch, and still enforce the limit during graceful shutdown so Ctrl-C on a healthy job lets it finish naturally while a hung job is killed; (b) replace `tee_result.and(status_result)` with `status_result.and(tee_result)` so the primary job error is never masked by a tee error; (c) remove the superfluous 5ms sleep before spawning the stderr tee thread. | Files: `src/cli/queue.rs` | Verify: `cargo test --lib cli::queue::tests`
- [x] **T2**: In `tests/queue_cli_test.rs` acquire `SHUTDOWN_TEST_LOCK` in every test calling `run_queue_with_exe_options` or `execute_job` (add it to `execute_job_rejects_stale_snapshot_when_job_was_cancelled`; the two shutdown tests already hold it), and add one deterministic regression test: enqueue `/bin/sh -c "sleep 60"`, call `request_shutdown()` from a signaler thread once the job is running, run `run_queue_with_exe_options` with `job_timeout_secs = 1` and `watch = true`, assert exit within timeout + 1s with status `failed` and `last_error` containing `timed out`, resetting the shutdown flag via a Drop guard; then run the full verification chain including the 5x flake loop, e2e tests, context check, and scope confirmation. | Files: `tests/queue_cli_test.rs` | Verify: `cargo test --test queue_cli_test && cargo test --test cli_e2e_test && for i in 1 2 3 4 5; do cargo test --test queue_cli_test -q || exit 1; done && flow context check && git diff --name-only main...HEAD && git status --short`

## Execution Log

# Progress Log

## Goal
Fix two reliability defects found in the v1.3.2 review of the persistent FIFO queue strictly from the current codebase (do NOT modify src/engine/*, src/runners/*, ~/.config/flow/config.toml, historical docs/specs/*, or CHANGELOG.md; do NOT edit PLAN.md/PROGRESS.md; leave "make check" to "flow complete"; prefer surgical edits over full-file rewrites and do not spend turns re-reading unrelated files): 1. In src/cli/queue.rs wait_for_child (lines 469-496), the `if shutdown_requested()` branch calls blocking child.wait() before the --job-timeout check, so Ctrl-C disables the timeout on an in-flight hung job. Evaluate `started.elapsed() >= limit` before the shutdown branch (and still enforce the limit during graceful shutdown) so --job-timeout N always kills the child process group and finishes the job as failed with `timed out after Ns`, while Ctrl-C on a healthy job still lets it finish naturally. Also replace `tee_result.and(status_result)` at line 599 with `status_result.and(tee_result)` so the primary job error is never masked by a tee error, and remove the superfluous 5ms sleep before spawning the stderr tee thread (line 582). 2. In tests/queue_cli_test.rs, fix the global SHUTDOWN_REQUESTED test-isolation race: acquire SHUTDOWN_TEST_LOCK in every test that calls run_queue_with_exe_options or execute_job (not only the two shutdown tests), keeping the existing public API and test semantics unchanged. Add one deterministic regression test for defect 1: enqueue a `/bin/sh -c "sleep 60"` job, call request_shutdown() from a signaler thread once the job is running, run run_queue_with_exe_options with job_timeout_secs = 1 and watch = true, assert it exits within timeout + 1s with status failed and last_error containing `timed out`, and reset the shutdown flag via a Drop guard. 3. Verify with `cargo test --test queue_cli_test && cargo test --test cli_e2e_test && cargo test --lib cli::queue::tests`, then run `for i in 1 2 3 4 5; do cargo test --test queue_cli_test -q || exit 1; done` to confirm no flake, plus `flow context check`, and confirm with `git diff --name-only <base-branch>...HEAD` and `git status --short` that only src/cli/queue.rs and tests/queue_cli_test.rs were touched.

Next task: done

## T1 — In `src/cli/queue.rs` make three surgical edits: (a) in `wait_for_child` evaluate `started.elapsed() >= limit` (timeout kill + `timed out after Ns`) BEFORE the `if shutdown_requested()` branch, and still enforce the limit during graceful shutdown so Ctrl-C on a healthy job lets it finish naturally while a hung job is killed; (b) replace `tee_result.and(status_result)` with `status_result.and(tee_result)` so the primary job error is never masked by a tee error; (c) remove the superfluous 5ms sleep before spawning the stderr tee thread. [2026-12-24 10:52:45]
- **Verify**: `cargo test --lib cli::queue::tests` passed (auto-verified by `flow`).

## T2 — In `tests/queue_cli_test.rs` acquire `SHUTDOWN_TEST_LOCK` in every test calling `run_queue_with_exe_options` or `execute_job` (add it to `execute_job_rejects_stale_snapshot_when_job_was_cancelled`; the two shutdown tests already hold it), and add one deterministic regression test: enqueue `/bin/sh -c "sleep 60"`, call `request_shutdown()` from a signaler thread once the job is running, run `run_queue_with_exe_options` with `job_timeout_secs = 1` and `watch = true`, assert exit within timeout + 1s with status `failed` and `last_error` containing `timed out`, resetting the shutdown flag via a Drop guard; then run the full verification chain including the 5x flake loop, e2e tests, context check, and scope confirmation. [2026-12-24 10:53:40]
- **Verify**: `cargo test --test queue_cli_test && cargo test --test cli_e2e_test && for i in 1 2 3 4 5; do cargo test --test queue_cli_test -q || exit 1; done && flow context check && git diff --name-only main...HEAD && git status --short` passed (auto-verified by `flow`).
