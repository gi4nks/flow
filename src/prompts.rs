use std::fs;
use std::path::{Path, PathBuf};

use crate::error::FlowError;

const EMBEDDED_PLAN: &str = include_str!("../prompts/plan.md");
const EMBEDDED_STEP: &str = include_str!("../prompts/step.md");
const EMBEDDED_HANDOFF: &str = include_str!("../prompts/handoff.md");
const EMBEDDED_COMPLETE: &str = include_str!("../prompts/complete.md");
const EMBEDDED_REPAIR: &str = include_str!("../prompts/repair.md");
const EMBEDDED_ANALYZE: &str = include_str!("../prompts/analyze.md");
const EMBEDDED_ANALYZE_GRAPH: &str = include_str!("../prompts/analyze_graph.md");
const EMBEDDED_CRAFT_QUESTIONS: &str = include_str!("../prompts/craft_questions.md");
const EMBEDDED_CRAFT_SYNTHESIZE: &str = include_str!("../prompts/craft_synthesize.md");

/// Load a prompt template by phase name, checking an optional override directory first.
pub fn load_prompt_from(name: &str, override_dir: Option<&Path>) -> Result<String, FlowError> {
    if let Some(dir) = override_dir {
        let candidate = dir.join(format!("{name}.md"));
        if candidate.is_file() {
            return Ok(fs::read_to_string(candidate)?);
        }
    }

    match name {
        "plan" => Ok(EMBEDDED_PLAN.to_string()),
        "step" => Ok(EMBEDDED_STEP.to_string()),
        "handoff" => Ok(EMBEDDED_HANDOFF.to_string()),
        "complete" => Ok(EMBEDDED_COMPLETE.to_string()),
        "repair" => Ok(EMBEDDED_REPAIR.to_string()),
        "analyze" => Ok(EMBEDDED_ANALYZE.to_string()),
        "analyze_graph" => Ok(EMBEDDED_ANALYZE_GRAPH.to_string()),
        "craft_questions" => Ok(EMBEDDED_CRAFT_QUESTIONS.to_string()),
        "craft_synthesize" => Ok(EMBEDDED_CRAFT_SYNTHESIZE.to_string()),
        _ => Err(FlowError::Usage(format!("unknown prompt template: {name}"))),
    }
}

/// Load a prompt template checking `~/.config/flow/prompts/` (or legacy `pi-flow/prompts/`) then embedded defaults.
pub fn load_prompt(name: &str) -> Result<String, FlowError> {
    let override_dir: Option<PathBuf> = crate::config::global_config_root().map(|d| {
        let primary = d.join("flow").join("prompts");
        if primary.is_dir() {
            primary
        } else {
            d.join("pi-flow").join("prompts")
        }
    });
    load_prompt_from(name, override_dir.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_embedded_prompts() {
        for name in [
            "plan",
            "step",
            "handoff",
            "complete",
            "repair",
            "analyze",
            "analyze_graph",
            "craft_questions",
            "craft_synthesize",
        ] {
            let content = load_prompt_from(name, None).expect("embedded prompt should load");
            assert!(!content.trim().is_empty());
        }
    }

    #[test]
    fn loads_override_prompt_when_present() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("plan.md"), "CUSTOM PLAN $@").expect("write");
        let content = load_prompt_from("plan", Some(dir.path())).expect("override should load");
        assert_eq!(content, "CUSTOM PLAN $@");
    }

    #[test]
    fn rejects_unknown_prompt_name() {
        let err = load_prompt_from("nonexistent", None).expect_err("should fail");
        assert!(matches!(err, FlowError::Usage(_)));
    }

    #[test]
    fn embedded_analyze_graph_contains_guidance_rules() {
        for rule in [
            "EXACTLY ONE fenced ```json code block",
            "\"schema_version\": 1",
            "shared libraries before their consumers",
            "Minimal dependencies",
            "No shell",
        ] {
            assert!(
                EMBEDDED_ANALYZE_GRAPH.contains(rule),
                "missing analyze_graph rule: {rule}"
            );
        }
        assert!(EMBEDDED_ANALYZE_GRAPH.contains("$@"));
    }

    #[test]
    fn embedded_step_contains_guidance_rules() {
        for rule in [
            "requesting chunks of at least 400 lines",
            "Keep edits strictly within the Active Task scope; do not modify unrelated files or weaken existing tests to make Verify pass.",
            "If `Previous attempt ...` feedback is present below, address that exact failure first.",
        ] {
            assert!(EMBEDDED_STEP.contains(rule), "missing step rule: {rule}");
        }
    }

    #[test]
    fn embedded_plan_contains_guidance_rules() {
        for rule in [
            "request chunks of at least 400 lines",
            "use single backslashes (\\., \\?), never doubled \\\\",
            "ONE final context-sync task updating CONTEXT.md",
            "Skip it for bugfixes, tests, UI tweaks, and internal refactors",
            "This documentation task is the one allowed exception",
        ] {
            assert!(EMBEDDED_PLAN.contains(rule), "missing plan rule: {rule}");
        }
    }
}
