# 2026-12-30-03 — Prefix Invariance Test, Early No-Progress Guardrail, and Cache-Suffix Metrics

## Context
Follow-up to the M1 Max / `aristotele` benchmark suite (`#212/#214 → #215/#218/#219 → #220/#221/#222`). Real telemetry showed:
- Prompt cache hits drop cold TTFT from `13.6 s` to `0.31 s` (`99.8%` reused).
- The biggest wasted cost in autonomous runs was long exploration loops without edits (`#221`: 40 turns, `1.049k` prompt tokens).
- Console usage lines showed `cache` without immediately exposing the uncached suffix (`new`).

## Changes
1. **Prompt prefix byte-invariance test** (`src/context/layer.rs`):
   - Added `render_prompt_with_context_prefix_is_byte_identical_across_requests` confirming that two consecutive calls with different dynamic requirements (unchanged repo) produce byte-identical prefixes before the dynamic requirement marker.
2. **Early no-progress guardrail** (`src/engine/state.rs`):
   - Added `turns_since_edit` counter (incremented on `TurnStart`, reset on any edit/write tool call).
   - Added `EARLY_NO_PROGRESS_TURNS = 8`: `check_early_guardrail()` fires the one-shot nudge after 8 consecutive turns without edits when `edit_calls <= LOW_EDIT_OUTPUT_MAX_EDITS` (instead of waiting until 70% of `max_turns`, e.g. turn 28/40).
   - Added `early_guardrail_fires_after_eight_turns_without_edits_and_resets_on_edit` and updated `early_guardrail_triggers_at_seventy_percent_budget_with_low_edits` to verify the 70% trigger on smaller budgets (`7/10`).
3. **Uncached suffix metric in console usage** (`src/ui/mod.rs`):
   - Updated `format_usage_line()` to display `new <uncached>` alongside `cache <cached>` whenever `cached > 0`, e.g.:
     `  ↳ in 23.5k (cache 512, new 23.0k) · out 1.2k (think 857)`.
   - Updated the unit test in `src/ui/mod.rs`.

## Verification
- `cargo fmt --check` — passed
- `cargo clippy --all-targets -- -D warnings` — passed
- `cargo test` — full gate executed via `make check`
