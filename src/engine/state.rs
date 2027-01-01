//! Engine-owned run control state: collects turn/token counters and bash/edit
//! tracking from the runner event stream.

use std::collections::HashMap;
use std::time::Instant;

use crate::runners::RunEvent;

fn is_shell_tool(tool: &str) -> bool {
    matches!(tool, "bash" | "run_cmd")
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(
        tool,
        "edit" | "edit_file" | "write" | "write_file" | "append_file"
    )
}

/// Extract a canonical repo-relative path from a `read_file` hint such as
/// `./src/engine/state.rs (offset=101, limit=100)`, stripping pagination
/// suffixes and collapsing `.`/`..` segments lexically (no filesystem I/O).
fn canonicalize_read_path(hint: &str) -> Option<String> {
    let raw = hint.trim();
    if raw.is_empty() {
        return None;
    }
    let path_part = match raw.rsplit_once(" (") {
        Some((path, suffix))
            if suffix.ends_with(')')
                && (suffix.starts_with("offset=") || suffix.starts_with("limit=")) =>
        {
            path.trim()
        }
        _ => raw,
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in path_part.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunControlState {
    pub turns: usize,
    pub tool_calls: usize,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub llm_ttft_ms: u64,
    /// Total ToolStart→ToolEnd wall time in milliseconds.
    pub tools_ms: u64,
    pub last_bash_ok_cmd: Option<String>,
    pub edited_after_bash: bool,
    /// Non-empty when an engine-level guardrail (turn cap or tool-loop breaker)
    /// aborted the runner early.
    pub abort_reason: Option<String>,
    /// True when a runner reported `RunEvent::MaxTurnsReached` for this run.
    pub max_turns_reached: bool,
    /// The max-turns cap reported by the runner when `max_turns_reached` is true.
    pub max_turns_limit: Option<usize>,
    /// Bash command hint seen at ToolStart, not yet confirmed by ToolEnd.
    pending_bash_cmd: Option<String>,
    /// Set at TurnStart; consumed by the first Thinking/TextDelta/ToolStart.
    turn_started_at: Option<Instant>,
    /// True when the current turn's ttft was already measured from the stream.
    turn_ttft_measured: bool,
    /// ToolStart timestamps per tool name, awaiting ToolEnd.
    tool_started_at: HashMap<String, Instant>,
    /// Recent non-edit tool invocations `(tool, normalized_hint)` since the last edit/write,
    /// used to detect repetitive tool-call loops across any runner.
    recent_non_edit_tools: Vec<(String, String)>,
    /// `read_file` call counts by canonical path since the last edit/write.
    read_file_path_counts: HashMap<String, usize>,
    /// Number of edit/write tool calls made in this step.
    edit_calls: usize,
    /// Consecutive turns elapsed since the last edit/write tool call.
    turns_since_edit: usize,
    /// True once the one-shot early guardrail diagnostic has been emitted.
    early_guardrail_fired: bool,
    /// Failing shell command counts by normalized command string.
    failing_cmd_counts: HashMap<String, usize>,
    /// True once the repeat-failing-verify guardrail diagnostic has been emitted.
    repeat_failing_verify_fired: bool,
}

/// Reads of the same canonical path in one step that trigger the early diagnostic.
const EARLY_READ_REPEATS: usize = 4;
/// Consecutive turns without any edit/write tool call that trigger the early diagnostic.
const EARLY_NO_PROGRESS_TURNS: usize = 8;
/// Percentage of `max_turns` at which low-edit progress triggers the early diagnostic.
const EARLY_BUDGET_PERCENT: usize = 70;
/// Maximum edit calls still considered low edit output at the budget threshold.
const LOW_EDIT_OUTPUT_MAX_EDITS: usize = 1;

/// Consecutive identical failing shell commands that trigger the repeat-failing-verify guardrail.
const REPEAT_FAILING_VERIFY_LIMIT: usize = 3;

/// Maximum number of non-edit tool calls kept in the sliding window for loop detection.
const TOOL_LOOP_WINDOW: usize = 24;
/// Consecutive identical single-tool calls (without edits) that trip the breaker.
const SINGLE_TOOL_LOOP_REPEATS: usize = 4;
/// Consecutive identical `read` calls (without edits) that trip the breaker.
/// Reads of large files are legitimately paginated, so they get more headroom.
const READ_TOOL_LOOP_REPEATS: usize = 6;
/// Consecutive identical multi-tool cycles (period 2..=6, without edits) that trip the breaker.
const CYCLE_TOOL_LOOP_REPEATS: usize = 3;
/// Maximum cycle length checked by the tool-loop breaker.
const MAX_TOOL_LOOP_PERIOD: usize = 6;

impl RunControlState {
    pub fn on_turn_start(&mut self) {
        self.turns += 1;
        self.turns_since_edit += 1;
        self.turn_started_at = Some(Instant::now());
        self.turn_ttft_measured = false;
    }

    /// Record time-to-first-token for the current turn (TurnStart → first
    /// Thinking/TextDelta/ToolStart), at most once per turn.
    fn record_ttft(&mut self) {
        if let Some(started) = self.turn_started_at.take() {
            self.llm_ttft_ms += started.elapsed().as_millis() as u64;
            self.turn_ttft_measured = true;
        }
    }

    pub fn on_event(&mut self, ev: &RunEvent) {
        match ev {
            RunEvent::TurnStart => self.on_turn_start(),
            RunEvent::ToolStart { tool, hint } => self.on_tool_start(tool, hint.as_deref()),
            RunEvent::ToolEnd { tool, is_error, .. } => self.on_tool_end(tool, *is_error),
            RunEvent::Usage {
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                reasoning_tokens,
            } => self.on_usage(
                *prompt_tokens,
                *cached_tokens,
                *completion_tokens,
                *reasoning_tokens,
            ),
            RunEvent::Info(msg) => {
                if let Some(raw) = msg.strip_prefix("llm_ttft_ms=") {
                    if let Ok(ms) = raw.trim().parse::<u64>() {
                        // Prefer stream-measured ttft when available.
                        if !self.turn_ttft_measured {
                            // Consume turn_started_at so a subsequent ToolStart
                            // or non-streaming TextDelta on the same turn (e.g.
                            // 0-think tool-only turns) cannot double-count TTFT
                            // via record_ttft().
                            let _ = self.turn_started_at.take();
                            self.llm_ttft_ms += ms;
                        }
                    }
                }
            }
            RunEvent::MaxTurnsReached { max_turns } => {
                self.max_turns_reached = true;
                self.max_turns_limit = Some(*max_turns);
            }
            RunEvent::Thinking => self.record_ttft(),
            RunEvent::TextDelta(_) => self.record_ttft(),
            RunEvent::Error(_) => {}
        }
    }

    pub fn on_tool_start(&mut self, tool: &str, hint: Option<&str>) {
        self.tool_calls += 1;
        self.record_ttft();
        self.tool_started_at
            .insert(tool.to_string(), Instant::now());
        if is_edit_tool(tool) {
            self.recent_non_edit_tools.clear();
            self.read_file_path_counts.clear();
            self.turns_since_edit = 0;
            self.edit_calls += 1;
            if self.last_bash_ok_cmd.is_some() {
                self.edited_after_bash = true;
            }
        } else {
            let norm_hint = hint
                .map(|h| h.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            self.recent_non_edit_tools
                .push((tool.to_string(), norm_hint));
            if tool == "read_file" {
                if let Some(path) = canonicalize_read_path(hint.unwrap_or_default()) {
                    *self.read_file_path_counts.entry(path).or_insert(0) += 1;
                }
            }
            if self.recent_non_edit_tools.len() > TOOL_LOOP_WINDOW {
                let excess = self.recent_non_edit_tools.len() - TOOL_LOOP_WINDOW;
                self.recent_non_edit_tools.drain(..excess);
            }
            if is_shell_tool(tool) {
                self.pending_bash_cmd = hint.map(String::from);
            }
        }
    }

    /// Detects repetitive non-edit tool-call loops at the tail of `recent_non_edit_tools`:
    /// - Period 1: the exact same `(tool, hint)` repeated `READ_TOOL_LOOP_REPEATS` times for
    ///   `read` and `SINGLE_TOOL_LOOP_REPEATS` times for other non-edit tools.
    /// - Period 2..=6: the exact same sequence repeated `CYCLE_TOOL_LOOP_REPEATS` times.
    pub fn detect_tool_loop(&self) -> Option<String> {
        let n = self.recent_non_edit_tools.len();
        let repeats = if self
            .recent_non_edit_tools
            .last()
            .is_some_and(|(tool, _)| tool == "read")
        {
            READ_TOOL_LOOP_REPEATS
        } else {
            SINGLE_TOOL_LOOP_REPEATS
        };
        if n >= repeats {
            let last = &self.recent_non_edit_tools[n - 1];
            if self.recent_non_edit_tools[n - repeats..n]
                .iter()
                .all(|item| item == last)
            {
                return Some(format!(
                    "tool-call loop detected: '{}' repeated {}x without edits",
                    last.0, repeats
                ));
            }
        }
        let max_period = MAX_TOOL_LOOP_PERIOD.min(n / CYCLE_TOOL_LOOP_REPEATS);
        for period in 2..=max_period {
            let tail = &self.recent_non_edit_tools[n - period..n];
            let mut all_match = true;
            for r in 1..CYCLE_TOOL_LOOP_REPEATS {
                let start = n - period * (r + 1);
                if &self.recent_non_edit_tools[start..start + period] != tail {
                    all_match = false;
                    break;
                }
            }
            if all_match {
                let seq: Vec<&str> = tail.iter().map(|(t, _)| t.as_str()).collect();
                return Some(format!(
                    "tool-call loop detected: [{}] repeated {}x without edits",
                    seq.join(" -> "),
                    CYCLE_TOOL_LOOP_REPEATS
                ));
            }
        }
        None
    }

    /// Returns an abort reason when either the live turn cap is exceeded or a
    /// non-edit tool-call loop is detected.
    pub fn check_abort(&self, max_turns: usize) -> Option<String> {
        if self.turns > max_turns {
            return Some(format!(
                "live turn cap exceeded ({} > {max_turns})",
                self.turns
            ));
        }
        self.detect_tool_loop()
    }

    /// One-shot early diagnostic before the hard abort: fires when the same
    /// canonical path is repeatedly read or when the turn budget is nearly
    /// exhausted with negligible edit output.
    pub fn check_early_guardrail(&mut self, max_turns: usize) -> Option<String> {
        if self.early_guardrail_fired {
            return None;
        }
        if let Some((path, _)) = self
            .read_file_path_counts
            .iter()
            .max_by_key(|(_, count)| **count)
            .filter(|(_, count)| **count >= EARLY_READ_REPEATS)
        {
            self.early_guardrail_fired = true;
            return Some(format!(
                "Previous attempt stalled: stop re-reading {path}; write the remaining report/code now"
            ));
        }
        if self.turns_since_edit >= EARLY_NO_PROGRESS_TURNS
            && self.edit_calls <= LOW_EDIT_OUTPUT_MAX_EDITS
        {
            self.early_guardrail_fired = true;
            return Some(format!(
                "Previous attempt stalled: {} turns without edits; stop exploring and write the remaining report/code now",
                self.turns_since_edit
            ));
        }
        if max_turns > 0
            && self.turns.saturating_mul(100) >= max_turns.saturating_mul(EARLY_BUDGET_PERCENT)
            && self.edit_calls <= LOW_EDIT_OUTPUT_MAX_EDITS
        {
            self.early_guardrail_fired = true;
            return Some(
                "Previous attempt stalled: stop exploring; write the remaining report/code now"
                    .to_string(),
            );
        }
        None
    }

    /// One-shot diagnostic for repeated identical failing shell commands.
    pub fn check_repeat_failing_verify(&mut self) -> Option<String> {
        if self.repeat_failing_verify_fired {
            return None;
        }
        if let Some((cmd, count)) = self
            .failing_cmd_counts
            .iter()
            .max_by_key(|(_, count)| **count)
            .filter(|(_, count)| **count >= REPEAT_FAILING_VERIFY_LIMIT)
        {
            self.repeat_failing_verify_fired = true;
            return Some(format!(
                "Previous attempt repeated the same failing verify command {count} times (`{cmd}`); the test may be exposing a genuine product defect — stop iterating blindly, report the failing assertion/finding and apply a minimal fix or escalate"
            ));
        }
        None
    }

    pub fn on_tool_end(&mut self, tool: &str, is_error: bool) {
        if let Some(started) = self.tool_started_at.remove(tool) {
            self.tools_ms += started.elapsed().as_millis() as u64;
        }
        if !is_shell_tool(tool) {
            return;
        }
        if is_error {
            if let Some(cmd) = self.pending_bash_cmd.take() {
                let normalized = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
                if !normalized.is_empty() {
                    *self.failing_cmd_counts.entry(normalized).or_insert(0) += 1;
                }
            }
            self.last_bash_ok_cmd = None;
        } else {
            let cmd = self.pending_bash_cmd.take();
            if let Some(ref c) = cmd {
                let normalized = c.split_whitespace().collect::<Vec<_>>().join(" ");
                if !normalized.is_empty() {
                    self.failing_cmd_counts.remove(&normalized);
                }
            }
            self.last_bash_ok_cmd = cmd;
            self.edited_after_bash = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_usage(
        &mut self,
        prompt_tokens: u64,
        cached_tokens: u64,
        completion_tokens: u64,
        reasoning_tokens: u64,
    ) {
        self.prompt_tokens += prompt_tokens;
        self.cached_tokens += cached_tokens;
        self.completion_tokens += completion_tokens;
        self.reasoning_tokens += reasoning_tokens;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_turns_and_tokens() {
        let mut s = RunControlState::default();
        s.on_turn_start();
        s.on_turn_start();
        s.on_usage(10, 4, 6, 2);
        s.on_usage(5, 1, 3, 1);
        s.on_event(&RunEvent::Info("llm_ttft_ms=142".into()));
        s.on_event(&RunEvent::Info("llm_ttft_ms=58".into()));
        s.on_event(&RunEvent::Info("unrelated info".into()));
        assert_eq!(s.turns, 2);
        assert_eq!(s.prompt_tokens, 15);
        assert_eq!(s.cached_tokens, 5);
        assert_eq!(s.completion_tokens, 9);
        assert_eq!(s.reasoning_tokens, 3);
        assert_eq!(s.llm_ttft_ms, 200);
    }

    #[test]
    fn tracks_bash_then_edit_sequence() {
        let mut s = RunControlState::default();
        s.on_tool_start("edit", Some("src/a.rs"));
        assert!(!s.edited_after_bash);
        assert_eq!(s.tool_calls, 1);

        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", false);
        assert_eq!(s.last_bash_ok_cmd.as_deref(), Some("cargo test"));

        s.on_tool_start("edit", Some("src/a.rs"));
        assert!(s.edited_after_bash);

        s.on_tool_end("bash", false);
        assert!(!s.edited_after_bash);
    }

    #[test]
    fn failed_bash_clears_tracking() {
        let mut s = RunControlState::default();
        s.on_tool_start("bash", Some("cargo build"));
        s.on_tool_end("bash", false);
        assert_eq!(s.last_bash_ok_cmd.as_deref(), Some("cargo build"));

        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", true);
        assert_eq!(s.last_bash_ok_cmd, None);

        s.on_tool_start("bash", None);
        s.on_tool_end("bash", false);
        assert_eq!(s.last_bash_ok_cmd, None);
    }

    #[test]
    fn non_bash_tools_do_not_touch_bash_state() {
        let mut s = RunControlState::default();
        s.on_tool_start("read_file", Some("src/main.rs"));
        s.on_tool_end("read_file", false);
        assert_eq!(s.tool_calls, 1);
        assert_eq!(s.last_bash_ok_cmd, None);
    }

    #[test]
    fn tracks_already_verified_and_edited_after_bash_for_pidev_tools() {
        let is_already_verified = |s: &RunControlState, cmd: &str| {
            !s.edited_after_bash && s.last_bash_ok_cmd.as_deref() == Some(cmd)
        };

        for edit_tool in ["edit", "write"] {
            let mut s = RunControlState::default();
            s.on_event(&RunEvent::ToolStart {
                tool: "bash".into(),
                hint: Some("cargo test".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: "bash".into(),
                is_error: false,
                message: None,
            });
            assert!(is_already_verified(&s, "cargo test"));
            assert!(!s.edited_after_bash);

            s.on_event(&RunEvent::ToolStart {
                tool: edit_tool.into(),
                hint: Some("src/lib.rs".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: edit_tool.into(),
                is_error: false,
                message: None,
            });
            assert!(s.edited_after_bash);
            assert!(!is_already_verified(&s, "cargo test"));

            // A subsequent passing bash run clears edited_after_bash.
            s.on_event(&RunEvent::ToolStart {
                tool: "bash".into(),
                hint: Some("cargo test".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: "bash".into(),
                is_error: false,
                message: None,
            });
            assert!(!s.edited_after_bash);
            assert!(is_already_verified(&s, "cargo test"));
        }
    }

    #[test]
    fn measures_tools_ms_and_stream_ttft() {
        let mut s = RunControlState::default();
        s.on_event(&RunEvent::TurnStart);
        std::thread::sleep(std::time::Duration::from_millis(10));
        // First Thinking consumes the TurnStart timestamp as ttft.
        s.on_event(&RunEvent::Thinking);
        assert!(
            s.llm_ttft_ms >= 5,
            "ttft should be measured: {}",
            s.llm_ttft_ms
        );
        assert!(s.turn_ttft_measured);
        // A runner-reported ttft is ignored once measured from the stream.
        s.on_event(&RunEvent::Info("llm_ttft_ms=9999".into()));
        assert!(s.llm_ttft_ms < 9000);

        std::thread::sleep(std::time::Duration::from_millis(10));
        s.on_event(&RunEvent::ToolStart {
            tool: "bash".into(),
            hint: Some("sleep 0.01".into()),
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        s.on_event(&RunEvent::ToolEnd {
            tool: "bash".into(),
            is_error: false,
            message: None,
        });
        assert!(
            s.tools_ms >= 5,
            "tools_ms should be measured: {}",
            s.tools_ms
        );

        // Next TurnStart re-enables ttft measurement; ToolStart alone counts.
        s.on_event(&RunEvent::TurnStart);
        s.on_event(&RunEvent::ToolStart {
            tool: "edit".into(),
            hint: Some("src/lib.rs".into()),
        });
        assert!(s.turn_ttft_measured);
    }

    #[test]
    fn runner_reported_ttft_prevents_tool_start_double_count() {
        // Reproduces 0-think tool-only turns (e.g. nemochonk-turbo):
        // TurnStart -> SSE tool_calls (no Thinking/TextDelta) -> Info("llm_ttft_ms=...")
        // -> ToolStart. Previously turn_started_at was left armed, so ToolStart added
        // the full turn duration a second time (~1.8x llm_total_ms).
        let mut s = RunControlState::default();
        let phase_started = Instant::now();

        for _ in 0..3 {
            s.on_event(&RunEvent::TurnStart);
            std::thread::sleep(std::time::Duration::from_millis(15));
            s.on_event(&RunEvent::Info("llm_ttft_ms=10".into()));
            // Subsequent ToolStart / non-streaming TextDelta must NOT add another TTFT sample.
            s.on_event(&RunEvent::ToolStart {
                tool: "read_file".into(),
                hint: Some("src/lib.rs".into()),
            });
            s.on_event(&RunEvent::TextDelta("done".into()));
            s.on_event(&RunEvent::ToolEnd {
                tool: "read_file".into(),
                is_error: false,
                message: None,
            });
        }

        let phase_total_ms = phase_started.elapsed().as_millis() as u64;
        assert_eq!(
            s.llm_ttft_ms, 30,
            "must count runner TTFT exactly once per turn"
        );
        assert!(
            s.llm_ttft_ms <= phase_total_ms,
            "summed ttft ({}) must never exceed phase total ({})",
            s.llm_ttft_ms,
            phase_total_ms
        );
    }

    #[test]
    fn tracks_already_verified_and_edited_after_bash_for_native_tools() {
        let is_already_verified = |s: &RunControlState, cmd: &str| {
            !s.edited_after_bash && s.last_bash_ok_cmd.as_deref() == Some(cmd)
        };

        for edit_tool in ["edit_file", "write_file", "append_file"] {
            let mut s = RunControlState::default();
            s.on_event(&RunEvent::TurnStart);
            s.on_event(&RunEvent::Thinking);
            s.on_event(&RunEvent::ToolStart {
                tool: "run_cmd".into(),
                hint: Some("cargo test".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: "run_cmd".into(),
                is_error: false,
                message: None,
            });
            s.on_event(&RunEvent::Usage {
                prompt_tokens: 100,
                cached_tokens: 20,
                completion_tokens: 30,
                reasoning_tokens: 5,
            });
            assert_eq!(s.turns, 1);
            assert_eq!(s.prompt_tokens, 100);
            assert_eq!(s.cached_tokens, 20);
            assert_eq!(s.completion_tokens, 30);
            assert_eq!(s.reasoning_tokens, 5);
            assert!(is_already_verified(&s, "cargo test"));
            assert!(!s.edited_after_bash);

            s.on_event(&RunEvent::ToolStart {
                tool: edit_tool.into(),
                hint: Some("src/lib.rs".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: edit_tool.into(),
                is_error: false,
                message: None,
            });
            assert!(s.edited_after_bash);
            assert!(!is_already_verified(&s, "cargo test"));

            // A failed run_cmd clears tracking.
            s.on_event(&RunEvent::ToolStart {
                tool: "run_cmd".into(),
                hint: Some("cargo test".into()),
            });
            s.on_event(&RunEvent::ToolEnd {
                tool: "run_cmd".into(),
                is_error: true,
                message: None,
            });
            assert_eq!(s.last_bash_ok_cmd, None);
            assert!(!is_already_verified(&s, "cargo test"));
        }
    }

    #[test]
    fn detects_repeated_single_tool_and_multi_tool_cycles_and_resets_on_edit() {
        // Period-1 loop: 3 identical grep calls are allowed; 4th trips breaker.
        let mut s = RunControlState::default();
        for _ in 0..3 {
            s.on_tool_start("grep", Some("pattern"));
            assert!(s.detect_tool_loop().is_none());
        }
        s.on_tool_start("grep", Some("pattern"));
        assert!(s
            .detect_tool_loop()
            .as_deref()
            .is_some_and(|m| m.contains("grep")));

        // An edit resets the window cleanly.
        s.on_tool_start("edit", Some("src/engine/mod.rs"));
        assert!(s.detect_tool_loop().is_none());

        // Multi-tool cycle: [read, read, read, bash] repeated 3x trips breaker.
        let mut s2 = RunControlState::default();
        for cycle in 0..3 {
            for _ in 0..3 {
                s2.on_tool_start("read", Some("src/engine/mod.rs"));
            }
            s2.on_tool_start("bash", Some("cargo check --lib"));
            if cycle < 2 {
                assert!(s2.detect_tool_loop().is_none());
            }
        }
        assert!(s2
            .detect_tool_loop()
            .as_deref()
            .is_some_and(|m| m.contains("read -> read -> read -> bash")));

        // Live turn cap check.
        let mut s3 = RunControlState::default();
        s3.on_turn_start();
        s3.on_turn_start();
        assert!(s3.check_abort(2).is_none());
        s3.on_turn_start();
        assert!(s3
            .check_abort(2)
            .as_deref()
            .is_some_and(|m| m.contains("live turn cap exceeded")));
    }

    #[test]
    fn read_loop_breaker_allows_paginated_reads() {
        let mut s = RunControlState::default();
        for _ in 0..4 {
            s.on_tool_start("read", Some("src/db.rs"));
            assert!(s.detect_tool_loop().is_none());
        }
        for _ in 0..2 {
            s.on_tool_start("read", Some("src/db.rs"));
        }
        assert!(s
            .detect_tool_loop()
            .as_deref()
            .is_some_and(|m| m.contains("read") && m.contains("6x")));
    }

    #[test]
    fn non_read_single_tool_loop_still_trips_at_four() {
        let mut s = RunControlState::default();
        for _ in 0..3 {
            s.on_tool_start("grep", Some("pattern"));
            assert!(s.detect_tool_loop().is_none());
        }
        s.on_tool_start("grep", Some("pattern"));
        assert!(s
            .detect_tool_loop()
            .as_deref()
            .is_some_and(|m| m.contains("grep") && m.contains("4x")));
    }

    #[test]
    fn tracks_max_turns_reached_event() {
        let mut s = RunControlState::default();
        assert!(!s.max_turns_reached);
        assert_eq!(s.max_turns_limit, None);

        s.on_event(&RunEvent::MaxTurnsReached { max_turns: 12 });
        assert!(s.max_turns_reached);
        assert_eq!(s.max_turns_limit, Some(12));

        // Other counters are untouched by the event.
        assert_eq!(s.turns, 0);
        assert_eq!(s.tool_calls, 0);
        assert_eq!(s.prompt_tokens, 0);
    }

    #[test]
    fn early_guardrail_fires_after_eight_turns_without_edits_and_resets_on_edit() {
        let mut s = RunControlState::default();
        for _ in 0..7 {
            s.on_turn_start();
            assert!(s.check_early_guardrail(40).is_none());
        }
        // An edit resets the no-progress turn streak before the threshold.
        s.on_tool_start("edit_file", Some("src/lib.rs"));
        for _ in 0..7 {
            s.on_turn_start();
            assert!(s.check_early_guardrail(40).is_none());
        }
        s.on_turn_start();
        let msg = s
            .check_early_guardrail(40)
            .expect("8th turn without edit should trigger early guardrail");
        assert!(msg.contains("8 turns without edits"));
        // One-shot: does not fire again.
        assert!(s.check_early_guardrail(40).is_none());
    }

    #[test]
    fn early_guardrail_triggers_on_same_path_across_pagination_and_dot_prefixes() {
        let mut s = RunControlState::default();
        let hints = [
            "./src/engine/state.rs",
            "src/engine/state.rs (offset=101, limit=100)",
            "src/./engine/../engine/state.rs (offset=201)",
            "src/engine/state.rs (limit=50)",
        ];
        for (i, hint) in hints.iter().enumerate() {
            s.on_tool_start("read_file", Some(hint));
            let diag = s.check_early_guardrail(40);
            if i + 1 < EARLY_READ_REPEATS {
                assert!(diag.is_none(), "unexpected trigger at read {}", i + 1);
            } else {
                assert_eq!(
                    diag.as_deref(),
                    Some("Previous attempt stalled: stop re-reading src/engine/state.rs; write the remaining report/code now")
                );
            }
        }
        // One-shot: never repeats even if the path is read again.
        s.on_tool_start("read_file", Some("src/engine/state.rs"));
        assert!(s.check_early_guardrail(40).is_none());
    }

    #[test]
    fn early_guardrail_triggers_at_seventy_percent_budget_with_low_edits() {
        // When max_turns is small enough that 70% arrives before
        // EARLY_NO_PROGRESS_TURNS (e.g. 7/10 = 70%), the budget percentage
        // trigger fires first.
        let mut s = RunControlState::default();
        for _ in 0..6 {
            s.on_turn_start();
        }
        assert!(s.check_early_guardrail(10).is_none());
        s.on_turn_start(); // 7/10 = 70%
        assert_eq!(
            s.check_early_guardrail(10).as_deref(),
            Some("Previous attempt stalled: stop exploring; write the remaining report/code now")
        );
        // One-shot even on later turns with still no edits.
        s.on_turn_start();
        assert!(s.check_early_guardrail(10).is_none());

        // Editing progress (more than LOW_EDIT_OUTPUT_MAX_EDITS) avoids both
        // the no-progress turn trigger and the low-edit budget trigger.
        let mut s2 = RunControlState::default();
        s2.on_tool_start("edit", Some("src/a.rs"));
        s2.on_tool_start("edit", Some("src/b.rs"));
        for _ in 0..30 {
            s2.on_turn_start();
        }
        assert!(s2.check_early_guardrail(40).is_none());
    }

    #[test]
    fn early_guardrail_avoids_false_positives_on_multi_file_reads_and_edits() {
        let mut s = RunControlState::default();
        for i in 0..12 {
            s.on_tool_start(
                "read_file",
                Some(&format!(
                    "src/file_{i}.rs (offset={}, limit=100)",
                    i * 100 + 1
                )),
            );
            assert!(s.check_early_guardrail(40).is_none());
        }
        // Re-reading after an edit resets the same-path count.
        for _ in 0..3 {
            s.on_tool_start("read_file", Some("src/file_0.rs"));
        }
        s.on_tool_start("edit", Some("src/file_0.rs"));
        assert_eq!(s.edit_calls, 1);
        assert!(s.check_early_guardrail(40).is_none());
        for _ in 0..3 {
            s.on_tool_start("read_file", Some("src/file_0.rs"));
        }
        assert!(s.check_early_guardrail(40).is_none());
    }

    #[test]
    fn repeat_failing_verify_triggers_after_three_identical_failures() {
        let mut s = RunControlState::default();
        for _ in 0..3 {
            s.on_tool_start("bash", Some("cargo test"));
            s.on_tool_end("bash", true);
        }
        assert_eq!(
            s.check_repeat_failing_verify().as_deref(),
            Some("Previous attempt repeated the same failing verify command 3 times (`cargo test`); the test may be exposing a genuine product defect — stop iterating blindly, report the failing assertion/finding and apply a minimal fix or escalate")
        );
    }

    #[test]
    fn repeat_failing_verify_triggers_even_with_edits_between_attempts() {
        let mut s = RunControlState::default();
        for _ in 0..3 {
            s.on_tool_start("bash", Some("cargo test"));
            s.on_tool_end("bash", true);
            s.on_tool_start("edit", Some("src/lib.rs"));
            s.on_tool_end("edit", false);
        }
        assert!(s.check_repeat_failing_verify().is_some());
    }

    #[test]
    fn repeat_failing_verify_is_one_shot() {
        let mut s = RunControlState::default();
        for _ in 0..3 {
            s.on_tool_start("bash", Some("cargo test"));
            s.on_tool_end("bash", true);
        }
        assert!(s.check_repeat_failing_verify().is_some());
        // One-shot: does not fire again.
        assert!(s.check_repeat_failing_verify().is_none());
    }

    #[test]
    fn repeat_failing_verify_does_not_trigger_on_distinct_failures() {
        let mut s = RunControlState::default();
        for cmd in ["cargo test", "cargo check", "cargo clippy"] {
            s.on_tool_start("bash", Some(cmd));
            s.on_tool_end("bash", true);
        }
        assert!(s.check_repeat_failing_verify().is_none());
    }

    #[test]
    fn repeat_failing_verify_does_not_trigger_on_interleaved_successes() {
        let mut s = RunControlState::default();
        // ok, fail, ok, fail, fail -> max count is 2.
        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", false);
        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", true);
        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", false);
        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", true);
        s.on_tool_start("bash", Some("cargo test"));
        s.on_tool_end("bash", true);
        assert!(s.check_repeat_failing_verify().is_none());
    }

    #[test]
    fn repeat_failing_verify_normalizes_whitespace() {
        let mut s = RunControlState::default();
        for cmd in ["cargo test", "  cargo   test  ", "cargo\ttest"] {
            s.on_tool_start("bash", Some(cmd));
            s.on_tool_end("bash", true);
        }
        assert!(s.check_repeat_failing_verify().is_some());
    }

    #[test]
    fn repeat_failing_verify_does_not_consume_early_guardrail_flag() {
        let mut s = RunControlState::default();
        // Trigger repeat-failing-verify.
        for _ in 0..3 {
            s.on_tool_start("bash", Some("cargo test"));
            s.on_tool_end("bash", true);
        }
        assert!(s.check_repeat_failing_verify().is_some());

        // The early guardrail should still be available and fire normally.
        for _ in 0..8 {
            s.on_turn_start();
        }
        let msg = s
            .check_early_guardrail(40)
            .expect("early guardrail should still fire");
        assert!(msg.contains("8 turns without edits"));

        // And it is one-shot too.
        assert!(s.check_early_guardrail(40).is_none());
    }
}
