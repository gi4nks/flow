# ADR 019: Read-only graph-plan generation from `flow analyze --graph`

- **Status**: accepted
- **Date**: 2026-12-26

## Context
ADR 018 introduced a deterministic graph submission contract (`flow queue graph`,
`flow enqueue --graph`) with strict schema validation, canonicalized repo roots,
argv-array-only args, topological ordering, atomic insertion, and transitive failure
propagation. Constructing a valid multi-repository plan by hand is error-prone:
a producer must know the exact `schema_version: 1` shape, resolve absolute repo
paths, choose minimal cross-repo ordering edges, and inject `--bump auto` into
workflow args (ADR 015). Keeping analysis strictly read-only also matters: an
analysis response must never mutate `runs.db`, `PLAN.md`, `PROGRESS.md`, or the
working tree, and human-readable banners must not contaminate machine-readable
JSON output.

## Decision
1. **`--graph` on `flow analyze`** — `Commands::Analyze` gains `#[arg(long)] graph:
   bool` in `src/main.rs` and dispatches to `cli::analyze::run_with_options(...,
   graph)` (the temporary `run` shim is removed once call sites are migrated).
   `--graph` keeps the same read-only `ToolAccess::ReadOnly` runner path and
   `PhaseKind::Plan` timeout as normal analysis; `flow enqueue --graph` and
   `flow queue graph` remain the only commands that write queue rows.
2. **Dedicated prompt contract** — `prompts/analyze_graph.md`, embedded in
   `src/prompts.rs` as `analyze_graph`, instructs the model to inspect only what
   is needed and emit exactly one fenced ```json block with
   `{"schema_version": 1, "nodes": [{"label", "repo", "args", "after"}]}`.
   Rules require unique non-numeric labels, existing absolute `repo` directories,
   `args` as an argv array of separate strings (no shell), `after` referencing
   only intra-graph labels or positive job IDs, shared libraries before consumers
   with minimal true ordering edges, and no extra fields or files.
3. **Shared deterministic validation, no enqueue** — `src/cli/analyze.rs` provides
   `extract_graph_json` (prefers a fenced ```json block, falls back to a bare JSON
   object, and reports a raw-report snippet when missing or invalid) and
   `build_graph_plan`. The latter reuses `cli::queue::parse_graph_plan` and
   `validate_graph_dependencies` (ADR 018), so canonicalization, allowed roots,
   `--bump auto` injection, unknown-label rejection, and cycle detection behave
   identically to `flow queue graph`. Output is pretty JSON in deterministic
   topological order, ready to pass directly to `flow queue graph` or
   `flow enqueue --graph`; no store is opened and no rows are inserted.
4. **Machine-readable stdout** — in graph mode, startup header, phase banner,
   finish timing, `Topological order: <labels>` summary, and save confirmation
   are emitted to stderr; stdout carries pure JSON (or is empty if `--out` is
   set, with the same JSON written to the file). Non-graph analysis output is
   unchanged.

## Consequences
- Positive: the ADR 018 graph contract is produced from an ad-hoc natural-language
  request with one shared validator and zero duplicated parsing rules; the plan is
  reviewable before submission and cannot enqueue anything implicitly.
- Negative: graph-plan generation still depends on the model obeying the prompt
  contract, so extraction and ADR 018 validation remain strict fail-closed gates;
  a generated plan with disallowed repos or cycles must be corrected or regenerated.

## Scope / Files
- `prompts/analyze_graph.md`, `src/prompts.rs` (embedded prompt and tests)
- `src/cli/analyze.rs` (`extract_graph_json`, `build_graph_plan`,
  `topological_order_summary`, `run_with_options`, unit tests)
- `src/main.rs` (`--graph` flag, dispatch, parse tests)
- `tests/analyze_graph_test.rs` (mocked read-only NDJSON runner, DAG parity with
  `flow queue graph`, `--bump auto`, stderr summary, cycle/unknown-label/invalid
  input errors)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
