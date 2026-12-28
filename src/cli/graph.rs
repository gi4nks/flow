//! Graph-plan parsing, validation, and atomic submission (ADR 018/019).
//!
//! This module is the shared Seam for every graph-plan consumer:
//! `flow enqueue --graph`, `flow queue graph`, and `flow analyze --graph`.
//! Parsing/validation is pure (no database access); submission is the only
//! side-effecting entry point.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::config::{expand_tilde, load_resolved_config};
use crate::error::FlowError;
use crate::store::{GraphJobNode, RunStore};
use crate::ui::{color, format_startup_header};

use super::queue::{
    canonicalize_existing_dir, label_to_job_id, normalize_job_label, with_auto_bump,
};
use super::write_stdout_line;

/// JSON envelope printed by `submit_graph_plan` when `--json` is requested.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GraphSubmitJsonOutput {
    pub schema_version: u32,
    pub mapping: BTreeMap<String, i64>,
}

/// Parse and strictly validate a graph plan JSON document into store nodes.
///
/// Accepted schema: `{schema_version: 1, nodes: [{label?, repo, args: string[],
/// after?: (string|number)[]}]}`. Validation is pure: no database access and no
/// side effects. `allowed_roots` bounds canonicalized repo directories; when
/// empty, only existence/directory checks are performed here.
pub fn parse_graph_plan(
    raw: &str,
    allowed_roots: &[PathBuf],
) -> Result<Vec<GraphJobNode>, FlowError> {
    parse_graph_plan_with_known_labels(raw, allowed_roots, &HashSet::new())
}

/// Variant of `parse_graph_plan` that also accepts `after` references to
/// already-known labels from the queue store.
pub fn parse_graph_plan_with_known_labels(
    raw: &str,
    allowed_roots: &[PathBuf],
    known_labels: &HashSet<String>,
) -> Result<Vec<GraphJobNode>, FlowError> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|e| FlowError::Usage(format!("invalid graph plan json: {e}")))?;
    let obj = expect_object(&root, "graph plan")?;
    check_keys(
        obj,
        &["schema_version", "nodes"],
        &["schema_version", "nodes"],
        "graph plan",
    )?;
    match obj.get("schema_version") {
        Some(Value::Number(n)) if n.as_u64() == Some(1) => {}
        Some(other) => {
            return Err(FlowError::Usage(format!(
                "unsupported graph plan schema_version {other}; expected 1"
            )));
        }
        None => {
            return Err(FlowError::Usage(
                "graph plan missing schema_version (expected 1)".into(),
            ));
        }
    }
    let nodes_value = obj
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| FlowError::Usage("graph plan 'nodes' must be an array".into()))?;
    if nodes_value.is_empty() {
        return Err(FlowError::Usage(
            "graph plan must contain at least one node".into(),
        ));
    }

    let canonical_roots = allowed_roots
        .iter()
        .map(|root| canonicalize_existing_dir(root))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|e| FlowError::Usage(format!("invalid allowed root: {e}")))?;

    let mut labels = HashMap::new();
    let mut nodes = Vec::with_capacity(nodes_value.len());
    for (idx, value) in nodes_value.iter().enumerate() {
        let ctx = format!("graph node #{idx}");
        let node_obj = expect_object(value, &ctx)?;
        check_keys(
            node_obj,
            &["label", "repo", "args", "after"],
            &["repo", "args"],
            &ctx,
        )?;

        let label = match node_obj.get("label") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(
                normalize_job_label(Some(s))?
                    .ok_or_else(|| FlowError::Usage(format!("{ctx}: label cannot be empty")))?,
            ),
            Some(other) => {
                return Err(FlowError::Usage(format!(
                    "{ctx}: label must be a string (got {other})"
                )));
            }
        };
        let node_ctx = label
            .as_deref()
            .map(|l| format!("graph node '{l}'"))
            .unwrap_or(ctx);
        if let Some(label) = &label {
            if labels.insert(label.clone(), idx).is_some() {
                return Err(FlowError::Usage(format!(
                    "duplicate graph node label '{label}'"
                )));
            }
        }

        let repo_raw = node_obj
            .get("repo")
            .and_then(Value::as_str)
            .ok_or_else(|| FlowError::Usage(format!("{node_ctx}: repo must be a string")))?;
        let repo_dir = canonicalize_existing_dir(Path::new(repo_raw))
            .map_err(|e| FlowError::Usage(format!("{node_ctx}: invalid repo '{repo_raw}': {e}")))?;
        if !canonical_roots.is_empty() && !canonical_roots.iter().any(|r| repo_dir.starts_with(r)) {
            return Err(FlowError::Usage(format!(
                "{node_ctx}: repo '{repo_raw}' is outside allowed roots"
            )));
        }

        let args_array = node_obj
            .get("args")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                FlowError::Usage(format!("{node_ctx}: args must be an array of strings"))
            })?;
        if args_array.is_empty() {
            return Err(FlowError::Usage(format!(
                "{node_ctx}: args cannot be empty"
            )));
        }
        let mut args = Vec::with_capacity(args_array.len());
        for arg in args_array {
            let text = arg.as_str().ok_or_else(|| {
                FlowError::Usage(format!("{node_ctx}: args must contain only strings"))
            })?;
            args.push(text.to_string());
        }
        let args_json = serde_json::to_string(&with_auto_bump(&args))
            .map_err(|e| FlowError::Usage(format!("{node_ctx}: failed to serialize args: {e}")))?;

        let after = match node_obj.get("after") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut after = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(s) => {
                            let text = s.trim();
                            if text.is_empty() {
                                return Err(FlowError::Usage(format!(
                                    "{node_ctx}: after cannot contain an empty reference"
                                )));
                            }
                            after.push(text.to_string());
                        }
                        Value::Number(n) => {
                            let id = n.as_i64().ok_or_else(|| {
                                FlowError::Usage(format!(
                                    "{node_ctx}: after numeric references must be positive integers"
                                ))
                            })?;
                            if id <= 0 {
                                return Err(FlowError::Usage(format!(
                                    "{node_ctx}: after numeric references must be positive integers"
                                )));
                            }
                            after.push(id.to_string());
                        }
                        other => {
                            return Err(FlowError::Usage(format!(
                                "{node_ctx}: after entries must be strings or positive integers (got {other})"
                            )));
                        }
                    }
                }
                after
            }
            Some(other) => {
                return Err(FlowError::Usage(format!(
                    "{node_ctx}: after must be an array (got {other})"
                )));
            }
        };

        nodes.push(GraphJobNode {
            label,
            repo_path: repo_dir.display().to_string(),
            args_json,
            after,
        });
    }

    validate_graph_dependencies(&nodes, &labels, known_labels)?;
    Ok(nodes)
}

fn expect_object<'a>(
    value: &'a Value,
    ctx: &str,
) -> Result<&'a serde_json::Map<String, Value>, FlowError> {
    value
        .as_object()
        .ok_or_else(|| FlowError::Usage(format!("{ctx} must be a JSON object")))
}

fn check_keys(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
    required: &[&str],
    ctx: &str,
) -> Result<(), FlowError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(FlowError::Usage(format!("{ctx}: unknown field '{key}'")));
        }
    }
    for key in required {
        if !obj.contains_key(*key) {
            return Err(FlowError::Usage(format!("{ctx}: missing field '{key}'")));
        }
    }
    Ok(())
}

/// Deterministic topological validation of intra-graph `after` references.
/// Returns the submission order of node indices; rejects unknown labels,
/// self-references, and cycles.
pub fn validate_graph_dependencies(
    nodes: &[GraphJobNode],
    labels: &HashMap<String, usize>,
    known_labels: &HashSet<String>,
) -> Result<Vec<usize>, FlowError> {
    let mut edges = BTreeSet::new();
    let mut indegree = vec![0usize; nodes.len()];
    for (idx, node) in nodes.iter().enumerate() {
        let ctx = node
            .label
            .as_deref()
            .map(|l| format!("graph node '{l}'"))
            .unwrap_or_else(|| format!("graph node #{idx}"));
        for entry in &node.after {
            if let Some(&target) = labels.get(entry) {
                if target == idx {
                    return Err(FlowError::Usage(format!("{ctx} cannot depend on itself")));
                }
                if edges.insert((target, idx)) {
                    indegree[idx] += 1;
                }
            } else if !entry.parse::<i64>().is_ok_and(|id| id > 0) && !known_labels.contains(entry)
            {
                return Err(FlowError::Usage(format!(
                    "unknown dependency '{entry}' in {ctx}"
                )));
            }
        }
    }

    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (target, dependent) in edges {
        adjacency[target].push(dependent);
    }
    let mut ready: BTreeSet<usize> = (0..nodes.len()).filter(|&idx| indegree[idx] == 0).collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(idx) = ready.pop_first() {
        order.push(idx);
        for &dependent in &adjacency[idx] {
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                ready.insert(dependent);
            }
        }
    }
    if order.len() != nodes.len() {
        let remaining = nodes
            .iter()
            .enumerate()
            .filter(|(idx, _)| indegree[*idx] > 0)
            .map(|(idx, node)| node.label.clone().unwrap_or_else(|| format!("#{idx}")))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(FlowError::Usage(format!(
            "dependency cycle detected in graph plan involving: {remaining}"
        )));
    }
    Ok(order)
}

/// Resolve `after` entries that name existing (non-graph) job labels to their
/// numeric job IDs, leaving intra-graph labels and numeric IDs untouched.
fn resolve_graph_external_labels(
    store: &RunStore,
    nodes: &[GraphJobNode],
) -> Result<Vec<GraphJobNode>, FlowError> {
    let in_graph: HashSet<&str> = nodes.iter().filter_map(|n| n.label.as_deref()).collect();
    let mut resolved = Vec::with_capacity(nodes.len());
    for node in nodes {
        let ctx = node
            .label
            .as_deref()
            .map(|l| format!("graph node '{l}'"))
            .unwrap_or_else(|| "graph node".to_string());
        let mut after = Vec::with_capacity(node.after.len());
        for entry in &node.after {
            if in_graph.contains(entry.as_str()) || entry.parse::<i64>().is_ok_and(|id| id > 0) {
                after.push(entry.clone());
            } else {
                let id = label_to_job_id(store, entry)?.ok_or_else(|| {
                    FlowError::Usage(format!("unknown dependency '{entry}' in {ctx}"))
                })?;
                after.push(id.to_string());
            }
        }
        resolved.push(GraphJobNode {
            label: node.label.clone(),
            repo_path: node.repo_path.clone(),
            args_json: node.args_json.clone(),
            after,
        });
    }
    Ok(resolved)
}

/// Derive default allowed roots for graph plans: the canonicalized `cwd` plus
/// the nearest ancestor marked as the monorepo root (`commons/` directory,
/// `AGENTS.md`, or the known `/srv/data/Projects/github/gi4nks` path).
/// Outside a monorepo, falls back to `cwd` only.
fn default_allowed_roots(cwd: &Path) -> Vec<PathBuf> {
    let Ok(canonical) = canonicalize_existing_dir(cwd) else {
        return vec![cwd.to_path_buf()];
    };
    let mut roots = vec![canonical.clone()];
    let known_monorepo = Path::new("/srv/data/Projects/github/gi4nks");
    for ancestor in canonical.ancestors().skip(1) {
        if ancestor.join("commons").is_dir()
            || ancestor.join("AGENTS.md").exists()
            || ancestor == known_monorepo
        {
            roots.push(ancestor.to_path_buf());
            break;
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// Atomically submit every node of a graph plan in one transaction, printing
/// either `label -> id` lines or a JSON envelope. Returns `(label, id)` pairs
/// in submission order.
pub fn submit_graph_plan(
    global_path: Option<&Path>,
    cwd: &Path,
    plan_path: &Path,
    allowed_roots: &[PathBuf],
    json: bool,
) -> Result<Vec<(String, i64)>, FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    if !json {
        eprintln!(
            "{}",
            color::banner(&format_startup_header("queue", &resolved.project_name))
        );
    }
    let raw = fs::read_to_string(plan_path).map_err(|e| {
        FlowError::Usage(format!(
            "failed to read graph plan '{}': {e}",
            plan_path.display()
        ))
    })?;
    let roots = if allowed_roots.is_empty() {
        canonicalize_existing_dir(cwd)
            .map_err(|e| FlowError::Usage(format!("invalid cwd '{}': {e}", cwd.display())))?;
        default_allowed_roots(cwd)
    } else {
        allowed_roots.to_vec()
    };
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let known_labels: HashSet<String> = store
        .list_queue_jobs(usize::MAX)?
        .into_iter()
        .filter_map(|job| job.label)
        .collect();
    let nodes = parse_graph_plan_with_known_labels(&raw, &roots, &known_labels)?;
    let nodes = resolve_graph_external_labels(&store, &nodes)?;
    let mapping = store.submit_graph_jobs(&nodes)?;
    if json {
        super::json_output::print_json(&GraphSubmitJsonOutput {
            schema_version: super::json_output::JSON_SCHEMA_VERSION,
            mapping: mapping.iter().cloned().collect(),
        })?;
    } else {
        for (label, id) in &mapping {
            write_stdout_line(&format!("{label} -> {id}"))?;
        }
    }
    Ok(mapping)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::queue::{enqueue_in_store_with_options, EnqueueOptions};
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn opts(label: Option<&str>, after: Option<&str>) -> EnqueueOptions {
        EnqueueOptions {
            label: label.map(str::to_string),
            after: after.map(str::to_string),
        }
    }

    fn test_config_path(dir: &Path) -> PathBuf {
        let config_path = dir.join("config.toml");
        fs::write(
            &config_path,
            format!("[state]\ndb_path = \"{}\"\n", dir.join("runs.db").display()),
        )
        .unwrap();
        config_path
    }

    #[test]
    fn parse_graph_plan_validates_schema_repos_and_edges() {
        let dir = TempDir::new().unwrap();
        let repo_a = dir.path().join("a");
        let repo_b = dir.path().join("b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let roots = [dir.path().to_path_buf()];

        let raw = format!(
            r#"{{
              "schema_version": 1,
              "nodes": [
                {{"label": "first", "repo": "{}", "args": ["--dry-run", "ship a"], "after": [2]}},
                {{"label": "second", "repo": "{}", "args": ["history"], "after": ["first"]}}
              ]
            }}"#,
            repo_a.display(),
            repo_b.display()
        );
        let nodes = parse_graph_plan(&raw, &roots).unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].label.as_deref(), Some("first"));
        assert_eq!(nodes[0].after, vec!["2"]);
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&nodes[0].args_json).unwrap(),
            vec!["--dry-run", "ship a", "--bump", "auto"]
        );
        assert_eq!(nodes[1].after, vec!["first"]);
        assert_eq!(
            nodes[0].repo_path,
            fs::canonicalize(&repo_a).unwrap().display().to_string()
        );

        let bad = [
            (r#"{"schema_version": 2, "nodes": []}"#, "schema_version"),
            (
                r#"{"schema_version": 1, "nodes": [], "extra": 1}"#,
                "unknown field",
            ),
            (r#"{"schema_version": 1}"#, "missing field"),
            (r#"{"schema_version": 1, "nodes": []}"#, "at least one node"),
        ];
        for (json, needle) in bad {
            let err = parse_graph_plan(json, &roots).unwrap_err();
            assert!(err.to_string().contains(needle), "{json} -> {err}");
        }

        let outside = TempDir::new().unwrap();
        let node_template = |label: &str, after: &str, repo: &Path, args: &str| {
            format!(
                r#"{{"label": "{label}", "repo": "{}", "args": {args}, "after": {after}}}"#,
                repo.display()
            )
        };
        let plan = |nodes: &str| format!(r#"{{"schema_version": 1, "nodes": [{nodes}]}}"#);

        let err = parse_graph_plan(
            &plan(&node_template("a", "[]", outside.path(), r#"["history"]"#)),
            &roots,
        )
        .unwrap_err();
        assert!(err.to_string().contains("outside allowed roots"));

        let err = parse_graph_plan(
            &plan(&node_template(
                "a",
                "[]",
                &dir.path().join("missing"),
                r#"["history"]"#,
            )),
            &roots,
        )
        .unwrap_err();
        assert!(err.to_string().contains("invalid repo"));

        for bad_args in [r#"[]"#, r#"["history", 3]"#] {
            let err = parse_graph_plan(&plan(&node_template("a", "[]", &repo_a, bad_args)), &roots)
                .unwrap_err();
            assert!(err.to_string().contains("args"));
        }

        let err = parse_graph_plan(
            &plan(&format!(
                "{},{}",
                node_template("a", "[]", &repo_a, r#"["history"]"#),
                node_template("a", "[]", &repo_b, r#"["history"]"#)
            )),
            &roots,
        )
        .unwrap_err();
        assert!(err.to_string().contains("duplicate graph node label"));

        let err = parse_graph_plan(
            &plan(&node_template(
                "a",
                r#"["ghost"]"#,
                &repo_a,
                r#"["history"]"#,
            )),
            &roots,
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown dependency"));

        let cycle = plan(&format!(
            "{},{}",
            node_template("a", r#"["b"]"#, &repo_a, r#"["history"]"#),
            node_template("b", r#"["a"]"#, &repo_b, r#"["history"]"#)
        ));
        let err = parse_graph_plan(&cycle, &roots).unwrap_err();
        assert!(err.to_string().contains("dependency cycle"));
        assert!(err.to_string().contains("a, b"));
    }

    #[test]
    fn validate_graph_dependencies_returns_deterministic_topological_order() {
        let nodes = vec![
            GraphJobNode {
                label: Some("z".into()),
                repo_path: "/tmp/a".into(),
                args_json: "[]".into(),
                after: vec!["y".into()],
            },
            GraphJobNode {
                label: Some("y".into()),
                repo_path: "/tmp/a".into(),
                args_json: "[]".into(),
                after: vec!["x".into()],
            },
            GraphJobNode {
                label: Some("x".into()),
                repo_path: "/tmp/a".into(),
                args_json: "[]".into(),
                after: vec![],
            },
        ];
        let labels = HashMap::from([
            ("z".to_string(), 0usize),
            ("y".to_string(), 1usize),
            ("x".to_string(), 2usize),
        ]);
        assert_eq!(
            validate_graph_dependencies(&nodes, &labels, &HashSet::new()).unwrap(),
            vec![2, 1, 0]
        );
    }

    #[test]
    fn submit_graph_plan_submits_atomically_and_resolves_external_labels() {
        let dir = TempDir::new().unwrap();
        let config_path = test_config_path(dir.path());
        let repo_a = dir.path().join("a");
        let repo_b = dir.path().join("b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let store = RunStore::open(&dir.path().join("runs.db")).unwrap();
        let external = enqueue_in_store_with_options(
            &store,
            &repo_a,
            &["history".into()],
            &opts(Some("base"), None),
        )
        .unwrap();

        let plan_path = dir.path().join("plan.json");
        fs::write(
            &plan_path,
            format!(
                r#"{{"schema_version": 1, "nodes": [
                  {{"label": "first", "repo": "{}", "args": ["history"], "after": ["base"]}},
                  {{"label": "second", "repo": "{}", "args": ["--dry-run", "second"], "after": ["first"]}}
                ]}}"#,
                repo_a.display(),
                repo_b.display()
            ),
        )
        .unwrap();

        let mapping = submit_graph_plan(
            Some(&config_path),
            dir.path(),
            &plan_path,
            &[dir.path().to_path_buf()],
            false,
        )
        .unwrap();
        assert_eq!(mapping.len(), 2);
        let first_id = mapping.iter().find(|(l, _)| l == "first").unwrap().1;
        let second_id = mapping.iter().find(|(l, _)| l == "second").unwrap().1;
        assert_eq!(
            store
                .get_queue_job(first_id)
                .unwrap()
                .unwrap()
                .depends_on_json
                .as_deref(),
            Some(format!("[{external}]").as_str())
        );
        assert_eq!(
            store
                .get_queue_job(second_id)
                .unwrap()
                .unwrap()
                .depends_on_json
                .as_deref(),
            Some(format!("[{first_id}]").as_str())
        );

        let envelope = GraphSubmitJsonOutput {
            schema_version: super::super::json_output::JSON_SCHEMA_VERSION,
            mapping: mapping.iter().cloned().collect(),
        };
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["mapping"]["first"], first_id);
        assert_eq!(json["mapping"]["second"], second_id);
    }

    #[test]
    fn default_allowed_roots_discovers_nested_monorepo_ancestor() {
        let dir = TempDir::new().unwrap();
        let monorepo = dir.path().join("gi4nks");
        let nested = monorepo.join("flowstate").join("src");
        fs::create_dir_all(monorepo.join("commons")).unwrap();
        fs::create_dir_all(&nested).unwrap();

        let roots = default_allowed_roots(&nested);
        let mut expected = vec![
            fs::canonicalize(&nested).unwrap(),
            fs::canonicalize(&monorepo).unwrap(),
        ];
        expected.sort();
        assert_eq!(roots, expected);

        // AGENTS.md alone also marks the monorepo root.
        let agents_dir = dir.path().join("agents-monorepo");
        let agents_nested = agents_dir.join("repo");
        fs::create_dir_all(&agents_nested).unwrap();
        fs::write(agents_dir.join("AGENTS.md"), "monorepo\n").unwrap();
        let mut expected = vec![
            fs::canonicalize(&agents_nested).unwrap(),
            fs::canonicalize(&agents_dir).unwrap(),
        ];
        expected.sort();
        assert_eq!(default_allowed_roots(&agents_nested), expected);
    }

    #[test]
    fn default_allowed_roots_deduplicates_when_cwd_is_monorepo_root() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("commons")).unwrap();

        let roots = default_allowed_roots(dir.path());
        assert_eq!(roots, vec![fs::canonicalize(dir.path()).unwrap()]);
    }

    #[test]
    fn default_allowed_roots_falls_back_to_cwd_outside_monorepo() {
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("plain").join("repo");
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(
            default_allowed_roots(&nested),
            vec![fs::canonicalize(&nested).unwrap()]
        );
    }

    #[test]
    fn submit_graph_plan_defaults_to_monorepo_ancestor_and_rejects_outside() {
        let dir = TempDir::new().unwrap();
        let config_path = test_config_path(dir.path());
        let monorepo = dir.path().join("gi4nks");
        fs::create_dir_all(monorepo.join("commons").join("ant")).unwrap();
        let nested = monorepo.join("flowstate");
        fs::create_dir_all(&nested).unwrap();
        let outside = dir.path().join("elsewhere");
        fs::create_dir_all(&outside).unwrap();

        let plan_path = dir.path().join("plan.json");
        let write_plan = |repo: &Path| {
            fs::write(
                &plan_path,
                format!(
                    r#"{{"schema_version": 1, "nodes": [
                      {{"label": "one", "repo": "{}", "args": ["history"]}},
                      {{"label": "two", "repo": "{}", "args": ["history"], "after": ["one"]}}
                    ]}}"#,
                    monorepo.join("commons").join("ant").display(),
                    repo.display()
                ),
            )
            .unwrap();
        };

        write_plan(&nested);
        let mapping =
            submit_graph_plan(Some(&config_path), &nested, &plan_path, &[], false).unwrap();
        assert_eq!(mapping.len(), 2);

        write_plan(&outside);
        let err =
            submit_graph_plan(Some(&config_path), &nested, &plan_path, &[], false).unwrap_err();
        assert!(err.to_string().contains("outside allowed roots"));
    }
}
