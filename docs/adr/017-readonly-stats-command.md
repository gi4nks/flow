# ADR 017: Strictly read-only, model-centric `flow stats` command

- **Status**: accepted
- **Date**: 2026-12-26

## Context
Token-throughput analysis over `runs.db` previously required ad-hoc SQLite queries or
external scripts that risked triggering migrations, pragma writes, or accidental
modification of the state database. The original `flow stats` grouped by `(phase, runner)`
and `runs.mode`, which reported phase labels rather than the models actually doing the
work; run grouping needed deterministic attribution with no new database columns.
Zero-usage adapters (e.g. `agy`) and non-terminal phases also distorted naive averages:
treating missing usage as `0 tok/s` silently understates throughput and hides telemetry
coverage gaps. A built-in command needed to be deterministic, safe to run against a live
DB, and free of sensitive fields in its machine-readable output.

## Decision
1. **No schema change and no writes** — `SCHEMA_VERSION` stays 5 and
   `src/store/schema.sql` is unchanged. `read_stats_snapshot_since(db_path, days)` in
   `src/store/mod.rs` opens SQLite once with `OpenFlags::SQLITE_OPEN_READ_ONLY` and
   returns `StatsSnapshot { runs, phases }`. `days` must be `> 0`; the SQL
   `created_at >= ?1` predicate is a coarse lexical prefilter with one day of margin,
   and the exact instant cutoff (`Utc::now() - Duration::days(days)`) is applied in Rust
   so `Z` and `+00:00` RFC3339 offsets are equivalent. `StatsRunRow` contains `id`,
   `status`, `phase_runner` (first non-empty `phases.runner` by `phases.id`), and
   `queue_args_json` (`args_json` of the lowest-`id` `queue` row linked by `run_id`).
   `StatsPhaseUsageRow` adds `run_id` to phase name, runner, status, token counts, and
   `llm_ttft_ms`/`llm_total_ms`, ordered by `phases.id`. No migrations, `CREATE INDEX`,
   or pragma writes are performed.
2. **Deterministic per-run model attribution** — `resolve_attribution` in
   `src/cli/stats.rs` resolves a profile with strict precedence: (1) non-empty
   `phase_runner` → `by_phase`; (2) `--profile <NAME>` or `--profile=<NAME>` from linked
   `queue.args_json` (also JSON string or `{"profile": ...}` object forms) → `by_queue`;
   (3) active profile from resolved config (`resolved.active_profile_name`, inferred) →
   `by_default`. `profile_to_model` maps that profile to `profiles[name].model`, else
   `providers[provider].model` when the profile's runner or the profile name itself is
   `native:<provider>`, else `unknown (<profile/runner>)`. Each phase is attributed to
   its run's model (falling back to the active profile's model), so no run-level column
   or schema migration is needed.
3. **Deterministic aggregate math** — `build_report` groups runs by model into `models`
   sorted by `jobs` desc then model name, plus an overall `total`. Run statuses are
   classified into `completed`, `failed`, `stalled`, `cancelled`, `running` (any other
   status → `running`). `jobs_pct = jobs / total_jobs`, `success_rate = completed / jobs`,
   `failure_rate = (failed + stalled) / jobs`, `uncached_prompt_tokens =
   prompt.saturating_sub(cached)`, and `cache_hit_ratio = (min(sum(cached_tokens),
   sum(prompt_tokens)) / max(sum(prompt_tokens), 1)).clamp(0.0, 1.0)` (providers report
   cache tokens either inside or outside `prompt_tokens`; bounding keeps `CACHE%`
   comparable without altering subset cases). `total_tokens = sum(prompt + completion +
   reasoning)` over all phases. All throughput aggregates use sum-of-numerators /
   sum-of-denominators, never a mean of per-phase ratios.
   - Eligibility: only `status == "completed"` phases with `completion_tokens > 0 &&
     llm_total_ms > 0` contribute to throughput and TTFT aggregates.
   - `output_tps = sum(completion_tokens + reasoning_tokens) * 1000 /
     sum(max(llm_total_ms - llm_ttft_ms, llm_total_ms))` — falls back to `llm_total_ms`
     as the denominator when `llm_total_ms <= llm_ttft_ms`.
   - `total_tps = sum(prompt_tokens + completion_tokens + reasoning_tokens) * 1000 /
     sum(llm_total_ms)`, counting all prompt tokens (cached and uncached).
   - `avg_ttft_ms` is the mean eligible `llm_ttft_ms` (`0.0` when none).
4. **Coverage and attribution guard** — `coverage` reports `phases_with_usage /
   phase_count` over all phases in the window (eligible count over all phases, including
   non-terminal and zero-usage ones), and `attribution` reports `by_phase`, `by_queue`,
   `by_default` totals summing to `total.jobs`; every model row carries its own
   `attribution` counts. When `phases_with_usage == 0`, `output_tps` and `total_tps` are
   `None` (JSON `null`, human `-`) rather than `0.0`, so zero-usage adapters are never
   silently averaged as 0 tok/s.
5. **CLI and output contract** — `Commands::Stats { days, json }` in `src/main.rs` uses
   `--days` (default `30`, validated `> 0` by `parse_days`) and `--json`. The default
   output replaces the old `(phase, runner)` and `by_mode` tables with a single aligned
   table (one row per model plus `TOTAL`) with columns `MODEL`, `JOBS`, `%JOBS`,
   `SUCCESS%`, `FAIL%`, `OUT TPS`, `TOT TPS`, `PROMPT`, `CACHED`, `CACHE%`, `AVG TTFT`,
   and a `schema_version` banner on stderr. `--json` emits a pretty-printed, ANSI-free
   payload even with `CLICOLOR_FORCE=1`:
   `{ "schema_version": 2, "days": <i64>, "generated_at": <RFC3339>, "total": {...},
   "models": [...], "coverage": {...}, "attribution": {...} }`, containing only metrics,
   model labels, and counts — no paths, goals, or secrets.

## Consequences
- Positive: job counts, success/failure rates, model throughput, TTFT, and telemetry
  coverage are inspectable directly from the CLI with a guarantee that `runs.db` bytes
  are unchanged; missing usage is explicit instead of misleadingly averaged as zero, and
  profile/model attribution requires no schema changes.
- Negative: attribution falls back to the active profile when neither phase runners nor
  linked queue args identify a profile, so historical runs can be inferred; coverage
  reflects only adapters that persist token/timing telemetry (groups dominated by `agy`
  show low coverage and `null` throughput); the lexical SQL prefilter relies on
  RFC3339-style timestamps stored in `runs.created_at`.

## Scope / Files
- `src/store/mod.rs` (`StatsRunRow`, `StatsPhaseUsageRow`, `StatsSnapshot`,
  `read_stats_snapshot_since`, unit tests)
- `src/cli/stats.rs` (attribution, model report, weighted metrics, JSON/human rendering,
  unit tests)
- `src/cli/mod.rs`, `src/main.rs` (`Commands::Stats`, `parse_days`, dispatch, parse tests)
- `tests/stats_test.rs` (end-to-end read-only and exact-metrics assertions)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
