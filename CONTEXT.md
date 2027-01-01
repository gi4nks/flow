# Repository Context

> Keep short (<100 lines); link details via `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — handlers; `args.rs` (clap surface, ADR 012, `tests/cli_args_test.rs`); `graph.rs` (pure graph-plan parse/validate/topo-order shared by `enqueue --graph`, `queue graph`, `analyze --graph`, ADR 018/019); `queue.rs` (raw ANSI logs, ADR 013; `--slots 1..=4`, ADR 014; `--bump auto`, ADR 015; `--label`/`--after`, ADR 018; unified `shutdown_step`); `stats.rs` (ADR 017); `analyze.rs` (ADR 019).
- `src/config/` — TOML config (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs`, `layer.rs` (`CONTEXT.md`, ADRs, globs, `check`), `packer.rs` (symbol truncation, file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair, `plan.rs` + post-PLAN re-split gate, `router.rs`).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs` (adapter, re-exports `flow::runners::native::*`), `sse.rs` (SSE + `RepetitionGuard`), `budget.rs` (token estimation + compaction, ADR 021/023), `tool_policy.rs` (`ToolAccess`, failed-call signatures, ADR 011), `tools.rs` (`ReadLedger`), `usage.rs` (`UsageAdapter`).
- `src/integrations/` — git, deploy (default `version` before `push` unless `--bump skip`; spec pointer, ADR 016), `version.rs` (SemVer classifier, ADR 015).
- `src/hooks.rs`, `src/benchmark.rs`, `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite schema 6; `mod.rs` (`RunStore` facade + migrations), `runs.rs`, `queue.rs` (`BEGIN IMMEDIATE`, deps, ADR 014/018), `stats.rs` (ADR 017). Re-exports preserve `crate::store::*`.
- `src/ui/` — ANSI CLI output, compact banners, `format_usage_line`.

## Shared Helpers (Reuse First)
- `src/runners/usage.rs` — `UsageAdapter`, `TokenUsage`.
- `src/context/layer.rs` — `load_context_index`, `repo_file_map`, `format_step_rules`, `check_context_layer`, `create_adr_file`, `build_context_sync_prompt`, `render_prompt_with_context`.
- `src/ui/mod.rs` — `format_startup_header`, `format_phase_banner`, `format_turn_banner`, `format_usage_line`.

## Domain Invariants
- Stack-agnostic, zero-bloat; prefer deterministic rules over magic.
- Pass `make check` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`); docs/ADRs/commits in English.
- Tests never write to the user's real `~/.local/state/flow/runs.db`.
- `queue-logs/<id>.log` keeps raw ANSI/SGR (`CLICOLOR_FORCE=1` when `NO_COLOR` unset); consumers escape SGR safely.
- Queue (ADR 014): `--slots 1..=4` via `BEGIN IMMEDIATE`, per-repo exclusivity/`--stop-on-fail`; SIGINT/SIGTERM stops claiming cleanly.
- Auto-versioning (ADR 015): `enqueue` adds `--bump auto` unless set/non-workflow; `complete` bumps unless `--bump skip` (major > minor > patch; major needs `breaking change[-]:` or `!:`).
- Job deps (ADR 018): schema 6 `queue.label`/`depends_on_json`; claims only when deps are `done`, propagates failures; atomic graph insert after checks; `default_allowed_roots(cwd)` or `--allow-root <DIR>`.
- Spec artifact (ADR 016): `flow complete` records one `artifacts` row (`kind = "spec"`, `sha256 = NULL`, fail-soft).
- Prompt architecture (ADR 020/021): `render_prompt_with_context` fixes `## Context Layer` → `## Repository Files` → `$@`; `split_system_user_prompt` keeps dynamic tail in user turn (KV cache); read-only: ≥400-line chunks.
- Local read state (ADR 022): per-run `ReadLedger` tracks merged ranges; >50% overlap or offset-1 restart returns compact stub; >3 duplicate reads stop reading; mutating tools invalidate.
- Guardrails & budgets (ADR 023): one-shot hint at ≥4 `read_file` on one path or ≥70% `max_turns` with ≤1 edit; local profiles default 40 turns; repeated identical failed tool call rejected per step.
- Tool-output compaction (ADR 023): prune only when estimated tokens exceed `max(70% of max_prompt_tokens, 3000)` (no unconditional turn-count trigger, strictly above the 50% warm-session ceiling to preserve KV cache); `KEEP_RECENT_TOOL_TURNS = 6`, preserves `tool_call_id` pairs, skips `ERROR:`/stub markers.
- Hardware-adaptive execution (ADR 024): `context_options_from` inherits `provider.context_window` into `ContextBudget::for_window`; `ProfileConfig.step_session` (`auto`|`fresh`|`warm`, default `auto` -> `warm` when `context_window >= 131_072` and `cache_prompt = true`) reuses native runner threads across clean steps (deduplicating known `## File:` blocks, cleared on `run_cmd`), resetting above `max(50% of max_prompt_tokens, 12_000)` real server `prompt_tokens` or on retry/abort; `prompts/step.md` batches independent tools per turn.
- Post-PLAN re-split (ADR 023): `should_resplit_plan` triggers ONE extra PLAN round (even in `block`) on density warnings against the step profile's limit, then applies `plan_gate_mode`.
- Graph-plan analysis (ADR 019): `flow analyze --graph` emits validated topological JSON with `--bump auto`, never opens store or enqueues.
- Stats (ADR 017): `flow stats [--days N] [--json]` reads schema 6 read-only; completed phases only for token/tps; JSON v2 / flowstate `1.0.0`.

## ADR Index (docs/adr/)
- 001 Dogfood flow/context; 002 single-binary Rust; 003 fail-closed verify; 004 routing (superseded by 010); 005 Context Layer; 006 dynamic budget; 007 `UsageAdapter`/SQLite; 008 benchmark manifest; 009 hooks.
- 010 Profiles/workflows/providers; 011 `ToolAccess`/`RunControlState`; 012 CLI/Engine split; 013 raw ANSI logs; 014 parallel slots; 015 auto SemVer; 016 spec artifact pointer.
- 017 Read-only `flow stats`; 018 job dependencies (schema 6); 019 `flow analyze --graph`; 020 `render_prompt_with_context`; 021 prompt KV-cache invariants; 022 `ReadLedger`; 023 guardrails, budgets, compaction, post-PLAN re-split; 024 hardware-adaptive execution and warm step sessions; 025 complexity-tier routing (`[routing]`, `profile = "auto"`, `--tier`, `plan_thinking`); 026 per-provider queue concurrency limits (`max_concurrent_jobs` bucketed by `base_url`).
