# Per-Provider Queue Concurrency Limits (`max_concurrent_jobs`) & Explicit `--tier` Fix (`v2.10.0`)

**Date:** 2027-01-01
**Version:** `v2.10.0` (minor bump from `v2.9.0`)
**ADR:** [ADR 026](../adr/026-per-provider-queue-concurrency-limits.md)
**Status:** Completed

## Changes

- Added `ProviderConfig::max_concurrent_jobs: Option<usize>` in `src/config/mod.rs`.
- Added `RunStore::claim_next_pending_job_where` in `src/store/queue.rs` for atomic predicate-filtered job claiming.
- Added endpoint-keyed concurrency buckets (`resolve_job_concurrency_bucket`, `SlotState::in_flight_buckets`, panic-safe `InFlightRepoGuard`) in `src/cli/queue.rs` so `--slots 3` runs up to 1 local Strata job alongside up to 2 cloud jobs (`opencode` / `agy`).
- Fixed explicit `--tier` override in `resolve_routing_for_run` so Post-PLAN `auto_step_refinement` no longer overrides an explicit `--tier fast` or `--tier deep`.
- Updated `~/.config/flow/config.toml` (`max_prompt_tokens = 180000` on `aristotele` / `aristotele-nemochonk`, `max_concurrent_jobs = 1` on all `aristotele*` providers).
- Restarted `flowstate-worker.service` on `flow 2.10.0 --watch --slots 3`.

## Verification

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `make install` (`flow 2.10.0`)
- Unit tests for per-provider bucket serialization + cloud parallelism + panic-safe release.
- `flow doctor` OK + `flowstate` health OK.
