# ADR 014: Bounded parallel queue slots with atomic claims and per-repo exclusivity

- **Status**: accepted
- **Date**: 2026-12-25

## Context
`flow queue run` executed one job at a time with an in-process `flock` on
`queue.lock` and a snapshot + conditional `mark_queue_job_running` claim.
Running multiple jobs concurrently requires race-free claiming and must not
break `--stop-on-fail`, per-job log/process isolation, or deterministic FIFO
when `--slots` is not specified. Historical specs retain the single-slot
contract and are left untouched.

## Decision
1. **Bounded slots** — `--slots <N>` defaults to `1` and accepts `1..=4`
   (other values are rejected with a usage/range error). `--slots 1` keeps the
   existing sequential snapshot + `mark_queue_job_running` path byte-for-byte.
2. **Single coordinator, atomic claim** — one coordinator process holds the
   global `queue.lock`. For `N > 1`, it runs a current-thread tokio coordinator
   with a semaphore of `N` permits and bounded `spawn_blocking` workers.
   `Store::claim_next_pending_job(exclude_repos)` selects the lowest-id
   eligible pending job and conditionally marks it `running` with `started_at`
   inside a `BEGIN IMMEDIATE` transaction (`TransactionBehavior::Immediate`),
   returning `None` on a concurrent claim. `attach_queue_job_log` then adopts
   the claimed `running` row with `log_path IS NULL`; `mark_queue_job_running`
   is unchanged and still used by `--slots 1`.
3. **Isolation and exclusions** — claim exclusions union `failed_repos`
   (`--stop-on-fail`) and `in_flight_repos`, guaranteeing per-repo exclusivity
   (never two concurrent jobs with the same `repo_path`). Each worker keeps its
   own `queue-logs/<id>.log`, `-pgid`, `FLOW_QUEUE_JOB_ID`, `--job-timeout`,
   raw ANSI log contract (ADR 013), and SIGINT/SIGTERM graceful stop with
   SIGKILL escalation; stdout/stderr chunk writes are synchronized.
4. **Graceful shutdown** — on SIGINT/SIGTERM the coordinator stops claiming new
   jobs and waits for all in-flight tasks to finish clean teardown; unclaimed
   pending jobs stay `pending`, and watch polling retains bounded backoff.

## Consequences
- Positive: up to four independent repos make progress in parallel without
  duplicate claims, cross-repo interference, or second coordinators.
- Negative: jobs targeting the same repo still serialize, and total throughput
  is capped at four concurrent child processes.

## Scope / Files
- `src/store/mod.rs` (`claim_next_pending_job`, `attach_queue_job_log`, unit tests)
- `src/cli/queue.rs` (sequential/parallel coordinators, `execute_claimed_job`, unit tests)
- `src/main.rs` (`--slots` parser and `QueueAction::Run` dispatch)
- `tests/queue_cli_test.rs` (overlap, same-repo exclusion, FIFO, shutdown, flag validation)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
