# ADR 026: Per-Provider Queue Concurrency Limits (`max_concurrent_jobs`)

- **Status:** Accepted
- **Date:** 2027-01-01
- **Version:** `v2.10.0`

## Context

`flow queue run --watch --slots N` enforces per-repository exclusivity (`in_flight_repos`), but previously had no way to cap concurrency per inference backend. Because single-GPU local servers (e.g. Strata on Apple M1 Max) must process at most one LLM job at a time, operators had to run the global worker with `--slots 1`—which unnecessarily serialized independent cloud jobs (`opencode`, `agy`) behind long local runs.

## Decision

1. **Declarative per-provider cap in `~/.config/flow/config.toml`**: Add optional `max_concurrent_jobs: Option<usize>` on `ProviderConfig` (default `None` = bounded only by worker `--slots`).
2. **Endpoint-grouped concurrency buckets**: When `slots > 1`, `flow queue run` resolves each pending candidate's effective provider before claiming it via `RunStore::claim_next_pending_job_where`. Native providers (`native:<name>`) declaring `max_concurrent_jobs` are bucketed by their normalized `base_url` (trimmed, lowercased, trailing `/` stripped), so multiple named providers pointing at the same physical server (e.g. `aristotele`, `aristotele-nemochonk`, `aristotele-qwen4`) automatically share one concurrency cap.
3. **Panic-safe release**: `InFlightRepoGuard` tracks and releases both `in_flight_repos` and `in_flight_buckets` on drop.
4. **ADR 025 explicit `--tier` polish**: Passing an explicit `--tier <fast|balanced|deep>` pins the resolved profile for the whole run instead of allowing Post-PLAN `auto_step_refinement` to override it.

## Consequences

- The global worker can safely run with `--slots 3` while `[providers.aristotele*]` declare `max_concurrent_jobs = 1`: at most 1 job hits `aristotele:8080` at any moment, while up to 2 cloud jobs (`opencode` / `agy`) execute concurrently on separate repositories.
- Fully backwards-compatible (`max_concurrent_jobs = None` preserves existing behavior).
