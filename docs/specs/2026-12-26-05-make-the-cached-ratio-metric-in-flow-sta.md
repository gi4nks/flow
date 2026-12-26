# Spec: Make the `cached_ratio` metric in `flow stats` comparable across providers and bounded to `[0.0, 1.0]` by clamping it to `min(cached_tokens, prompt_tokens) / max(prompt_tokens, 1)`, leaving every other metric unchanged.

- **Date**: 2026-12-26 09:46:01 +0000
- **Branch**: flow/fix-the-cached-ratio-metric-in-f-20261226
- **Status**: Completed (3/3 tasks)

## Goal

Make the `cached_ratio` metric in `flow stats` comparable across providers and bounded to `[0.0, 1.0]` by clamping it to `min(cached_tokens, prompt_tokens) / max(prompt_tokens, 1)`, leaving every other metric unchanged.

## Non-Negotiable Constraints

- Surgical `edit` changes only; do not touch other CLI commands, `prompts/*`, `src/runners/usage.rs`, or the SQLite schema (`SCHEMA_VERSION` stays 5, read-only DB guarantee preserved).
- Compute the clamp once in `src/cli/stats.rs::compute_metrics` over aggregated `cached_sum`/`prompt_sum` with a code comment explaining mixed provider cache-token semantics (OpenAI `prompt_tokens_details.cached_tokens` is a subset of `prompt_tokens`, while Anthropic/Gemini `cache_read_input_tokens`/`cached_content_token_count` are reported outside `input_tokens`). All other metric formulas and JSON schema stay identical.
- Deterministic tests only; never write to the real `~/.local/state/flow/runs.db`, isolate e2e runs in `TempDir` with `HOME`/`XDG_STATE_HOME`/`XDG_CONFIG_HOME` overrides.
- Keep `CONTEXT.md` under 100 lines (`.flow.toml` `[context]` limits) and all documentation in English; no deprecated shims and no whole-repo lint commands in per-task `Verify:` (leave `make check` and `flow complete --bump patch -y` to `flow complete`).

## Tasks

- [x] **T1**: Clamp `cached_ratio` in `src/cli/stats.rs::compute_metrics` to `min(cached_sum, prompt_sum) as f64 / prompt_sum.max(1) as f64` (clamped to `[0.0, 1.0]`) with an explanatory comment on mixed provider cache-token semantics; keep all other metrics untouched. Add unit tests asserting `cached_ratio == 1.0` and `<= 1.0` when `cached_tokens > prompt_tokens` (single and mixed groups), and that normal subset cases still equal `cached/prompt`. | Files: `src/cli/stats.rs` | Verify: `cargo test --lib cli::stats`
- [x] **T2**: Extend `tests/stats_test.rs` with a deterministic `TempDir` v5 DB seeded with a phase whose `cached_tokens > prompt_tokens` (plus a normal subset phase) and assert via `flow stats --json` and `flow stats` that every `cached_ratio` across rows, `by_mode`, and `total` is `<= 1.0`, the over-cache group is exactly `1.0`, subset groups keep their exact `cached/prompt` ratio, all other metrics remain unchanged, and the DB bytes/hash are unchanged. | Files: `tests/stats_test.rs` | Verify: `cargo test --test stats_test`
- [x] **T3**: Context sync: update the ADR 017 cached-ratio formula bullet in `docs/adr/017-readonly-stats-command.md` to the clamped definition and its rationale, and concisely reflect the bounded `cached_ratio` invariant in `CONTEXT.md` (replace-don't-append, keep under 100 lines). | Files: `CONTEXT.md`, `docs/adr/017-readonly-stats-command.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Fix the `cached_ratio` metric in `flow stats` (/srv/data/Projects/github/gi4nks/pi-flow) so it is comparable across providers and never exceeds 100%. Observed: `flow stats --days 30` prints `CACHE` values up to 892.8% and 1552.6%. Cause: `src/runners/usage.rs` extracts cached tokens from both OpenAI-style `prompt_tokens_details.cached_tokens` (a subset of `prompt_tokens`) and Anthropic/Gemini-style `cache_read_input_tokens` / `cached_content_token_count` (reported outside `input_tokens`), so `cached / prompt` can exceed 1. Surgical fix: 1. In the stats aggregation (`src/integrations/stats.rs` or wherever `cached_ratio` is computed), define `cached_ratio = min(cached_tokens, prompt_tokens) / max(prompt_tokens, 1)`, clamped to `[0.0, 1.0]`, and document in a code comment why (mixed provider cache-token semantics). Keep all other metrics unchanged. 2. Update/extend deterministic tests to assert `cached_ratio <= 1.0` even when `cached_tokens > prompt_tokens`, and that normal subset cases are unchanged. 3. Verify with `make check`. `flow complete --bump patch -y` will merge, push and `make install`. Do not touch other CLI commands or `prompts/*`.

Next task: done

## T1 — Clamp `cached_ratio` in `src/cli/stats.rs::compute_metrics` to `min(cached_sum, prompt_sum) as f64 / prompt_sum.max(1) as f64` (clamped to `[0.0, 1.0]`) with an explanatory comment on mixed provider cache-token semantics; keep all other metrics untouched. Add unit tests asserting `cached_ratio == 1.0` and `<= 1.0` when `cached_tokens > prompt_tokens` (single and mixed groups), and that normal subset cases still equal `cached/prompt`. [2026-12-26 09:43:19]
- **Verify**: `cargo test --lib cli::stats` passed (auto-verified by `flow`).

## T2 — Extend `tests/stats_test.rs` with a deterministic `TempDir` v5 DB seeded with a phase whose `cached_tokens > prompt_tokens` (plus a normal subset phase) and assert via `flow stats --json` and `flow stats` that every `cached_ratio` across rows, `by_mode`, and `total` is `<= 1.0`, the over-cache group is exactly `1.0`, subset groups keep their exact `cached/prompt` ratio, all other metrics remain unchanged, and the DB bytes/hash are unchanged. [2026-12-26 09:44:40]
- **Verify**: `cargo test --test stats_test` passed (auto-verified by `flow`).

## T3 — Context sync: update the ADR 017 cached-ratio formula bullet in `docs/adr/017-readonly-stats-command.md` to the clamped definition and its rationale, and concisely reflect the bounded `cached_ratio` invariant in `CONTEXT.md` (replace-don't-append, keep under 100 lines). [2026-12-26 09:45:16]
- **Verify**: `flow context check` passed (auto-verified by `flow`).
