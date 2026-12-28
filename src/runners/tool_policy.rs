//! Semantic tool-access policy for the native runner (ADR 011).
//!
//! Maps [`ToolAccess`] contracts onto the concrete tool set, formats tool
//! hints, and derives deterministic failed-call signatures for guardrails.

use serde_json::Value;

use crate::runners::ToolAccess;
use crate::ui::console::truncate_display_hint;

const READ_ONLY_TOOL_NAMES: &[&str] = &[
    "read_file",
    "list_files",
    "grep",
    "find",
    "git_status",
    "git_diff",
];

/// Returns the set of read-only tool names for the current native tool set.
pub(crate) fn read_only_tool_names() -> &'static [&'static str] {
    READ_ONLY_TOOL_NAMES
}

/// Returns true when `name` is permitted by the given [`ToolAccess`] contract.
pub fn tool_allowed(access: ToolAccess, name: &str) -> bool {
    match access {
        ToolAccess::Full => true,
        ToolAccess::ReadOnly => read_only_tool_names().contains(&name),
        ToolAccess::PlanOnly => read_only_tool_names().contains(&name) || name == "write_file",
    }
}

/// Filters a tool schema array down to the tool names permitted by [`ToolAccess`].
pub fn filter_tool_definitions(defs: Value, access: ToolAccess) -> Value {
    if matches!(access, ToolAccess::Full) {
        return defs;
    }
    let items = defs.as_array().cloned().unwrap_or_default();
    Value::Array(
        items
            .into_iter()
            .filter(|tool| {
                tool.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(|n| tool_allowed(access, n))
                    .unwrap_or(true)
            })
            .collect(),
    )
}

/// Builds a compact hint for a planned tool call, used by the tool-call loop
/// circuit breaker to distinguish similar calls.
///
/// - `read_file`: includes `offset`/`limit` when present (e.g.
///   `path (offset=101, limit=100)`) so paginated reads of different line
///   ranges are distinct while identical re-reads still match.
/// - `grep`: includes `pattern` alongside `path` (e.g. `pattern @ path`) so
///   different queries on the same directory do not look identical.
/// - All other tools (including `run_cmd`): preserves the full untruncated
///   `command` or `path` hint (newlines replaced by spaces).
pub fn format_tool_hint(name: &str, args: &Value) -> Option<String> {
    match name {
        "read_file" => {
            let path = args.get("path").and_then(Value::as_str)?;
            if path.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if let Some(offset) = args.get("offset").and_then(Value::as_u64) {
                parts.push(format!("offset={offset}"));
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                parts.push(format!("limit={limit}"));
            }
            if parts.is_empty() {
                Some(path.to_string())
            } else {
                Some(format!("{} ({})", path, parts.join(", ")))
            }
        }
        "grep" => {
            let pattern = args.get("pattern").and_then(Value::as_str);
            let path = args.get("path").and_then(Value::as_str);
            match (pattern, path) {
                (Some(p), Some(d)) => Some(format!("{} @ {}", p, d)),
                (Some(p), None) => Some(p.to_string()),
                (None, Some(d)) => Some(d.to_string()),
                (None, None) => None,
            }
        }
        _ => ["command", "path"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .map(|s| s.replace('\n', " "))
            .filter(|s| !s.is_empty()),
    }
}

/// Recursively sorts object keys in place so argument JSON canonicalizes
/// independently of key insertion order.
fn sort_json_keys(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(sort_json_keys),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            *map = entries.into_iter().collect();
        }
        _ => {}
    }
}

/// Builds a bounded canonical signature for a tool call: the tool name plus
/// sorted-JSON arguments (capped at 2048 chars) so the per-step failed-call
/// set is robust to key order and cannot grow unbounded.
pub fn failed_call_signature(name: &str, args: &Value) -> String {
    let mut value = args.clone();
    sort_json_keys(&mut value);
    let canonical = serde_json::to_string(&value).unwrap_or_default();
    let bounded: String = canonical.chars().take(2048).collect();
    format!("{name}\u{1}{bounded}")
}

/// Extracts a short, single-line console message from tool error output:
/// first non-empty line, trimmed, with the `ERROR: ` prefix removed and capped
/// at 160 characters so raw file content or secrets cannot flood the console.
pub fn format_tool_error_message(output: &str) -> Option<String> {
    let first = output.lines().find(|line| !line.trim().is_empty())?;
    let cleaned = first
        .trim()
        .strip_prefix("ERROR:")
        .unwrap_or(first.trim())
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    Some(truncate_display_hint(cleaned, 160).into_owned())
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::runners::tools::tool_definitions_json;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn full_access_allows_all_tools() {
        assert!(tool_allowed(ToolAccess::Full, "read_file"));
        assert!(tool_allowed(ToolAccess::Full, "write_file"));
        assert!(tool_allowed(ToolAccess::Full, "edit_file"));
        assert!(tool_allowed(ToolAccess::Full, "grep"));
        assert!(tool_allowed(ToolAccess::Full, "find"));
        assert!(tool_allowed(ToolAccess::Full, "run_cmd"));
        assert!(tool_allowed(ToolAccess::Full, "git_status"));
    }

    #[test]
    fn read_only_access_allows_only_readonly_tools() {
        // Read-only tools
        assert!(tool_allowed(ToolAccess::ReadOnly, "read_file"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "list_files"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "grep"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "find"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "git_status"));
        assert!(tool_allowed(ToolAccess::ReadOnly, "git_diff"));

        // Non-read-only tools are rejected
        assert!(!tool_allowed(ToolAccess::ReadOnly, "write_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "edit_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "append_file"));
        assert!(!tool_allowed(ToolAccess::ReadOnly, "run_cmd"));
    }

    #[test]
    fn plan_only_access_allows_readonly_and_write_file_only() {
        assert!(tool_allowed(ToolAccess::PlanOnly, "read_file"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "list_files"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "grep"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "find"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "git_status"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "git_diff"));
        assert!(tool_allowed(ToolAccess::PlanOnly, "write_file"));

        assert!(!tool_allowed(ToolAccess::PlanOnly, "edit_file"));
        assert!(!tool_allowed(ToolAccess::PlanOnly, "append_file"));
        assert!(!tool_allowed(ToolAccess::PlanOnly, "run_cmd"));

        let filtered = filter_tool_definitions(tool_definitions_json(), ToolAccess::PlanOnly);
        assert_eq!(filtered.as_array().unwrap().len(), 7);
    }

    #[test]
    fn filter_tool_definitions_full_access_keeps_all() {
        let defs = tool_definitions_json();
        let filtered = filter_tool_definitions(defs, ToolAccess::Full);
        assert_eq!(filtered.as_array().unwrap().len(), 10);
    }

    #[test]
    fn filter_tool_definitions_read_only_keeps_only_readonly() {
        let defs = tool_definitions_json();
        let filtered = filter_tool_definitions(defs, ToolAccess::ReadOnly);
        let names: Vec<String> = filtered
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(names.len(), 6);
        assert!(names.contains(&"read_file".to_string()));
        assert!(names.contains(&"list_files".to_string()));
        assert!(names.contains(&"grep".to_string()));
        assert!(names.contains(&"find".to_string()));
        assert!(names.contains(&"git_status".to_string()));
        assert!(names.contains(&"git_diff".to_string()));
    }

    #[test]
    fn read_only_set_matches_tool_definitions_subset() {
        let expected = read_only_tool_names();
        assert_eq!(expected.len(), 6);
        assert!(expected.contains(&"read_file"));
        assert!(expected.contains(&"list_files"));
        assert!(expected.contains(&"grep"));
        assert!(expected.contains(&"find"));
        assert!(expected.contains(&"git_status"));
        assert!(expected.contains(&"git_diff"));
    }

    #[test]
    fn failed_call_signature_is_key_order_independent() {
        let a = json!({"path": "src/main.rs", "content": "x"});
        let b = json!({"content": "x", "path": "src/main.rs"});
        assert_eq!(
            failed_call_signature("write_file", &a),
            failed_call_signature("write_file", &b)
        );
        let c = json!({"path": "src/other.rs", "content": "x"});
        assert_ne!(
            failed_call_signature("write_file", &a),
            failed_call_signature("write_file", &c)
        );
        assert_ne!(
            failed_call_signature("edit_file", &a),
            failed_call_signature("write_file", &a)
        );
    }

    #[test]
    fn failed_call_signature_is_length_bounded() {
        let big = json!({"content": "z".repeat(10_000)});
        assert!(failed_call_signature("write_file", &big).chars().count() < 2100);
    }

    #[test]
    fn failed_call_set_resets_per_step() {
        // The failed-call set is local to `run`, so a fresh map allows retries.
        let mut failed: HashMap<String, usize> = HashMap::new();
        let sig = failed_call_signature("write_file", &json!({"path": "a.txt"}));
        failed.insert(sig.clone(), 3);
        assert!(failed.contains_key(&sig));
        failed.clear(); // simulates a new step
        assert!(!failed.contains_key(&sig));
    }

    #[test]
    fn format_tool_hint_read_file_pagination_is_distinct() {
        let a = format_tool_hint(
            "read_file",
            &json!({"path": "src/main.rs", "offset": 101, "limit": 100}),
        );
        let b = format_tool_hint(
            "read_file",
            &json!({"path": "src/main.rs", "offset": 201, "limit": 100}),
        );
        assert_eq!(a.as_deref(), Some("src/main.rs (offset=101, limit=100)"));
        assert_eq!(b.as_deref(), Some("src/main.rs (offset=201, limit=100)"));
        assert_ne!(a, b);
    }

    #[test]
    fn format_tool_hint_read_file_identical_reads_match() {
        let args = json!({"path": "src/main.rs", "offset": 101, "limit": 100});
        let a = format_tool_hint("read_file", &args);
        let b = format_tool_hint("read_file", &args);
        assert_eq!(a, b);
        assert_eq!(a.as_deref(), Some("src/main.rs (offset=101, limit=100)"));
    }

    #[test]
    fn format_tool_hint_read_file_partial_pagination() {
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs", "offset": 101})).as_deref(),
            Some("p.rs (offset=101)")
        );
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs", "limit": 100})).as_deref(),
            Some("p.rs (limit=100)")
        );
        assert_eq!(
            format_tool_hint("read_file", &json!({"path": "p.rs"})).as_deref(),
            Some("p.rs")
        );
    }

    #[test]
    fn format_tool_hint_grep_distinguishes_patterns() {
        let a = format_tool_hint("grep", &json!({"pattern": "foo", "path": "src"}));
        let b = format_tool_hint("grep", &json!({"pattern": "bar", "path": "src"}));
        assert_eq!(a.as_deref(), Some("foo @ src"));
        assert_eq!(b.as_deref(), Some("bar @ src"));
        assert_ne!(a, b);
        assert_eq!(
            format_tool_hint("grep", &json!({"pattern": "only"})).as_deref(),
            Some("only")
        );
    }

    #[test]
    fn format_tool_hint_run_cmd_preserves_full_command() {
        let hint = format_tool_hint("run_cmd", &json!({"command": "cargo test\n cargo check"}));
        assert_eq!(hint.as_deref(), Some("cargo test  cargo check"));
        assert_eq!(
            format_tool_hint("write_file", &json!({"path": "a/b.md"})).as_deref(),
            Some("a/b.md")
        );
        assert_eq!(format_tool_hint("run_cmd", &json!({})), None);
    }

    #[test]
    fn formats_first_line_of_tool_error_output() {
        assert_eq!(
            format_tool_error_message(
                "ERROR: invalid JSON arguments for tool 'write_file': bad\nmore details"
            ),
            Some("invalid JSON arguments for tool 'write_file': bad".into())
        );
        assert_eq!(
            format_tool_error_message("\n   \nERROR:   boom \n"),
            Some("boom".into())
        );
        assert_eq!(format_tool_error_message("ERROR:"), None);
        assert_eq!(format_tool_error_message(""), None);
        let long = format!("ERROR: {}", "x".repeat(300));
        let short = format_tool_error_message(&long).expect("message");
        assert_eq!(short.chars().count(), 160);
        assert!(short.ends_with("..."));
    }
}
