# ADR 025: Declarative Complexity-Tier Routing and Per-Profile `plan_thinking`

- **Status:** Accepted
- **Date:** 2026-12-31
- **Version:** `v2.9.0`

## Context

1. `ProfileConfig` previously exposed `step_thinking` for `STEP` phases, while `PhaseKind::Plan` hardcoded `thinking = None` and always fell back to the provider's `reasoning_effort`. Running a model with `PLAN` thinking disabled (e.g. for fast micro-tasks) forced users to duplicate entire `[providers.<name>]` blocks solely to vary `reasoning_effort`.
2. Repositories pinned a single static `profile` in `.flow.toml` (e.g. `local-fast`), causing small 1–2 file UI/test jobs to pay ~1.5–2.3 minutes of unnecessary `PLAN` thinking while larger refactor/security tasks benefited from full reasoning.
3. Hardcoding model or profile names inside the Rust binary would break `flow`'s model-agnostic design and portability across machines (e.g. M1 Max vs M4 vs cloud).

## Decision

1. **Per-profile `plan_thinking`**: Add optional `plan_thinking: Option<String>` to `ProfileConfig` and wire it through `ContextOptions` into `PhaseKind::Plan`. When omitted, `PLAN` continues inheriting `provider.reasoning_effort` (100% backwards-compatible).
2. **Declarative `[routing]` in `~/.config/flow/config.toml`**: Map abstract complexity tiers (`fast`, `balanced`, `deep`, plus `default` tier) to existing profile or workflow names. `flow doctor` validates referential integrity (fail-closed on unknown targets), and `flow config show --json` exposes `routing` additively under `schema_version = 1`.
3. **Opt-in `profile = "auto"` and `min_tier` in `.flow.toml`**:
   - Repositories opt in with `profile = "auto"` and can declare `min_tier = "fast" | "balanced" | "deep"` as a minimum quality floor.
   - CLI adds `--tier <fast|balanced|deep>`.
   - Precedence: explicit `--workflow` / concrete `--profile` > explicit `--tier` > `profile = "auto"` deterministic goal classifier (clamped upward by `min_tier`) > static `.flow.toml` profile.
4. **Two-stage deterministic routing (zero LLM overhead, KV-cache safe)**:
   - **Pre-PLAN**: `classify_goal_tier` inspects explicit task/file counts and risk/localized keywords, failing safe to `balanced`, and prints the transparent decision (`routing: <tier> -> <target> (<reason>)`).
   - **Post-PLAN**: When `profile = "auto"` is active, `refine_step_thinking_for_task` adjusts per-task `step_thinking` using the parsed `PlanTask` (`files.len()` and risky path tokens) while strictly preserving the active provider/model so KV prompt cache hits are never invalidated.

## Consequences

- Switching local models (e.g. NemoChonk ↔ Qwen4) requires editing only `[routing]` in `~/.config/flow/config.toml`; none of the repository `.flow.toml` files need to change.
- Eliminates duplicate `*-fast` provider definitions.
- Existing configs without `[routing]`, `plan_thinking`, or `profile = "auto"` behave identically to `v2.8.0`.
