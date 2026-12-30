# Changelog

## [2.7.1] - 2026-12-30

- Release v2.7.1

## [2.7.0] - 2026-12-30

### Added
- Add deterministic prompt-prefix byte-invariance test (`src/context/layer.rs`).
- Trigger early one-shot no-progress guardrail after 8 consecutive turns without edits (`EARLY_NO_PROGRESS_TURNS = 8`, when `edit_calls <= 1`).
- Show uncached suffix (`new <tokens>`) alongside `cache` in per-turn console usage lines (`src/ui/mod.rs`).
- Archive spec `docs/specs/2026-12-30-03-prefix-invariant-early-no-progress-guardrail-and-cache-suffix-metrics.md`.

All notable changes to `pi-flow` are documented in this file using [Semantic Versioning](https://semver.org/).

## [2.6.0] - 2026-12-30

- Release v2.6.0

## [2.5.5] - 2026-12-30

- Release v2.5.5

## [2.5.4] - 2026-12-29

- Exit `PLAN` (`ToolAccess::PlanOnly`) immediately once `PLAN.md` is written cleanly via `write_file`/`edit_file`, eliminating the redundant closing LLM turn and post-write compaction re-prefill.

## [2.5.3] - 2026-12-29

- Fix `resolve_reasoning_effort` for `thinking = "off"` / `"none"`: send `"reasoning_effort": "none"` explicitly instead of omitting the field so servers with a non-off default (e.g. Strata/llama.cpp defaulting to `low`) actually disable thinking during `STEP`.
- Fix `read_file` + `ReadLedger` truncation accounting: bound returned lines to `max_chars` (default raised from 12,000 to 24,000) before recording in `ReadLedger` and computing `end_line` / `next offset`, so reading large files without `limit` never falsely marks unread tail lines as already-read.

## [2.5.2] - 2026-12-29

- Align warm-session reset and compaction thresholds (`warm_session_reset_threshold` = 50% < compaction = 70% of `max_prompt_tokens`), ensuring warm sessions never enter the compaction zone and thrash KV prefix cache.

## [2.5.1] - 2026-12-29

- Surgical warm-session optimizations (ADR 024 follow-up):
  - Check the warm-session reset ceiling against the server's real reported `prompt_tokens` (falling back to `chars/4` only when unavailable), preventing silent context growth above the 60% budget ceiling.
  - Deduplicate already-fresh `## File:` blocks in warm step continuations (`warm_continuation_user_prompt_dedup`), replacing known files with a one-line pointer while clearing `known_files` on `run_cmd` so externally mutated files always reload fresh.

## [2.5.0] - 2026-12-29

- Hardware-adaptive execution & warm step sessions (ADR 024):
  - `context_options_from` now inherits `provider.context_window` when `profile.context_window` is unset, enabling `ContextBudget::for_window` automatic sizing (64K -> 3 files/16k; 128K -> 6 files/32k; 256K+ -> 10 files/65k) without hardcoded per-machine profile caps.
  - Added `ProfileConfig.step_session` (`"auto"` default, `"fresh"`, `"warm"`): `"auto"` enables warm cross-step KV-cached threads in `NativeOpenAiRunner` when `context_window >= 131_072` and `cache_prompt = true`, appending task-specific `## File:` + dynamic sections cleanly and resetting automatically above `max(60% of max_prompt_tokens, 12_000)` tokens or on any verify failure / guardrail abort / `MaxTurnsReached`.
  - Added multi-tool batching rule in `prompts/step.md` to reduce LLM round-trips across all hardware tiers.
  - Added ADR 024 (`docs/adr/024-hardware-adaptive-execution-and-warm-step-sessions.md`).

## [2.4.1] - 2026-12-28

- Architecture deepening (C1-C5 from the architecture review): extracted `cli/graph.rs` (graph-plan Seam), split `runners/native.rs` into `sse.rs` / `budget.rs` / `tool_policy.rs`, decomposed `store/mod.rs` into `runs.rs` / `queue.rs` / `stats.rs` behind the unchanged `RunStore` facade, moved the clap surface to `cli/args.rs` (main.rs now pure wiring), and unified queue shutdown polling.
- Preserve KV prefix cache on high-context native runs: `should_prune_tool_results_with_turns` now triggers compaction strictly on the token threshold (`max(40% of max_prompt_tokens, 3000)`) instead of unconditionally on every turn after `assistant_tool_turns >= 12`.

## [2.4.0] - 2026-12-28

- Release v2.4.0

## [2.3.11] - 2026-12-26

- Release v2.3.11

## [2.3.10] - 2026-12-26

- Release v2.3.10

## [2.3.8] - 2026-12-26

- Release v2.3.8

## [2.3.7] - 2026-12-26

- Release v2.3.7

## [2.3.6] - 2026-12-26

- Release v2.3.6

## [2.3.5] - 2026-12-26

- Release v2.3.5

## [2.3.4] - 2026-12-26

- Release v2.3.4

## [2.3.3] - 2026-12-26

- Release v2.3.3

## [2.3.2] - 2026-12-26

- Release v2.3.2

## [2.3.1] - 2026-12-26

- Release v2.3.1

## [2.3.0] - 2026-12-26

- Release v2.3.0

## [2.2.1] - 2026-12-26

- Release v2.2.1

## [2.2.0] - 2026-12-26

- Release v2.2.0

## [2.1.2] - 2026-12-26

- Release v2.1.2

## [2.1.1] - 2026-12-26

- Release v2.1.1

## [2.1.0] - 2026-12-26

- Release v2.1.0

## [2.0.3] - 2026-12-26

- Release v2.0.3

## [2.0.1] - 2026-12-26

- Release v2.0.1

## [2.0.0] - 2026-12-26

- Release v2.0.0

## [1.3.2] - 2026-12-24

- Release v1.3.2

## [1.3.1] - 2026-12-24

- Release v1.3.1

## [1.2.1] - 2026-12-23

- Release v1.2.1

## [1.2.0] - 2026-12-23

- Release v1.2.0

## [1.1.2] - 2026-12-23

* test(pidev): write mock scripts atomically to prevent Linux `ETXTBSY` flake

## [1.1.1] - 2026-12-23

* docs(readme): add flow logo and inline CI/release/license badges
* chore: sanitize private host in test fixture and local-only note in CONTEXT.md

## [1.1.0] - 2026-12-23

- Release v1.1.0

## [1.0.2] - 2026-12-22

- Release v1.0.2

## [1.0.1] - 2026-12-22

- Release v1.0.1

## [1.0.0] - 2026-12-22

First stable release of `flow` (`pi-flow`).

* **Out-of-the-box configuration** (ADR 010): simplified `[providers.*]`, single-runner `[profiles.*]` (`runner`, `allow_skip_permissions`), `[workflows.*]` per-phase routing, and generic `[hooks]` (ADR 009) replacing hardcoded personal integrations.
* **Safe execution & contracts** (ADR 011, 012): typed `ToolAccess` (`Full | ReadOnly`) contract across runners, engine-owned `RunControlState`, bounded async `run_cmd_bounded` for verify/deploy gates, symlink-escape protection, and exact `PLAN.md` task ticking.
* **Language-agnostic guardrails**: `max_turns_per_step`, `plan_gate_mode` (`warn`/`block`), compact multi-language `verify_extract` (`auto`, `generic`, `cargo`, `ts`, `python`, `java`), and static prompt prefix caching.
* **CLI & docs**: refactored `src/main.rs` and `src/engine/mod.rs` (`plan_io` extracted), removed legacy positional routing, added full regression tests, rewrote `README.md` and `docs/manual.md`, and synchronized `CONTEXT.md` + ADRs 001–012.

## [0.21.0] - 2026-12-22

- Release v0.21.0

## [0.20.0] - 2026-12-21

- Release v0.20.0

## [0.19.2] - 2026-12-21

* chore(release): publish opt-in defaults for `[harriet]` and `[integrations.memory]` and updated manual

## [0.19.1] - 2026-12-21

* fix(config): make `[harriet]` and `[integrations.memory]` opt-in (`enabled = false`, `ph_enabled = false`) by default for out-of-the-box external use
* docs(manual): add Optional Integrations & Policy Gate section documenting opt-in defaults

## [0.19.0] - 2026-12-21

* feat(plan,engine,config): add language-agnostic planning & execution guardrails (`max_turns_per_step`, `plan_gate_mode`, `[verify].error_profile`)
* feat(engine): add `verify_extract` compact multi-language error extractor (`auto`, `generic`, `cargo`, `ts`, `python`, `java`)
* feat(config): include commented guardrail defaults in `flow init` and `flow setup` templates; align `NativeOpenAiRunner::max_tool_turns` to 25

## [0.18.0] - 2026-12-21

- Release v0.18.0

## [0.17.1] - 2026-12-20

* fix(cli): sync `resolved.project.workflow` in `apply_workflow_override` so startup header reflects `--workflow` overrides

## [0.17.0] - 2026-12-20

* feat(benchmark,store): persist generation/budget parameters and `repair_iterations` in `RunStore` and surface them in `BenchmarkManifest::from_run`
* feat(engine,cli): add `--time-budget <SECONDS>` and `--token-budget <TOKENS>` enforcement to `flow` and `flow loop`
* feat(prompts): keep deterministic static prefix before variable task/error sections for KV/prompt caching
* test(benchmark): add integration tests for `BenchmarkManifest::from_run` with a real SQLite `RunStore`

## [0.16.1] - 2026-12-20

- Release v0.16.1

## [Unreleased]

## [2.0.2] (2026-12-26)

* release v2.0.2


## [1.4.0] (2026-12-25)

* 09aaf1d chore(flow): complete remaining changes
* 1b52b83 fix(queue): refuse retry on done jobs, do not trip --stop-on-fail on cancelled, exit 130 on SIGINT
* 7b3d93d feat(flow): T4 — Add TempDir-isolated tests in `tests/queue_cli_test.rs` and `tests/cli_e2e_test.rs` covering retry (new pending row, original terminal row and log preserved, `retried_from_job_id`, verbatim raw args array with shell metacharacters, refusal on pending/running/unknown) and `--json` on `queue`, `queue list`, `history`, and `config show` (valid JSON, `schema_version == 1`, stable fields, no ANSI banner), then run the full targeted verification and confirm the touched-file set.
* 4803efb feat(flow): T3 — Add opt-in `--json` read commands: create `src/cli/json_output.rs` with serde output types rooted at `schema_version: 1` and stable fields (queue jobs with `id`, `status`, `repo_path`, `args_json`, `log_path`, `run_id`, `retried_from_job_id`, `created_at`/`started_at`/`finished_at`, `last_error`; history runs with `id`, `project`, `status`, `mode`, `timings`, `usage` aggregated via `list_phases`; config with resolved providers/profiles/workflows, active names, and sorted `available_names`); wire `--json` on `Commands::Queue`, `QueueAction::List`, `Commands::History`, and `ConfigAction::Show` in `src/main.rs`, `src/cli/queue.rs`, `src/cli/history.rs`, `src/cli/config.rs`, leaving default human/TOML output untouched.
* b9e8503 feat(flow): T2 — Wire `flow queue retry <id>`: add `QueueAction::Retry { id }` and its dispatch in `src/main.rs`; add `retry` and `retry_in_store` in `src/cli/queue.rs` to look up the original job, refuse unknown/`pending`/`running` ids with `FlowError::Usage`, create the new pending row via `enqueue_retry_job` with the original `repo_path` and raw `args_json` (no shell interpolation), write the startup banner to stderr and only the new numeric job id to stdout (mirroring `enqueue`).
* d88ca95 feat(flow): T1 — Add additive store foundation for retries: add `retried_from_job_id INTEGER` to `queue` in `src/store/schema.sql`; bump `SCHEMA_VERSION` 4 -> 5 with an idempotent `current_version < 5` migration (check `PRAGMA table_info(queue)` before `ALTER TABLE`); add `retried_from_job_id: Option<i64>` to `QueueJob`, centralize `QUEUE_COLUMNS` for every queue SELECT and `row_to_queue_job`, and add `enqueue_retry_job(retried_from_job_id, repo_path, args_json)` creating a `pending` row; complete compile-required `QueueJob` literals in inline tests and the `SCHEMA_VERSION` assertion.
* 6693c65 feat(flow): T4 — (Step C — remove shims, enforce status guards, regression tests) In `src/store/mod.rs` move `WHERE status = 'running'` directly into `update_run_status` and `finish_queue_job` and remove the temporary `*_if_running` wrappers; migrate their call sites in `src/cli/mod.rs` and `src/cli/queue.rs` (use `record_queue_job_stale_error` for the stale-snapshot branch so a cancelled job stays `cancelled` and update the existing `execute_job_rejects_stale_snapshot_when_job_was_cancelled` assertion in `tests/queue_cli_test.rs`). Add regression tests in `tests/store_test.rs` for the status guard (cancelled run/queue not overwritten), pid/pgid persistence, and `cancel_running_execution` reconciliation, plus tests in `tests/queue_cli_test.rs` for pid/pgid persisted by `execute_job`, `flow queue stop` graceful + orphan reconciliation, and unchanged `--watch` SIGINT semantics; all tests use isolated temp DBs.
* 2f33703 feat(flow): T3 — (Step B — `flow queue stop <id>` command) Add `QueueAction::Stop { id }` in `src/main.rs` dispatching to a new `cli::queue::stop` / `stop_in_store` in `src/cli/queue.rs`: look up the running job's stored `(pid, pgid)`, send `SIGTERM` to `-pgid`, wait a bounded grace polling the process group, escalate to `SIGKILL` if still alive, then call `store.cancel_running_execution(id)` to reconcile runs + queue to `cancelled` when the child did not; reject missing/non-running jobs and stale process IDs cleanly while keeping `queue cancel` for pending jobs unchanged.
* 64c78a9 feat(flow): T2 — (Step B — child graceful cancellation and worker process tracking) Enable `tokio` feature `"signal"` in `Cargo.toml`; in `src/cli/mod.rs` (`execute_workflow_with_bump`) install tokio SIGINT/SIGTERM tasks backed by an `AtomicBool` that mark the current `run_id` `cancelled` via `update_run_status_if_running` and the `FLOW_QUEUE_JOB_ID` queue row `cancelled` via `finish_queue_job_if_running`, then exit with code 143 (no SQLite in the POSIX handler). In `src/cli/queue.rs`, persist the spawned child's `(pid, pgid)` after `cmd.spawn()` on Unix, extend `wait_for_child` to observe job cancellation (queue status `cancelled`, distinct from `--watch` shutdown), send `SIGTERM` to `-pgid` with a short grace before `SIGKILL`, and propagate a cancellation outcome so `execute_job` neither marks `done` nor `failed` while preserving `--watch` and `--job-timeout` behavior.
* 2375091 feat(flow): T1 — (Step A — additive schema + new store API, existing contracts intact) Extend `src/store/schema.sql` `queue` table with `pid INTEGER` and `pgid INTEGER`; in `src/store/mod.rs` extend the `if current_version < 4` migration with idempotent `ALTER TABLE queue ADD COLUMN pid/pgid` alongside `idx_queue_status_repo_id`, and add new methods `set_queue_job_process(id, pid, pgid)`, `get_queue_job_process(id) -> Option<(i32, i32)>`, `is_queue_job_cancelled(id)`, `finish_queue_job_if_running(id, status, last_error)`, `update_run_status_if_running(run_id, status)`, `record_queue_job_stale_error(id, err)` (sets `last_error` without changing status), and `cancel_running_execution(id)` (guarded `cancelled` update of the running queue row and its linked running `runs` row). Leave `finish_queue_job` and `update_run_status` unchanged as temporary adapters for this step.


## [1.3.9] (2026-12-25)

* 393eb19 chore(flow): complete remaining changes
* 780c6b9 feat(flow): T3 — Add focused regression tests in `tests/engine_test.rs` with a configurable mock runner whose first PLAN call writes source-file mutations plus a `PLAN.md` with zero unchecked tasks (or no `PLAN.md`) and whose second call writes a valid `PLAN.md` with unchecked tasks; assert the retry occurs, the strict no-edit instruction appears in the retry prompt, accidental mutations are reverted when the run started clean, pre-existing user dirty work is NOT reverted (and no cleanup/retry happens on a dirty start), and a persistent zero-task PLAN fails closed with the revert note.
* 695e3b0 feat(flow): T2 — Harden `run_plan_phase` in `src/engine/mod.rs`: record `started_clean = !has_dirty_code_changes_async(&opts.repo_dir).await?` before the first PLAN invocation; treat `!plan_path.is_file()`, `plan_io::read_plan(plan_path).count_remaining() == 0`, or (`started_clean && has_dirty_code_changes_async(&opts.repo_dir).await?`) as a PLAN failure; on failure when `started_clean`, call the revert helper, remove transient `PLAN.md`/`PROGRESS.md`, emit a concise warning, and retry PLAN ONCE with the exact appended instruction `IMPORTANT: PLAN phase may ONLY create PLAN.md in the repository root. Do NOT edit, create, or delete any other file and do NOT run mutating commands. Write 2-5 unchecked tasks (`- [ ] **T1**: ...
* 1acd598 feat(flow): T1 — Add a small async helper `revert_plan_working_tree_async` (or equivalent) in `src/integrations/git.rs` that, when called solely for a clean-start run, runs `git checkout -- .` and `git clean -fd` via `run_git_async`, returning `Result<(), FlowError>` on failure and safely no-oping when `repo_dir` is not a git repo; keep existing git helpers untouched.


## [1.3.8] (2026-12-24)

* c013c35 chore(flow): complete remaining changes
* d9766a4 feat(flow): T2 — Remove the dead `global_config_path: Option<PathBuf>` field and its `Default` initializer from `ContextOptions` in `src/engine/mod.rs`, its assignment in `context_options_from` in `src/cli/mod.rs`, and the `context_options_carry_global_config_path` test that only asserts on that field; keep `custom_workflow_requires_non_none_global_config_path` and remove any imports left unused.
* 0853adc feat(flow): T1 — Make color handling and queue unit tests TTY-safe: in `src/ui/color.rs` `use_color`, treat explicit `CLICOLOR_FORCE=0` or `FORCE_COLOR=0` as a hard disable before falling back to `std::io::stdout().is_terminal()` (preserving `NO_COLOR` precedence and `=1` force-enable), add a `FORCE_COLOR=0` disable test; in `src/cli/queue.rs`, strip ANSI with `strip_ansi` in `compact_row_aligns_with_table_header_and_uses_basename` before comparing header/column offsets and in `format_summary_uses_global_counts` before asserting the exact summary string.
* 6da895a feat(flow): T2 — In `src/engine/state.rs`, add `READ_TOOL_LOOP_REPEATS = 6` and use it for the period-1 check when `tool == "read"` (keeping `SINGLE_TOOL_LOOP_REPEATS = 4` for other non-edit tools and cycle detection unchanged); update the existing period-1 assertion in `detects_repeated_single_tool_and_multi_tool_cycles_and_resets_on_edit` and add unit tests asserting 4 identical `("read", "src/db.rs")` calls do NOT trip the breaker, 6 DO, and 4 identical `("grep", "pattern")` still DO.
* 8d165fa feat(flow): T1 — In `src/runners/cli.rs`, extend `parse_opencode_json_line`'s `tool_use` hint construction so a `read` hint built from `filePath`/`path` appends `offset` and/or `limit` from `state.input` as `filePath:offset:limit`, `filePath:offset`, or `filePath::limit`, leaving hints unchanged when neither field is present and leaving `command`/`pattern` hints unchanged; add unit tests for all offset/limit hint shapes and for no-offset behavior.


## [1.3.7] (2026-12-24)

* d9b809d chore(flow): complete remaining changes
* 207f08a feat(flow): T3 — Remove the shim and cover regressions (step C): delete the lossy `ResolvedConfig` reconstruction and override replay (and now-unused imports) from `run_plan_phase` so CLI-resolved routing is the single source of truth; add a deterministic regression test in `tests/config_test.rs` that writes a global config with `[workflows.opencode]` (step `opencode` profile with `runner = "opencode"`, `model = "opencode/hy4-flash-free"`), `local-fast` (`runner = "pi-dev"`), and a project `.flow.toml` with `profile = "local-fast"`, applies CLI `--workflow opencode` in `main.rs` order (`apply_workflow_override`, `apply_profile_override`, `apply_phase_profile_overrides`), builds `ContextOptions` with `context_options_from`, and asserts the rendered startup detail line contains `opencode` / `opencode/hy4-flash-free` and does NOT contain `pi-dev` or `profile:`; also cover `--profile local-fast` (`profile: local-fast · pi-dev`) and verify the implicit `--plan-profile`/`--step-profile` detail line and `flow analyze` PLAN-phase detail line.
* f7d038a feat(flow): T2 — Migrate the PLAN-phase header call-site (step B): in `run_plan_phase` (`src/engine/mod.rs`), pass `ctx_opts.startup_details.as_deref()` to `format_startup_header_with_details` while keeping the base `mode_label` line and dim detail line; retain the existing `load_resolved_config`/`apply_workflow_override`/`apply_profile_override` replay only as the `None` fallback for legacy `ContextOptions::default()` callers.
* d040348 feat(flow): T1 — Additive routing carry (step A): add `pub startup_details: Option<String>` to `ContextOptions` (`Default`: `None`) in `src/engine/mod.rs` and populate it in `context_options_from` (`src/cli/mod.rs`) via `Some(startup_details(cfg, PhaseKind::Step))`; in `src/config/mod.rs`, make `startup_details` render phase routing whenever `resolved.active_workflow` is materialized (including an implicit workflow created by `--plan-profile`/`--step-profile`), not only when `active_workflow_name.is_some()`, so CLI phase-profile overrides are reflected while `--profile` and `flow analyze` PLAN rendering remain unchanged. Leave `run_plan_phase`'s existing override replay intact as a temporary shim.


## [1.3.6] (2026-12-24)

* 3e1ce5b chore(flow): complete remaining changes
* 2e65e67 feat(flow): T2 — In `src/config/mod.rs`, replace `startup_details` with a phase-scoped detail-line composer using `profile_for_phase`, `phase_runner_spec`, `provider_for_phase`, and `resolved.active_workflow_name` (never inspect another phase's provider; omit ` · <model>` only when no model can be determined): workflow active + `PhaseKind::Step` -> `step: <step_runner>[ · <step_model>]` plus ` | plan: same` when PLAN resolves to the same runner and model, else ` | plan: <plan_runner>[ · <plan_model>]` (no `workflow=` or `profile=`); `active_workflow_name.is_none()` (`--profile` override or profile-only `.flow.toml`) -> `profile: <active_profile_name> · <runner>[ · <model>]`, omitting `<runner> · ` when runner equals profile name (e.g. `profile: opencode · opencode/hy4-flash-free`); `PhaseKind::Plan` -> `plan: <plan_runner>[ · <plan_model>]` (or the profile-only shape). Update tests in `tests/config_test.rs` (and `tests/router_test.rs` if needed) to assert exact strings for `local-native` (step + `plan: same`), `hybrid` (plan divergence), `opencode` profile-only and `--profile` override, and `flow analyze` PLAN-phase rendering
* 5c837e6 feat(flow): T1 — In `src/ui/mod.rs`, change `format_startup_header_with_details(mode, project, details)` to emit TWO lines: line 1 remains exactly `⚡ flow v{version} · {mode} · {project}` (identical to `flow queue`), line 2 is `  {color::dim(details)}` when `details` is `Some(non-empty)` (no second line for `None` or empty), and no details text on line 1; keep `format_startup_header` delegating with `None`. Update the unit tests to assert exact two-line output with/without details and `NO_COLOR`/`CLICOLOR_FORCE` dim behavior
* 5b95762 fix(engine): carry global config path into phase-resolved config (custom workflows in PLAN phase)


## [1.3.5] (2026-12-24)

* ed8133c chore(flow): complete remaining changes
* be28263 feat(flow): T3 — Wire the details into `src/engine/mod.rs` at the existing startup header (STEP phase details via `startup_details`, plus compact `plan=<plan_profile>` hint when `profile_for_phase(Plan)` differs from `profile_for_phase(Step)`, reconstructing the `ResolvedConfig` from `load_resolved_config` and honoring `ctx_opts.project_config.workflow`/`profile` overrides) and into `src/cli/analyze.rs` (PLAN phase details), leaving `src/cli/queue.rs` untouched; then run the targeted checks and confirm the touched-file list with git
* d54bec8 feat(flow): T2 — In `src/config/mod.rs`, add `startup_details(resolved: &ResolvedConfig, phase: PhaseKind) -> String` returning `workflow=<active_workflow_name or "profile"> profile=<phase profile name> runner=<phase_runner_spec> model=<model>` where `<model>` comes from `provider_for_phase(...).model` for `native:<name>` runners or profile `model` / `runner@model` inline suffix for external CLI runners (omit `model=` only when undeterminable; never leak another phase's provider); add focused exact-string/isolation tests in `tests/config_test.rs` and/or `tests/router_test.rs` covering `local-native`, `opencode`, `hybrid` plan vs step isolation, and `--profile` override
* c6cbcce feat(flow): T1 — In `src/ui/mod.rs`, add `format_startup_header_with_details(mode: &str, project: &str, details: Option<&str>) -> String` appending ` · {color::dim(details)}` after `⚡ flow v{version} · {mode} · {project}` when `details` is `Some`, and make `format_startup_header` delegate with `None`; add focused unit tests in `src/ui/mod.rs` asserting the exact rendered string with/without details and dim behavior with `NO_COLOR`/`CLICOLOR_FORCE`


## [1.3.4] (2026-12-24)

* 4fcf4c0 chore(flow): complete remaining changes
* 4f551de feat(flow): T1 — In `src/config/mod.rs`, add a small `insert_root_comments` helper that inserts a comment block immediately before the first line starting with `[` (with a blank line separating root keys from tables), use it in `init_project_config` so `# max_turns_per_step = 25` and `# plan_gate_mode = "warn"` precede every `[table]` while clearly marking the `# error_profile = "auto"` note as belonging to `[verify]`, and remove the misleading project-level guardrail keys from `setup_global_config` so the generated global config stays valid and unambiguous.
* 76e8425 chore(flow): complete remaining changes
* ab5fccf feat(flow): T2 — Color-coded column table for `flow queue`, global status counts, active-first ordering, compact goal/age cells, and configurable per-project max_turns_per_step = 60
* 5cdfda8 feat(flow): T1 — In `src/store/mod.rs`, add `queue_status_counts(&self) -> Result<Vec<(String, i64)>, FlowError>` running `SELECT status, COUNT(*) FROM queue GROUP BY status`, and change `list_queue_jobs_filtered` ordering to `ORDER BY CASE status WHEN 'pending' THEN 0 WHEN 'running' THEN 1 WHEN 'interrupted' THEN 2 WHEN 'failed' THEN 3 WHEN 'done' THEN 4 ELSE 5 END, id DESC`. In `tests/store_test.rs`, add assertions for global status counts (including zero rows / multiple statuses) and active-first ordering with `id DESC` within the same status, while keeping the existing same-status ordering test green.


## [1.3.3] (2026-12-24)

* 17bc0e5 chore(flow): complete remaining changes
* 4211d3f feat(flow): T2 — In `tests/queue_cli_test.rs` acquire `SHUTDOWN_TEST_LOCK` in every test calling `run_queue_with_exe_options` or `execute_job` (add it to `execute_job_rejects_stale_snapshot_when_job_was_cancelled`; the two shutdown tests already hold it), and add one deterministic regression test: enqueue `/bin/sh -c "sleep 60"`, call `request_shutdown()` from a signaler thread once the job is running, run `run_queue_with_exe_options` with `job_timeout_secs = 1` and `watch = true`, assert exit within timeout + 1s with status `failed` and `last_error` containing `timed out`, resetting the shutdown flag via a Drop guard; then run the full verification chain including the 5x flake loop, e2e tests, context check, and scope confirmation.
* 86ba835 feat(flow): T1 — In `src/cli/queue.rs` make three surgical edits: (a) in `wait_for_child` evaluate `started.elapsed() >= limit` (timeout kill + `timed out after Ns`) BEFORE the `if shutdown_requested()` branch, and still enforce the limit during graceful shutdown so Ctrl-C on a healthy job lets it finish naturally while a hung job is killed; (b) replace `tee_result.and(status_result)` with `status_result.and(tee_result)` so the primary job error is never masked by a tee error; (c) remove the superfluous 5ms sleep before spawning the stderr tee thread.


## [1.3.0] (2026-12-24)

* 31ee4c7 chore(flow): complete remaining changes
* ebb6110 feat(flow): T3 — Add `Commands::Enqueue` (accepting raw trailing args via `--` without duplicating flow flags) and `Commands::Queue` (`run`, `cancel`, default list) to `src/main.rs` with parser unit tests, and add isolated CLI integration tests in `tests/queue_cli_test.rs` covering FIFO ordering, `--` arg pass-through, `cancel`, stale `running` recovery, `flock` contention, and per-repo `--stop-on-fail`
* bce16c6 feat(flow): T2 — Implement `src/cli/queue.rs` with exclusive Unix kernel `flock` guard on `<state_dir>/queue.lock` (using `libc::flock`, adding `libc = "0.2"` to `Cargo.toml` if needed), `enqueue` (validating repo path and storing raw `args_json`), `list` (displaying id, status, repo, command summary, `log_path`, `run_id`, timestamps), `cancel <id>`, and `run [--watch] [--stop-on-fail]` (reconciling stale `running` rows to `interrupted`, executing pending jobs strictly FIFO via `std::process::current_exe()` with `current_dir(&job.repo_path)`, redirecting stdout+stderr to `<state_dir>/queue-logs/<id>.log`, setting `FLOW_QUEUE_JOB_ID`, recording exit status/error, and scoping `--stop-on-fail` per `repo_path`); register `pub mod queue;` and link `run_id` via `FLOW_QUEUE_JOB_ID` in `src/cli/mod.rs`
* ae6ba7b feat(flow): T1 — Add the `queue` table (`id`, `repo_path`, `args_json`, `status` in `pending|running|done|failed|interrupted|cancelled`, `log_path`, `run_id`, `created_at`, `started_at`, `finished_at`, `last_error`) and idempotent migration (`SCHEMA_VERSION` 2 -> 3) in `src/store/schema.sql`, implement `QueueJob` and FIFO CRUD/state helpers (`enqueue_job`, `list_queue_jobs`, `get_queue_job`, `cancel_queue_job`, `next_pending_job`, `mark_queue_job_running`, `finish_queue_job`, `mark_running_queue_interrupted`, `link_queue_job_run`) in `src/store/mod.rs`, and add unit tests for FIFO ordering, cancellation, run linking, and stale `running` recovery in `tests/store_test.rs` (updating any existing `SCHEMA_VERSION` assertion if present)


## [1.2.2] (2026-12-23)

* 3a8aa12 ci(release): support manual SemVer bump via workflow_dispatch
* be336c4 fix: persist effective max turns in run parameters (#1)


## [1.0.4] (2026-12-23)

* 6145f51 feat(engine): add live tool-loop circuit breaker, turn cap abort, and pidev kill_on_drop
* 704d529 chore(flow): complete remaining changes
* 2452ed7 feat(flow): T1 — Add a unit test in the `mod tests` block of `src/engine/plan.rs` asserting `validate_plan` produces an `unsafe path` warning for a task file containing `..` (e.g. `src/../secret.rs`) and for an absolute path (e.g. `/etc/passwd`), and that a clean relative path produces no such warning
* ad6d5ac chore(flow): complete remaining changes
* c0778da feat(flow): T1 — Add unit tests in the `mod tests` block of `src/engine/plan.rs` asserting `validate_plan` emits the whole-repo lint warning for a Verify command containing `make check` and for one containing `-D warnings` (e.g. via `parse_plan` on a minimal task markdown, checking the warning text mentions the strict lint guidance); assert no such warning for a clean fast command.
* 4aaa1af chore(flow): complete remaining changes
* 8e0b88e feat(flow): T12 — (PERF-V2-03 console): In `src/ui/console.rs` `spawn_console_renderer`, optimize `line_buf` handling to avoid repeated `drain(..=nl)` + `to_string()` allocations (swap-buffer approach) while keeping identical rendered output asserted by existing console tests.
* f1f1838 feat(flow): T11 — (PERF-V2-15): In `src/doctor.rs`, run the required CLI binary checks (`check_binary` loop) concurrently via `JoinSet` while preserving the deterministic output order of `collect_checks`.
* 294f642 feat(flow): T10 — (PERF-V2-16): Add `CREATE INDEX IF NOT EXISTS idx_runs_created_at ON runs(created_at);` to `src/store/schema.sql` and ensure the store applies it on open/migrate without breaking existing store tests.
* b7881df feat(flow): T9 — (PERF-V2-07, PERF-V2-09): Cache the canonicalized `repo_dir` per runner/step in `src/runners/native.rs` (avoid repeated `fs::canonicalize` in parallel tool dispatch paths) and reduce per-call clones (`repo_dir`, `pre_exec`, args) in the read-only batch executor.
* 14296e2 feat(flow): T8 — (PERF-V2-06, PERF-V2-10, PERF-V2-11): In `src/runners/native.rs`, make `use_streaming`/`send_stream_options` runner-level state cached across steps (interior mutability, keeping `NativeOpenAiRunner::run` signature unchanged), switch the SSE stream timeout to a read-idle timeout that does not kill slow-but-active streams, and eliminate the per-line `Vec<u8>` drain allocation in `consume_sse_stream_bytes` (slice-based line scanning); preserve existing SSE fallback/stream-options-rejection test behavior.
* e8c4fab feat(flow): T7 — (PERF-V2-02, PERF-V2-03): In `src/runners/native.rs` step loop, cap the `run_cmd` output injected into recent (kept-recent) tool messages and avoid unnecessary per-turn cloning of `tools`/`messages` (build request body by reference/clone-once instead of re-cloning the full message vector each turn).
* 6ddaa2b feat(flow): T6 — (PERF-V2-13, PERF-V2-14): In `src/runners/tools.rs`, extend `should_skip_walk_dir`/walk to also skip `.next`, `dist`, `build`, `.venv`, `vendor` (honor `.gitignore` where feasible), add a per-file size cap in `grep`, and remove per-line `to_lowercase()` allocations (compare via `eq_ignore_ascii_case` on ASCII or precomputed lowercase needle); update/extend the in-module grep/find tests and add unit tests for the new ignore rules.
* ad122be feat(flow): T5 — (PERF-V2-17, PERF-V2-18): Add `tools_ms` and real `llm_ttft_ms` tracking to `RunControlState` (`src/engine/state.rs`): measure ToolStart→ToolEnd durations and TurnStart→first Thinking/TextDelta/ToolStart latency from the event stream (internal timing without breaking `PartialEq`/`Eq` derives or existing assertions); surface into phase timings where `invoke_phase` consumes the state in `src/engine/mod.rs` so pi-dev/cli runs record real timings.
* 9a62138 feat(flow): T4 — (PERF-V2-12): In `src/engine/mod.rs` `repo_file_map`, replace goal-based `rank_repo_files` reordering with a deterministic alphabetical sort so the PLAN prompt preserves KV prefix cache across runs (keep `rank_repo_files` in packer untouched for its other callers).
* 09e7b39 feat(flow): T3 — (PERF-V2-05): In `src/engine/mod.rs` `run_complete_phase` auto-repair, pre-load compact snippets of files referenced in the verify error output (reuse existing `src/context/packer.rs` helpers) and append them to the repair prompt so the model does not rediscover them with tool turns.
* 4839448 feat(flow): T2 — (PERF-V2-08): Throttle/optimize `detect_repetition_loop` so per-SSE-chunk invocation no longer allocates a `Vec<usize>(~4096)` nor scans O(W^2) from scratch: use a bounded incremental check (e.g. early-exit on tail-only rescan with cached char offsets or a cheap prefilter) while preserving the exact public signature `detect_repetition_loop(&str, usize, usize) -> bool` and existing guard semantics asserted in tests.
* 635d2a0 feat(flow): T1 — (PERF-V2-01): Extend `split_system_user_prompt` in `src/runners/native.rs` so `DYNAMIC_SECTION_MARKERS` also matches `'\nRequirement:'`, `'\nUser request:'`, and `'\nUser idea:'` (earliest-match wins, same trim semantics); add targeted unit tests for the new markers plus existing `## Active Task` behavior.


## [1.0.3] (2026-12-22)

* 4636ad6 fix(plan,metrics,tests): add ToolAccess::PlanOnly, wire llm_ttft_ms, fix ETXTBSY flake
* c56a610 chore(flow): complete remaining changes
* 58346b7 feat(flow): T10 — Fix token usage capture/parsing (`input_tokens`, `output_tokens`, `reasoning_tokens`, `cached_tokens`) on CLI and native/SSE adapters so phases are not recorded with `in=0, out=0`, and shorten unnecessarily long `sleep 5` timeout tests to fast anti-flake durations (e.g. `sleep 1` with `200ms` timeout) (`PERF-34`).
* e92a4fc feat(flow): T9 — Eliminate blocking calls in async Tokio paths, parallelize provider HTTP checks in `doctor` with deterministic output ordering, add `[profile.release]` (`lto = "thin"`, `codegen-units = 1`, `strip = true`), narrow `tokio` features from `"full"` to used features, and drop unused `reqwest` `"multipart"` feature (`PERF-20`, `PERF-26`, `PERF-32`). Convert async-path git spawns (including `deploy.rs` `git push`) to `tokio::process::Command` with `kill_on_drop(true)` and explicit timeout, and move blocking `std::fs`/stdin work off async threads.
* 0b6d4d8 feat(flow): T8 — Optimize engine orchestration, caching, hooks, deterministic handoff, verify diagnostics, and per-phase observability (`PERF-02` engine, `PERF-06` engine, `PERF-12`, `PERF-13`, `PERF-14`, `PERF-21` engine, `PERF-22`, `PERF-23`, `PERF-24`, `PERF-25` engine, `PERF-31`, `PERF-33` engine). Align dynamic prepends in `src/engine/mod.rs`; pass `ToolAccess::ReadOnly` to Plan; implement deterministic Rust HANDOFF snapshot without launching a full LLM session; pass full bounded output to `extract_verify_diagnostics` in `run_step_verify` and `flow complete` auto-repair; cache `is_git_repo`, git status snapshot, `PLAN.md`/`PROGRESS.md` state, skill index, and single `RunStore` connection per run; skip redundant `verify.gate` in `complete` on clean unchanged HEAD; preserve truncated stdout/stderr in `hooks.rs` `failure_outcome`; pass `Some(&ctx_opts.hooks.pre_exec)` in `run_step_verify`; raise `mpsc::channel` capacity to 512+; record distinct `phases` rows (`plan`, `step`, `triage`, `handoff`, `complete`) with timing breakdown surfaced in run summary.
* 21294a9 feat(flow): T7 — Harden `RunStore` SQLite schema, pragmas, `user_version`-guarded migrations, `idx_phases_run_id`, phase timing breakdown columns (`pack_ms`, `llm_ttft_ms`, `llm_total_ms`, `tools_ms`, `verify_ms`, `git_ms`, `human_wait_ms`), and eliminate N+1 phase summaries in `flow history` with a JOIN/aggregated query (`PERF-25` store/schema/history, `PERF-33` store/history). Add migration and N+1-free summary tests in `tests/store_test.rs`.
* 1fb6a19 feat(flow): T6 — Reuse `TempDir` skill staging across steps in `PiDevRunner`, preserve full command hint for verify matching in `pidev.rs`, pre-format `repo_dir.display()` outside tool loops, and batch `stdout().flush()` in `src/ui/console.rs` (`PERF-11` pidev/console, `PERF-19`, `PERF-21` console, `PERF-29`). Keep console truncation at 60/120 chars strictly for display rendering.
* 1198dfd feat(flow): T5 — Implement SSE streaming (`stream: true`) with usage fallback, `llm_ttft_ms` measurement, intra-turn timeout/repetition guard, and reused `reqwest::Client` connection pooling in `NativeOpenAiRunner` (`PERF-17`, `PERF-18`). Assemble `delta.content`, `delta.reasoning_content`, and `delta.tool_calls` by index, emit `TextDelta`/`ThinkingDelta` live, fall back cleanly when endpoint rejects `stream_options` or returns non-stream JSON, and test SSE streaming + fallback + TTFT.
* d1227a9 feat(flow): T4 — Upgrade `NativeOpenAiRunner` turn/message handling (`PERF-03`, `PERF-04` runner, `PERF-05`, `PERF-07` runner, `PERF-10`, `PERF-11` native, `PERF-30`). Split initial `role: "system"` static prefix and `role: "user"` dynamic task; omit `cache_prompt` JSON field when `None` and send `true` when `Some(true)`; honor `req.thinking` explicitly (mapping `off`/`none`, `minimal` -> `low`, fallback to `provider.reasoning_effort` only when `None`); add rolling compaction/pruning preserving OpenAI `tool_call`/`tool_result` pairing and dedup identical `read_file` calls within a step when unmodified; return explicit tool error on malformed/truncated JSON tool args (including `finish_reason == "length"`); run read-only tool calls in parallel preserving order while keeping mutating/shell calls sequential; pass full untruncated command hint for verify matching; change `read_only_tool_names()` to return `&'static [&'static str]`. Add targeted tests in `tests/native_runner_test.rs`.
* 8e6928f feat(flow): T3 — Add `ProviderConfig.cache_prompt: Option<bool>`, raise default `max_tokens` to `8192`, add lazy `OnceLock` schema caching and missing native tools (`edit_file`, `grep`, `find`, `read_file` `offset`/`limit` with total line count), invalidate `already_verified` on `edit_file`, and instruct `prompts/step.md` to prefer `edit_file` (`PERF-04` config, `PERF-06` tools, `PERF-07` config, `PERF-09`, `PERF-15`). Remove stale doc reference to `assemble_prompt` in `src/runners/tools.rs`. Expose `grep` and `find` in `ReadOnly` and `Full`; expose `edit_file` in `Full`.
* 64de545 feat(flow): T2 — Replace exponential `**` glob backtracking with linear DP/iterative slice matching (no `String` allocations) and optimize `file_rank` / `slice_to_char_budget` allocations (`PERF-27`, `PERF-28`). Add an anti-catastrophic-backtracking unit test for `glob_matches`, replace `format!("/{d}")` in `file_rank` with static `&'static [&'static str]`, and do a single `.char_indices()` scan in `slice_to_char_budget`.
* 1169fe1 feat(flow): T1 — Reorder `pack_context` and prompt templates for strict prefix-cache stability, remove dead `assemble_prompt`, unify token estimation with incremental counting, and verify dynamic `max_files_per_step` granularity in `prompts/plan.md` (`PERF-01`, `PERF-02` prompts, `PERF-08`, `PERF-16`). Move goal placeholder `$@` to the tail of `prompts/plan.md`, `prompts/analyze.md`, and `prompts/craft_questions.md`; keep static/semi-static sections first and dynamic `PROGRESS.md` / `Active Task` / `verify_feedback` last in `pack_context` with deterministic sorted file order; unify `estimate_tokens` / `approx_tokens` into one helper and track incremental tokens; update `src/runners/tools.rs` doc comment only if needed in T3.


## [0.16.0] (2026-12-20)

* feat(benchmark): add `flow.benchmark.manifest/v1` schema, `RunStore::list_phases`, and `flow benchmark schema|manifest` subcommands

## [0.15.3] (2026-12-20)

* 595d761 feat(runners,store): add UsageAdapter pattern for pi-dev/CLI/OpenAI and persist phase tokens


## [0.15.2] (2026-12-19)

* ea96ede fix(store): record phase start/end for runs so flow history shows phase metrics


## [0.15.1] (2026-12-19)

* ad6a60c feat(store): persist per-phase token usage columns and surface totals in flow history


## [0.15.0] (2026-12-19)

* c314b5e feat(context,native): dynamic context budget, symbol-focused truncation, ranked file map, and turn/usage telemetry


## [0.14.3] (2026-12-19)

* 21a6169 feat(ui): print compact startup header on all commands (goal, loop, complete, analyze)


## [0.14.2] (2026-12-19)

* 91be155 feat(ui): print compact single-line version/mode/project header on startup


## [0.14.1] (2026-12-19)

* fa86964 fix(ui): compact banner rule and turn timestamp for mobile terminals


## [0.14.0] (2026-12-19)

* beda0e6 feat: add complete verify auto-repair, context sync prompt, and history phase metrics


## [0.13.3] (2026-12-19)

* 17d682a fix(plan): preserve || and | operators inside task titles


## [0.13.2] (2026-12-19)

* 96d672e fix(plan): include existing tests asserting on modified return values/errors


## [0.13.1] (2026-12-19)

* 2c471da feat(context): add ADR template support with Date and Scope sections


## [0.13.0] (2026-12-19)

* 545876a feat(context): add generic context layer with CONTEXT.md, ADRs, glob rules, and CLI
* 1ed0a76 docs: refer to project as flow instead of pi-flow


## [0.12.4] (2026-12-18)

* 5a1c065 docs: update manual with workflows/profiles and add GitHub release workflow


## [0.12.3] (2026-12-18)

* e1a16ec fix(progress): update Next task line after step completion and drop TUI from README


## [0.12.2] (2026-12-18)

* 6f28bb3 perf(plan): avoid duplicate final verify task and normalize PROGRESS.md goal
* 641de46 fix(plan): parse multiline wrapped task lines with Files and Verify
* fee55cb chore(release): v0.12.1
* dbb17c5 fix(engine): retry /plan once when PLAN.md is not written on first attempt
* aebcd12 chore(release): v0.12.0
* d42ce97 feat(workflows): add WorkflowConfig per-phase profile orchestration and --workflow CLI
* 2b14586 chore(release): v0.11.3
* 4646221 feat(config): add flow setup --upgrade and flow config upgrade/show --profile
* 5b62489 chore(release): v0.11.2
* 26be5f5 feat(cli): add --plan-profile and --step-profile overrides
* 8b880fd chore(release): v0.11.1
* 4475929 feat(profiles): support per-profile model and runner@model for pi-dev, agy, and opencode
* 3909b32 chore(release): v0.11.0
* 93be899 feat(profiles): make prompt budget, file-per-step limit, and plan granularity profile-driven
* 4a1413d chore(release): v0.10.6
* d9222b2 fix(engine): always run Verify command even when task requires no file edits
* e423a84 chore(release): v0.10.5
* 173476a fix(engine): retry up to 2x on Verify or no-op step and clarify truncated file headers
* 1a755d0 chore(release): v0.10.4
* 28b96b2 fix(engine): log Verify output, retry once with feedback, and avoid next lint
* 18e4ee1 chore(release): v0.10.3
* 920ac0a fix(agy): use --dangerously-skip-permissions in headless agy adapter
* 9ba0528 chore(release): v0.10.2
* 2ee0480 feat(cli): support --profile override on flow, loop, and complete
* ba69263 chore(release): v0.10.1
* a0ab74e fix(version): prioritize feat/minor over docs/patch signals in auto bump
* 1c3f553 chore(release): v0.10.0
* c90434f feat(version): add optional SemVer bump step and --bump flag to flow complete
* 8263968 chore(release): v0.9.3
* 61bf522 refactor(ui): remove unused ratatui TUI and crossterm dependencies
* 7c510b7 chore(release): v0.9.2
* b0cf72c feat(spec): use daily sequential numbering YYYY-MM-DD-01-<slug>.md for archived specs
* d807a52 chore(release): v0.9.1
* 0a2b656 feat(packer,plan): pre-pack inline file refs and enforce task-level type-check in plan prompt
* 9f6d7d5 chore(release): v0.9.0
* 39658ca feat(engine): add deterministic Plan Gate and line-ref support in context packer
* 96afe0f chore(release): v0.8.3
* 36790e1 fix(engine): make step auto-commits non-fatal with --no-verify and log run_failed events
* ad3d876 chore(release): v0.8.2
* 82ed1b5 fix(plan): ignore unquoted prose Verify lines and enforce backticked commands
* a79b87d chore(release): v0.8.1
* 76c161e refactor(memory): remove sapiens integration
* 4f3c5e9 chore(release): v0.8.0
* 29a02ea feat(spec): add flow archive command and archive step to complete pipeline
* 1744586 chore(release): v0.7.1
* 7799380 fix(plan,engine): handle verify-only tasks and backtick Verify commands
* 4519635 chore(release): v0.7.0
* 0fcba64 perf(engine): skip redundant double-verify and align PLAN/Step toolset for KV cache
* c65e852 chore(release): v0.6.1
* 23357e2 perf(plan,packer): inject repo file map, auto-init PROGRESS.md, and label complete snippets
* 18c4ba8 chore(release): v0.6.0
* 6db7d9b perf(engine): automate step bookkeeping, cap preloaded file snippets, and add turn telemetry
* 238d41b docs: point repository URLs to github.com/gi4nks/flow
* 2087a61 fix(config): use ~/.config/flow on macOS and Linux consistently
* cd4c5e1 chore(oss): sanitize local defaults, add MIT license, English docs, and GitHub CI
* 5d76db2 chore(release): v0.5.0
* 1c7d1e7 feat(ui): colorize and format PLAN task lists and Next lines
* 0923c69 chore(release): v0.4.0
* 1fde327 feat(ui): format and colorize streamed LLM Markdown output
* 8fefbd4 chore(ui): standardize English output and structured phase delimiters
* de191c2 feat: add interactive 1-shot flow craft command
* cfdeb28 fix(complete): run declarative pipeline when git.remote is set and guard push on git repo
* badbd0e feat(picot): render Markdown analysis reports to safe HTML
* d6c684e feat: add read-only flow analyze command with PicoT and --out support
* 2cdcaa0 fix(memory): skip sapiens requests when sapiens_url is empty
* d4d344b fix(git): use git add -A + reset for PLAN/PROGRESS so gitignored files do not fail


## [0.12.1] (2026-12-18)

* dbb17c5 fix(engine): retry /plan once when PLAN.md is not written on first attempt


## [0.12.0] (2026-12-18)

* d42ce97 feat(workflows): add WorkflowConfig per-phase profile orchestration and --workflow CLI


## [0.11.3] (2026-12-18)

* 4646221 feat(config): add flow setup --upgrade and flow config upgrade/show --profile


## [0.11.2] (2026-12-18)

* 26be5f5 feat(cli): add --plan-profile and --step-profile overrides


## [0.11.1] (2026-12-18)

* 4475929 feat(profiles): support per-profile model and runner@model for pi-dev, agy, and opencode


## [0.11.0] (2026-12-18)

* 93be899 feat(profiles): make prompt budget, file-per-step limit, and plan granularity profile-driven


## [0.10.6] (2026-12-17)

* d9222b2 fix(engine): always run Verify command even when task requires no file edits


## [0.10.5] (2026-12-17)

* 173476a fix(engine): retry up to 2x on Verify or no-op step and clarify truncated file headers


## [0.10.4] (2026-12-17)

* 28b96b2 fix(engine): log Verify output, retry once with feedback, and avoid next lint


## [0.10.3] (2026-12-17)

* 920ac0a fix(agy): use --dangerously-skip-permissions in headless agy adapter


## [0.10.2] (2026-12-17)

* 2ee0480 feat(cli): support --profile override on flow, loop, and complete


## [0.10.1] (2026-12-17)

* a0ab74e fix(version): prioritize feat/minor over docs/patch signals in auto bump


## [0.10.0] (2026-12-17)

* c90434f feat(version): add optional SemVer bump step and --bump flag to flow complete


## [0.9.3] (2026-12-17)

* 61bf522 refactor(ui): remove unused ratatui TUI and crossterm dependencies


## [0.9.2] (2026-12-17)

* b0cf72c feat(spec): use daily sequential numbering YYYY-MM-DD-01-<slug>.md for archived specs


## [0.9.1] (2026-12-17)

* 0a2b656 feat(packer,plan): pre-pack inline file refs and enforce task-level type-check in plan prompt


## [0.9.0] (2026-12-17)

* 39658ca feat(engine): add deterministic Plan Gate and line-ref support in context packer


## [0.8.3] (2026-12-16)

* 36790e1 fix(engine): make step auto-commits non-fatal with --no-verify and log run_failed events


## [0.8.2] (2026-12-16)

* 82ed1b5 fix(plan): ignore unquoted prose Verify lines and enforce backticked commands


## [0.8.1] (2026-12-16)

* 76c161e refactor(memory): remove sapiens integration


## [0.8.0] (2026-12-15)

* 29a02ea feat(spec): add flow archive command and archive step to complete pipeline


## [0.7.1] (2026-12-15)

* 7799380 fix(plan,engine): handle verify-only tasks and backtick Verify commands


## [0.7.0] (2026-12-15)

* 0fcba64 perf(engine): skip redundant double-verify and align PLAN/Step toolset for KV cache


## [0.6.1] (2026-12-15)

* 23357e2 perf(plan,packer): inject repo file map, auto-init PROGRESS.md, and label complete snippets


## [0.6.0] (2026-12-15)

* 6db7d9b perf(engine): automate step bookkeeping, cap preloaded file snippets, and add turn telemetry
* 238d41b docs: point repository URLs to github.com/gi4nks/flow
* 2087a61 fix(config): use ~/.config/flow on macOS and Linux consistently
* cd4c5e1 chore(oss): sanitize local defaults, add MIT license, English docs, and GitHub CI


## [0.5.0] (2026-12-14)

* 1c7d1e7 feat(ui): colorize and format PLAN task lists and Next lines


## [0.4.0] (2026-12-14)

* 1fde327 feat(ui): format and colorize streamed LLM Markdown output
* 8fefbd4 chore(ui): standardize English output and structured phase delimiters
* de191c2 feat: add interactive 1-shot flow craft command
* cfdeb28 fix(complete): run declarative pipeline when git.remote is set and guard push on git repo
* badbd0e feat(picot): render Markdown analysis reports to safe HTML
* d6c684e feat: add read-only flow analyze command with PicoT and --out support
* 2cdcaa0 fix(memory): skip sapiens requests when sapiens_url is empty
* d4d344b fix(git): use git add -A + reset for PLAN/PROGRESS so gitignored files do not fail


## [0.2.0] (2026-12-13)

- **Rust Orchestrator & Daemon (`pi-flowd`)**: Single binary replacing Bash v1 scripts (preserved in `legacy/`).
- **Hierarchical TOML Config**: `~/.config/pi-flow/config.toml` + `.pi-flow.toml` with strict `deny_unknown_fields`, `pi-flow init`, `pi-flow config show`, `pi-flow doctor`.
- **Hybrid Execution & Context Diet**: `PiDevAdapter` (NDJSON + isolated `--no-skills --skill`), `NativeOpenAiRunner` (5 safe tools), `GenericCliAdapter` (`opencode`, `codex`, `lens`), `SkillSelector` (1–3 skills), `ContextPacker` (token budget).
- **Harriet & Ecosystem**: `HarrietPolicyGate` (`enforce`/`observe`), native PicoT publisher with SHA-256 verification, `ph`/Sapiens memory integration, `CatoGate`, Git/Deploy pipeline.
- **Daemon & Web UI**: `axum` HTTP/SSE + SQLite WAL `RunStore`, `status`/`attach`/`approve`/`cancel`, lightweight dashboard at `/`, `systemd`/`launchd` service files.

## [0.1.0] (2026-12-13)

- **Bash/Node v1 Baseline**: `bin/pi-flow`, `bin/pi-loop`, `bin/plan-to-picot.mjs`, `install.sh`, and `prompts/{plan,step,handoff,complete}.md` (preserved in `legacy/` and tagged `v0.1.0`).
