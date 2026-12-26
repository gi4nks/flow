# ADR 017: Strictly read-only `flow stats` command

- **Status**: accepted
- **Date**: 2026-12-26

## Context
Token-throughput analysis over `runs.db` previously required ad-hoc SQLite queries or
external scripts that risked triggering migrations, pragma writes, or accidental
modification of the state database. Zero-usage adapters (e.g. `agy`) and non-terminal
phases also distorted naive averages: treating missing usage as `0 tok/s` silently
understates throughput and hides telemetry coverage gaps. A built-in command needed to
be deterministic, safe to run against a live DB, and free of sensitive fields in its
machine-readable output.

## Decision
1. **No schema change and no writes** — `SCHEMA_VERSION` stays 5 and
   `src/store/schema.sql` is unchanged. `read_stats_phases_since(db_path, days)` in
   `src/store/mod.rs` opens SQLite with `OpenFlags::SQLITE_OPEN_READ_ONLY` and runs a
   single prepared `SELECT ... FROM phases p JOIN runs r ON p.run_id = r.id WHERE
   r.created_at >= ?1 ORDER BY p.id`, returning `StatsPhaseRow` values (phase name,
   runner, status, run mode, prompt/cached/completion/reasoning tokens, `llm_ttft_ms`,
   `llm_total_ms`). No migrations, `CREATE INDEX`, or pragma writes are performed.
   `days` must be `> 0`; the SQL `created_at >= ?1` predicate is a coarse lexical
   prefilter with one day of margin, and the exact instant cutoff
   (`Utc::now() - Duration::days(days)`) is applied in Rust so `Z` and `+00:00`
   RFC3339 offsets are equivalent.
2. **Deterministic aggregate math** — `src/cli/stats.rs` groups rows by `(name, runner)`
   sorted by name/runner, by `runs.mode` sorted by mode, and overall `total`. All
   throughput aggregates use sum-of-numerators / sum-of-denominators, never a mean of
   per-phase ratios.
   - Eligibility: only `status == "completed"` phases with `completion_tokens > 0 &&
     llm_total_ms > 0` contribute to throughput and TTFT aggregates.
   - `output_tps = sum(completion_tokens + reasoning_tokens) * 1000 /
     sum(max(llm_total_ms - llm_ttft_ms, llm_total_ms))` — falls back to `llm_total_ms`
     as the denominator when `llm_total_ms <= llm_ttft_ms`.
   - `total_tps = sum(prompt_tokens + completion_tokens + reasoning_tokens) * 1000 /
     sum(llm_total_ms)`.
   - `avg_ttft_ms`, `p50_ttft_ms`, `p95_ttft_ms` (nearest-rank over sorted eligible
     `llm_ttft_ms`), `cached_ratio = min(sum(cached_tokens), sum(prompt_tokens)) /
     max(sum(prompt_tokens), 1)` clamped to `[0.0, 1.0]` (over all phases; `0.0` when no
     prompt tokens). Providers mix cache-token semantics: OpenAI-style
     `prompt_tokens_details.cached_tokens` is a subset of `prompt_tokens`, while
     Anthropic/Gemini-style `cache_read_input_tokens` /
     `cached_content_token_count` are reported outside `input_tokens`, so the
     unclamped ratio can exceed 100%; bounding it keeps `CACHE` comparable across
     providers without altering subset cases. `success_rate = completed / phase_count`,
     and `total_tokens = sum(prompt + completion + reasoning)` over all phases.
3. **Coverage guard** — `phase_count` counts all phases in the window (including
   non-terminal and zero-usage ones), `phases_with_usage` counts eligible phases, and
   `coverage = phases_with_usage / phase_count`. When `phases_with_usage == 0`,
   `output_tps` and `total_tps` are `None` (JSON `null`, human `-`) rather than `0.0`,
   so zero-usage adapters are never silently averaged as 0 tok/s. Non-terminal phases
   are excluded from throughput aggregates but remain in `phase_count` and the coverage
   denominator.
4. **CLI and output contract** — `Commands::Stats { days, json }` in `src/main.rs`
   uses `--days` (default `30`, validated `> 0` by `parse_days`) and `--json`. Human
   output renders compact aligned tables via `color::` with a `schema_version` banner
   on stderr. `--json` emits a pretty-printed, ANSI-free payload even with
   `CLICOLOR_FORCE=1`:
   `{ "schema_version": 1, "days": <i64>, "generated_at": <RFC3339>, "rows": [...],
   "by_mode": [...], "total": {...} }`, containing only metrics, phase/runner/mode
   labels, and no paths, goals, or secrets.

## Consequences
- Positive: token throughput, TTFT, and telemetry coverage are inspectable directly
  from the CLI with a guarantee that `runs.db` bytes are unchanged, and missing usage
  is explicit instead of misleadingly averaged as zero.
- Negative: coverage reflects only adapters that persist token/timing telemetry, so
  groups dominated by `agy` phases show low coverage and `null` throughput; the
  lexical SQL prefilter relies on RFC3339-style timestamps stored in `runs.created_at`.

## Scope / Files
- `src/store/mod.rs` (`StatsPhaseRow`, `read_stats_phases_since`, unit tests)
- `src/cli/stats.rs` (metrics, report, JSON/human rendering, unit tests)
- `src/cli/mod.rs`, `src/main.rs` (`Commands::Stats`, `parse_days`, dispatch, parse tests)
- `tests/stats_test.rs` (end-to-end read-only and exact-metrics assertions)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
