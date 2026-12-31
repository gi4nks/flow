# Declarative Tier Routing (`[routing]`, `profile = "auto"`, `--tier`) & `plan_thinking` (`v2.9.0`)

**Date:** 2026-12-31
**Version:** `v2.9.0` (minor bump from `v2.8.0`)
**ADR:** [ADR 025](../adr/025-declarative-tier-routing-and-plan-thinking.md)
**Status:** Completed

## Changes

- Added `src/config/routing.rs`: `RoutingTier` (`fast` < `balanced` < `deep`), `RoutingConfig`, `RoutingDecision`, deterministic Pre-PLAN `classify_goal_tier`, and Post-PLAN `refine_step_thinking_for_task`.
- Extended `src/config/mod.rs`: `ProfileConfig::plan_thinking`, `Config::routing`, `ProjectConfig::min_tier`, `profile = "auto"` support in `load_resolved_config` & `apply_profile_override`, and `resolve_routing_for_run`.
- Wired `plan_thinking` and Post-PLAN per-task thinking refinement in `src/engine/mod.rs` and `src/cli/mod.rs`.
- Added `--tier <fast|balanced|deep>` to `src/cli/args.rs` and `src/main.rs`.
- Exposed `routing` in `ConfigJsonOutput` (`src/cli/json_output.rs`, `schema_version = 1`) and validated `[routing]` references in `src/doctor.rs`.
- Added unit tests in `src/config/routing.rs` and integration tests in `tests/routing_test.rs`.
- Migrated `~/.config/flow/config.toml` (deduplicated provider, `plan_thinking` on profiles, `[routing]` block) and all 19 repository `.flow.toml` files to `profile = "auto"` (with `min_tier = "balanced"` on core repos).

## Verification

- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`
- `make install` (`flow 2.9.0`)
- `flow doctor` and `flow context check` across migrated repos.
