# ADR 018: Deterministic job dependencies and atomic graph submission

- **Status**: accepted
- **Date**: 2026-12-26

## Context
`flow enqueue` and `flow queue run` previously expressed only FIFO order (or up to four
independent jobs with `--slots`), so multi-step work across repositories had to be
sequenced externally by scripts or ad-hoc polling. Adding an external scheduler would
introduce a second lock/coordinator and break the single `queue.lock` ownership model
(ADR 014). Graph submission also needed all-or-nothing semantics: a cycle, unknown
reference, or disallowed repo must not leave a partially enqueued graph behind, and a
blocked job must never occupy a coordinator slot or stall unrelated repositories.

## Decision
1. **Additive schema migration `5 -> 6`** — `SCHEMA_VERSION: i32 = 6` in
   `src/store/mod.rs`; `queue` gains `label TEXT` and `depends_on_json TEXT` in
   `src/store/schema.sql`. The `if current_version < 6` migration is idempotent and
   non-destructive, guarded by `PRAGMA table_info(queue)` column-existence checks.
   `depends_on_json` stores an optional sorted, deduplicated JSON array of positive job
   IDs (`parse_depends_on_ids`). `QUEUE_COLUMNS`, `row_to_queue_job`, `QueueJob`, and
   `QueueJobJson` gain `label: Option<String>` and `depends_on_json: Option<String>`;
   `JSON_SCHEMA_VERSION` stays `1` for `flow queue --json` compatibility.
2. **`--label` and `--after` on `flow enqueue`** — `--label <NAME>` is trimmed,
   non-empty, non-numeric, and unique among active (`pending`/`running`) jobs via
   `active_job_labels`. `--after <id1,id2,...>` accepts comma-separated positive integer
   IDs and already-known labels (resolved to the highest-ID job owning that label),
   sorted/deduplicated into `depends_on_json`. Unknown IDs/labels, self-reference, and
   terminal non-`done` dependencies (`failed`, `cancelled`, `interrupted`) are rejected
   with a `FlowError::Usage` error. `with_auto_bump` still injects `--bump auto` into
   workflow args, leaving non-workflow subcommands untouched.
3. **Graph CLI contract** — `flow queue graph <plan.json>` and
   `flow enqueue --graph <plan.json>` (mutually exclusive with `--label`, `--after`,
   and positional args) read `{schema_version: 1, nodes: [{label?, repo, args:
   string[], after?: (string|number)[]}]}`. Validation is strict and deterministic:
   exact allowed/required keys, non-empty `nodes`, unique non-numeric labels, existing
   canonicalized `repo` directories under allowed roots (default: current directory),
   `args` as a non-empty string array only (no shell interpolation), and `with_auto_bump`
   per node. `after` entries may be intra-graph labels, existing queue labels, or
   positive integer IDs. `validate_graph_dependencies` performs a deterministic Kahn
   topological sort (BTreeSet/BTreeMap ordering), rejecting unknown references,
   self-references, and cycles with `dependency cycle detected in graph plan
   involving: <labels>`.
   Allowed roots default to `default_allowed_roots(cwd)`: canonicalize `cwd`, walk up
   to the nearest ancestor containing monorepo root markers (`commons/` directory,
   `AGENTS.md`, or `/srv/data/Projects/github/gi4nks`), and deduplicate canonical
   roots; when no marker matches, fall back to `cwd` only. Repeatable
   `--allow-root <DIR>` on `flow queue graph` and `flow enqueue --graph` overrides
   the defaults entirely. Paths are still canonicalized (`fs::canonicalize`) and must
   stay within an allowed root, so arbitrary absolute paths and symlink escapes remain
   rejected.
4. **Atomic graph submission** — `submit_graph_jobs` resolves all `after` labels to
   precomputed new IDs and inserts every node in ONE `BEGIN IMMEDIATE` transaction,
   re-checking active label duplicates and terminal non-`done` existing dependencies,
   running `detect_graph_cycles`, then committing all rows or none. It prints a
   `label -> id` mapping (or, with `--json`, an ANSI-free envelope
   `{"schema_version": 1, "mapping": {"<label>": <id>}}`).
5. **Coordinator ready-set and propagation** — `claim_next_pending_job` runs inside
   `BEGIN IMMEDIATE`: it first calls `propagate_failed_dependencies` to a fixed point,
   then selects the lowest-id pending candidate outside excluded repos whose every
   `depends_on_json` ID has status `done`, marking it `running`. Any `failed`,
   `cancelled`, `interrupted`, or missing dependency marks the dependent `failed` with
   `last_error = "dependency #<id> did not complete (<status>)"` and propagates to
   transitive descendants without occupying a slot. Blocked pending jobs do not consume
   slots or block other repos; `--slots 1..=4`, per-repo exclusivity, `--stop-on-fail`,
   graceful shutdown, and raw ANSI queue logs (ADR 013) are unchanged.
6. **Retry and inspection** — `retry_in_store` preserves `depends_on_json`, and
   preserves `label` only when no active job owns it. `flow queue --verbose` renders
   `label=` and `after=` alongside existing fields.

## Consequences
- Positive: multi-repository DAGs are submitted atomically and executed deterministically
  by the existing single coordinator, with no external scheduler, no slot waste on
  blocked jobs, and explicit failure reasons propagated through descendant jobs.
- Negative: `depends_on_json` can only reference queue job IDs/labels in the same DB,
  existing job labels resolve to their highest-ID owner, and a failed dependency
  requires explicit `flow queue retry` on downstream jobs rather than automatic
  re-enqueue.

## Scope / Files
- `src/store/schema.sql`, `src/store/mod.rs` (migration, `QueueJob`,
  `enqueue_job_with_deps`, `active_job_labels`, `submit_graph_jobs`,
  `claim_next_pending_job`, `propagate_failed_dependencies`, unit tests)
- `src/cli/queue.rs` (`EnqueueOptions`, `enqueue_with_options`,
  `default_allowed_roots`, `submit_graph_plan`, graph validation/topological sort,
  retry, display, tests)
- `src/cli/json_output.rs`, `src/main.rs` (`--label`, `--after`, `--graph`,
  repeatable `--allow-root`, `QueueAction::Graph`, parse tests)
- `tests/store_test.rs`, `tests/queue_cli_test.rs` (schema version 6,
  end-to-end dependency and graph contracts)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
