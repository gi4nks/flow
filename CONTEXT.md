# Repository Context

> Keep this file short (under 100 lines). Link detailed rules from `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — CLI subcommand handlers; `queue.rs`: raw ANSI `queue-logs/<id>.log` (ADR 013), `--slots 1..=4` under `queue.lock` (ADR 014), `--bump auto` in workflow `args_json` (ADR 015), `--label`/`--after`/`queue graph` (ADR 018); `stats.rs`: deterministic model-centric analytics (ADR 017); `analyze.rs`: read-only `--graph` plans via shared ADR 018 helpers, no enqueue (ADR 019).
- `src/config/` — TOML config resolution (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs` (dynamic sizing from `context_window`), `layer.rs` (`CONTEXT.md`, ADRs, glob rules, `check`), `packer.rs` (symbol-focused truncation, ranked file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair on verify failure, `plan.rs` parser, `router.rs` profile/workflow routing).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs`, `tools.rs`, `usage.rs` (`UsageAdapter` trait for token usage parsing).
- `src/integrations/` — git, deploy (default `version` step before `push`, unless `--bump skip`; records the archived spec artifact pointer, ADR 016), and `version.rs` (`ChangeEvidence`, `collect_change_evidence`, evidence-based SemVer classifier; ADR 015).
- `src/hooks.rs` — Generic shell hook runner; `src/benchmark.rs` benchmark manifest/CLI; `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite run/phase/event store (`SCHEMA_VERSION = 6`) with token usage columns and `BEGIN IMMEDIATE` atomic `claim_next_pending_job` / `attach_queue_job_log` (ADR 014); `queue.label`/`depends_on_json`, `submit_graph_jobs`, ready-set eligibility, transitive failure propagation (ADR 018); `read_stats_snapshot_since` is a strictly read-only runs+queue+phases query boundary (ADR 017).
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
- Queue (ADR 014): `--slots 1..=4` (default 1 = strict FIFO) claims via `BEGIN IMMEDIATE`, enforces per-repo exclusivity and `--stop-on-fail` repo exclusion; on SIGINT/SIGTERM stop claiming and wait for in-flight jobs to finish clean teardown, leaving pending rows pending.
- Automatic versioning (ADR 015): `flow enqueue` appends `--bump auto` unless `--bump` is already present or the command is a non-workflow subcommand; `flow complete` bumps by default (`None`/`Auto`/`Explicit` → `Auto`), skipping only for `--bump skip`; `Auto` classifies commits, changed files, and diff lines (major > minor > patch, ambiguous → patch, never skip), ignoring keywords in `feat(flow): T<n>` task prose; major breaking-change detection accepts only conventional footer lines (`breaking change:` / `breaking-change:` case-insensitive at line start) or explicit `!:` subjects, never prose mentions.
- Job dependencies (ADR 018): schema 6 adds `queue.label`/`depends_on_json`; `claim_next_pending_job` claims in one `BEGIN IMMEDIATE` only when all deps are `done`, failing and propagating transitive dependents on terminal non-`done`/missing deps (`"dependency #<id> did not complete (<status>)"`) without occupying a slot; `flow queue graph`/`flow enqueue --graph` inserts all nodes in one `BEGIN IMMEDIATE` after strict schema, allowroot, argv-array, and acyclicity validation (`label -> id` or `--json` keeping `schema_version: 1`); `retry` preserves `depends_on_json` and `label` only if no active duplicate.
- Spec artifact pointer (ADR 016): `flow complete` records one `artifacts` row (`kind = "spec"`, `sha256 = NULL`) with the archived spec path relative to the repo, resolved deterministically to a run, deduped, and fail-soft; no `SCHEMA_VERSION` change at introduction (current schema is 6 per ADR 018).
- Graph-plan analysis (ADR 019): `flow analyze --graph` uses `prompts/analyze_graph.md` (`ToolAccess::ReadOnly`) for one fenced JSON block matching ADR 018; `build_graph_plan` reuses `parse_graph_plan`/`validate_graph_dependencies`, emits pretty topological JSON with `--bump auto`, never opening the store or enqueuing; banners/summary/status go to stderr so stdout and `--out` stay pure JSON.
- Read-only stats (ADR 017): `flow stats [--days N] [--json]` (default 30, `N > 0`) opens `runs.db` `SQLITE_OPEN_READ_ONLY` only (no schema change; `SCHEMA_VERSION = 6`), window `runs.created_at >= now - days`. Counts use ALL `runs` in window; attribution: `phases.runner` (`by_phase`) → `--profile` in linked `queue.args_json` (`by_queue`) → active profile (`by_default`); profile→model via `profiles[name].model`, `pi-dev` → `providers.parmenide.model`, `native:<provider>` → `providers[provider].model`, else `unknown (<runner/name>)`; canonical labels `local-fast`/`local-native` → `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M`, `opencode` → `opencode-go/hy4-flash`, `agy` → `gemini-helium-medium`. Token/throughput sums ONLY over `completed` phases with `completion_tokens > 0 && llm_total_ms > 0`; `coverage = phases_with_usage/phase_count`, `null`/`-` tps when none, formulas/bounded `cache_hit_ratio`/`failure_rate` in ADR 017. JSON v2 (`models` sorted by jobs desc, `total`, `coverage`, `attribution`) is ANSI-free, no paths/goals/secrets; parity fixture `tests/stats_parity_test.rs`.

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
