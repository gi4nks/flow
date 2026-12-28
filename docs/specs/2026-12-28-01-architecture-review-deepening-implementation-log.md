# 2026-12-28 — Architecture review deepening: implementation log

Execution log of the five refactoring candidates from
`docs/pi-flow-architecture-review.html`. Each step was implemented, verified
(`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`),
and timed wall-clock by the executing agent, to measure the cost of deepening
each Seam.

## Step timings (wall clock, agent-measured)

| Step | Candidate | Elapsed | Verification result |
|------|-----------|---------|---------------------|
| C1 | Extract `QueueGraph` deep module from `cli/queue.rs` | 864 s | fmt ✓ clippy ✓ 459 tests ✓ |
| C2 | Split `runners/native.rs` into `sse.rs` / `budget.rs` / `tool_policy.rs` | 1397 s | fmt ✓ clippy ✓ 459 tests ✓ |
| C3 | Decompose `store/mod.rs` into `runs.rs` / `queue.rs` / `stats.rs` behind `RunStore` | 950 s | fmt ✓ clippy ✓ 459 tests ✓ |
| C4 | Move clap surface to `cli/args.rs`; tests to `tests/cli_args_test.rs`; `main.rs` pure wiring | 325 s | fmt ✓ clippy ✓ 459 tests ✓ |
| C5 | Unify duplicated shutdown/sleep helpers via shared `shutdown_step` core | 152 s | fmt ✓ clippy ✓ 459 tests ✓ |

Total implementation time: ~3688 s (~61 min), excluding the initial analysis
phase. Test count stayed constant at 459 (no test deleted; C4 moved 8 inline
binary tests into the integration suite).

## What changed, step by step

### C1 — `src/cli/graph.rs` (new, 749 lines)

- Moved out of `src/cli/queue.rs`: `GraphSubmitJsonOutput`, `parse_graph_plan`,
  `parse_graph_plan_with_known_labels`, `expect_object`, `check_keys`,
  `validate_graph_dependencies`, `resolve_graph_external_labels`,
  `default_allowed_roots`, `submit_graph_plan`, plus the 7 graph-related tests.
- `cli/queue.rs`: 3403 → 2691 lines (now 2704 after C5).
- Fixed the Leakage: `cli/analyze.rs` now imports `super::graph::*` (peer seam)
  instead of reaching into `super::queue::*`; `main.rs` calls
  `cli::graph::submit_graph_plan`.
- Shared enqueue helpers (`canonicalize_existing_dir`, `normalize_job_label`,
  `with_auto_bump`, `label_to_job_id`) stayed in `queue.rs` as `pub(crate)`.

### C2 — `src/runners/{sse,budget,tool_policy}.rs` (new)

- `sse.rs` (671 lines): `RepetitionGuard`, `detect_repetition_loop`,
  `AssembledToolCall`, `TurnCompletion`, SSE line/stream consumption,
  `parse_sse_payload_str`, non-stream JSON turn parsing, plus the
  `sse_parser_test` module.
- `budget.rs` (414 lines): turn-cap constants, `estimate_messages_tokens`,
  `should_prune_tool_results*`, `prune_old_tool_results`, `cap_run_cmd_output`,
  `resolve_max_tool_turns`, `tool_call_label`, plus 6 moved tests.
- `tool_policy.rs` (357 lines): `READ_ONLY_TOOL_NAMES`, `tool_allowed`,
  `filter_tool_definitions`, `format_tool_hint`, `failed_call_signature`,
  `format_tool_error_message`, `sort_json_keys`, plus 15 moved tests.
- `native.rs`: 2566 → 1188 lines (runner adapter only). Re-exports the moved
  public items so every existing `flow::runners::native::*` path (config,
  engine, integration tests) keeps working unchanged.

### C3 — `src/store/{runs,queue,stats}.rs` (new)

- `mod.rs` (649 lines) keeps the `RunStore` facade, `open()`/migrations,
  `lock_conn`, `map_sql`, schema constants, and the test module; re-exports all
  public types so `crate::store::*` paths are unchanged.
- `runs.rs` (786 lines): run/phase/event/artifact types + persistence methods +
  timings formatting.
- `queue.rs` (835 lines): `QueueJob`/`GraphJobNode`, claim logic, dependency
  propagation, cycle detection, row mapping (ADR 014/018).
- `stats.rs` (145 lines): read-only stats snapshot (ADR 017).
- No interface change: zero consumer edits.

### C4 — `src/cli/args.rs` (new, 333 lines) + `tests/cli_args_test.rs` (new, 444 lines)

- `Cli`, `Commands`, `QueueAction`, `parse_slots`, `parse_days` moved from the
  binary into the library (ADR 012 CLI/Engine split completed).
- The 8 inline clap-parsing tests moved to the integration suite.
- `main.rs`: 1077 → 301 lines (pure `main`/`run`/`dispatch` wiring).

### C5 — unified shutdown polling in `cli/queue.rs`

- Both schedulers now poll through one `shutdown_step(&mut Duration)` core;
  `sleep_with_shutdown` (sync, sequential scheduler) and
  `sleep_with_shutdown_async` (async, parallel slots) are thin wrappers. The
  ADR 014 SIGINT contract now lives in one place.

## Notes for future sessions

- `native.rs` still owns prompt shaping (`split_system_user_prompt`,
  `resolve_reasoning_effort`) and the runner loop; further splitting is
  optional (speculative candidate in the review).
- `store::RunStore` remains the single persistence Seam; submodules are private.
- All public import paths were preserved via re-exports; no test files needed
  changes except the C4 test relocation.