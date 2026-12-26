# Spec: Documentation-only context sync after the `cached_ratio` clamp fix (#77): ensure `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md` state the exact current `cached_ratio` definition (`min(sum(cached_tokens), sum(prompt_tokens)) / max(sum(prompt_tokens), 1)` clamped to `[0.0, 1.0]`) and the mixed-provider cache-token rationale, with all other ADR 017 content unchanged.

- **Date**: 2026-12-26 09:47:59 +0000
- **Branch**: flow/documentation-only-context-sync-20261226
- **Status**: Completed (1/1 tasks)

## Goal

Documentation-only context sync after the `cached_ratio` clamp fix (#77): ensure `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md` state the exact current `cached_ratio` definition (`min(sum(cached_tokens), sum(prompt_tokens)) / max(sum(prompt_tokens), 1)` clamped to `[0.0, 1.0]`) and the mixed-provider cache-token rationale, with all other ADR 017 content unchanged.

## Non-Negotiable Constraints

- Touch only `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md` (replace-don't-append); do NOT modify application code, tests, config, `prompts/*`, or `PROGRESS.md`.
- Keep `CONTEXT.md` under 100 lines / 2000 tokens and all documentation in English; prefer surgical `edit` over whole-file rewrites.
- Keep all other ADR 017 content (`flow stats`, coverage guard, read-only SQLite boundary, JSON v1 contract) unchanged.
- Rationale to state: OpenAI-style adapters report `cached_tokens` inside `prompt_tokens`, while Anthropic/Gemini-style adapters report cache reads outside `input_tokens`, so an unclamped ratio can exceed 100% and is not comparable across providers; subset ratios are unchanged.
- Leave global lint/format/full-suite checks and `flow complete --bump patch -y` (spec archive, merge, push, `make install`) to `flow complete`.

## Tasks

- [x] **T1**: Verify and, if needed, surgically update the `cached_ratio` bullet in `docs/adr/017-readonly-stats-command.md` to the exact formula `min(sum(cached_tokens), sum(prompt_tokens)) / max(sum(prompt_tokens), 1)` clamped to `[0.0, 1.0]` with the OpenAI-style subset vs Anthropic/Gemini-style out-of-band cache-read rationale, and the corresponding concise bounded-`cached_ratio` invariant in `CONTEXT.md` (both already reflect this at HEAD — keep idempotent, replace-don't-append, under budget, other ADR 017 sections untouched). | Files: `docs/adr/017-readonly-stats-command.md`, `CONTEXT.md` | Verify: `flow context check && cargo test --lib cli::stats::tests::cached_ratio_is_clamped_for_mixed_provider_cache_token_semantics`

## Execution Log

# Progress Log

## Goal
Documentation-only context sync in pi-flow (/srv/data/Projects/github/gi4nks/pi-flow) after the cached_ratio clamp fix (#77). Update `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md` (replace-don't-append, keep under 100 lines / 2000 tokens) to reflect the exact current `cached_ratio` definition: `min(sum(cached_tokens), sum(prompt_tokens)) / max(sum(prompt_tokens), 1)` clamped to `[0, 1]`, with the rationale that OpenAI-style adapters report `cached_tokens` inside `prompt_tokens` while Anthropic/Gemini-style adapters report cache reads outside `input_tokens`, so an unclamped ratio can exceed 100% and is not comparable across providers. Keep all other ADR 017 content (`flow stats`, coverage guard, read-only boundary, JSON v1) unchanged; do NOT modify application code, tests, config or `prompts/*`. Verify with `flow context check && cargo test --lib integrations::version::tests` (or the relevant stats unit tests). `flow complete --bump patch -y` will archive the spec, merge, push and `make install`.

Next task: done

## T1 — Verify and, if needed, surgically update the `cached_ratio` bullet in `docs/adr/017-readonly-stats-command.md` to the exact formula `min(sum(cached_tokens), sum(prompt_tokens)) / max(sum(prompt_tokens), 1)` clamped to `[0.0, 1.0]` with the OpenAI-style subset vs Anthropic/Gemini-style out-of-band cache-read rationale, and the corresponding concise bounded-`cached_ratio` invariant in `CONTEXT.md` (both already reflect this at HEAD — keep idempotent, replace-don't-append, under budget, other ADR 017 sections untouched). [2026-12-26 09:47:30]
- **Verify**: `flow context check && cargo test --lib cli::stats::tests::cached_ratio_is_clamped_for_mixed_provider_cache_token_semantics` passed (auto-verified by `flow`).
