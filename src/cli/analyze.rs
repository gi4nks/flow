use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::config::{
    apply_profile_override, load_resolved_config, startup_details, timeout_sec_for_phase,
};
use crate::context::layer::render_prompt_with_context;
use crate::engine::router::PhaseRouter;
use crate::error::FlowError;
use crate::prompts::load_prompt;
use crate::runners::PhaseKind;
use crate::ui::{color, format_duration, format_phase_banner, format_startup_header_with_details};

use super::{run_readonly_prompt_silent_with_turns, run_readonly_prompt_with_turns};

/// Extract the single graph-plan JSON document from an analysis response.
/// Prefers a fenced ```json block and falls back to a bare JSON object.
pub fn extract_graph_json(text: &str) -> Result<String, FlowError> {
    if let Some(block) = fenced_json_block(text) {
        let candidate = block.trim();
        let _: Value = serde_json::from_str(candidate).map_err(|e| {
            FlowError::Usage(format!("invalid graph plan json in fenced block: {e}"))
        })?;
        return Ok(candidate.to_string());
    }

    let bare = text.trim();
    if bare.starts_with('{') && bare.ends_with('}') {
        let value: Value = serde_json::from_str(bare)
            .map_err(|e| FlowError::Usage(format!("invalid graph plan json: {e}")))?;
        if value.is_object() {
            return Ok(bare.to_string());
        }
    }

    let snippet = text.trim();
    let snippet: String = snippet.chars().take(240).collect();
    Err(FlowError::Usage(format!(
        "no graph plan JSON block found in analysis output; expected one fenced ```json block with schema_version 1 and nodes (raw report: {snippet})"
    )))
}

fn fenced_json_block(text: &str) -> Option<&str> {
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let is_json_fence = line
            .trim()
            .strip_prefix("```")
            .is_some_and(|tag| tag.trim().eq_ignore_ascii_case("json"));
        offset += line.len();
        if !is_json_fence {
            continue;
        }
        let body_start = offset;
        for inner in lines.by_ref() {
            let closes = inner.trim().starts_with("```");
            let inner_start = offset;
            offset += inner.len();
            if closes {
                return Some(&text[body_start..inner_start]);
            }
        }
        return Some(&text[body_start..]);
    }
    None
}

/// Validate and normalize a graph-plan response into pretty JSON ready for
/// `flow queue graph`, in deterministic topological order with `--bump auto`
/// already injected into workflow args.
pub fn build_graph_plan(text: &str) -> Result<String, FlowError> {
    let raw = extract_graph_json(text)?;
    let nodes = super::graph::parse_graph_plan(&raw, &[])?;
    let labels: HashMap<String, usize> = nodes
        .iter()
        .enumerate()
        .filter_map(|(idx, node)| node.label.as_ref().map(|label| (label.clone(), idx)))
        .collect();
    let order = super::graph::validate_graph_dependencies(&nodes, &labels, &HashSet::new())?;
    let ordered_nodes: Vec<Value> = order
        .into_iter()
        .map(|idx| {
            let node = &nodes[idx];
            let args: Vec<String> = serde_json::from_str(&node.args_json)
                .map_err(|e| FlowError::Usage(format!("invalid graph node args: {e}")))?;
            let mut obj = serde_json::Map::new();
            if let Some(label) = &node.label {
                obj.insert("label".into(), json!(label));
            }
            obj.insert("repo".into(), json!(node.repo_path));
            obj.insert("args".into(), json!(args));
            if !node.after.is_empty() {
                obj.insert("after".into(), json!(node.after));
            }
            Ok(Value::Object(obj))
        })
        .collect::<Result<_, FlowError>>()?;
    let plan = json!({ "schema_version": 1, "nodes": ordered_nodes });
    serde_json::to_string_pretty(&plan)
        .map_err(|e| FlowError::Usage(format!("failed to serialize graph plan: {e}")))
}

fn topological_order_summary(plan_json: &str) -> String {
    let Ok(plan) = serde_json::from_str::<Value>(plan_json) else {
        return String::new();
    };
    plan["nodes"]
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .enumerate()
                .map(|(idx, node)| {
                    node.get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("#{idx}"))
                })
                .collect::<Vec<_>>()
                .join(" -> ")
        })
        .unwrap_or_default()
}

pub async fn run_with_options(
    global_path: Option<&Path>,
    cwd: &Path,
    query: String,
    out: Option<PathBuf>,
    profile: Option<String>,
    graph: bool,
    max_turns: Option<usize>,
) -> Result<(), FlowError> {
    let mut resolved = load_resolved_config(global_path, cwd)?;
    apply_profile_override(&mut resolved, profile)?;
    let router = PhaseRouter::from_config(&resolved)?;
    let template = load_prompt(if graph { "analyze_graph" } else { "analyze" })?;
    let ctx_cfg = resolved
        .project
        .context
        .with_profile_cap(resolved.active_profile.max_context_tokens);
    let prompt = render_prompt_with_context(cwd, &ctx_cfg, &template, None, &query).await;

    // Graph mode keeps stdout strictly machine-readable (pure JSON), so banners,
    // status lines and the topological order summary go to stderr instead.
    let emit = |line: String| {
        if graph {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };

    let started = std::time::Instant::now();
    let title = if graph { "ANALYZE GRAPH" } else { "ANALYZE" };
    emit(
        color::banner(&format_startup_header_with_details(
            &resolved.active_profile_name,
            &resolved.project_name,
            Some(&startup_details(&resolved, PhaseKind::Plan)),
        ))
        .to_string(),
    );
    emit(
        color::banner(&format_phase_banner(
            title,
            Some(&format!(
                "read-only{} | profile: {}",
                if graph { " | graph plan" } else { "" },
                resolved.active_profile_name
            )),
        ))
        .to_string(),
    );
    let timeout_sec = timeout_sec_for_phase(&resolved, PhaseKind::Plan);
    let thinking = {
        let raw = resolved.active_profile.step_thinking.trim();
        if raw.is_empty() {
            None
        } else {
            Some(raw.to_string())
        }
    };
    let output_text = if graph {
        let raw = run_readonly_prompt_silent_with_turns(
            &router,
            cwd,
            prompt,
            timeout_sec,
            max_turns,
            thinking,
        )
        .await?;
        build_graph_plan(&raw)?
    } else {
        run_readonly_prompt_with_turns(&router, cwd, prompt, timeout_sec, max_turns, thinking)
            .await?
    };

    emit(format!(
        "\n{}",
        color::dim(&format!(
            "✓ {title} finished in {}",
            format_duration(started.elapsed())
        ))
    ));
    if graph {
        emit(format!(
            "Topological order: {}",
            topological_order_summary(&output_text)
        ));
        println!("{output_text}");
    }

    if let Some(path) = out {
        std::fs::write(&path, &output_text)?;
        emit(
            color::ok(&format!(
                "✓ Saved {} to {}",
                if graph { "graph plan" } else { "analysis" },
                path.display()
            ))
            .to_string(),
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn extract_graph_json_finds_fenced_block() {
        let raw = "Analysis summary:\n\n```json\n{\"schema_version\": 1, \"nodes\": [{\"label\": \"a\", \"repo\": \".\", \"args\": [\"history\"]}]}\n```\n\nDone.";
        let extracted = extract_graph_json(raw).expect("fenced block should be extracted");
        let value: Value = serde_json::from_str(&extracted).expect("valid json");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["nodes"][0]["label"], "a");
    }

    #[test]
    fn extract_graph_json_falls_back_to_bare_json() {
        let raw =
            "  {\"schema_version\": 1, \"nodes\": [{\"repo\": \".\", \"args\": [\"history\"]}]}  ";
        let extracted = extract_graph_json(raw).expect("bare json should be accepted");
        assert!(extracted.starts_with('{') && extracted.ends_with('}'));
        let value: Value = serde_json::from_str(&extracted).expect("valid json");
        assert_eq!(value["nodes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn extract_graph_json_errors_when_block_missing() {
        let err =
            extract_graph_json("No JSON here, only prose with {braces}.").expect_err("should fail");
        assert!(matches!(err, FlowError::Usage(_)));
        assert!(err.to_string().contains("no graph plan JSON block"));

        let bad = "```json\n{not valid json}\n```";
        let err = extract_graph_json(bad).expect_err("invalid block should fail");
        assert!(err
            .to_string()
            .contains("invalid graph plan json in fenced block"));
    }

    #[test]
    fn build_graph_plan_reuses_validator_and_injects_bump_auto() {
        let dir = tempdir().expect("tempdir");
        let lib = dir.path().join("lib");
        let app = dir.path().join("app");
        fs::create_dir_all(&lib).expect("create lib");
        fs::create_dir_all(&app).expect("create app");
        let raw = format!(
            "Plan:\n```json\n{{\"schema_version\": 1, \"nodes\": [\n\
             {{\"label\": \"app\", \"repo\": \"{}\", \"args\": [\"--dry-run\", \"app\"], \"after\": [\"lib\"]}},\n\
             {{\"label\": \"lib\", \"repo\": \"{}\", \"args\": [\"--dry-run\", \"lib\"]}}\n\
             ]}}\n```\n",
            app.display(),
            lib.display()
        );

        let plan_str = build_graph_plan(&raw).expect("valid graph plan");
        let plan: Value = serde_json::from_str(&plan_str).expect("pretty json");
        assert_eq!(plan["schema_version"], 1);
        let nodes = plan["nodes"].as_array().expect("nodes array");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["label"], "lib");
        assert_eq!(
            nodes[0]["repo"],
            json!(fs::canonicalize(&lib).unwrap().display().to_string())
        );
        assert_eq!(
            nodes[0]["args"],
            json!(["--dry-run", "lib", "--bump", "auto"])
        );
        assert!(nodes[0].get("after").is_none());
        assert_eq!(nodes[1]["label"], "app");
        assert_eq!(
            nodes[1]["args"],
            json!(["--dry-run", "app", "--bump", "auto"])
        );
        assert_eq!(nodes[1]["after"], json!(["lib"]));
        crate::cli::graph::parse_graph_plan(&plan_str, &[]).expect("output is a valid graph plan");
    }

    #[test]
    fn topological_order_summary_lists_labels_in_plan_order() {
        let raw = json!({
            "schema_version": 1,
            "nodes": [
                {"label": "lib", "repo": ".", "args": ["history"]},
                {"repo": ".", "args": ["history"]},
                {"label": "app", "repo": ".", "args": ["history"], "after": ["lib"]}
            ]
        })
        .to_string();
        assert_eq!(topological_order_summary(&raw), "lib -> #1 -> app");
        assert_eq!(topological_order_summary("not json"), "");
    }

    #[test]
    fn build_graph_plan_rejects_cycles() {
        let dir = tempdir().expect("tempdir");
        let repo = dir.path().display().to_string();
        let raw = format!(
            "{{\"schema_version\": 1, \"nodes\": [\
             {{\"label\": \"a\", \"repo\": \"{repo}\", \"args\": [\"history\"], \"after\": [\"b\"]}}, \
             {{\"label\": \"b\", \"repo\": \"{repo}\", \"args\": [\"history\"], \"after\": [\"a\"]}}]}}"
        );
        let err = build_graph_plan(&raw).expect_err("cycle should be rejected");
        assert!(err.to_string().contains("dependency cycle detected"));
    }
}
