# Adaptive Context Budget and +20% Soft Warning Band

**Date:** 2026-12-31
**Version:** `v2.8.0` (minor bump from `v2.7.1`)
**Status:** Completed

## Motivation

During the overnight `flowstate` waves (`#229`–`#244`) running on `aristotele` (Apple M1 Max, `512K` context window, `max_prompt_tokens = 65000`), jobs `#242` and `#243` stalled at the `60`-turn cap solely because `CONTEXT.md` reached `2101` tokens against the hard `max_tokens = 2000` budget in `.flow.toml`. With prompt caching active on Strata, an extra `1000`–`1500` static prefix tokens add ~`6`–`9s` once on a cold prefill and effectively `0 ms` on cached turns, whereas a rigid hard error triggers expensive retry loops.

At the same time, `.flow.toml` is versioned per repository and shared across hardware classes (M1 Max vs M4 vs cloud profiles), so budgets should stay portable while allowing wider injection caps on high-RAM hosts.

## Changes

1. **Raised `ContextConfig` defaults** (`src/config/mod.rs`):
   - `max_lines`: `100` → `150`
   - `max_tokens`: `2000` → `3500`
   - `max_rule_tokens`: `400` → `600`
2. **+20% soft warning tolerance band** (`src/context/layer.rs`):
   - `check_context_layer` emits a non-fatal **warning** (`is_ok() == true`) when `CONTEXT.md` is between `100%` and `120%` of `max_lines` or `max_tokens`.
   - Hard **errors** trigger only above `120%` (with default `3500`, soft warn `3501–4200`, hard error `> 4200`; lines soft warn `151–180`, hard error `> 180`).
3. **Optional per-profile `max_context_tokens` override** (`src/config/mod.rs`, `src/cli/mod.rs`, `src/cli/craft.rs`, `src/cli/analyze.rs`):
   - Added `ProfileConfig::max_context_tokens: Option<usize>` and `ContextConfig::with_profile_cap(...)`.
   - Prompt injection uses the profile override when present (`local-fast`/`local-native` on M1 Max: `4000`, `agy`/`opencode`: `3500`, recommended M4: `2400`), while `flow context check` continues validating against the repository's `.flow.toml`.
4. **Monorepo rollout**:
   - Updated `[context]` (`max_lines = 150`, `max_tokens = 3500`, `max_rule_tokens = 600`) across all 19 `.flow.toml` files in `/srv/data/Projects/github/gi4nks/`.

## Verification

- Unit tests:
  - `check_context_layer_uses_twenty_percent_soft_warning_band`
  - `load_context_index_respects_profile_max_context_tokens_override`
  - `profile_max_context_tokens_deserializes_optionally`
- `cargo fmt`, `make check`, `make install`
- `flow context check` across the 19 repositories.
