# ADR 023: Early inefficiency guardrails and local-profile turn budgets

- **Status**: accepted
- **Date**: 2026-12-27

## Context
ADR 022 added `ReadLedger` deduplication and an explicit `read_file` header after
local profiles (Qwen4-35B-A3B) re-read the same file across many offsets without
producing findings. Two related inefficiencies remained:

1. Even with overlap suppression, a model can keep issuing `read_file` calls or
   explore without editing until it hits the hard `check_abort` turn/tool-loop
   limit, wasting turns and prompt tokens before any corrective hint appears.
2. Local profiles were capped at 20 turns per step (`max_turns_per_step`),
   below the native runner's 40-turn ceiling, while the read-ledger guardrails
   now bound redundant reads.

## Decision
1. **One-shot early diagnostic (G3)** — `RunControlState` in `src/engine/state.rs`
   gains additive fields `read_file_path_counts: HashMap<String, usize>`,
   `edit_calls: usize` and `early_guardrail_fired: bool`, plus constants
   `EARLY_READ_REPEATS = 4`, `EARLY_BUDGET_PERCENT = 70` and
   `LOW_EDIT_OUTPUT_MAX_EDITS = 1`. `on_tool_start` normalizes the `read_file`
   hint to a canonical repo path (strip ` (offset=..., limit=...)` suffixes, trim
   `./`, collapse `.`/`..`) and counts reads by path; edit tools clear the path
   counts and increment `edit_calls`. `check_early_guardrail(max_turns)` returns
   one single diagnostic when either a canonical path reaches 4 reads in the step
   (`Previous attempt stalled: stop re-reading <path>; write the remaining
   report/code now`) or `turns * 100 >= max_turns * 70` with `edit_calls <= 1`
   (`Previous attempt stalled: stop exploring; write the remaining report/code
   now`). `detect_tool_loop` and `check_abort` are unchanged.
2. **Append-only turn injection** — `NativeOpenAiRunner::run` keeps one
   `RunControlState` per run and feeds emitted `RunEvent`s through a local emit
   helper. At the start of each turn, `check_early_guardrail(max_turns)` appends
   one `{"role": "user", "content": diagnostic}` message (KV-cache friendly)
   and one `RunEvent::Info("early guardrail: ...")` hint. Runner signatures,
   `RunEvent` variants, `ToolAccess`/allowlists, and abort gates are untouched;
   abort remains the last resort.
3. **40-turn local profile ceiling (G4)** — `src/config/mod.rs` defines
   `LOCAL_PROFILE_MAX_TURNS_PER_STEP = 40` and an optional
   `ProfileConfig::max_turns_per_step` (`Some(40)` on `local-fast` and on the
   new `local-native` default profile). `effective_max_turns_for_profile`
   resolves the cap: an explicit `ProjectConfig::max_turns_per_step` override
   wins, always clamped by `MAX_TOOL_TURNS_SAFETY_CAP`; otherwise local profiles
   get 40 and other profiles fall back to `effective_max_turns_per_step`.
   `router.rs`, `cli/mod.rs` and `engine/mod.rs` use the resolved cap so runner
   stop and handoff stop stay aligned (`invoke_phase` receives `Some(cap)`).
   `flow config show --json` exposes `local-fast` and `local-native` at 40.

4. **Per-step failed tool-call rejection (G5)** — `NativeOpenAiRunner::run`
   keeps a per-step `failed_calls: HashMap<String, usize>` (signature → turn).
   `failed_call_signature(name, args)` canonicalizes arguments via
   `serde_json::Value` sorted-key serialization with a length bound (hash
   fallback for oversized payloads). Before dispatch in both the batch
   `PlannedCall::Execute` path and the sequential single-tool path, an exact
   signature match is rejected without executing the tool: the result is the
   stub `[tool rejected: identical failed call already attempted at turn N;
   change arguments or strategy]` with `is_error = true` and a ≤160-char
   first-line `ToolEnd.message`; the first repeat per step emits one
   `RunEvent::Info` hint ("Repeated failed tool call '<tool>'; stop retrying
   identical arguments and change approach."). `Err(e)` from
   `execute_tool_with_ledger` records `(signature, turn)`; successful calls are
   not recorded. The set is local to one `run` (step), so a new step/session
   may retry. Policy gates, allowlists and hook stdout are untouched.

## Consequences
- Positive: the model receives a concrete `Previous attempt ...` nudge before
  burning the whole turn budget, without mutating prior messages or weakening
  safety/policy gates. Local profiles get the 40-turn headroom needed to finish
  multi-file steps, compensated by G1/G2 exact-key dedup, `ReadLedger` overlap
  suppression and the duplicate-read diagnostic.
- Negative: a higher ceiling can consume more tokens when the early diagnostic
  is ignored; the hard turn cap and tool-loop breaker remain as backstops.
  No store schema change (schema 6) and no CLI protocol change.

## Scope / Files
- `src/engine/state.rs` — early guardrail constants, state, canonical read-path
  counting, `check_early_guardrail`, unit tests.
- `src/runners/native.rs` — per-run control state and one-shot user-message
  injection; `tests/native_runner_test.rs` scripted-mock tests.
- `src/config/mod.rs`, `src/engine/router.rs`, `src/cli/mod.rs`,
  `src/engine/mod.rs` — G4 cap API, call-site migration, tests in
  `tests/config_test.rs`, `tests/cli_e2e_test.rs`, `src/cli/json_output.rs`.
- `CONTEXT.md` (local execution guardrails invariant and ADR Index).
