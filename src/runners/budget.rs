//! Token-budget estimation and tool-output compaction (ADR 021/023).
//!
//! Pure functions over the OpenAI message array: token estimation, pruning
//! decisions, rolling-window compaction, and output capping. No HTTP, no state.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::context::packer::chars_to_tokens;

/// Default tool-turn cap applied when no explicit cap is configured.
pub const DEFAULT_MAX_TOOL_TURNS: usize = 25;
/// Hard safety cap: configured turn limits are clamped to this maximum.
pub const MAX_TOOL_TURNS_SAFETY_CAP: usize = 100;
/// Number of most-recent assistant tool-call turns kept verbatim before pruning older outputs.
pub const KEEP_RECENT_TOOL_TURNS: usize = 6;
/// Older tool results exceeding this character threshold are replaced with a compact stub.
pub const PRUNE_TOOL_OUTPUT_CHARS: usize = 400;
/// Cap applied to `run_cmd` output injected into kept-recent tool messages (`PERF-V2-02`).
pub const RUN_CMD_RECENT_OUTPUT_CHARS: usize = 4000;

fn tool_call_label(tc: &Value) -> String {
    let func = tc.get("function").unwrap_or(&Value::Null);
    let name = func.get("name").and_then(Value::as_str).unwrap_or("tool");
    let raw_args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
    if let Ok(args) = serde_json::from_str::<Value>(raw_args) {
        if let Some(detail) = ["path", "command", "pattern"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
        {
            let compact: String = detail.replace('\n', " ").chars().take(60).collect();
            return format!("{name}:{compact}");
        }
    }
    name.to_string()
}

/// Estimates the token count of a message list by summing stringified content
/// and `tool_calls` function-argument characters, then converting via
/// `chars_to_tokens` (chars / 4, rounded up).
pub fn estimate_messages_tokens(messages: &[Value]) -> usize {
    let mut chars = 0usize;
    for msg in messages {
        if let Some(content) = msg.get("content") {
            match content {
                Value::String(text) => chars += text.chars().count(),
                Value::Array(parts) => {
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            chars += text.chars().count();
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                if let Some(args) = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    chars += args.chars().count();
                }
            }
        }
    }
    chars_to_tokens(chars)
}

/// Returns `true` when pruning old tool results is warranted: the estimated
/// Returns `true` when pruning old tool results is warranted: the estimated
/// prompt size exceeds 70% of `max_prompt_tokens` (bounded absolute floor of
/// 3000 tokens). Keeping compaction strictly above the warm-session reset
/// ceiling (50%) guarantees warm threads never enter KV-thrashing pruning.
pub fn should_prune_tool_results_with_turns(
    messages: &[Value],
    max_prompt_tokens: usize,
    _assistant_tool_turns: usize,
) -> bool {
    let threshold = (max_prompt_tokens * 70 / 100).max(3000);
    estimate_messages_tokens(messages) > threshold
}

/// Backwards-compatible wrapper: pruning decision based on the token
/// threshold only (turn count 0).
pub fn should_prune_tool_results(messages: &[Value], max_prompt_tokens: usize) -> bool {
    should_prune_tool_results_with_turns(messages, max_prompt_tokens, 0)
}

/// Token ceiling above which a warm cross-step conversation thread is reset
/// to a fresh session before starting the next task (ADR 024). Kept strictly
/// below the 70% compaction threshold so warm sessions never thrash KV cache.
pub fn warm_session_reset_threshold(max_prompt_tokens: usize) -> usize {
    (max_prompt_tokens * 50 / 100).max(12_000)
}

/// Compacts older tool result payloads beyond the rolling window while preserving
/// every OpenAI `tool_call` / `tool_result` pair (`role: "tool"` + `tool_call_id`).
/// Returns the set of `tool_call_id`s whose contents are truncated.
pub fn prune_old_tool_results(
    messages: &mut [Value],
    keep_recent_turns: usize,
    max_chars: usize,
) -> HashSet<String> {
    let assistant_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let is_assistant = m.get("role").and_then(Value::as_str) == Some("assistant");
            let has_calls = m
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if is_assistant && has_calls {
                Some(i)
            } else {
                None
            }
        })
        .collect();

    if assistant_indices.len() <= keep_recent_turns {
        return HashSet::new();
    }

    let cutoff = assistant_indices.len() - keep_recent_turns;
    let mut old_calls: HashMap<String, String> = HashMap::new();
    for &idx in &assistant_indices[..cutoff] {
        if let Some(calls) = messages[idx].get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    old_calls.insert(id.to_string(), tool_call_label(tc));
                }
            }
        }
    }

    let mut pruned_ids = HashSet::new();
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let id = match msg.get("tool_call_id").and_then(Value::as_str) {
            Some(id) if old_calls.contains_key(id) => id.to_string(),
            _ => continue,
        };
        let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
        if content.starts_with("[output truncated:") {
            pruned_ids.insert(id);
            continue;
        }
        // Never hide error strings or existing policy/guardrail stubs: only
        // genuine tool output payloads are compacted into truncation stubs.
        if content.starts_with("ERROR:")
            || content.starts_with("[read_file deduplicated:")
            || content.starts_with("[tool rejected:")
        {
            continue;
        }
        let char_len = content.chars().count();
        if char_len > max_chars {
            let label = &old_calls[&id];
            msg["content"] =
                Value::String(format!("[output truncated: {label}, {char_len} chars]"));
            pruned_ids.insert(id);
        }
    }
    pruned_ids
}

/// Caps `run_cmd` output injected into recent tool messages, keeping a head slice
/// and appending a compact truncation stub (`PERF-V2-02`).
pub fn cap_run_cmd_output(output: &str, max_chars: usize) -> String {
    let char_len = output.chars().count();
    if char_len <= max_chars {
        return output.to_string();
    }
    let head: String = output.chars().take(max_chars).collect();
    format!("{head}\n[output truncated: run_cmd, {char_len} chars]")
}

/// Resolves the effective tool-turn cap from an optional configured value:
/// `None` falls back to [`DEFAULT_MAX_TOOL_TURNS`], and any provided value is
/// clamped to [`MAX_TOOL_TURNS_SAFETY_CAP`].
pub fn resolve_max_tool_turns(cap: Option<usize>) -> usize {
    cap.unwrap_or(DEFAULT_MAX_TOOL_TURNS)
        .min(MAX_TOOL_TURNS_SAFETY_CAP)
}

#[cfg(test)]
mod budget_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn estimate_messages_tokens_empty_is_zero() {
        assert_eq!(estimate_messages_tokens(&[]), 0);
    }

    #[test]
    fn estimate_messages_tokens_counts_content_and_tool_call_args() {
        let messages = vec![
            json!({"role": "user", "content": "a".repeat(40)}),
            json!({
                "role": "assistant",
                "content": "b".repeat(20),
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "run_cmd", "arguments": "c".repeat(40)}
                }]
            }),
        ];
        // 40 + 20 + 40 = 100 chars -> 25 tokens.
        assert_eq!(estimate_messages_tokens(&messages), 25);
    }

    #[test]
    fn should_prune_respects_threshold_and_floor() {
        // Floor of 3000 tokens: even a large max_prompt_tokens keeps the floor.
        let small = vec![json!({"role": "user", "content": "x".repeat(100)})];
        assert!(!should_prune_tool_results(&small, 1_000_000));

        // Below 70% of budget -> no prune.
        // 10_000 tokens budget -> threshold max(7000, 3000) = 7000 tokens
        // -> 28_000 chars; 24_000 chars = 6000 tokens stays below.
        let below = vec![json!({"role": "user", "content": "x".repeat(24_000)})];
        assert!(!should_prune_tool_results(&below, 10_000));

        // Above 70% of budget -> prune (32_000 chars = 8000 tokens > 7000).
        let above = vec![json!({"role": "user", "content": "x".repeat(32_000)})];
        assert!(should_prune_tool_results(&above, 10_000));

        // Floor respected: 1000-token budget -> threshold max(400, 3000) = 3000
        // tokens -> 12_000 chars.
        let floor_below = vec![json!({"role": "user", "content": "x".repeat(12_000)})];
        assert!(!should_prune_tool_results(&floor_below, 1_000));
        let floor_above = vec![json!({"role": "user", "content": "x".repeat(20_000)})];
        assert!(should_prune_tool_results(&floor_above, 1_000));
    }

    #[test]
    fn should_prune_preserves_kv_cache_below_token_threshold_even_on_long_steps() {
        // 15 assistant tool-call turns with modest outputs: well under the
        // 40% token threshold. Stay append-only so KV prefix cache is not
        // invalidated on every turn on high-context providers.
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        for i in 0..15 {
            messages.push(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{i}"),
                    "type": "function",
                    "function": {"name": "run_cmd", "arguments": "{\"cmd\": \"ls\"}"}
                }]
            }));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": "file_a.txt\nfile_b.txt"
            }));
        }
        // Sanity: below the token threshold (10_000-token budget -> 4000
        // tokens -> 16_000 chars).
        assert!(estimate_messages_tokens(&messages) < 4000);
        assert!(!should_prune_tool_results(&messages, 10_000));
        assert!(!should_prune_tool_results_with_turns(&messages, 10_000, 11));
        assert!(!should_prune_tool_results_with_turns(&messages, 10_000, 12));
        assert!(!should_prune_tool_results_with_turns(&messages, 10_000, 15));

        // Once the prompt crosses the absolute floor token threshold, pruning enables.
        if let Some(last) = messages
            .iter_mut()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        {
            last["content"] = Value::String("x".repeat(20_000));
        }
        assert!(estimate_messages_tokens(&messages) > 3000);
        assert!(should_prune_tool_results_with_turns(&messages, 2_000, 15));

        // Every tool_call / tool_result pair stays balanced after pruning.
        let mut pruned = messages.clone();
        let ids =
            prune_old_tool_results(&mut pruned, KEEP_RECENT_TOOL_TURNS, PRUNE_TOOL_OUTPUT_CHARS);
        let call_ids: HashSet<String> = pruned
            .iter()
            .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
            .flatten()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        let result_ids: HashSet<String> = pruned
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
            .filter_map(|m| m.get("tool_call_id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        assert_eq!(call_ids, result_ids);
        assert!(
            ids.is_empty(),
            "modest outputs are under max_chars, nothing to truncate"
        );
    }

    #[test]
    fn prune_leaves_short_steps_byte_identical_for_cache_hits() {
        // Short step: 5 assistant tool-call turns (< 12) with low token usage.
        // Even oversized individual outputs must stay untouched so the KV
        // prefix cache is preserved (messages remain byte-identical).
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        for i in 0..5 {
            messages.push(json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": format!("call_{i}"),
                        "type": "function",
                        "function": {"name": "read_file", "arguments": format!("{{\"path\": \"f{i}.txt\"}}")}
                    }]
                }));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": "x".repeat(PRUNE_TOOL_OUTPUT_CHARS * 2)
            }));
        }
        let before = messages.clone();
        let ids = prune_old_tool_results(
            &mut messages,
            KEEP_RECENT_TOOL_TURNS,
            PRUNE_TOOL_OUTPUT_CHARS,
        );
        assert!(ids.is_empty(), "short step must not truncate anything");
        assert_eq!(messages, before, "short step messages must stay untouched");
        assert!(
            !should_prune_tool_results_with_turns(&messages, 10_000, 5),
            "short step stays below both prune triggers"
        );
    }

    #[test]
    fn prune_truncates_oversized_non_run_cmd_outputs_but_never_errors() {
        // 10 turns with keep_recent_turns = 6 -> cutoff = 4, so the first
        // four tool results are eligible for truncation.
        let mut messages = vec![json!({"role": "user", "content": "task"})];
        let names = ["read_file", "run_cmd", "read_file", "run_cmd"];
        for i in 0..10 {
            let name = names.get(i).copied().unwrap_or("read_file");
            messages.push(json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": format!("call_{i}"),
                        "type": "function",
                        "function": {"name": name, "arguments": "{\"path\": \"a.txt\", \"command\": \"ls\"}"}
                    }]
                }));
            let content = if i == 1 {
                // Old ERROR payload: must never be hidden by truncation.
                format!("ERROR: {}", "boom ".repeat(300))
            } else {
                "y".repeat(PRUNE_TOOL_OUTPUT_CHARS * 3)
            };
            messages.push(json!({
                "role": "tool",
                "tool_call_id": format!("call_{i}"),
                "content": content
            }));
        }
        let ids = prune_old_tool_results(
            &mut messages,
            KEEP_RECENT_TOOL_TURNS,
            PRUNE_TOOL_OUTPUT_CHARS,
        );

        let content_of = |id: &str| {
            messages
                .iter()
                .find(|m| m.get("tool_call_id").and_then(Value::as_str) == Some(id))
                .and_then(|m| m.get("content").and_then(Value::as_str))
                .unwrap_or("")
                .to_string()
        };

        // Oversized non-run_cmd outputs (read_file) are truncated with a stub.
        assert!(ids.contains("call_0") && ids.contains("call_2"));
        assert!(content_of("call_0").starts_with("[output truncated: read_file:a.txt, "));
        assert!(content_of("call_2").starts_with("[output truncated: read_file:a.txt, "));
        // Oversized run_cmd outputs are truncated too.
        assert!(ids.contains("call_3"));
        assert!(content_of("call_3").starts_with("[output truncated: run_cmd:a.txt, "));
        // ERROR content is never truncated, even when old.
        assert!(!ids.contains("call_1"));
        assert!(content_of("call_1").starts_with("ERROR: "));
        // Recent window (last 6 turns) stays untouched.
        for i in 4..10 {
            assert!(!ids.contains(&format!("call_{i}")));
        }
        // Every tool_call / tool_result pair remains balanced after pruning.
        let call_ids: HashSet<String> = messages
            .iter()
            .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
            .flatten()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        let result_ids: HashSet<String> = messages
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
            .filter_map(|m| m.get("tool_call_id").and_then(Value::as_str))
            .map(String::from)
            .collect();
        assert_eq!(call_ids, result_ids);
    }
}
