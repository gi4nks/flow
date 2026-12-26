# Repository Context

> Keep this file short (under 100 lines). Link detailed rules from `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — CLI handlers; `queue.rs`: raw ANSI `queue-logs/<id>.log` (ADR 013), `--slots 1..=4` under `queue.lock` (ADR 014), `--bump auto` in `args_json` (ADR 015), `--label`/`--after`/`queue graph` (ADR 018); `stats.rs`: model-centric analytics (ADR 017); `analyze.rs`: read-only `--graph` plans via ADR 018 helpers (ADR 019).
- `src/config/` — TOML config resolution (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs` (dynamic sizing from `context_window`), `layer.rs` (`CONTEXT.md`, ADRs, glob rules, `check`, shared prompt injection), `packer.rs` (symbol-focused truncation, ranked file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair on verify failure, `plan.rs` parser, `router.rs` profile/workflow routing).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs`, `tools.rs`, `usage.rs` (`UsageAdapter` trait for token usage parsing).
- `src/integrations/` — git, deploy (default `version` step before `push`, unless `--bump skip`; records the archived spec artifact pointer, ADR 016), and `version.rs` (`ChangeEvidence`, `collect_change_evidence`, evidence-based SemVer classifier; ADR 015).
- `src/hooks.rs` — Generic shell hook runner; `src/benchmark.rs` benchmark manifest/CLI; `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite run/phase/event store (`SCHEMA_VERSION = 6`) with token usage columns and `BEGIN IMMEDIATE` atomic `claim_next_pending_job`/`attach_queue_job_log` (ADR 014); `queue.label`/`depends_on_json`, `submit_graph_jobs`, ready-set eligibility, failure propagation (ADR 018); `read_stats_snapshot_since` read-only query boundary (ADR 017).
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
- `queue-logs/<id>.log` keeps raw ANSI/SGR from `tee_stream` and quiet file-only child runs; `CLICOLOR_FORCE=1` is forced when `NO_COLOR` is unset (unless `CLICOLOR_FORCE=0`/`FORCE_COLOR=0`); consumers must parse/escape SGR safely.
- Queue (ADR 014): `--slots 1..=4` (default 1 = strict FIFO) claims via `BEGIN IMMEDIATE`, enforces per-repo exclusivity and `--stop-on-fail` repo exclusion; on SIGINT/SIGTERM stop claiming and wait for in-flight jobs to finish clean teardown, leaving pending rows pending.
- Automatic versioning (ADR 015): `flow enqueue` appends `--bump auto` unless `--bump` is present or the subcommand is non-workflow; `flow complete` bumps by default (`None`/`Auto`/`Explicit` → `Auto`), skipping only `--bump skip`; `Auto` classifies commits, files, and diff lines (major > minor > patch, ambiguous → patch, never skip), ignoring keywords in `feat(flow): T<n>` task prose; major breaking changes require conventional footer lines (`breaking change:`/`breaking-change:` case-insensitive at line start) or explicit `!:` subjects, never prose mentions.
- Job dependencies (ADR 018): schema 6 adds `queue.label`/`depends_on_json`; `claim_next_pending_job` claims atomically only when all deps are `done`, propagating failure to transitive dependents on terminal non-`done`/missing deps (`"dependency #<id> did not complete (<status>)"`) without a slot; `flow queue graph`/`flow enqueue --graph` inserts all nodes atomically after schema, allowroot, argv-array, acyclicity validation (`label -> id` or `--json` with `schema_version: 1`); `retry` preserves `depends_on_json`/`label` only if no active duplicate.
- Spec artifact pointer (ADR 016): `flow complete` records one `artifacts` row (`kind = "spec"`, `sha256 = NULL`) with the repo-relative archived spec path, deterministic run resolution, deduped and fail-soft; no schema change (current `SCHEMA_VERSION = 6`).
- Prompt construction (ADR 020): `render_prompt_with_context` keeps deterministic `## Context Layer` → `## Repository Files` → `$@` tail order for prefix caching, degrades gracefully without context/git; read-only prompts use context first, `read_file`/`list_files`, ≥400-line chunks.
- Graph-plan analysis (ADR 019): `flow analyze --graph` uses `prompts/analyze_graph.md` (`ToolAccess::ReadOnly`) for one fenced ADR 018 JSON block; `build_graph_plan` reuses `parse_graph_plan`/`validate_graph_dependencies`, emits topological JSON with `--bump auto`, never opens the store or enqueues; banners/status go to stderr so stdout/`--out` stay pure JSON.
- Read-only stats (ADR 017): `flow stats [--days N] [--json]` (default 30, `N > 0`) opens `runs.db` `SQLITE_OPEN_READ_ONLY` (no schema change; `SCHEMA_VERSION = 6`), window `runs.created_at >= now - days`. Counts use ALL `runs`; attribution: `phases.runner` (`by_phase`) → `--profile` in linked `queue.args_json` (`by_queue`) → active profile (`by_default`); profile→model via `profiles[name].model`, `pi-dev` → `providers.parmenide.model`, `native:<provider>` → `providers[provider].model`, else `unknown (<runner/name>)`; canonical `local-fast`/`local-native` → `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M`, `opencode` → `opencode-go/hy4-flash`, `agy` → `gemini-helium-medium`. Token/tps sums ONLY over `completed` phases with `completion_tokens > 0 && llm_total_ms > 0`; `coverage = phases_with_usage/phase_count`, `null`/`-` tps when none; formulas in ADR 017. JSON v2 (`models` by jobs desc, `total`, `coverage`, `attribution`) is ANSI-free, no paths/goals/secrets; fixture `tests/stats_parity_test.rs`.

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
- 014 Bounded parallel queue slots with atomic claims and per-repo exclusivity.
- 015 Automatic version bumping on enqueue/complete and evidence-based SemVer classifier.
- 016 Deterministic spec artifact pointer on `flow complete`.
- 017 Read-only model-centric `flow stats`, profile→model attribution, throughput formulas, `cache_hit_ratio`, coverage, JSON v2.
- 018 Job dependencies (`--label`, `--after`, `queue graph`), schema 6, atomic graph submission, ready-set, failure propagation.
- 019 Read-only `flow analyze --graph`, `analyze_graph` prompt, shared ADR 018 validator, pure JSON stdout, no enqueue or schema change.
- 020 Shared `render_prompt_with_context` injection for PLAN/ANALYZE/CRAFT, prefix-cache order, graceful degradation, read-only guidance.
