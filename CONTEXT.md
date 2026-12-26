# Repository Context

> Keep this file short (under 100 lines). Link detailed rules from `.flow.toml` `[context.rules]`.

## Architecture
- `src/cli/` — CLI handlers; `queue.rs`: raw ANSI `queue-logs/<id>.log` (ADR 013), `--slots 1..=4` under `queue.lock` (ADR 014), `--bump auto` in `args_json` (ADR 015), `--label`/`--after`/`queue graph`/`--allow-root` (ADR 018); `stats.rs`: analytics (ADR 017); `analyze.rs`: read-only `--graph` plans (ADR 019).
- `src/config/` — TOML config resolution (`config.toml` + `.flow.toml`, `ContextConfig`, `ProfileConfig`, `WorkflowConfig`).
- `src/context/` — `budget.rs` (dynamic sizing from `context_window`), `layer.rs` (`CONTEXT.md`, ADRs, glob rules, `check`, shared prompt injection), `packer.rs` (symbol-focused truncation, ranked file map), `skills.rs`.
- `src/engine/` — Orchestrator (`plan`, `step loop`, `handoff`, `complete`, auto-repair on verify failure, `plan.rs` parser, `router.rs` profile/workflow routing).
- `src/runners/` — `pidev.rs`, `cli.rs`, `native.rs`, `tools.rs`, `usage.rs` (`UsageAdapter` trait for token usage parsing).
- `src/integrations/` — git, deploy (default `version` step before `push`, unless `--bump skip`; records the archived spec artifact pointer, ADR 016), and `version.rs` (`ChangeEvidence`, `collect_change_evidence`, evidence-based SemVer classifier; ADR 015).
- `src/hooks.rs` — Generic shell hook runner; `src/benchmark.rs` benchmark manifest/CLI; `src/doctor.rs`, `src/prompts.rs`.
- `src/store/` — SQLite run/phase/event store (schema 6), token usage columns, `BEGIN IMMEDIATE` `claim_next_pending_job`/`attach_queue_job_log` (ADR 014); `queue.label`/`depends_on_json`, `submit_graph_jobs`, ready-set, failure propagation (ADR 018); `read_stats_snapshot_since` read-only query (ADR 017).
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
- `queue-logs/<id>.log` keeps raw ANSI/SGR from `tee_stream` and quiet file-only child runs; `CLICOLOR_FORCE=1` forced when `NO_COLOR` unset (unless `CLICOLOR_FORCE=0`/`FORCE_COLOR=0`); consumers parse/escape SGR safely.
- Queue (ADR 014): `--slots 1..=4` (default 1 = FIFO) claims via `BEGIN IMMEDIATE`, enforces per-repo exclusivity/`--stop-on-fail`; SIGINT/SIGTERM stops claiming and waits for teardown, leaving pending rows pending.
- Automatic versioning (ADR 015): `flow enqueue` appends `--bump auto` unless `--bump` present or non-workflow subcommand; `flow complete` bumps by default (`None`/`Auto`/`Explicit` → `Auto`), skipping only `--bump skip`; `Auto` classifies commits/files/diff lines (major > minor > patch, ambiguous → patch, never skip), ignoring `feat(flow): T<n>` prose; major breaking requires conventional footer (`breaking change:`/`breaking-change:` at line start, case-insensitive) or `!:` subject.
- Job dependencies (ADR 018): schema 6 adds `queue.label`/`depends_on_json`; `claim_next_pending_job` claims only when all deps are `done`, propagating failure to transitive dependents on terminal non-`done`/missing deps (`"dependency #<id> did not complete (<status>)"`) without a slot; `queue graph`/`enqueue --graph` insert nodes atomically after schema, allowroot, argv-array, acyclicity checks (`label -> id` or `--json` `schema_version: 1`); default allowed roots = `default_allowed_roots(cwd)` (nearest monorepo ancestor with `commons/`, `AGENTS.md`, or `/srv/data/Projects/github/gi4nks`, else `cwd`), overridable by repeatable `--allow-root <DIR>`; `retry` keeps `depends_on_json`/`label` only without an active duplicate.
- Spec artifact pointer (ADR 016): `flow complete` records one `artifacts` row (`kind = "spec"`, `sha256 = NULL`) with the repo-relative archived spec path (deterministic run, deduped, fail-soft); no schema change (schema 6).
- Prompt architecture (ADR 020/021): `render_prompt_with_context` fixes `## Context Layer` → `## Repository Files` → `$@` order (graceful without context/git); `DYNAMIC_SECTION_MARKERS`/`split_system_user_prompt` keep dynamic task/progress/error (`## Error Output`) in the user turn (KV cache); read-only prompts: context first, ≥400-line chunks; step/complete minimal/deterministic.
- Graph-plan analysis (ADR 019): `flow analyze --graph` uses `prompts/analyze_graph.md` (`ReadOnly`) for one fenced ADR 018 JSON block; `build_graph_plan` reuses `parse_graph_plan`/`validate_graph_dependencies`, emits topological JSON with `--bump auto`, never opens the store or enqueues; status/banners to stderr keep stdout/`--out` pure JSON.
- Read-only stats (ADR 017): `flow stats [--days N] [--json]` (default 30, `N > 0`): `runs.db` read-only (schema 6, no writes), `runs.created_at >= now - days`; attribution (all `runs`): `phases.runner` (`by_phase`) → `--profile` in `queue.args_json` (`by_queue`) → active (`by_default`); profile→model: `profiles[name].model`, `pi-dev`→`providers.parmenide.model`, `native:<provider>`→`providers[provider].model`, else `unknown (<runner/name>)`; `local-fast`/`local-native`→`unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M`, `opencode`→`opencode-go/hy4-flash`, `agy`→`gemini-helium-medium`. Token/tps ONLY over `completed` phases (`completion_tokens > 0 && llm_total_ms > 0`); scalar `coverage = phases_with_usage/phase_count` (both counts in `total`/`models[]`), `null`/`-` tps when none. JSON v2 / flowstate `1.0.0`: 8 keys incl. `contract_version`, `total.jobs_pct=1.0`, `total.attribution` top-level, `models` by jobs desc, ANSI-free, no paths/goals/secrets.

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
- 015 Automatic version bumping and evidence-based SemVer classifier.
- 016 Deterministic spec artifact pointer on `flow complete`.
- 017 Read-only model-centric `flow stats`, profile→model attribution, throughput, `cache_hit_ratio`, scalar coverage, JSON v2 / flowstate `1.0.0`.
- 018 Job dependencies (`--label`, `--after`, `queue graph`), schema 6, atomic graph submission, ready-set, failure propagation.
- 019 Read-only `flow analyze --graph`, `analyze_graph` prompt, shared ADR 018 validator, pure JSON stdout.
- 020 Shared `render_prompt_with_context` injection, prefix-cache order, graceful degradation, read-only guidance.
- 021 Consolidated prompt-architecture invariants (KV-cache split, context injection, step/complete, repair).
