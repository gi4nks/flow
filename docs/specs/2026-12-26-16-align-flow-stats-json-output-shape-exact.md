# Spec: Align `flow stats --json` output shape EXACTLY with flowstate `GET /api/stats` (companion job #101) as canonical JSON v2 / contract `1.0.0`, keeping every numeric value, formula, attribution rule, and the human table output unchanged. Document the canonical JSON schema in `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md`, and add deterministic tests asserting exact canonical key sets and parity fixture values. Full `make check` gate is run by `flow complete --bump patch -y`.

- **Date**: 2026-12-26 13:01:10 +0000
- **Branch**: flow/align-flow-stats-json-output-sha-20261226
- **Status**: Completed (3/3 tasks)

## Goal

Align `flow stats --json` output shape EXACTLY with flowstate `GET /api/stats` (companion job #101) as canonical JSON v2 / contract `1.0.0`, keeping every numeric value, formula, attribution rule, and the human table output unchanged. Document the canonical JSON schema in `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md`, and add deterministic tests asserting exact canonical key sets and parity fixture values. Full `make check` gate is run by `flow complete --bump patch -y`.

## Non-Negotiable Constraints

- Do NOT change any formulas, eligibility filter, attribution precedence, model labels, window rules, or human table rendering from #84 / ADR 017.
- Canonical JSON v2 shape:
  - Top level exact keys: `schema_version: 2`, `contract_version: "1.0.0"`, `days`, `generated_at`, `coverage` (scalar `f64 = phases_with_usage / phase_count`, `0.0` when `phase_count == 0`, not an object), `attribution: { by_phase, by_queue, by_default }`, `total`, `models`.
  - `total`: all current fields (including `phases_with_usage`, `phase_count`) PLUS `jobs_pct: 1.0` and `attribution: { by_phase, by_queue, by_default }` (equal to top-level attribution).
  - Each `models[]` row: all current fields PLUS `phase_count` and `phases_with_usage` (from that model's accumulator).
- Public contract change first, integration test updates second, documentation sync last; never combine contract migration and test updates in one task.
- Prefer surgical `edit` on existing files; keep changes minimal and consistent with surrounding Rust style.
- Tests must stay isolated in `TempDir`; never touch the user's real `~/.local/state/flow/runs.db`.
- All documentation in English; `CONTEXT.md` under 100 lines; no new ADR (ADR 017 already owns this decision).
- Per-task `Verify:` uses fast targeted commands; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and full `cargo test` (`make check`) are left to `flow complete`.

## Tasks

- [x] **T1**: Emit the canonical JSON v2 / contract `1.0.0` shape in `src/cli/stats.rs`: add `STATS_JSON_CONTRACT_VERSION = "1.0.0"` and `StatsReport.contract_version`; change `StatsReport.coverage` from `StatsCoverage` to scalar `f64` (remove `StatsCoverage`); add `jobs_pct: 1.0` and `attribution: StatsAttribution` to `StatsTotal`; add `phase_count`/`phases_with_usage` to `StatsModelRow`; order `StatsReport` fields as `schema_version`, `contract_version`, `days`, `generated_at`, `coverage`, `attribution`, `total`, `models`; keep `render_human` untouched. Adjust inline unit tests for the new fields and scalar coverage | Files: `src/cli/stats.rs` | Verify: `cargo test --lib cli::stats::tests`
- [x] **T2**: Update integration tests with an exact-key-set helper asserting canonical top-level (8 keys), `attribution` (3), `total` (22 keys incl. `jobs_pct: 1.0`, `attribution`, `phases_with_usage`, `phase_count`), and `models[]` (23 keys incl. `phase_count`, `phases_with_usage`); assert scalar `coverage`, `contract_version`, `total.attribution` equal to top-level attribution, and parity fixture values (`coverage=3/7`, total `3/7`, parmenide `1/2`, opencode `2/4`, agy `0/1`), plus `stats_test.rs` 30-day/90-day scalar coverage and model phase counts | Files: `tests/stats_test.rs`, `tests/stats_parity_test.rs` | Verify: `cargo test --test stats_test --test stats_parity_test`
- [x] **T3**: Sync documentation: update the JSON v2 field semantics and canonical flowstate contract in ADR 017 and the read-only stats invariant line (plus ADR 017 index line) in `CONTEXT.md`, replace-don't-append, keeping `CONTEXT.md` under 100 lines | Files: `CONTEXT.md`, `docs/adr/017-readonly-stats-command.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Align `flow stats --json` output shape EXACTLY with flowstate `GET /api/stats` (companion job #101), keeping all numeric values unchanged. Canonical JSON schema (document in `docs/adr/017-readonly-stats-command.md` and `CONTEXT.md`): - Top level: `{ schema_version: 2, contract_version: "1.0.0", days, generated_at, coverage: <scalar>, attribution: {...}, total: {...}, models: [...] }` - `total`: all current fields PLUS `jobs_pct: 1.0`, `attribution: { by_phase, by_queue, by_default }`, `phases_with_usage`, `phase_count` - each `models[]` row: all current fields PLUS `phase_count`, `phases_with_usage` - `coverage` at top level is a scalar (`phases_with_usage / phase_count`), not an object Human table output unchanged. Add/adjust deterministic tests asserting the exact canonical key sets and parity fixture values. Verify `make check`; `flow complete --bump patch -y` will merge, push and `make install`. Do not change formulas or attribution rules from #84.

Next task: done

## T1 — Emit the canonical JSON v2 / contract `1.0.0` shape in `src/cli/stats.rs`: add `STATS_JSON_CONTRACT_VERSION = "1.0.0"` and `StatsReport.contract_version`; change `StatsReport.coverage` from `StatsCoverage` to scalar `f64` (remove `StatsCoverage`); add `jobs_pct: 1.0` and `attribution: StatsAttribution` to `StatsTotal`; add `phase_count`/`phases_with_usage` to `StatsModelRow`; order `StatsReport` fields as `schema_version`, `contract_version`, `days`, `generated_at`, `coverage`, `attribution`, `total`, `models`; keep `render_human` untouched. Adjust inline unit tests for the new fields and scalar coverage [2026-12-26 12:56:12]
- **Verify**: `cargo test --lib cli::stats::tests` passed (auto-verified by `flow`).

## T2 — Update integration tests with an exact-key-set helper asserting canonical top-level (8 keys), `attribution` (3), `total` (22 keys incl. `jobs_pct: 1.0`, `attribution`, `phases_with_usage`, `phase_count`), and `models[]` (23 keys incl. `phase_count`, `phases_with_usage`); assert scalar `coverage`, `contract_version`, `total.attribution` equal to top-level attribution, and parity fixture values (`coverage=3/7`, total `3/7`, parmenide `1/2`, opencode `2/4`, agy `0/1`), plus `stats_test.rs` 30-day/90-day scalar coverage and model phase counts [2026-12-26 12:58:04]
- **Verify**: `cargo test --test stats_test --test stats_parity_test` passed (auto-verified by `flow`).

## T3 — Sync documentation: update the JSON v2 field semantics and canonical flowstate contract in ADR 017 and the read-only stats invariant line (plus ADR 017 index line) in `CONTEXT.md`, replace-don't-append, keeping `CONTEXT.md` under 100 lines [2026-12-26 13:00:03]
- **Verify**: `flow context check` passed (auto-verified by `flow`).
