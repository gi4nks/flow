# ADR 022: Session read ledger and explicit read state

- **Status**: accepted
- **Date**: 2026-12-27

## Context
Local profiles (`local-native`, Qwen4-35B-A3B) repeatedly re-read the same source file
during a single step: in `ph` review #151, `src/db.rs` was read at offsets 1, 400,
799, 1198, 1597 and then again at 1, burning 25 turns and 1.45M input tokens in 55m
without producing findings. The existing `read_cache` in `src/runners/native.rs`
only deduplicates exact `read_file` argument keys, and `read_file`'s header reported
the current slice and total line count without telling the model which ranges were
already returned. Without explicit in-context state, local models lose track of read
progress and restart from line 1 even after reading to the end of the file.

## Decision
1. **Session-scoped `ReadLedger`** — `src/runners/tools.rs` owns `ReadLedger`
   (`ranges: Arc<Mutex<HashMap<String, Vec<(usize, usize)>>>>` keyed by canonical
   path, plus a monotonic `duplicate_reads: Arc<AtomicUsize>`) and
   `MAX_DUPLICATE_READS = 3`. `execute_tool_with_ledger(repo_dir, name, args,
   pre_exec, ledger: Option<&ReadLedger>)` is the dispatch entry point;
   `execute_tool` and `execute_tool_with_pre_exec` remain delegating shims passing
   `None` (additive migration, no shim removal).
2. **Explicit read state in `read_file` output** — each non-empty body starts with
   `[lines X-Y of N · next offset=Y+1 · already-read: 1-400,400-799]`, where
   `already-read` lists the merged, sorted inclusive ranges returned so far for that
   canonical path. Empty slices keep `[lines 0-0 of N]`.
3. **Overlap suppression with compact stub** — before returning a body, compute the
   requested inclusive `(offset, end_line)` and treat it as duplicate when either
   `>50%` of requested lines overlap an already-returned range (`overlap * 2 >
   requested`) or the read restarts at `offset == 1` after any recorded range starts
   above 1. Duplicates increment `duplicate_reads` and return
   `[already read lines ... of N; highest read end=...; next offset=...]` without
   re-sending the file body; non-overlapping ranges are recorded and return the body
   with the updated header.
4. **Guardrail diagnostic** — once `duplicate_reads > MAX_DUPLICATE_READS` (i.e. on
   the 4th duplicate), `read_file` returns
   `repeated read of <path>; stop reading and write findings now` instead of the
   stub. `NativeOpenAiRunner::run` emits one `RunEvent::Info` hint
   (`"repeated read_file calls detected; stop reading and write findings now"`) when
   the cap is exceeded. The monotonic counter cannot be reset by `run_cmd`.
5. **Invalidation in lockstep** — one `ReadLedger` is created per
   `NativeOpenAiRunner::run` and threaded into both the parallel read-only batch
   and sequential execute call-sites. On `run_cmd` or a mutating tool call, ledger
   ranges are cleared/invalidated alongside `read_cache` so post-edit reads see
   fresh content. Exact-key `read_cache` dedup hits call
   `read_ledger.record_duplicate_read()`, so all suppression forms share the cap.
   Stdout protocols and shell hook contexts are unchanged.

## Consequences
- Positive: local models retain read progress in the tool output itself, redundant
  file bodies are not re-sent, and a terminal diagnostic stops runaway read loops
  before the turn budget is exhausted. The additive helper keeps existing tool
  callers and hook protocols untouched; no store schema change (schema 6).
- Negative: `read_file` now reads the file to compute total lines before suppressing
  overlapping ranges, and header/range bookkeeping adds a small per-call cost.
  `run_cmd` clears all recorded ranges conservatively (it may have modified files),
  so a subsequent full read of a small file is allowed again while the duplicate
  counter stays monotonic.

## Scope / Files
- `src/runners/tools.rs` — `ReadLedger`, `MAX_DUPLICATE_READS`,
  `execute_tool_with_ledger`, `is_duplicate_read`, header/stub/diagnostic, tests.
- `src/runners/native.rs` — per-run `ReadLedger`, dedup hit counting, lockstep
  invalidation, single `RunEvent::Info` guardrail hint.
- `CONTEXT.md` (local read state invariant and ADR Index).
