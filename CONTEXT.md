# Repository Context

> Keep short (<100 lines); link details via `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — handlers; `queue.rs`: raw ANSI logs (ADR 013), `--slots 1..=4` under `queue.lock` (ADR 014), `--bump auto` in `args_json` (ADR 015), `--label`/`--after`/`queue graph`/`--allow-root` (ADR 018); `stats.rs` (ADR 017); `analyze.rs` (ADR 019).
- `src/config/` — TOML config resolution (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs` (dynamic sizing), `layer.rs` (`CONTEXT.md`, ADRs, globs, `check`, prompt injection), `packer.rs` (symbol truncation, ranked file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair on verify failure, `plan.rs` parser, `router.rs` profile/workflow routing).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs`, `tools.rs` (`ReadLedger`), `usage.rs` (`UsageAdapter` trait for token usage parsing).
- `src/integrations/` — git, deploy (default `version` before `push` unless `--bump skip`; spec artifact pointer, ADR 016), `version.rs` (`ChangeEvidence`, evidence-based SemVer classifier; ADR 015).
- `src/hooks.rs` — Generic shell hook runner; `src/benchmark.rs` benchmark manifest/CLI; `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite schema 6, token usage, `BEGIN IMMEDIATE` `claim_next_pending_job`/`attach_queue_job_log` (ADR 014); `queue.label`/`depends_on_json`, `submit_graph_jobs`, ready-set, failure propagation (ADR 018); `read_stats_snapshot_since` (ADR 017).
- `src/ui/` — ANSI CLI output, compact mobile-friendly banners, `format_usage_line`.

## Shared Helpers (Reuse First)
- `src/runners/usage.rs` — `UsageAdapter` trait and `TokenUsage` accumulator.
- `src/context/layer.rs` — `load_context_index`, `repo_file_map`, `format_step_rules`, `check_context_layer`, `create_adr_file`, `build_context_sync_prompt`, `render_prompt_with_context`.
- `src/ui/mod.rs` — `format_startup_header`, `format_phase_banner`, `format_turn_banner`, `format_usage_line`.

## Domain Invariants
- Keep `flow` stack-agnostic and zero-bloat; prefer deterministic rules over magic.
- Always pass `make check` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`).
- Write all documentation, ADRs, and commit messages in English.
- Never let tests write to the user's real `~/.local/state/flow/runs.db`.
- `queue-logs/<id>.log` keeps raw ANSI/SGR from `tee_stream` and quiet child runs; `CLICOLOR_FORCE=1` when `NO_COLOR` unset (unless `CLICOLOR_FORCE=0`/`FORCE_COLOR=0`); consumers escape SGR safely.
- Queue (ADR 014): `--slots 1..=4` (default 1 = FIFO) claims via `BEGIN IMMEDIATE`, enforces per-repo exclusivity/`--stop-on-fail`; SIGINT/SIGTERM stops claiming, waits for teardown, leaves pending rows pending.
- Automatic versioning (ADR 015): `enqueue` appends `--bump auto` unless `--bump` set or non-workflow; `complete` bumps by default (`None`/`Auto`/`Explicit`→`Auto`), skipping only `--bump skip`; `Auto` classifies commits/files/diff lines (major > minor > patch, ambiguous → patch, never skip); major needs footer `breaking change[-]:` at line start or `!:` subject.
- Job dependencies (ADR 018): schema 6 adds `queue.label`/`depends_on_json`; `claim_next_pending_job` claims only when deps are `done`, propagating failure to transitive dependents without a slot; `queue graph`/`enqueue --graph` insert atomically after schema/allowroot/argv/acyclicity checks (`label -> id` or `--json` `schema_version: 1`); default roots = `default_allowed_roots(cwd)` (nearest ancestor with `commons/`, `AGENTS.md`, or `/srv/data/Projects/github/gi4nks`), `--allow-root <DIR>` overrides.
- Spec artifact pointer (ADR 016): `flow complete` records one `artifacts` row (`kind = "spec"`, `sha256 = NULL`) with the repo-relative archived spec path (deterministic, deduped, fail-soft).
- Prompt architecture (ADR 020/021): `render_prompt_with_context` fixes `## Context Layer` → `## Repository Files` → `$@` order; `DYNAMIC_SECTION_MARKERS`/`split_system_user_prompt` keep dynamic task/progress/error in the user turn (KV cache); read-only: context first, ≥400-line chunks.
- Local read state (ADR 022): one `ReadLedger` per `native.rs` run tracks merged ranges by canonical path; `read_file` header `[lines X-Y of N · next offset=Y+1 · already-read: ...]` compact stub on >50% overlap or offset-1 restart; exact-key hits count as duplicates; >`MAX_DUPLICATE_READS` (3) returns `repeated read of <path>; stop reading and write findings now` + `RunEvent::Info`; mutating tools/`run_cmd` invalidate the ledger.
- Early guardrails & local budgets (ADR 023): one-shot `Previous attempt ...` user message (append-only) at ≥4 `read_file` calls on one canonical path (normalized, reset on edits) or ≥70% of `max_turns` with ≤1 edit; `local-fast`/`local-native` default 40 turns (`effective_max_turns_for_profile`, override + safety cap win); abort stays last resort. Native runner rejects per-step repeats of an identical failed tool call (sorted-JSON `(tool, args)` signature): `[tool rejected: ...]` stub (`is_error = true`, `ToolEnd.message`) + one-shot `RunEvent::Info`; set resets each step.
- Tool-output compaction (ADR 023): prune when estimated prompt tokens exceed `max(40% of max_prompt_tokens, 3000)` OR `assistant_tool_turns >= 12`; `prune_old_tool_results` keeps a rolling window (`KEEP_RECENT_TOOL_TURNS = 6`), preserves every `tool_call`/`tool_result` id pair, truncates oversized payloads (`> PRUNE_TOOL_OUTPUT_CHARS`, any tool) into `[output truncated: <label>, N chars]`, never touching `ERROR:`/stub markers; short steps stay append-only (KV cache).
- Graph-plan analysis (ADR 019): `flow analyze --graph` uses `prompts/analyze_graph.md` (`ReadOnly`) for one fenced ADR 018 JSON block; `build_graph_plan` reuses `parse_graph_plan`/`validate_graph_dependencies`, emits topological JSON with `--bump auto`, never opens store or enqueues.
- Read-only stats (ADR 017): `flow stats [--days N] [--json]` (default 30, `N > 0`) reads `runs.db` (schema 6, no writes) over `runs.created_at >= now - days`; attribution: `phases.runner` → `queue.args_json --profile` → active; profile→model via `profiles[name].model`/`providers.*.model`, else `unknown (<runner/name>)`. Token/tps ONLY over `completed` phases (`completion_tokens > 0 && llm_total_ms > 0`); `coverage = phases_with_usage/phase_count`, `null`/`-` tps when none. JSON v2 / flowstate `1.0.0`: 8 keys, no paths/goals/secrets.

## ADR Index (docs/adr/)
- 001 Dogfood flow with context layer and Rust invariants.
- 002 Rust single-binary CLI, no TUI.
- 003 Deterministic orchestrator, fail-closed verify gate.
- 004 Multi-phase profile and workflow routing (superseded by ADR 010).
- 005 Generic Context Layer (`CONTEXT.md`, glob rules, budgets).
- 006 Dynamic budget, symbol truncation, ranked file map.
- 007 `UsageAdapter` trait + SQLite per-phase token persistence.
- 008 Benchmark manifest/CLI and test isolation invariants.
- 009 Generic declarative shell hooks.
- 010 Single-runner profiles, per-phase workflows, isolated providers.
- 011 Semantic `ToolAccess`, engine-owned `RunControlState`.
- 012 CLI/Engine split, exact plan I/O, bounded async gates.
- 013 Raw ANSI queue logs, detached color forcing.
- 014 Parallel queue slots, atomic claims, per-repo exclusivity.
- 015 Automatic version bumping and evidence-based SemVer classifier.
- 016 Deterministic spec artifact pointer.
- 017 Read-only model-centric `flow stats` (JSON v2 / flowstate `1.0.0`).
- 018 Job dependencies (`--label`/`--after`/`queue graph`), schema 6.
- 019 Read-only `flow analyze --graph`, shared validator, pure JSON.
- 020 Shared `render_prompt_with_context` injection, prefix cache.
- 021 Consolidated prompt-architecture invariants (KV cache, repair).
- 022 Per-session read ledger, explicit `read_file` header, duplicate-read guardrail.
- 023 Early inefficiency guardrails, local-profile turn budgets, and long-step tool-output compaction.
