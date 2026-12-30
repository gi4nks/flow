# Spec: Harden `PiDevAdapter` so every flow-orchestrated `pi -p` phase run is hermetic: always pass `--no-skills`, `--no-context-files`, `--no-prompt-templates` and `--no-session`, while preserving staged skills (`--skill <dir>` when `req.skills_dir` is `Some`) and the existing `--no-extensions`, `--no-mcp`, `--tools`, `--thinking`, `--model` behavior. Command/argv construction is factored into a small pure helper, covered by argv-assertion tests (Plan, Step, skills_dir staging) in the existing mock-script harness.

- **Date**: 2026-12-30 16:14:57 +0000
- **Branch**: flow/harden-pidevadapter-for-flow-orc-20261230
- **Status**: Completed (2/2 tasks)

## Goal

Harden `PiDevAdapter` so every flow-orchestrated `pi -p` phase run is hermetic: always pass `--no-skills`, `--no-context-files`, `--no-prompt-templates` and `--no-session`, while preserving staged skills (`--skill <dir>` when `req.skills_dir` is `Some`) and the existing `--no-extensions`, `--no-mcp`, `--tools`, `--thinking`, `--model` behavior. Command/argv construction is factored into a small pure helper, covered by argv-assertion tests (Plan, Step, skills_dir staging) in the existing mock-script harness.

## Non-Negotiable Constraints

- Modify ONLY `src/runners/pidev.rs` and `tests/pidev_adapter_test.rs`; do not touch `src/runners/native.rs`, global config, or any other file.
- No public signature / trait / `PhaseRequest` changes: `PiDevAdapter`, `PhaseRunner::run`, and the NDJSON parsing API stay exactly as they are.
- `--no-skills` must be emitted unconditionally; `--skill <skills_dir>` is appended only when `req.skills_dir` is `Some` (staged skills take precedence over discovery); never emit `--skill` when `skills_dir` is `None`.
- Preserve current semantics of `disable_extensions` -> `--no-extensions`, `disable_mcp` -> `--no-mcp`, `ToolAccess` -> `--tools read` / `--tools read,write` / (none for `Full`), `thinking` -> `--thinking <value>`, `model` -> `--model <value>`, and the leading `-p <prompt> --mode json`.
- Argv order must remain deterministic and the helper must be pure (no I/O, no `Command` side effects) so it is unit-testable.
- Keep existing tests green: `tests/pidev_adapter_test.rs` (`pidev_adapter_passes_tools_allowlist_flag` asserts `--tools read` positionally) and `tests/router_test.rs` must still pass.
- Prefer surgical `edit`-style changes; do not reformat or restructure unrelated code in `pidev.rs`.
- Docs/ADRs/commits in English; no new ADR (external-tool invocation flags, not a domain invariant or public flow contract).
- Leave `lint` and the full suite/build to `flow complete` (per-task `Verify:` stays targeted).

## Tasks

- [x] **T1**: Factor argv construction in `src/runners/pidev.rs` into a pure, public helper (e.g. `pub fn build_phase_args(model: Option<&str>, req: &PhaseRequest) -> Vec<String>`) that always appends `--no-skills --no-context-files --no-prompt-templates --no-session`, keeps `--skill <dir>` when `req.skills_dir` is `Some`, and preserves `--no-extensions` / `--no-mcp` / `--tools` / `--thinking` / `--model` behavior; rewrite `PhaseRunner::run` for `PiDevAdapter` to build the `tokio::process::Command` from that helper without changing spawn, stdio, timeout, stderr forwarding, or NDJSON event handling. | Files: `src/runners/pidev.rs` | Verify: `cargo test --test pidev_adapter_test && cargo build --tests`
- [x] **T2**: Add argv-assertion tests to `tests/pidev_adapter_test.rs` reusing the existing mock-script harness (`write_exec_script` + `SCRIPT_TEST_LOCK` + `printf '%s\n' "$@" > args.txt`): (a) Plan phase with `skills_dir: None` records all four new flags and no `--skill`; (b) Step phase with `disable_extensions`/`disable_mcp`/`tool_access: PlanOnly`/`thinking: Some("high")` records `--no-extensions`, `--no-mcp`, `--tools read,write`, `--thinking high` alongside the new flags; (c) `skills_dir: Some(<staged dir>)` records `--no-skills` followed by `--skill <staged dir>` and no other skills flag; plus direct unit assertions on `build_phase_args` for flag presence/ordering. | Files: `tests/pidev_adapter_test.rs` | Verify: `cargo test --test pidev_adapter_test`

## Execution Log

# Progress Log

## Goal
Harden PiDevAdapter for flow-orchestrated runs: always pass --no-skills, --no-context-files, --no-prompt-templates and --no-session on every phase in src/runners/pidev.rs (preserve --skill <staged_dir> when req.skills_dir is Some, and preserve existing --no-extensions, --no-mcp, --tools, --thinking behavior). Rationale: flow already packs CONTEXT.md/AGENTS.md/ADRs and explicitly staged skills into the prompt, while pi -p spawns a fresh process per phase and currently re-discovers AGENTS.md/CLAUDE.md/prompt templates and leaves throwaway .jsonl session files in ~/.pi/agent/sessions/. Factor command/argv construction into a small testable helper and add argv-assertion tests in tests/pidev_adapter_test.rs using the existing mock-script harness, covering Plan, Step and skills_dir staging. Verify with make check (cargo fmt --check, cargo clippy --all-targets -- -D warnings, cargo test). Constraints: modify only src/runners/pidev.rs and tests/pidev_adapter_test.rs; do not touch native.rs or global config.

Next task: done

## T1 — Extract argv construction from `PhaseRunner::run` into a pure public helper in `src/runners/pidev.rs` (e.g. `pub fn build_pidev_args(model: Option<&str>, req: &PhaseRequest) -> Vec<String>` returning the full argument list after the binary, starting with `-p <prompt> --mode json`), unconditionally appending `--no-skills`, `--no-context-files`, `--no-prompt-templates`, `--no-session`; keep `--skill <skills_dir>` when `req.skills_dir` is `Some`; keep `--model`, `--no-extensions`, `--no-mcp`, `--tools` (ReadOnly→`read`, PlanOnly→`read,write`, Full→none) and `--thinking` exactly as today. Rewrite the `Command` setup in `run` to feed the helper's argv into `cmd.args(...)` while leaving `current_dir`/`Stdio`/`kill_on_drop` and the spawn, stderr/stdout draining, timeout and exit-code handling byte-for-byte unchanged; add a short doc comment on the helper explaining the rationale (flow already packs CONTEXT.md/AGENTS.md/ADRs and staged skills into the prompt; `pi -p` is a fresh process per phase and would otherwise re-discover context/prompt templates and leave throwaway `.jsonl` sessions). [2026-12-30 13:35:24]
- **Verify**: `cargo check --all-targets && cargo test --test pidev_adapter_test` passed (auto-verified by `flow`).

## T1 — Factor argv construction in `src/runners/pidev.rs` into a pure, public helper (e.g. `pub fn build_phase_args(model: Option<&str>, req: &PhaseRequest) -> Vec<String>`) that always appends `--no-skills --no-context-files --no-prompt-templates --no-session`, keeps `--skill <dir>` when `req.skills_dir` is `Some`, and preserves `--no-extensions` / `--no-mcp` / `--tools` / `--thinking` / `--model` behavior; rewrite `PhaseRunner::run` for `PiDevAdapter` to build the `tokio::process::Command` from that helper without changing spawn, stdio, timeout, stderr forwarding, or NDJSON event handling. [2026-12-30 16:10:02]
- **Verify**: `cargo test --test pidev_adapter_test && cargo build --tests` passed (auto-verified by `flow`).

## T2 — Add argv-assertion tests to `tests/pidev_adapter_test.rs` reusing the existing mock-script harness (`write_exec_script` + `SCRIPT_TEST_LOCK` + `printf '%s\n' "$@" > args.txt`): (a) Plan phase with `skills_dir: None` records all four new flags and no `--skill`; (b) Step phase with `disable_extensions`/`disable_mcp`/`tool_access: PlanOnly`/`thinking: Some("high")` records `--no-extensions`, `--no-mcp`, `--tools read,write`, `--thinking high` alongside the new flags; (c) `skills_dir: Some(<staged dir>)` records `--no-skills` followed by `--skill <staged dir>` and no other skills flag; plus direct unit assertions on `build_phase_args` for flag presence/ordering. [2026-12-30 16:13:16]
- **Verify**: `cargo test --test pidev_adapter_test` passed (auto-verified by `flow`).
