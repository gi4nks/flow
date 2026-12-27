# Spec: Fix the GitHub CI clippy 1.101 failure in `src/cli/stats.rs` by replacing two `.then(|| ...)` pure f64 arithmetic closures with `.then_some(...)`, with zero behavioral change.

- **Date**: 2026-12-27 20:51:14 +0000
- **Branch**: flow/fix-the-github-ci-clippy-failure-20261227
- **Status**: Completed (1/1 tasks)

## Goal

Fix the GitHub CI clippy 1.101 failure in `src/cli/stats.rs` by replacing two `.then(|| ...)` pure f64 arithmetic closures with `.then_some(...)`, with zero behavioral change.

## Non-Negotiable Constraints

- Scope strictly limited to `src/cli/stats.rs` (no other source/config edits); no version bump or tag.
- Prefer surgical `edit` tool changes over file rewrites.
- Both expressions are pure f64 arithmetic safe for eager evaluation; preserve exact `Option<f64>` metrics.
- Do not add whole-repo strict lints (`clippy --all-targets -- -D warnings`) or full-suite checks to per-task `Verify:`; leave those to `flow complete`.
- No `CONTEXT.md`/ADR updates: lint-only bugfix, no domain invariant, schema, or public contract change.

## Tasks

- [x] **T1**: Replace `.then(|| ...)` with `.then_some(...)` at `src/cli/stats.rs:220-223` for `output_tps` and `total_tps` in `UsageAccumulator::into_metrics` | Files: `src/cli/stats.rs`, `tests/stats_test.rs`, `tests/stats_parity_test.rs` | Verify: `cargo clippy --lib -- -D clippy::unnecessary_lazy_evaluations && cargo test --test stats_test --test stats_parity_test`

## Execution Log

# Progress Log

## Goal
Fix the GitHub CI clippy failure on `flow` (/srv/data/Projects/github/gi4nks/pi-flow) caused by Rust/clippy 1.101 (`dtolnay/rust-toolchain@stable` on ubuntu-latest), while local 1.100.1 did not flag it. `--bump skip`: no version bump/tag. Scope: `src/cli/stats.rs` only (plus tests if strictly needed). Observed errors in run `52169190321` (`cargo clippy --all-targets -- -D warnings`, clippy 1.101.0): - `src/cli/stats.rs:220-221`: `unnecessary closure used with bool::then` → `.then(|| self.output_tokens as f64 * 1000.0 / output_denominator as f64)` should be `.then_some(self.output_tokens as f64 * 1000.0 / output_denominator as f64)` - `src/cli/stats.rs:222-223`: same for `.then(|| self.total_tps_numerator as f64 * 1000.0 / self.total_denominator_ms as f64)` → `.then_some(...)` Apply those two minimal edits (no behavioral change: both branches are pure f64 arithmetic, safe under `then_some`), run `make check` (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`) and `flow context check`, then `flow complete --bump skip -y` (archive spec, commit, merge, push to `origin` and `github`, `make install`). Report the diff and confirm GitHub CI turns green on the pushed commit.

Next task: done

## T1 — Replace `.then(|| ...)` with `.then_some(...)` at `src/cli/stats.rs:220-223` for `output_tps` and `total_tps` in `UsageAccumulator::into_metrics` [2026-12-27 20:50:57]
- **Verify**: `cargo clippy --lib -- -D clippy::unnecessary_lazy_evaluations && cargo test --test stats_test --test stats_parity_test` passed (auto-verified by `flow`).
