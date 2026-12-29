# ADR 024: Hardware-Adaptive Execution and Warm Step Sessions

- **Status:** Accepted
- **Date:** 2026-12-29

## Context

`flow` originally optimized for small local setups (16 GB RAM, 64K–128K context, fast GPU prefill such as Apple M4): small 1–3 file micro-tasks and a brand-new LLM conversation per step to prevent context rot.

When running on high-RAM, large-context hardware (e.g. Apple M1 Max 64 GB / 512K context, Mac Studio, or cloud models with prompt caching), two structural bottlenecks emerged from production telemetry (`runs.db`):

1. **Unused auto-sizing curve**: `ContextBudget::for_window()` (`src/context/budget.rs`) already interpolates `max_prompt_tokens`, `max_files_per_step`, and `max_chars_per_file` from 64K to 256K+, but `context_options_from()` only read `active_profile.context_window` and ignored `provider.context_window`. Profiles pinned to `max_files_per_step = 3` forced 64 GB / 512K machines to slice cohesive work into many small cold-start steps.
2. **Cold-start KV cache resets between steps**: starting a fresh HTTP message thread on every step (`T1` -> `T2` -> `T3`) discarded the server's KV prefix cache repeatedly, forcing redundant cold prefills on slow-TTFT GPUs. Meanwhile, single-tool-per-turn behavior (`~1.02` tools/turn) multiplied round-trip latency (~97% of step wall time spent in LLM calls).

## Decision

Derive execution behavior from two physical provider properties (`context_window` and `cache_prompt`) rather than machine-specific hacks:

1. **Provider `context_window` inheritance**: `context_options_from()` resolves the effective context window as `active_profile.context_window.or_else(|| step_provider.context_window)` and feeds it into `ContextBudget::for_window()`. Profiles that omit hardcoded `max_files_per_step` / `max_prompt_tokens` / `max_chars_per_file` automatically adapt to any host (64K -> 3 files / 16k prompt; 128K -> 6 files / 32k prompt; 256K+ -> 10 files / 65k prompt).
2. **Configurable `step_session` continuity (`auto` | `fresh` | `warm`)**:
   - Add `step_session: StepSessionMode` (default `auto`) to `ProfileConfig`.
   - `fresh`: start a clean conversation on every step (preserving strict anti-context-rot behavior on small-context hosts).
   - `warm`: reuse the `NativeOpenAiRunner` message history across consecutive successful steps via an optional `WarmSessionHandle` (`Arc<Mutex<Vec<Value>>>`) on `PhaseRequest`, appending only the next step's dynamic user prompt (`split_system_user_prompt().1`) to preserve 95–99% KV prefix cache hits. CLI runners (`agy`, `opencode`, `pi-dev`) ignore the handle cleanly.
   - Automatic safety resets: clear the warm thread whenever estimated tokens exceed `max(60% of max_prompt_tokens, 12_000)` before a new step, or whenever a step fails `Verify:`, hits a guardrail abort, or exhausts `max_turns` (retries always start fresh).
   - `auto`: resolves to `warm` when `effective_context_window >= 131_072 && provider.cache_prompt == Some(true)`, and `fresh` otherwise.
3. **Multi-tool batching in `prompts/step.md`**: instruct agents to emit independent `read_file`, `write_file`, and `edit_file` calls in a single turn to minimize LLM round-trips and cumulative TTFT across all hardware tiers.
4. **KV-cache preservation in `budget.rs`**: keep compaction strictly token-threshold-driven (`max(40% of max_prompt_tokens, 3000)`) with no unconditional per-turn rolling truncation, keeping threads append-only below budget.

## Consequences

- **Small-context / low-RAM hosts (e.g. M4 16 GB, 64K window)**: automatically get `fresh` sessions, 3-file micro-tasks, and 16k prompt budgets with zero config bloat.
- **High-RAM / large-context hosts (e.g. M1 Max 64 GB, 512K window, `cache_prompt = true`)**: automatically get cohesive 6–10 file tasks, 32k pre-loaded file caps, and warm KV-cached step continuity without sacrificing `Verify:` gates or atomic per-task commits.
- **Predictable failure isolation**: retries and guardrail aborts always clear the warm thread so failed attempts never poison subsequent retries.

## Scope / Files

- `src/config/mod.rs` (`StepSessionMode`, `ProfileConfig.step_session`)
- `src/cli/mod.rs` (`context_options_from` inheriting `provider.context_window` and resolving `warm_step_session`)
- `src/runners/mod.rs` (`WarmSessionHandle`, `PhaseRequest.warm_session`)
- `src/runners/native.rs` (warm thread continuation, 60% reset threshold, clean clear on error/max-turns)
- `src/engine/mod.rs` (`ContextOptions.warm_step_session`, warm handle lifecycle and reset on retry/abort)
- `prompts/step.md` (multi-tool batching guidance)
- `CONTEXT.md`, `CHANGELOG.md`
