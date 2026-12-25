# Repository Context

> Keep this file short (under 100 lines). Link detailed rules from `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — CLI subcommand handlers; `queue.rs` preserves raw ANSI in `queue-logs/<id>.log` (ADR 013).
- `src/config/` — TOML config resolution (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs` (dynamic sizing from `context_window`), `layer.rs` (`CONTEXT.md`, ADRs, glob rules, `check`), `packer.rs` (symbol-focused truncation, ranked file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair on verify failure, `plan.rs` parser, `router.rs` profile/workflow routing).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs`, `tools.rs`, `usage.rs` (`UsageAdapter` trait for token usage parsing).
- `src/integrations/` — git, deploy, version adapters.
- `src/hooks.rs` — Generic shell hook runner; `src/benchmark.rs` benchmark manifest/CLI; `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite run/phase/event store with token usage columns.
- `src/ui/` — ANSI CLI output, compact mobile-friendly banners, `format_usage_line`.

## Shared Helpers (Reuse First)
- `src/runners/usage.rs` — `UsageAdapter` trait and `TokenUsage` accumulator.
- `src/context/layer.rs` — `load_context_index`, `format_step_rules`, `check_context_layer`, `create_adr_file`, `build_context_sync_prompt`.
- `src/ui/mod.rs` — `format_startup_header`, `format_phase_banner`, `format_turn_banner`, `format_usage_line`.

## Domain Invariants
- Keep `flow` stack-agnostic and zero-bloat; prefer deterministic rules over magic.
- Always pass `make check` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`).
- Write all documentation, ADRs, and commit messages in English.
- Never let tests write to the user's real `~/.local/state/flow/runs.db`.
- `queue-logs/<id>.log` keeps raw ANSI (including SGR) from `tee_stream` and quiet file-only child runs for colored UI rendering; `CLICOLOR_FORCE=1` is forced whenever `NO_COLOR` is unset (unless `CLICOLOR_FORCE=0`/`FORCE_COLOR=0`); consumers must parse/escape SGR safely.

## ADR Index (docs/adr/)
- 001 Dogfood flow with context layer and Rust invariants.
- 002 Rust single-binary CLI, no TUI.
- 003 Deterministic PLAN → STEP LOOP → COMPLETE orchestrator, fail-closed verify gate.
- 004 Multi-phase profile and workflow routing (superseded by ADR 010).
- 005 Generic Context Layer (`CONTEXT.md`, ADR index, glob rules, hard budgets).
- 006 Dynamic budget from `context_window`, symbol-focused truncation, ranked file map.
- 007 `UsageAdapter` trait + SQLite per-phase token persistence.
- 008 Benchmark manifest/CLI and test isolation invariants.
- 009 Generic declarative shell hooks instead of in-tree personal integrations.
- 010 Simplified single-runner profiles, per-phase workflows, and isolated provider resolution.
- 011 Semantic `ToolAccess` contract and engine-owned `RunControlState`.
- 012 CLI/Engine structural split, exact plan I/O, and bounded async gates.
- 013 Raw ANSI in persistent queue logs and detached color forcing.
