# Spec: Fix TTFT Double-Counting on 0-Think Tool-Only Turns (v2.10.1)

**Date:** 2027-01-01
**Version:** `2.10.1` (patch release)

## Root Cause
On 0-thinking profiles (such as `nemochonk-turbo`), tool-only turns emit neither `RunEvent::Thinking` nor `RunEvent::TextDelta` while streaming SSE chunks. When the stream finishes:
1. `NativeOpenAiRunner` emits `RunEvent::Info("llm_ttft_ms=<ms>")` using the first `tool_calls` chunk timestamp (`src/runners/sse.rs`).
2. `RunControlState::on_event` (`src/engine/state.rs`) added `<ms>` to `self.llm_ttft_ms`, **without clearing `self.turn_started_at`**.
3. Immediately afterward, `NativeOpenAiRunner` emitted `RunEvent::ToolStart` to execute the tool call, which invoked `record_ttft()` and added `turn_started_at.elapsed()` a **second time** for the same turn — producing `llm_ttft_ms ≈ 1.6x–1.8x llm_total_ms` in production runs (`#313`, `#314`, `#324`).

## Changes
- `src/engine/state.rs`: Clear `self.turn_started_at` (`let _ = self.turn_started_at.take();`) when accepting `RunEvent::Info("llm_ttft_ms=...")`, preventing `ToolStart` or non-streaming `TextDelta` from adding a duplicate TTFT measurement on the same turn while preserving multi-message summary compatibility (`counts_turns_and_tokens`).
- `src/engine/state.rs`: Added unit test `runner_reported_ttft_prevents_tool_start_double_count` reproducing a 3-turn 0-think tool-only sequence and verifying `llm_ttft_ms` is counted once per turn and stays `<= phase_total_ms`.
- `src/cli/queue.rs`: Isolated `run_queue_with_exe_options` (test helper) from the host's `~/.config/flow/config.toml` (`global_path = None`) so parallel slot tests remain hermetic even when `max_concurrent_jobs = 1` is configured on the host.
- `Cargo.toml` / `Cargo.lock`: Bumped version `2.10.0` → `2.10.1`.

## Verification
- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`
- `make install && flow --version` (`flow 2.10.1`)
- `flow doctor && flow context check`
