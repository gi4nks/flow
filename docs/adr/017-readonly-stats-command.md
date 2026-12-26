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
1. **Canonical window, no schema change and no writes** — `SCHEMA_VERSION` stays 5 and
   `src/store/schema.sql` is unchanged. `read_stats_snapshot_since(db_path, days)` in
   `src/store/mod.rs` opens SQLite once with `OpenFlags::SQLITE_OPEN_READ_ONLY` and
   returns `StatsSnapshot { runs, phases }` for `runs.created_at >= now - days`
   (`flow stats [--days N] [--json]`, default `30`, `N > 0`). The SQL `created_at >= ?1`
   predicate is a coarse lexical prefilter with one day of margin; the exact instant
   cutoff (`Utc::now() - Duration::days(days)`) is applied in Rust so `Z` and `+00:00`
   RFC3339 offsets are equivalent. `StatsRunRow` contains `id`, `status`, `phase_runner`
   (first non-empty `phases.runner` by `phases.id`), and `queue_args_json` (`args_json`
   of the lowest-`id` `queue` row linked by `run_id`). `StatsPhaseUsageRow` adds `run_id`
   to phase name, runner, status, token counts, and `llm_ttft_ms`/`llm_total_ms`,
   ordered by `phases.id`. Job and status counts use ALL `runs` in the window. No
   migrations, `CREATE INDEX`, or pragma writes are performed.
2. **Canonical per-run model attribution** — `resolve_attribution` in `src/cli/stats.rs`
   resolves a profile with strict precedence: (1) first non-empty `phases.runner` →
   `by_phase`; (2) `--profile <NAME>` or `--profile=<NAME>` from linked `queue.args_json`
   (array of args, JSON string, or `{"profile": ...}` object) → `by_queue`; (3) active
   profile from resolved config (`resolved.active_profile_name`, inferred) →
   `by_default`. `profile_to_model` maps that profile to `profiles[name].model` if set;
   else `providers.parmenide.model` when the profile's runner is `pi-dev`; else
   `providers[provider].model` when the profile's runner or the profile name itself is
   `native:<provider>`; else `unknown (<profile.runner or profile name>)`. Canonical
   labels for the standard config: `local-fast`/`pi-dev` and `local-native`/
   `native:parmenide` both resolve to `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M` (same
   model, so their jobs aggregate together), `opencode` → `opencode-go/hy4-flash`,
   `agy` → `gemini-helium-medium`. Each phase inherits its run's model (falling back to
   the active profile's model), so no run-level column or schema migration is needed.
3. **Canonical eligible-phase filter and aggregate math** — `build_report` groups runs
   by model into `models` sorted by `jobs` desc then model name, plus an overall `total`.
   Run statuses are classified into `completed`, `failed`, `stalled`, `cancelled`,
   `running` (any other status → `running`). `jobs_pct = jobs / total_jobs`,
   `success_rate = completed / jobs`, `failure_rate = (failed + stalled) / jobs` (also
   on `total`). All token sums and throughput/TTFT aggregates use ONLY phases of runs in
   the window with `status == 'completed' && completion_tokens > 0 && llm_total_ms > 0`
   (the same eligible set for every token column and for throughput). All throughput
   aggregates use sum-of-numerators / sum-of-denominators, never a mean of per-phase
   ratios, multiplied by `1000` for ms→s:
   - `output_tps = sum(completion_tokens + reasoning_tokens) * 1000 /
     sum(max(llm_total_ms - llm_ttft_ms, 0))`, falling back to `sum(llm_total_ms)` as
     the denominator when `sum(max(llm_total_ms - llm_ttft_ms, 0)) == 0`.
   - `total_tps = sum(prompt_tokens + completion_tokens + reasoning_tokens) * 1000 /
     sum(llm_total_ms)`, counting all prompt tokens (cached and uncached).
   - `uncached_prompt_tokens = max(sum(prompt_tokens) - min(sum(cached_tokens),
     sum(prompt_tokens)), 0)`, `cache_hit_ratio = (min(sum(cached_tokens),
     sum(prompt_tokens)) / max(sum(prompt_tokens), 1)).clamp(0.0, 1.0)` (providers
     report cache tokens either inside or outside `prompt_tokens`; bounding keeps
     `CACHE%` comparable without altering subset cases), and
     `total_tokens = sum(prompt_tokens + completion_tokens + reasoning_tokens)`.
   - `avg_ttft_ms = sum(llm_ttft_ms) / phases_with_usage` (`0.0` when none).
4. **Coverage and attribution guard** — `coverage` is a top-level scalar
   `phases_with_usage / phase_count` over all phases of runs in the window (eligible
   count over all phases, including non-terminal and zero-usage ones); `total` and each
   `models[]` row expose their own `phases_with_usage` and `phase_count` so per-scope
   coverage is derivable with no coverage object. `attribution` reports `by_phase`,
   `by_queue`, `by_default` totals summing to `total.jobs`; top-level `attribution`,
   `total.attribution`, and every model row's `attribution` use the same 3-key shape,
   with `total.attribution` equal to top-level `attribution`. When
   `phases_with_usage == 0`, `output_tps` and `total_tps` are `None` (JSON `null`, human
   `-`) rather than `0.0`, so zero-usage adapters are never silently averaged as
   0 tok/s.
5. **CLI and canonical JSON v2 / flowstate contract `1.0.0` field semantics** —
   `Commands::Stats { days, json }` in `src/main.rs` uses `--days` (default `30`,
   validated `> 0` by `parse_days`) and `--json`. The default output replaces the old
   `(phase, runner)` and `by_mode` tables with a single aligned table (one row per model
   plus `TOTAL`) with columns `MODEL`, `JOBS`, `%JOBS`, `SUCCESS%`, `FAIL%`, `OUT TPS`,
   `TOT TPS`, `PROMPT`, `CACHED`, `CACHE%`, `AVG TTFT`, and a `schema_version` banner on
   stderr. `--json` emits a pretty-printed, ANSI-free payload even with
   `CLICOLOR_FORCE=1`, aligned exactly with flowstate `GET /api/stats` (exact key sets,
   no extra or missing keys):
   - Top level (8 keys, serialized in order): `schema_version` (`2`),
     `contract_version` (`"1.0.0"`, `STATS_JSON_CONTRACT_VERSION`), `days` (`<i64>`),
     `generated_at` (`<RFC3339>`), `coverage` (scalar `f64`), `attribution`, `total`,
     `models`.
   - `attribution` (3 keys): `by_phase`, `by_queue`, `by_default`.
   - `total` (22 keys): `jobs`, `jobs_pct` (`1.0`), `completed`, `failed`, `stalled`,
     `cancelled`, `running`, `success_rate`, `failure_rate`, flattened usage metrics
     (`output_tps`, `total_tps`, `prompt_tokens`, `cached_tokens`,
     `uncached_prompt_tokens`, `cache_hit_ratio`, `completion_tokens`,
     `reasoning_tokens`, `total_tokens`, `avg_ttft_ms`), `phases_with_usage`,
     `phase_count`, `attribution`.
   - each `models[]` row (23 keys): `model`, all `total` job/status/rate and flattened
     usage keys, `attribution`, `phases_with_usage`, `phase_count`. `models` is sorted by
     `jobs` desc then `model` name.
   Payload contains only metrics, model labels, and counts — no paths, goals, or
   secrets. `tests/stats_test.rs` and `tests/stats_parity_test.rs` assert the exact
   canonical key sets and parity fixture values.

## Shared parity fixture (flowstate contract)

`tests/stats_parity_test.rs` is the deterministic 3-model fixture (6 runs, 7 phases,
3 eligible) shared with flowstate `/api/stats`. Config: `providers.parmenide.model =
"unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"`, `local-fast` → `pi-dev`, `local-native` →
`native:parmenide`, `opencode` → `opencode-go/hy4-flash`, `agy` → `gemini-helium-medium`,
active profile `local-fast`. Runs: `p_qwen_phase` completed (`by_phase`, local-fast),
`p_qwen_queue` failed (`by_queue`, `--profile local-native`), `p_qwen_default` stalled
(`by_default`), `p_oc_done` completed (`by_phase`, opencode), `p_oc_cancel` cancelled
(`by_queue`, `"complete --profile opencode"`), `p_agy` running (`by_phase`, agy).
Eligible phases: parmenide step `(p=1000, c=1500, o=400, r=100, ttft=200, total=1200)`
→ output denom `1000` (cached > prompt); opencode plan `(800, 200, 500, 0, 100, 600)`
→ denom `500`; opencode step `(200, 50, 300, 100, 100, 100)` → denom `0` (falls back
to per-group `total_ms`). Other 4 phases are excluded (failed/running or zero completion
and total ms).

| Scope | Exact / rational expectations |
| --- | --- |
| Coverage | `phases_with_usage=3`, `phase_count=7`, `coverage=3/7` |
| Attribution | `by_phase=3`, `by_queue=2`, `by_default=1` (sum = `total.jobs=6`) |
| Total | `jobs=6`, `jobs_pct=1.0`, `completed=2`, `failed=1`, `stalled=1`, `cancelled=1`, `running=1`, `success_rate=2/6`, `failure_rate=2/6`, `phases_with_usage=3`, `phase_count=7` (`coverage=3/7`), `prompt_tokens=2000`, `cached_tokens=1750`, `uncached_prompt_tokens=250`, `cache_hit_ratio=1750/2000`, `completion_tokens=1200`, `reasoning_tokens=200`, `total_tokens=3400`, `output_tps=1400000/1500`, `total_tps=3400000/1900`, `avg_ttft_ms=400/3` |
| `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M` | `jobs=3`, `jobs_pct=3/6`, `completed=1`, `failed=1`, `stalled=1`, `success_rate=1/3`, `failure_rate=2/3`, `attribution=(1,1,1)`, `phases_with_usage=1`, `phase_count=2` (`coverage=1/2`), `prompt=1000`, `cached=1500`, `uncached=0`, `cache_hit_ratio=1.0`, `completion=400`, `reasoning=100`, `total_tokens=1500`, `output_tps=500.0`, `total_tps=1250.0`, `avg_ttft_ms=200.0` |
| `opencode-go/hy4-flash` | `jobs=2`, `jobs_pct=2/6`, `completed=1`, `cancelled=1`, `success_rate=1/2`, `failure_rate=0.0`, `attribution=(1,1,0)`, `phases_with_usage=2`, `phase_count=4` (`coverage=2/4`), `prompt=1000`, `cached=250`, `uncached=750`, `cache_hit_ratio=0.25`, `completion=800`, `reasoning=100`, `total_tokens=1900`, `output_tps=1800.0`, `total_tps=1900000/700`, `avg_ttft_ms=100.0` |
| `gemini-helium-medium` | `jobs=1`, `jobs_pct=1/6`, `running=1`, `success_rate=0.0`, `failure_rate=0.0`, `attribution=(1,0,0)`, `phases_with_usage=0`, `phase_count=1` (`coverage=0/1`), all usage metrics `0` / `null` tps, `avg_ttft_ms=0.0` |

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
