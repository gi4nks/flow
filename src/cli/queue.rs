use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::config::{expand_tilde, load_resolved_config};
use crate::error::FlowError;
use crate::store::{parse_depends_on_ids, GraphJobNode, QueueJob, RunStore};
use crate::ui::{color, format_startup_header};

use super::write_stdout_line;

pub const FLOW_QUEUE_JOB_ID_ENV: &str = "FLOW_QUEUE_JOB_ID";
pub const DEFAULT_LIST_LIMIT: usize = 20;
const WATCH_POLL_INITIAL: Duration = Duration::from_millis(100);
const WATCH_POLL_MAX: Duration = Duration::from_secs(2);
const POLL_STEP: Duration = Duration::from_millis(100);

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Install a SIGINT handler that requests graceful queue shutdown.
pub fn install_sigint_handler() {
    unsafe {
        libc::signal(libc::SIGINT, sigint_handler as *const () as usize);
    }
}

extern "C" fn sigint_handler(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::Relaxed)
}

pub fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn reset_shutdown_flag() {
    SHUTDOWN_REQUESTED.store(false, Ordering::Relaxed);
}

/// Sleep up to `duration` in short steps, returning early when shutdown is requested.
fn sleep_with_shutdown(duration: Duration) {
    let mut remaining = duration;
    while !shutdown_requested() && !remaining.is_zero() {
        let step = remaining.min(POLL_STEP);
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

/// Exclusive kernel lock guard backed by Unix `flock(2)`.
/// Automatically released when dropped or when the process exits/crashes.
pub struct QueueLock {
    _file: File,
}

impl QueueLock {
    #[cfg(unix)]
    pub fn try_acquire(lock_path: &Path) -> Result<Self, FlowError> {
        use std::os::unix::io::AsRawFd;

        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;

        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Err(FlowError::Runner(format!(
                    "queue worker lock already held: {}",
                    lock_path.display()
                )));
            }
            return Err(FlowError::Io(err));
        }
        Ok(Self { _file: file })
    }

    #[cfg(not(unix))]
    pub fn try_acquire(lock_path: &Path) -> Result<Self, FlowError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        Ok(Self { _file: file })
    }
}

pub fn state_dir_for_db(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

/// Optional dependency metadata for `flow enqueue`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnqueueOptions {
    /// Optional unique label among active (`pending`/`running`) jobs.
    pub label: Option<String>,
    /// Comma-separated positive job IDs or already-known labels.
    pub after: Option<String>,
}

pub fn enqueue_with_options(
    global_path: Option<&Path>,
    cwd: &Path,
    args: &[String],
    options: &EnqueueOptions,
) -> Result<i64, FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    eprintln!(
        "{}",
        color::banner(&format_startup_header("queue", &resolved.project_name))
    );
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let id = enqueue_in_store_with_options(&store, cwd, args, options)?;
    write_stdout_line(&id.to_string())?;
    Ok(id)
}

pub fn enqueue_in_store_with_options(
    store: &RunStore,
    cwd: &Path,
    args: &[String],
    options: &EnqueueOptions,
) -> Result<i64, FlowError> {
    if args.is_empty() {
        return Err(FlowError::Usage(
            "no flow arguments provided; usage: flow enqueue -- <flow args...>".into(),
        ));
    }
    let repo_dir = canonicalize_existing_dir(cwd)
        .map_err(|e| FlowError::Usage(format!("invalid repo path '{}': {e}", cwd.display())))?;
    let label = normalize_job_label(options.label.as_deref())?;
    if let Some(label) = &label {
        if store.active_job_labels()?.contains(label) {
            return Err(FlowError::Usage(format!(
                "active queue job with label '{label}' already exists"
            )));
        }
    }
    let deps = resolve_after_dependencies(store, options.after.as_deref(), label.as_deref())?;
    let depends_on_json = if deps.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&deps)
                .map_err(|e| FlowError::Usage(format!("failed to serialize dependencies: {e}")))?,
        )
    };
    let args = with_auto_bump(args);
    let args_json = serde_json::to_string(&args)
        .map_err(|e| FlowError::Usage(format!("failed to serialize args: {e}")))?;
    store.enqueue_job_with_deps(
        &repo_dir.display().to_string(),
        &args_json,
        label.as_deref(),
        depends_on_json.as_deref(),
    )
}

fn canonicalize_existing_dir(path: &Path) -> io::Result<PathBuf> {
    let dir = fs::canonicalize(path)?;
    if !dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    Ok(dir)
}

/// Validate a `--label` value: non-empty, non-numeric, trimmed.
fn normalize_job_label(raw: Option<&str>) -> Result<Option<String>, FlowError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let label = raw.trim();
    if label.is_empty() {
        return Err(FlowError::Usage("queue job label cannot be empty".into()));
    }
    if label.parse::<i64>().is_ok() {
        return Err(FlowError::Usage(format!(
            "queue job label '{label}' cannot be numeric"
        )));
    }
    Ok(Some(label.to_string()))
}

/// Split a comma-separated `--after` specification into non-empty entries.
fn parse_after_entries(raw: Option<&str>) -> Result<Vec<String>, FlowError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    for part in raw.split(',') {
        let item = part.trim();
        if item.is_empty() {
            return Err(FlowError::Usage(
                "invalid empty entry in --after; expected comma-separated job IDs or labels".into(),
            ));
        }
        entries.push(item.to_string());
    }
    Ok(entries)
}

/// Resolve a known label to the highest-ID job that owns it.
fn label_to_job_id(store: &RunStore, label: &str) -> Result<Option<i64>, FlowError> {
    Ok(store
        .list_queue_jobs(usize::MAX)?
        .into_iter()
        .find(|job| job.label.as_deref() == Some(label))
        .map(|job| job.id))
}

/// Validate dependency IDs and labels, rejecting unknown IDs, self-reference,
/// and terminal non-`done` dependencies. Returns sorted, deduplicated IDs.
fn resolve_after_dependencies(
    store: &RunStore,
    after_raw: Option<&str>,
    own_label: Option<&str>,
) -> Result<Vec<i64>, FlowError> {
    let entries = parse_after_entries(after_raw)?;
    let mut deps = BTreeSet::new();
    for entry in &entries {
        if own_label == Some(entry.as_str()) {
            return Err(FlowError::Usage("queue job cannot depend on itself".into()));
        }
        let dep_id = match entry.parse::<i64>() {
            Ok(id) => {
                if id <= 0 {
                    return Err(FlowError::Usage(format!(
                        "invalid dependency id {id} in --after; expected a positive integer or known label"
                    )));
                }
                id
            }
            Err(_) => label_to_job_id(store, entry)?.ok_or_else(|| {
                FlowError::Usage(format!("unknown dependency label '{entry}' in --after"))
            })?,
        };
        let status = match store.get_queue_job(dep_id)? {
            Some(job) => job.status,
            None => {
                return Err(FlowError::Usage(format!(
                    "dependency job #{dep_id} not found"
                )));
            }
        };
        if matches!(status.as_str(), "failed" | "cancelled" | "interrupted") {
            return Err(FlowError::Usage(format!(
                "dependency job #{dep_id} did not complete ({status})"
            )));
        }
        deps.insert(dep_id);
    }
    Ok(deps.into_iter().collect())
}

/// Append `--bump auto` to workflow arguments unless a bump flag is already
/// present. Non-workflow subcommands are left untouched.
pub fn with_auto_bump(args: &[String]) -> Vec<String> {
    const NON_WORKFLOW_SUBCOMMANDS: &[&str] = &[
        "analyze",
        "config",
        "queue",
        "complete",
        "history",
        "context",
        "doctor",
        "setup",
        "init",
        "craft",
        "archive",
        "benchmark",
        "help",
        "loop",
    ];

    let mut out = args.to_vec();
    if args
        .first()
        .is_some_and(|first| NON_WORKFLOW_SUBCOMMANDS.contains(&first.as_str()))
    {
        return out;
    }
    if args
        .iter()
        .any(|arg| arg == "--bump" || arg.starts_with("--bump="))
    {
        return out;
    }
    out.push("--bump".to_string());
    out.push("auto".to_string());
    out
}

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

/// Re-enqueue a finished queue job with the same repository and raw arguments
/// (no shell interpolation), printing only the new numeric job id to stdout.
pub fn retry(global_path: Option<&Path>, cwd: &Path, id: i64) -> Result<i64, FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    eprintln!(
        "{}",
        color::banner(&format_startup_header("queue", &resolved.project_name))
    );
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let new_id = retry_in_store(&store, id)?;
    write_stdout_line(&new_id.to_string())?;
    Ok(new_id)
}

pub fn retry_in_store(store: &RunStore, id: i64) -> Result<i64, FlowError> {
    let job = store
        .get_queue_job(id)?
        .ok_or_else(|| FlowError::Usage(format!("queue job {id} not found")))?;
    if !matches!(job.status.as_str(), "failed" | "interrupted" | "cancelled") {
        return Err(FlowError::Usage(format!(
            "queue job {id} cannot be retried (status: {})",
            job.status
        )));
    }
    let active_labels = store.active_job_labels()?;
    let label = job.label.filter(|label| !active_labels.contains(label));
    store.enqueue_retry_job_with_deps(
        id,
        &job.repo_path,
        &job.args_json,
        label.as_deref(),
        job.depends_on_json.as_deref(),
    )
}

pub fn list(
    global_path: Option<&Path>,
    cwd: &Path,
    status: Option<&str>,
    limit: usize,
    verbose: bool,
    json: bool,
) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    if !json {
        println!(
            "{}",
            color::banner(&format_startup_header("queue", &resolved.project_name))
        );
    }
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let jobs = store.list_queue_jobs_filtered(status, limit)?;
    if json {
        return super::json_output::print_json(&super::json_output::QueueJsonOutput {
            schema_version: super::json_output::JSON_SCHEMA_VERSION,
            jobs: jobs
                .iter()
                .map(super::json_output::QueueJobJson::from)
                .collect(),
        });
    }
    let counts = store.queue_status_counts()?;
    if jobs.is_empty() {
        write_stdout_line(&format!(
            "No queued jobs recorded in {}.",
            db_path.display()
        ))?;
    } else {
        if !verbose {
            write_stdout_line(&queue_table_header())?;
        }
        for job in &jobs {
            if verbose {
                write_stdout_line(&format_queue_job(job))?;
            } else {
                write_stdout_line(&format_queue_job_compact(job))?;
            }
        }
        write_stdout_line(&format_summary(&counts))?;
    }
    Ok(())
}

pub fn list_filtered(
    global_path: Option<&Path>,
    cwd: &Path,
    status: Option<&str>,
    limit: usize,
    verbose: bool,
) -> Result<(), FlowError> {
    list(global_path, cwd, status, limit, verbose, false)
}

pub fn cancel(global_path: Option<&Path>, cwd: &Path, id: i64) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    println!(
        "{}",
        color::banner(&format_startup_header("queue", &resolved.project_name))
    );
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    cancel_in_store(&store, id)?;
    write_stdout_line(&format!("Cancelled queue job {id}."))?;
    Ok(())
}

pub fn cancel_in_store(store: &RunStore, id: i64) -> Result<(), FlowError> {
    if store.cancel_queue_job(id)? {
        return Ok(());
    }
    match store.get_queue_job(id)? {
        None => Err(FlowError::Usage(format!("queue job {id} not found"))),
        Some(job) => Err(FlowError::Usage(format!(
            "queue job {id} cannot be cancelled (status: {})",
            job.status
        ))),
    }
}

/// Stop a running queue job by signalling its process group and reconciling
/// runs + queue status to `cancelled` if the child did not update them.
pub fn stop(global_path: Option<&Path>, cwd: &Path, id: i64) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    println!(
        "{}",
        color::banner(&format_startup_header("queue", &resolved.project_name))
    );
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    stop_in_store(&store, id)?;
    write_stdout_line(&format!("Stopped queue job {id}."))?;
    Ok(())
}

pub fn stop_in_store(store: &RunStore, id: i64) -> Result<(), FlowError> {
    let job = store
        .get_queue_job(id)?
        .ok_or_else(|| FlowError::Usage(format!("queue job {id} not found")))?;
    if job.status != "running" {
        return Err(FlowError::Usage(format!(
            "queue job {id} cannot be stopped (status: {})",
            job.status
        )));
    }
    if let Some((pid, pgid)) = store.get_queue_job_process(id)? {
        stop_process_group(pid, pgid);
    }
    store.cancel_running_execution(id)?;
    Ok(())
}

pub fn remove(
    global_path: Option<&Path>,
    cwd: &Path,
    id: i64,
    force: bool,
    keep_log: bool,
) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    println!(
        "{}",
        color::banner(&format_startup_header("queue", &resolved.project_name))
    );
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let state_dir = state_dir_for_db(&db_path);
    let store = RunStore::open(&db_path)?;
    let job = store
        .get_queue_job(id)?
        .ok_or_else(|| FlowError::Usage(format!("queue job {id} not found")))?;
    if job.status == "running" && !force {
        return Err(FlowError::Usage(format!(
            "queue job {id} is running; use --force to remove"
        )));
    }
    if !store.remove_queue_job(id)? {
        return Err(FlowError::Usage(format!("queue job {id} not found")));
    }
    if !keep_log {
        let log_path = state_dir.join("queue-logs").join(format!("{id}.log"));
        let _ = fs::remove_file(log_path);
        if let Some(p) = job.log_path {
            let _ = fs::remove_file(p);
        }
    }
    write_stdout_line(&format!("Removed queue job {id}."))?;
    Ok(())
}

pub fn run_queue_with_options(
    global_path: Option<&Path>,
    cwd: &Path,
    watch: bool,
    stop_on_fail: bool,
    quiet: bool,
    job_timeout_secs: u64,
    slots: usize,
) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    if !quiet {
        println!(
            "{}",
            color::banner(&format_startup_header("queue", &resolved.project_name))
        );
    }
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let state_dir = state_dir_for_db(&db_path);
    let store = RunStore::open(&db_path)?;
    let exe = std::env::current_exe()
        .map_err(|e| FlowError::Runner(format!("failed to resolve current executable: {e}")))?;
    run_queue_with_exe_options(
        &store,
        &state_dir,
        &exe,
        watch,
        stop_on_fail,
        quiet,
        job_timeout_secs,
        slots,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_queue_with_exe_options(
    store: &RunStore,
    state_dir: &Path,
    exe: &Path,
    watch: bool,
    stop_on_fail: bool,
    quiet: bool,
    job_timeout_secs: u64,
    slots: usize,
) -> Result<(), FlowError> {
    if slots == 0 {
        return Err(FlowError::Usage("slots must be at least 1".into()));
    }
    let _lock = QueueLock::try_acquire(&state_dir.join("queue.lock"))?;
    let recovered = store.mark_running_queue_interrupted()?;
    if recovered > 0 && !quiet {
        let _ = write_stdout_line(&format!(
            "Recovered {recovered} stale running queue job(s) as interrupted."
        ));
    }

    let logs_dir = state_dir.join("queue-logs");
    fs::create_dir_all(&logs_dir)?;

    if slots == 1 {
        return run_queue_sequential(
            store,
            &logs_dir,
            exe,
            watch,
            stop_on_fail,
            quiet,
            job_timeout_secs,
        );
    }
    run_queue_parallel(
        store,
        &logs_dir,
        exe,
        watch,
        stop_on_fail,
        quiet,
        job_timeout_secs,
        slots,
    )
}

/// Strict FIFO sequential coordinator using the atomic `claim_next_pending_job`
/// and `execute_claimed_job` path so dependency checks and failure propagation
/// happen in the same `BEGIN IMMEDIATE` transaction.
fn run_queue_sequential(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    watch: bool,
    stop_on_fail: bool,
    quiet: bool,
    job_timeout_secs: u64,
) -> Result<(), FlowError> {
    let mut failed_repos: HashSet<String> = HashSet::new();
    let mut poll_interval = WATCH_POLL_INITIAL;
    loop {
        if shutdown_requested() {
            break;
        }
        let maybe_job = store.claim_next_pending_job(&failed_repos)?;
        let Some(job) = maybe_job else {
            if watch {
                sleep_with_shutdown(poll_interval);
                if shutdown_requested() {
                    break;
                }
                if poll_interval < WATCH_POLL_MAX {
                    poll_interval = (poll_interval * 2).min(WATCH_POLL_MAX);
                }
                continue;
            }
            break;
        };

        let _ok = execute_claimed_job(store, logs_dir, exe, &job, quiet, job_timeout_secs)?;
        // An explicit stop/cancel is not a failure and must not trip --stop-on-fail.
        if stop_on_fail
            && store
                .get_queue_job(job.id)?
                .is_some_and(|j| j.status == "failed")
        {
            failed_repos.insert(job.repo_path);
        }
        poll_interval = WATCH_POLL_INITIAL;
    }

    Ok(())
}

#[derive(Default)]
struct SlotState {
    in_flight_repos: HashSet<String>,
    failed_repos: HashSet<String>,
}

impl SlotState {
    fn excluded_repos(&self) -> HashSet<String> {
        let mut excluded = self.failed_repos.clone();
        excluded.extend(self.in_flight_repos.iter().cloned());
        excluded
    }
}

/// Ensures an in-flight repository slot is always released, even on panic.
struct InFlightRepoGuard {
    state: Arc<Mutex<SlotState>>,
    repo_path: String,
}

impl Drop for InFlightRepoGuard {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight_repos
            .remove(&self.repo_path);
    }
}

async fn sleep_with_shutdown_async(duration: Duration) {
    let mut remaining = duration;
    while !shutdown_requested() && !remaining.is_zero() {
        let step = remaining.min(POLL_STEP);
        tokio::time::sleep(step).await;
        remaining = remaining.saturating_sub(step);
    }
}

async fn await_slot_task(
    handle: tokio::task::JoinHandle<Result<bool, FlowError>>,
) -> Result<(), FlowError> {
    match handle.await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(FlowError::Runner(format!("queue task panicked: {e}"))),
    }
}

async fn drain_finished_slot_tasks(
    handles: &mut Vec<tokio::task::JoinHandle<Result<bool, FlowError>>>,
    first_error: &mut Option<FlowError>,
) {
    let mut active = Vec::with_capacity(handles.len());
    for handle in handles.drain(..) {
        if handle.is_finished() {
            if let Err(err) = await_slot_task(handle).await {
                eprintln!("[queue] slot task failed: {err}");
                if first_error.is_none() {
                    *first_error = Some(err);
                }
            }
        } else {
            active.push(handle);
        }
    }
    *handles = active;
}

/// Bounded parallel coordinator on a current-thread tokio runtime. Claims are
/// atomic and exclude both failed repos (`--stop-on-fail`) and repos currently
/// in flight (per-repo exclusivity).
#[allow(clippy::too_many_arguments)]
fn run_queue_parallel(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    watch: bool,
    stop_on_fail: bool,
    quiet: bool,
    job_timeout_secs: u64,
    slots: usize,
) -> Result<(), FlowError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| FlowError::Runner(format!("failed to build queue runtime: {e}")))?;
    runtime.block_on(async {
        let state = Arc::new(Mutex::new(SlotState::default()));
        let semaphore = Arc::new(tokio::sync::Semaphore::new(slots));
        let mut handles: Vec<tokio::task::JoinHandle<Result<bool, FlowError>>> = Vec::new();
        let mut first_error: Option<FlowError> = None;
        let mut poll_interval = WATCH_POLL_INITIAL;

        loop {
            if shutdown_requested() {
                break;
            }
            let had_in_flight = !handles.is_empty();
            drain_finished_slot_tasks(&mut handles, &mut first_error).await;

            let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                sleep_with_shutdown_async(POLL_STEP).await;
                continue;
            };

            let excluded = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .excluded_repos();
            let Some(job) = store.claim_next_pending_job(&excluded)? else {
                drop(permit);
                drain_finished_slot_tasks(&mut handles, &mut first_error).await;
                if watch {
                    let wait = if handles.is_empty() {
                        poll_interval
                    } else {
                        POLL_STEP
                    };
                    sleep_with_shutdown_async(wait).await;
                    if shutdown_requested() {
                        break;
                    }
                    if handles.is_empty() && poll_interval < WATCH_POLL_MAX {
                        poll_interval = (poll_interval * 2).min(WATCH_POLL_MAX);
                    }
                    continue;
                }
                if handles.is_empty() {
                    if !had_in_flight {
                        break;
                    }
                    // A task finished during the claim attempt and released its
                    // repo; retry claiming before deciding the queue is drained.
                    continue;
                }
                sleep_with_shutdown_async(POLL_STEP).await;
                continue;
            };

            poll_interval = WATCH_POLL_INITIAL;
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight_repos
                .insert(job.repo_path.clone());

            let worker_store = store.clone();
            let worker_state = state.clone();
            let logs_dir = logs_dir.to_path_buf();
            let exe = exe.to_path_buf();
            handles.push(tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let job_id = job.id;
                let repo_path = job.repo_path.clone();
                let _repo_guard = InFlightRepoGuard {
                    state: worker_state.clone(),
                    repo_path: repo_path.clone(),
                };
                let outcome = execute_claimed_job(
                    &worker_store,
                    &logs_dir,
                    &exe,
                    &job,
                    quiet,
                    job_timeout_secs,
                );
                if stop_on_fail
                    && worker_store
                        .get_queue_job(job_id)
                        .is_ok_and(|j| j.is_some_and(|j| j.status == "failed"))
                {
                    worker_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .failed_repos
                        .insert(repo_path);
                }
                outcome
            }));
        }

        // Claiming is shutdown-gated; wait for all in-flight jobs to finish teardown.
        for handle in handles {
            if let Err(err) = await_slot_task(handle).await {
                eprintln!("[queue] slot task failed: {err}");
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    })
}

/// Remove ANSI CSI/OSC/escape sequences while passing all other bytes (including
/// split UTF-8 sequences) through unchanged.
pub fn strip_ansi(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] != 0x1b {
            out.push(input[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= input.len() {
            break;
        }
        match input[i] {
            b'[' => {
                i += 1;
                while i < input.len() {
                    let b = input[i];
                    i += 1;
                    if (0x40..=0x7e).contains(&b) {
                        break;
                    }
                }
            }
            b']' | b'P' | b'^' | b'_' | b'X' => {
                i += 1;
                while i < input.len() {
                    if input[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if input[i] == 0x1b && i + 1 < input.len() && input[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            _ => {
                while i < input.len() && (0x20..=0x2f).contains(&input[i]) {
                    i += 1;
                }
                if i < input.len() {
                    i += 1;
                }
            }
        }
    }
    out
}

/// Read chunks from `reader` immediately flushing raw bytes (including ANSI
/// escape sequences) to both `parent` and the mutex-serialized `log`.
pub fn tee_stream<R: Read, P: Write, L: Write>(
    mut reader: R,
    parent: &mut P,
    log: &Arc<Mutex<L>>,
) -> Result<(), FlowError> {
    let mut buf = [0u8; 8192];
    let mut parent_broken = false;
    loop {
        let n = reader.read(&mut buf).map_err(FlowError::Io)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if !parent_broken {
            match parent.write_all(chunk).and_then(|()| parent.flush()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => parent_broken = true,
                Err(e) => return Err(FlowError::Io(e)),
            }
        }
        let mut log = log
            .lock()
            .map_err(|_| FlowError::Io(io::Error::other("mutex poisoned")))?;
        log.write_all(chunk).map_err(FlowError::Io)?;
        log.flush().map_err(FlowError::Io)?;
    }
    Ok(())
}

fn short_command(cmd: &str) -> String {
    if cmd.chars().count() > 80 {
        format!("{}...", cmd.chars().take(77).collect::<String>())
    } else {
        cmd.to_string()
    }
}

const CANCEL_SIGTERM_GRACE: Duration = Duration::from_secs(2);
const STOP_SIGTERM_GRACE: Duration = Duration::from_secs(2);

/// Send SIGTERM to the recorded process group, wait a bounded grace while
/// polling for it to exit, then escalate to SIGKILL. Stale or mismatched
/// pid/pgid values are ignored so an unrelated process group is never signalled.
#[cfg(unix)]
fn stop_process_group(pid: i32, pgid: i32) {
    if pid <= 0 || pid != pgid || !process_group_alive(pgid) {
        return;
    }
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    let deadline = Instant::now() + STOP_SIGTERM_GRACE;
    while process_group_alive(pgid) && Instant::now() < deadline {
        std::thread::sleep(POLL_STEP);
    }
    if process_group_alive(pgid) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        let deadline = Instant::now() + POLL_STEP * 2;
        while process_group_alive(pgid) && Instant::now() < deadline {
            std::thread::sleep(POLL_STEP);
        }
    }
}

#[cfg(unix)]
fn process_group_alive(pgid: i32) -> bool {
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn stop_process_group(_pid: i32, _pgid: i32) {}

enum ChildOutcome {
    Done,
    Failed(String),
    Cancelled,
}

impl ChildOutcome {
    fn and_tee(self, tee_result: Result<(), String>) -> Self {
        match self {
            Self::Cancelled => Self::Cancelled,
            Self::Done => match tee_result {
                Ok(()) => Self::Done,
                Err(err) => Self::Failed(err),
            },
            Self::Failed(err) => Self::Failed(err),
        }
    }
}

#[cfg(unix)]
fn terminate_child_group(child: &mut Child) {
    let pgid = child.id() as libc::pid_t;
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
}

#[cfg(not(unix))]
fn terminate_child_group(child: &mut Child) {
    let _ = child.kill();
}

/// Kill the child's whole process group, falling back to the child itself.
#[cfg(unix)]
fn kill_child_group(child: &mut Child) {
    let pgid = child.id() as libc::pid_t;
    if unsafe { libc::kill(-pgid, libc::SIGKILL) } != 0 {
        let _ = child.kill();
    }
}

#[cfg(not(unix))]
fn kill_child_group(child: &mut Child) {
    let _ = child.kill();
}

/// Persist the child's pid/pgid for external stop reconciliation. `pre_exec`
/// calls `setpgid(0, 0)`, so the process group id equals the child pid.
#[cfg(unix)]
fn record_child_process(store: &RunStore, job_id: i64, child: &Child) {
    let pid = child.id() as i32;
    let _ = store.set_queue_job_process(job_id, pid, pid);
}

#[cfg(not(unix))]
fn record_child_process(_store: &RunStore, _job_id: i64, _child: &Child) {}

/// Poll a spawned child every 100ms. On shutdown, let the child finish naturally
/// rather than killing it, so its output is flushed and the job result is recorded.
/// When the queue row is marked `cancelled`, send SIGTERM to the whole process
/// group and escalate to SIGKILL after a short grace, reporting cancellation so
/// the worker does not overwrite the terminal status.
/// When `job_timeout_secs` is non-zero, kill its process group on expiry, even
/// during graceful shutdown, so a hung job cannot bypass the timeout.
fn wait_for_child(
    child: &mut Child,
    store: &RunStore,
    job_id: i64,
    job_timeout_secs: u64,
) -> ChildOutcome {
    let started = Instant::now();
    let limit = (job_timeout_secs > 0).then(|| Duration::from_secs(job_timeout_secs));
    let mut cancel_sent_at: Option<Instant> = None;
    loop {
        let cancelled = store.is_queue_job_cancelled(job_id).unwrap_or(false);
        let exited = match child.try_wait() {
            Ok(Some(status)) => Some(status),
            Ok(None) => None,
            Err(e) => return ChildOutcome::Failed(format!("wait error: {e}")),
        };
        if let Some(status) = exited {
            if cancel_sent_at.is_some() || cancelled {
                kill_child_group(child);
                return ChildOutcome::Cancelled;
            }
            return if status.success() {
                ChildOutcome::Done
            } else {
                ChildOutcome::Failed(format!("exit status: {status}"))
            };
        }
        if let Some(limit) = limit {
            if started.elapsed() >= limit {
                kill_child_group(child);
                let _ = child.wait();
                return ChildOutcome::Failed(format!("timed out after {job_timeout_secs}s"));
            }
        }
        if cancelled {
            match cancel_sent_at {
                None => {
                    terminate_child_group(child);
                    cancel_sent_at = Some(Instant::now());
                }
                Some(sent_at) if sent_at.elapsed() >= CANCEL_SIGTERM_GRACE => {
                    kill_child_group(child);
                    let _ = child.wait();
                    return ChildOutcome::Cancelled;
                }
                _ => {}
            }
        }
        if cancel_sent_at.is_none() && shutdown_requested() && limit.is_none() {
            return match child.wait() {
                Ok(status) if status.success() => ChildOutcome::Done,
                Ok(status) => ChildOutcome::Failed(format!("exit status: {status}")),
                Err(e) => ChildOutcome::Failed(format!("wait error: {e}")),
            };
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// Serializes whole stdout/stderr chunk writes across concurrent slot workers.
static OUTPUT_CHUNK_LOCK: Mutex<()> = Mutex::new(());

struct SyncChunkWriter<W: Write>(W);

impl<W: Write> Write for SyncChunkWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _guard = OUTPUT_CHUNK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _guard = OUTPUT_CHUNK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.0.flush()
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let _guard = OUTPUT_CHUNK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.0.write_all(buf).and_then(|()| self.0.flush())
    }
}

pub fn execute_job(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    job: &QueueJob,
    quiet: bool,
    job_timeout_secs: u64,
) -> Result<bool, FlowError> {
    execute_job_inner(
        store,
        logs_dir,
        exe,
        job,
        quiet,
        job_timeout_secs,
        false,
        false,
    )
}

/// Execute a job already atomically claimed by the slots coordinator, adopting
/// its `log_path` without re-claiming the pending row.
pub fn execute_claimed_job(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    job: &QueueJob,
    quiet: bool,
    job_timeout_secs: u64,
) -> Result<bool, FlowError> {
    execute_job_inner(
        store,
        logs_dir,
        exe,
        job,
        quiet,
        job_timeout_secs,
        true,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_job_inner(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    job: &QueueJob,
    quiet: bool,
    job_timeout_secs: u64,
    pre_claimed: bool,
    sync_output: bool,
) -> Result<bool, FlowError> {
    let log_path = logs_dir.join(format!("{}.log", job.id));
    let log_file = File::create(&log_path)?;

    if pre_claimed {
        if !store.attach_queue_job_log(job.id, &log_path.display().to_string())? {
            let err = "claimed job is no longer running (cancelled?)";
            store.record_queue_job_stale_error(job.id, err)?;
            if !quiet {
                write_stdout_line(&format!("[queue #{}] failed: {err}", job.id))?;
            }
            return Ok(false);
        }
    } else if !store.mark_queue_job_running(job.id, &log_path.display().to_string())? {
        let err = "job is no longer pending (cancelled?)";
        store.record_queue_job_stale_error(job.id, err)?;
        if !quiet {
            write_stdout_line(&format!("[queue #{}] failed: {err}", job.id))?;
        }
        return Ok(false);
    }

    let args: Vec<String> = match serde_json::from_str(&job.args_json) {
        Ok(a) => a,
        Err(e) => {
            let err = format!("invalid args_json: {e}");
            store.finish_queue_job(job.id, "failed", Some(&err))?;
            if !quiet {
                write_stdout_line(&format!("[queue #{}] failed: {err}", job.id))?;
            }
            return Ok(false);
        }
    };

    if !quiet {
        write_stdout_line(&color::dim(&format!(
            "▶ #{} · {} · {}",
            job.id,
            repo_basename(&job.repo_path),
            goal_from_args(&args)
        )))?;
    }

    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .current_dir(&job.repo_path)
        .env(FLOW_QUEUE_JOB_ID_ENV, job.id.to_string());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let color_forced_off = ["CLICOLOR_FORCE", "FORCE_COLOR"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| v == "0"));
    if std::env::var_os("NO_COLOR").is_none() && !color_forced_off {
        cmd.env("CLICOLOR_FORCE", "1");
    }

    let result = if quiet {
        let stdout_file = log_file.try_clone()?;
        cmd.stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(log_file));
        match cmd.spawn() {
            Ok(mut child) => {
                record_child_process(store, job.id, &child);
                wait_for_child(&mut child, store, job.id, job_timeout_secs)
            }
            Err(e) => ChildOutcome::Failed(format!("spawn error: {e}")),
        }
    } else {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                record_child_process(store, job.id, &child);
                let child_stdout = child.stdout.take().expect("piped stdout");
                let child_stderr = child.stderr.take().expect("piped stderr");
                let shared_log = Arc::new(Mutex::new(log_file));
                let stdout_log = shared_log.clone();
                let stderr_log = shared_log.clone();

                let stdout_thread = std::thread::spawn(move || {
                    if sync_output {
                        tee_stream(
                            child_stdout,
                            &mut SyncChunkWriter(io::stdout()),
                            &stdout_log,
                        )
                    } else {
                        tee_stream(child_stdout, &mut io::stdout(), &stdout_log)
                    }
                });
                let stderr_thread = std::thread::spawn(move || {
                    if sync_output {
                        tee_stream(
                            child_stderr,
                            &mut SyncChunkWriter(io::stderr()),
                            &stderr_log,
                        )
                    } else {
                        tee_stream(child_stderr, &mut io::stderr(), &stderr_log)
                    }
                });

                let status_result = wait_for_child(&mut child, store, job.id, job_timeout_secs);
                let tee_result: Result<(), String> = (|| {
                    let stdout_res = stdout_thread
                        .join()
                        .map_err(|_| "stdout tee thread panicked".to_string())?;
                    stdout_res.map_err(|e| format!("stdout tee error: {e}"))?;
                    let stderr_res = stderr_thread
                        .join()
                        .map_err(|_| "stderr tee thread panicked".to_string())?;
                    stderr_res.map_err(|e| format!("stderr tee error: {e}"))?;
                    Ok(())
                })();
                status_result.and_tee(tee_result)
            }
            Err(e) => ChildOutcome::Failed(format!("spawn error: {e}")),
        }
    };

    match result {
        // A terminal `cancelled` written by the child or `queue stop` must not be
        // overwritten by the worker's later done/failed outcome.
        ChildOutcome::Done | ChildOutcome::Failed(_)
            if store.is_queue_job_cancelled(job.id).unwrap_or(false) =>
        {
            if !quiet {
                write_stdout_line(&format!("[queue #{}] cancelled", job.id))?;
            }
            Ok(false)
        }
        ChildOutcome::Done => {
            store.finish_queue_job(job.id, "done", None)?;
            if !quiet {
                write_stdout_line(&format!("[queue #{}] done", job.id))?;
            }
            Ok(true)
        }
        ChildOutcome::Cancelled => {
            if !quiet {
                write_stdout_line(&format!("[queue #{}] cancelled", job.id))?;
            }
            Ok(false)
        }
        ChildOutcome::Failed(err) => {
            store.finish_queue_job(job.id, "failed", Some(&err))?;
            if !quiet {
                let summary = err.strip_prefix("exit status: ").unwrap_or(&err);
                write_stdout_line(&format!("[queue #{}] failed: {summary}", job.id))?;
            }
            Ok(false)
        }
    }
}

const QUEUE_STATUS_WIDTH: usize = 8;
const QUEUE_REPO_WIDTH: usize = 12;
const QUEUE_GOAL_WIDTH: usize = 44;

fn status_color(status: &str) -> fn(&str) -> String {
    match status {
        "pending" => color::warn,
        "running" => color::tool,
        "interrupted" => color::heading,
        "failed" => color::err,
        "done" => color::ok,
        _ => color::dim,
    }
}

fn parse_queue_args(args_json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(args_json).unwrap_or_else(|_| vec![args_json.to_string()])
}

fn repo_basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// Truncate at a word boundary, appending a single ellipsis when truncated.
fn truncate_words(text: &str, max_width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_width {
        return text.to_string();
    }
    let limit = max_width.saturating_sub(1);
    let cut = if chars.get(limit).is_some_and(|c| c.is_whitespace()) {
        limit
    } else {
        let boundary = chars[..limit]
            .iter()
            .rposition(|c| c.is_whitespace())
            .unwrap_or(limit);
        if boundary == 0 {
            limit
        } else {
            boundary
        }
    };
    let mut out: String = chars[..cut].iter().collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

/// Extract the first free-form goal argument after stripping known flow flags.
pub fn goal_from_args(args: &[String]) -> String {
    const NO_VALUE_FLAGS: &[&str] = &[
        "-y",
        "--yes",
        "--complete",
        "--dry-run",
        "--resume",
        "--plan-only",
    ];
    const VALUE_FLAGS: &[&str] = &[
        "-w",
        "--workflow",
        "--profile",
        "--plan-profile",
        "--step-profile",
        "--max-steps",
        "--time-budget",
        "--token-budget",
    ];
    const BUMP_LEVELS: &[&str] = &["auto", "major", "minor", "patch", "skip", "none"];

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if NO_VALUE_FLAGS.contains(&arg) {
            i += 1;
            continue;
        }
        if VALUE_FLAGS.contains(&arg) {
            i += 1;
            if i < args.len() && !args[i].starts_with('-') {
                i += 1;
            }
            continue;
        }
        if VALUE_FLAGS
            .iter()
            .any(|flag| arg.starts_with(&format!("{flag}=")))
        {
            i += 1;
            continue;
        }
        if arg == "--bump" || arg.starts_with("--bump=") {
            i += 1;
            if arg == "--bump"
                && i < args.len()
                && BUMP_LEVELS.contains(&args[i].to_ascii_lowercase().as_str())
            {
                i += 1;
            }
            continue;
        }
        return arg.to_string();
    }
    short_command(&args.join(" "))
}

fn format_age(job: &QueueJob) -> String {
    let timestamp = if job.status == "pending" || job.status == "running" {
        job.created_at.as_str()
    } else {
        job.finished_at.as_deref().unwrap_or(&job.created_at)
    };
    let Ok(parsed) = DateTime::parse_from_rfc3339(timestamp) else {
        return "-".into();
    };
    let secs = Utc::now()
        .signed_duration_since(parsed.with_timezone(&Utc))
        .num_seconds()
        .max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

pub fn queue_table_header() -> String {
    color::accent(&format!(
        " {:>2}   {:<10}{:<12}{:<44}{}",
        "ID", "STATUS", "REPO", "GOAL", "AGE"
    ))
}

pub fn format_summary(counts: &[(String, i64)]) -> String {
    let mut parts = vec!["Summary:".to_string()];
    for status in [
        "pending",
        "running",
        "failed",
        "interrupted",
        "done",
        "cancelled",
    ] {
        let count = counts
            .iter()
            .find(|(s, _)| s == status)
            .map(|(_, n)| *n)
            .unwrap_or(0);
        let rendered = count.to_string();
        let colored = if count > 0 {
            status_color(status)(&rendered)
        } else {
            color::dim(&rendered)
        };
        parts.push(format!("{status}={colored}"));
    }
    parts.join(" ")
}

pub fn format_queue_job_compact(job: &QueueJob) -> String {
    let id_text = format!("#{}", job.id);
    let id_gap = " ".repeat(5usize.saturating_sub(id_text.chars().count()));
    let padded_status = format!("{:<width$}", job.status, width = QUEUE_STATUS_WIDTH);
    let colored_status = status_color(&job.status)(&padded_status);
    let repo = truncate_words(&repo_basename(&job.repo_path), QUEUE_REPO_WIDTH);
    let goal = truncate_words(
        &goal_from_args(&parse_queue_args(&job.args_json)),
        QUEUE_GOAL_WIDTH,
    );
    let age = format_age(job);

    format!(
        " {}{}{}  {:<repo_w$}{:<goal_w$}{}",
        color::bold(&id_text),
        id_gap,
        colored_status,
        repo,
        goal,
        color::dim(&age),
        repo_w = QUEUE_REPO_WIDTH,
        goal_w = QUEUE_GOAL_WIDTH
    )
}

pub fn format_queue_job(job: &QueueJob) -> String {
    let cmd = parse_queue_args(&job.args_json).join(" ");

    let mut parts = vec![format!(
        "#{} [{}] {} — {}",
        job.id,
        job.status,
        job.repo_path,
        short_command(&cmd)
    )];
    if let Some(run_id) = &job.run_id {
        parts.push(format!("run={run_id}"));
    }
    if let Some(log_path) = &job.log_path {
        parts.push(format!("log={log_path}"));
    }
    if let Some(label) = &job.label {
        parts.push(format!("label={label}"));
    }
    if let Some(depends_on_json) = &job.depends_on_json {
        let deps = parse_depends_on_ids(Some(depends_on_json))
            .unwrap_or_default()
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        if !deps.is_empty() {
            parts.push(format!("after={deps}"));
        }
    }
    parts.push(format!("created={}", job.created_at));
    if let Some(started) = &job.started_at {
        parts.push(format!("started={started}"));
    }
    if let Some(finished) = &job.finished_at {
        parts.push(format!("finished={finished}"));
    }
    if let Some(err) = &job.last_error {
        parts.push(format!("err={err}"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_test_store() -> (TempDir, RunStore) {
        let dir = TempDir::new().unwrap();
        let store = RunStore::open(&dir.path().join("runs.db")).unwrap();
        (dir, store)
    }

    fn enqueue_in_store_default(
        store: &RunStore,
        cwd: &Path,
        args: &[String],
    ) -> Result<i64, FlowError> {
        enqueue_in_store_with_options(store, cwd, args, &EnqueueOptions::default())
    }

    #[test]
    fn enqueue_rejects_empty_args_and_invalid_repo() {
        let (dir, store) = open_test_store();
        assert!(enqueue_in_store_default(&store, dir.path(), &[]).is_err());
        let missing = dir.path().join("does-not-exist");
        assert!(enqueue_in_store_default(&store, &missing, &["history".into()]).is_err());
    }

    #[test]
    fn enqueue_stores_canonical_repo_and_raw_args_json() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let args = vec![
            "complete".to_string(),
            "--dry-run".to_string(),
            "goal".to_string(),
        ];
        let id = enqueue_in_store_default(&store, &repo, &args).unwrap();
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(
            job.repo_path,
            fs::canonicalize(&repo).unwrap().display().to_string()
        );
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&job.args_json).unwrap(),
            args
        );
        assert_eq!(job.status, "pending");
    }

    #[test]
    fn enqueue_in_store_injects_auto_bump_and_preserves_explicit_bump() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let args = vec!["--complete".to_string(), "ship it".to_string()];
        let id = enqueue_in_store_default(&store, &repo, &args).unwrap();
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&job.args_json).unwrap(),
            with_auto_bump(&args)
        );
        assert_eq!(goal_from_args(&with_auto_bump(&args)), "ship it");

        let explicit = vec![
            "--dry-run".to_string(),
            "--bump".to_string(),
            "minor".to_string(),
            "ship it".to_string(),
        ];
        let explicit_id = enqueue_in_store_default(&store, &repo, &explicit).unwrap();
        let explicit_job = store.get_queue_job(explicit_id).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&explicit_job.args_json).unwrap(),
            explicit
        );
    }

    #[test]
    fn with_auto_bump_appends_only_for_workflow_invocations() {
        let s = |items: &[&str]| items.iter().map(|v| v.to_string()).collect::<Vec<String>>();

        assert_eq!(
            with_auto_bump(&s(&["--complete", "ship it"])),
            s(&["--complete", "ship it", "--bump", "auto"])
        );
        assert_eq!(
            with_auto_bump(&s(&["--dry-run", "ship it"])),
            s(&["--dry-run", "ship it", "--bump", "auto"])
        );
        assert_eq!(with_auto_bump(&[]), s(&["--bump", "auto"]));

        for with_flag in [
            vec!["--bump", "patch", "ship it"],
            vec!["--bump=major", "ship it"],
            vec!["--bump=skip"],
            vec!["--bump"],
        ] {
            assert_eq!(with_auto_bump(&s(&with_flag)), s(&with_flag));
        }

        for subcommand in [
            "analyze",
            "config",
            "queue",
            "complete",
            "history",
            "context",
            "doctor",
            "setup",
            "init",
            "craft",
            "archive",
            "benchmark",
            "help",
            "loop",
        ] {
            let args = s(&[subcommand, "--dry-run"]);
            assert_eq!(
                with_auto_bump(&args),
                args,
                "unexpected injection for {subcommand}"
            );
        }
    }

    #[test]
    fn goal_from_args_strips_injected_auto_bump() {
        let args: Vec<String> = [
            "--complete",
            "--dry-run",
            "ship the feature",
            "--bump",
            "auto",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(goal_from_args(&args), "ship the feature");

        let eq_args: Vec<String> = ["--bump=auto", "ship it"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(goal_from_args(&eq_args), "ship it");
    }

    #[test]
    fn cancel_handles_pending_missing_and_non_pending() {
        let (dir, store) = open_test_store();
        let id = enqueue_in_store_default(&store, dir.path(), &["history".into()]).unwrap();
        cancel_in_store(&store, id).unwrap();
        assert_eq!(
            store.get_queue_job(id).unwrap().unwrap().status,
            "cancelled"
        );
        assert!(cancel_in_store(&store, id).is_err());
        assert!(cancel_in_store(&store, 9999).is_err());
    }

    #[test]
    fn retry_creates_pending_copy_with_raw_args_and_refuses_active_ids() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let args = vec![
            "complete".to_string(),
            "--dry-run".to_string(),
            "$(id)".to_string(),
        ];
        let id = enqueue_in_store_default(&store, &repo, &args).unwrap();

        assert!(retry_in_store(&store, 9999).is_err());
        assert!(retry_in_store(&store, id).is_err());

        assert!(store.mark_queue_job_running(id, "job.log").unwrap());
        assert!(retry_in_store(&store, id).is_err());

        store.finish_queue_job(id, "failed", Some("boom")).unwrap();
        let retry_id = retry_in_store(&store, id).unwrap();
        assert_ne!(retry_id, id);
        let original = store.get_queue_job(id).unwrap().unwrap();
        let retried = store.get_queue_job(retry_id).unwrap().unwrap();
        assert_eq!(retried.status, "pending");
        assert_eq!(retried.retried_from_job_id, Some(id));
        assert_eq!(retried.repo_path, original.repo_path);
        assert_eq!(retried.args_json, original.args_json);
        assert_eq!(retried.args_json, serde_json::to_string(&args).unwrap());
    }

    #[test]
    fn flock_rejects_concurrent_acquisition_and_releases_on_drop() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("queue.lock");
        let guard = QueueLock::try_acquire(&lock_path).unwrap();
        assert!(QueueLock::try_acquire(&lock_path).is_err());
        drop(guard);
        let _guard2 = QueueLock::try_acquire(&lock_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_queue_recovers_stale_running_runs_fifo_and_scopes_stop_on_fail() {
        let (dir, store) = open_test_store();
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let stale =
            enqueue_in_store_default(&store, &repo_a, &["-c".into(), "exit 0".into()]).unwrap();
        assert!(store.mark_queue_job_running(stale, "old.log").unwrap());

        // Job 1 (repo A): fails
        let j1 = enqueue_in_store_default(
            &store,
            &repo_a,
            &["-c".into(), "echo fail-a $FLOW_QUEUE_JOB_ID; exit 3".into()],
        )
        .unwrap();
        // Job 2 (repo A): should be skipped due to --stop-on-fail scoped to repo A
        let j2 = enqueue_in_store_default(
            &store,
            &repo_a,
            &["-c".into(), "echo should-not-run".into()],
        )
        .unwrap();
        // Job 3 (repo B): should still run and succeed
        let j3 = enqueue_in_store_default(
            &store,
            &repo_b,
            &["-c".into(), "echo ok-b $FLOW_QUEUE_JOB_ID; pwd".into()],
        )
        .unwrap();

        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            true,
            false,
            0,
            1,
        )
        .unwrap();

        let stale_job = store.get_queue_job(stale).unwrap().unwrap();
        assert_eq!(stale_job.status, "interrupted");

        let job1 = store.get_queue_job(j1).unwrap().unwrap();
        assert_eq!(job1.status, "failed");
        assert!(job1
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("exit status"));
        let log1 = fs::read_to_string(job1.log_path.unwrap()).unwrap();
        assert!(log1.contains(&format!("fail-a {j1}")));

        let job2 = store.get_queue_job(j2).unwrap().unwrap();
        assert_eq!(job2.status, "pending");

        let job3 = store.get_queue_job(j3).unwrap().unwrap();
        assert_eq!(job3.status, "done");
        let log3 = fs::read_to_string(job3.log_path.unwrap()).unwrap();
        assert!(log3.contains(&format!("ok-b {j3}")));
        assert!(log3.contains(&fs::canonicalize(&repo_b).unwrap().display().to_string()));
    }

    #[test]
    fn strip_ansi_removes_csi_osc_and_escapes_and_preserves_split_utf8() {
        let input = b"\x1b[1;32mhello\x1b[0m \x1b]0;title\x07\x1b(Bcaf\xc3\xa9 \xe2\x9c\x93\n";
        assert_eq!(strip_ansi(input), b"hello caf\xc3\xa9 \xe2\x9c\x93\n");

        let utf8 = "café ✓".as_bytes();
        for split in 0..=utf8.len() {
            let mut combined = strip_ansi(&utf8[..split]);
            combined.extend_from_slice(&strip_ansi(&utf8[split..]));
            assert_eq!(combined, utf8);
        }
    }

    #[test]
    fn tee_stream_mirrors_raw_parent_bytes_and_preserves_raw_ansi_in_log_for_stdout_and_stderr() {
        let stdout_payload = b"\x1b[1;36mstdout\x1b[0m caf\xc3\xa9\n";
        let stderr_payload = b"\x1b[1;31mstderr\x1b[0m \x1b]0;title\x07oops\n";

        let mut parent_out = Vec::new();
        let log_out = Arc::new(Mutex::new(Vec::new()));
        tee_stream(&stdout_payload[..], &mut parent_out, &log_out).unwrap();
        assert_eq!(parent_out, stdout_payload);
        assert_eq!(log_out.lock().unwrap().as_slice(), stdout_payload);

        let mut parent_err = Vec::new();
        let log_err = Arc::new(Mutex::new(Vec::new()));
        tee_stream(&stderr_payload[..], &mut parent_err, &log_err).unwrap();
        assert_eq!(parent_err, stderr_payload);
        assert_eq!(log_err.lock().unwrap().as_slice(), stderr_payload);
    }

    /// Yields at most `chunk_size` bytes per read so each write to the shared log
    /// covers one complete line when `chunk_size` matches the line length.
    struct LineChunkReader {
        data: Vec<u8>,
        pos: usize,
        chunk_size: usize,
    }

    impl Read for LineChunkReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let remaining = &self.data[self.pos..];
            let n = remaining.len().min(self.chunk_size).min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn tee_stream_serializes_concurrent_stdout_and_stderr_log_writes() {
        let line_len = "\x1b[1;36mstdout-line-0000\x1b[0m\n".len();
        assert_eq!(line_len, "\x1b[1;31mstderr-line-0000\x1b[0m\n".len());

        let mut stdout_payload = Vec::new();
        let mut stderr_payload = Vec::new();
        let mut expected_lines = Vec::new();
        for i in 0..200 {
            stdout_payload
                .extend_from_slice(format!("\x1b[1;36mstdout-line-{i:04}\x1b[0m\n").as_bytes());
            stderr_payload
                .extend_from_slice(format!("\x1b[1;31mstderr-line-{i:04}\x1b[0m\n").as_bytes());
            expected_lines.push(format!("\x1b[1;36mstdout-line-{i:04}\x1b[0m"));
            expected_lines.push(format!("\x1b[1;31mstderr-line-{i:04}\x1b[0m"));
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let stdout_log = log.clone();
        let stderr_log = log.clone();
        let stdout_reader = LineChunkReader {
            data: stdout_payload.clone(),
            pos: 0,
            chunk_size: line_len,
        };
        let stderr_reader = LineChunkReader {
            data: stderr_payload.clone(),
            pos: 0,
            chunk_size: line_len,
        };

        let stdout_thread = std::thread::spawn(move || {
            let mut parent = Vec::new();
            tee_stream(stdout_reader, &mut parent, &stdout_log).unwrap();
            parent
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut parent = Vec::new();
            tee_stream(stderr_reader, &mut parent, &stderr_log).unwrap();
            parent
        });

        assert_eq!(stdout_thread.join().unwrap(), stdout_payload);
        assert_eq!(stderr_thread.join().unwrap(), stderr_payload);

        let log_text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
        let mut lines: Vec<&str> = log_text.lines().collect();
        lines.sort_unstable();
        expected_lines.sort();
        assert_eq!(lines, expected_lines);
    }

    #[cfg(unix)]
    #[test]
    fn execute_job_preserves_raw_ansi_in_tee_log_and_keeps_quiet_file_only_logging() {
        let script = "printf '\\033[1;32mout\\033[0m\\n'; printf '\\033[1;31merr\\033[0m\\n' >&2";
        let raw_log = "\x1b[1;32mout\x1b[0m\n\x1b[1;31merr\x1b[0m\n";

        let (dir, store) = open_test_store();
        let id =
            enqueue_in_store_default(&store, dir.path(), &["-c".into(), script.into()]).unwrap();
        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            false,
            true,
            0,
            1,
        )
        .unwrap();
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(job.status, "done");
        assert_eq!(fs::read_to_string(job.log_path.unwrap()).unwrap(), raw_log);

        let (dir, store) = open_test_store();
        let id =
            enqueue_in_store_default(&store, dir.path(), &["-c".into(), script.into()]).unwrap();
        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            false,
            false,
            0,
            1,
        )
        .unwrap();
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(job.status, "done");
        let log_text = fs::read_to_string(job.log_path.unwrap()).unwrap();
        let mut lines: Vec<&str> = log_text.lines().collect();
        lines.sort_unstable();
        let mut expected_lines: Vec<&str> = raw_log.lines().collect();
        expected_lines.sort_unstable();
        assert_eq!(lines, expected_lines);
    }

    /// Serializes tests that mutate process-wide color environment variables.
    #[cfg(unix)]
    static COLOR_ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(unix)]
    struct ColorEnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    #[cfg(unix)]
    impl ColorEnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            Self(
                keys.iter()
                    .map(|&key| (key, std::env::var_os(key)))
                    .collect(),
            )
        }

        fn set(&self, overrides: &[(&str, &str)]) {
            for &(key, _) in &self.0 {
                std::env::remove_var(key);
            }
            for &(key, value) in overrides {
                std::env::set_var(key, value);
            }
        }
    }

    #[cfg(unix)]
    impl Drop for ColorEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn execute_job_forces_color_without_tty_and_honors_color_disable_env() {
        let _guard = COLOR_ENV_TEST_LOCK.lock().unwrap();
        let env_guard = ColorEnvGuard::new(&["NO_COLOR", "CLICOLOR_FORCE", "FORCE_COLOR"]);
        let script = "printf 'CLICOLOR_FORCE=%s\\n' \"$CLICOLOR_FORCE\"";
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[], "CLICOLOR_FORCE=1\n"),
            (&[("NO_COLOR", "1")], "CLICOLOR_FORCE=\n"),
            (&[("CLICOLOR_FORCE", "0")], "CLICOLOR_FORCE=0\n"),
        ];

        for (overrides, expected) in cases {
            env_guard.set(overrides);
            let (dir, store) = open_test_store();
            let logs_dir = dir.path().join("queue-logs");
            fs::create_dir_all(&logs_dir).unwrap();
            let id = enqueue_in_store_default(&store, dir.path(), &["-c".into(), script.into()])
                .unwrap();
            let job = store.get_queue_job(id).unwrap().unwrap();
            assert!(execute_job(&store, &logs_dir, Path::new("/bin/sh"), &job, true, 0).unwrap());
            let job = store.get_queue_job(id).unwrap().unwrap();
            let log = fs::read_to_string(job.log_path.unwrap()).unwrap();
            assert_eq!(log, *expected, "unexpected child env for {overrides:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn execute_job_enforces_timeout_in_quiet_and_non_quiet_modes() {
        for quiet in [true, false] {
            let (dir, store) = open_test_store();
            let logs_dir = dir.path().join("queue-logs");
            fs::create_dir_all(&logs_dir).unwrap();
            let id =
                enqueue_in_store_default(&store, dir.path(), &["-c".into(), "sleep 30".into()])
                    .unwrap();
            let job = store.get_queue_job(id).unwrap().unwrap();
            let ok = execute_job(&store, &logs_dir, Path::new("/bin/sh"), &job, quiet, 1).unwrap();
            assert!(!ok);
            let job = store.get_queue_job(id).unwrap().unwrap();
            assert_eq!(job.status, "failed");
            assert_eq!(job.last_error.as_deref(), Some("timed out after 1s"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn execute_job_persists_child_process_and_preserves_cancelled_status() {
        for quiet in [true, false] {
            let (dir, store) = open_test_store();
            let logs_dir = dir.path().join("queue-logs");
            fs::create_dir_all(&logs_dir).unwrap();
            let id =
                enqueue_in_store_default(&store, dir.path(), &["-c".into(), "sleep 30".into()])
                    .unwrap();
            let job = store.get_queue_job(id).unwrap().unwrap();

            let worker_store = store.clone();
            let worker = std::thread::spawn(move || {
                execute_job(
                    &worker_store,
                    &logs_dir,
                    Path::new("/bin/sh"),
                    &job,
                    quiet,
                    0,
                )
            });

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some((pid, pgid)) = store.get_queue_job_process(id).unwrap() {
                    assert!(pid > 0);
                    assert_eq!(pid, pgid);
                    break;
                }
                assert!(Instant::now() < deadline, "child pid/pgid not persisted");
                std::thread::sleep(POLL_STEP);
            }

            store.finish_queue_job(id, "cancelled", None).unwrap();
            assert!(!worker.join().unwrap().unwrap());
            let job = store.get_queue_job(id).unwrap().unwrap();
            assert_eq!(job.status, "cancelled");
            assert_eq!(job.last_error, None);
        }
    }

    #[test]
    fn format_queue_job_includes_key_fields() {
        let job = QueueJob {
            id: 42,
            repo_path: "/tmp/demo".into(),
            args_json: r#"["complete","--dry-run"]"#.into(),
            status: "done".into(),
            log_path: Some("/tmp/queue-logs/42.log".into()),
            run_id: Some("run-123".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            started_at: Some("2026-01-01T00:00:01Z".into()),
            finished_at: Some("2026-01-01T00:00:02Z".into()),
            last_error: None,
            retried_from_job_id: None,
            label: None,
            depends_on_json: None,
        };
        let line = format_queue_job(&job);
        assert!(line.contains("#42"));
        assert!(line.contains("[done]"));
        assert!(line.contains("/tmp/demo"));
        assert!(line.contains("complete --dry-run"));
        assert!(line.contains("run=run-123"));
        assert!(line.contains("log=/tmp/queue-logs/42.log"));
        assert!(line.contains("created=2026-01-01T00:00:00Z"));
        assert!(line.contains("started=2026-01-01T00:00:01Z"));
        assert!(line.contains("finished=2026-01-01T00:00:02Z"));
    }

    #[test]
    fn goal_from_args_strips_known_flags_and_falls_back_to_command() {
        let args: Vec<String> = [
            "-y",
            "--complete",
            "--dry-run",
            "--resume",
            "--plan-only",
            "-w",
            "default",
            "--profile",
            "agy",
            "--plan-profile",
            "fast",
            "--step-profile",
            "codex",
            "--max-steps",
            "3",
            "--time-budget",
            "120",
            "--token-budget",
            "9000",
            "--bump",
            "patch",
            "ship the feature",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(goal_from_args(&args), "ship the feature");

        let only_flags: Vec<String> = ["--dry-run", "--bump"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(goal_from_args(&only_flags), "--dry-run --bump");
    }

    #[test]
    fn truncate_words_breaks_at_word_boundary_with_single_ellipsis() {
        let long = "ship a very long feature description that exceeds the goal column width";
        let out = truncate_words(long, 20);
        assert!(out.ends_with('…'));
        assert_eq!(out.matches('…').count(), 1);
        assert!(out.chars().count() <= 20);
        assert!(long.starts_with(out.trim_end_matches('…')));
    }

    #[test]
    fn compact_row_aligns_with_table_header_and_uses_basename() {
        let now = Utc::now().to_rfc3339();
        let job = QueueJob {
            id: 7,
            repo_path: "/tmp/some/nested/repo-a".into(),
            args_json: r#"["--dry-run", "--profile", "agy", "ship it"]"#.into(),
            status: "pending".into(),
            log_path: None,
            run_id: None,
            created_at: now,
            started_at: None,
            finished_at: None,
            last_error: None,
            retried_from_job_id: None,
            label: None,
            depends_on_json: None,
        };
        let header = String::from_utf8(strip_ansi(queue_table_header().as_bytes())).unwrap();
        let row = String::from_utf8(strip_ansi(format_queue_job_compact(&job).as_bytes())).unwrap();
        assert_eq!(header.find("STATUS"), row.find("pending"));
        assert_eq!(header.find("REPO"), row.find("repo-a"));
        assert_eq!(header.find("GOAL"), row.find("ship it"));
        let age_col = header.find("AGE").unwrap();
        assert!(row.len() > age_col);
        assert!(row[age_col..].trim().ends_with('s'));
        assert!(!row.contains("/tmp/some/nested"));
    }

    #[test]
    fn format_summary_uses_global_counts() {
        let counts = vec![("done".to_string(), 3), ("pending".to_string(), 1)];
        let summary = format_summary(&counts);
        assert_eq!(
            String::from_utf8(strip_ansi(summary.as_bytes())).unwrap(),
            "Summary: pending=1 running=0 failed=0 interrupted=0 done=3 cancelled=0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn claimed_job_adopts_log_and_respects_cancellation() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let logs_dir = dir.path().join("queue-logs");
        fs::create_dir_all(&logs_dir).unwrap();

        let first = enqueue_in_store_default(
            &store,
            &repo,
            &["-c".into(), "echo claimed-$FLOW_QUEUE_JOB_ID".into()],
        )
        .unwrap();
        let claimed = store
            .claim_next_pending_job(&HashSet::new())
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, first);
        assert_eq!(claimed.status, "running");
        assert!(claimed.started_at.is_some());
        assert!(claimed.log_path.is_none());

        assert!(
            execute_claimed_job(&store, &logs_dir, Path::new("/bin/sh"), &claimed, true, 0,)
                .unwrap()
        );
        let done = store.get_queue_job(first).unwrap().unwrap();
        assert_eq!(done.status, "done");
        let expected_log = logs_dir.join(format!("{first}.log"));
        assert_eq!(
            done.log_path.as_deref(),
            Some(expected_log.to_str().unwrap())
        );
        assert!(fs::read_to_string(expected_log)
            .unwrap()
            .contains(&format!("claimed-{first}")));

        let second =
            enqueue_in_store_default(&store, &repo, &["-c".into(), "echo late".into()]).unwrap();
        let claimed_second = store
            .claim_next_pending_job(&HashSet::new())
            .unwrap()
            .unwrap();
        assert_eq!(claimed_second.id, second);
        assert!(store.cancel_running_execution(second).unwrap());
        assert!(!execute_claimed_job(
            &store,
            &logs_dir,
            Path::new("/bin/sh"),
            &claimed_second,
            true,
            0,
        )
        .unwrap());
        assert_eq!(
            store.get_queue_job(second).unwrap().unwrap().status,
            "cancelled"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_queue_parallel_two_repos_overlap() {
        let (dir, store) = open_test_store();
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let start_a = dir.path().join("start-a");
        let start_b = dir.path().join("start-b");
        let done_a = dir.path().join("done-a");
        let done_b = dir.path().join("done-b");

        let script_a = format!(
            "echo a > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; echo done > '{}'",
            start_a.display(),
            start_b.display(),
            done_a.display()
        );
        let script_b = format!(
            "echo b > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; echo done > '{}'",
            start_b.display(),
            start_a.display(),
            done_b.display()
        );
        let id_a = enqueue_in_store_default(&store, &repo_a, &["-c".into(), script_a]).unwrap();
        let id_b = enqueue_in_store_default(&store, &repo_b, &["-c".into(), script_b]).unwrap();

        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            false,
            true,
            0,
            2,
        )
        .unwrap();

        for id in [id_a, id_b] {
            let job = store.get_queue_job(id).unwrap().unwrap();
            assert_eq!(job.status, "done", "unexpected error: {:?}", job.last_error);
        }
        assert!(done_a.exists());
        assert!(done_b.exists());
    }

    #[cfg(unix)]
    #[test]
    fn run_queue_parallel_never_overlaps_same_repo() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let start_first = dir.path().join("start-first");
        let start_second = dir.path().join("start-second");
        let done_first = dir.path().join("done-first");
        let done_second = dir.path().join("done-second");

        let script_first = format!(
            "echo first > '{}'; i=0; while [ $i -lt 10 ]; do [ -f '{}' ] && exit 9; sleep 0.05; i=$((i+1)); done; echo done > '{}'",
            start_first.display(),
            start_second.display(),
            done_first.display()
        );
        let script_second = format!(
            "echo second > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; echo done > '{}'",
            start_second.display(),
            done_first.display(),
            done_second.display()
        );
        let first = enqueue_in_store_default(&store, &repo, &["-c".into(), script_first]).unwrap();
        let second =
            enqueue_in_store_default(&store, &repo, &["-c".into(), script_second]).unwrap();

        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            false,
            true,
            0,
            2,
        )
        .unwrap();

        assert_eq!(store.get_queue_job(first).unwrap().unwrap().status, "done");
        assert_eq!(store.get_queue_job(second).unwrap().unwrap().status, "done");
        assert!(done_first.exists());
        assert!(done_second.exists());
    }

    #[cfg(unix)]
    #[test]
    fn run_queue_parallel_one_slot_preserves_sequential_stop_on_fail() {
        let (dir, store) = open_test_store();
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let order = dir.path().join("order");

        let j1 = enqueue_in_store_default(
            &store,
            &repo_a,
            &[
                "-c".into(),
                format!("echo one >> '{}'; exit 3", order.display()),
            ],
        )
        .unwrap();
        let j2 = enqueue_in_store_default(
            &store,
            &repo_a,
            &["-c".into(), format!("echo two >> '{}'", order.display())],
        )
        .unwrap();
        let j3 = enqueue_in_store_default(
            &store,
            &repo_b,
            &["-c".into(), format!("echo three >> '{}'", order.display())],
        )
        .unwrap();

        run_queue_with_exe_options(
            &store,
            dir.path(),
            Path::new("/bin/sh"),
            false,
            true,
            true,
            0,
            1,
        )
        .unwrap();

        assert_eq!(store.get_queue_job(j1).unwrap().unwrap().status, "failed");
        assert_eq!(store.get_queue_job(j2).unwrap().unwrap().status, "pending");
        assert_eq!(store.get_queue_job(j3).unwrap().unwrap().status, "done");
        assert_eq!(fs::read_to_string(order).unwrap(), "one\nthree\n");
    }

    #[test]
    fn in_flight_repo_guard_releases_repo_on_panic() {
        let state = Arc::new(Mutex::new(SlotState::default()));
        state
            .lock()
            .unwrap()
            .in_flight_repos
            .insert("/tmp/repo-x".into());

        let state_clone = state.clone();
        let res = std::panic::catch_unwind(move || {
            let _guard = InFlightRepoGuard {
                state: state_clone,
                repo_path: "/tmp/repo-x".into(),
            };
            panic!("simulated slot panic");
        });
        assert!(res.is_err());
        assert!(!state
            .lock()
            .unwrap()
            .in_flight_repos
            .contains("/tmp/repo-x"));
    }

    #[test]
    fn drain_finished_slot_tasks_preserves_running_tasks_on_error() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let failed = tokio::spawn(async { Err(FlowError::Runner("boom".into())) });
            let pending = tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(true)
            });
            // Let the failing task complete before draining.
            while !failed.is_finished() {
                tokio::task::yield_now().await;
            }
            let mut handles = vec![failed, pending];
            let mut first_error = None;
            drain_finished_slot_tasks(&mut handles, &mut first_error).await;

            assert!(first_error.is_some());
            assert_eq!(handles.len(), 1, "running task must remain tracked");
            for h in handles {
                assert!(await_slot_task(h).await.is_ok());
            }
        });
    }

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
    fn enqueue_options_stores_label_and_sorted_dependencies() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let j1 = enqueue_in_store_default(&store, &repo, &["history".into()]).unwrap();
        let j2 = enqueue_in_store_default(&store, &repo, &["history".into()]).unwrap();

        let id = enqueue_in_store_with_options(
            &store,
            &repo,
            &["--dry-run".into(), "goal".into()],
            &opts(Some("ship"), Some(&format!("{j2},{j1},{j2}"))),
        )
        .unwrap();
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(job.label.as_deref(), Some("ship"));
        assert_eq!(
            job.depends_on_json.as_deref(),
            Some(format!("[{j1},{j2}]").as_str())
        );
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&job.args_json).unwrap(),
            vec!["--dry-run", "goal", "--bump", "auto"]
        );
    }

    #[test]
    fn enqueue_options_resolves_known_after_labels() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let base = enqueue_in_store_with_options(
            &store,
            &repo,
            &["history".into()],
            &opts(Some("base"), None),
        )
        .unwrap();
        let id = enqueue_in_store_with_options(
            &store,
            &repo,
            &["history".into()],
            &opts(None, Some("base")),
        )
        .unwrap();
        assert_eq!(
            store
                .get_queue_job(id)
                .unwrap()
                .unwrap()
                .depends_on_json
                .as_deref(),
            Some(format!("[{base}]").as_str())
        );
    }

    #[test]
    fn enqueue_options_rejects_invalid_labels_and_dependencies() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let args = ["history".to_string()];

        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(Some("  "), None)).is_err()
        );
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(Some("42"), None)).is_err()
        );
        assert!(enqueue_in_store_with_options(
            &store,
            &repo,
            &args,
            &opts(Some("base"), Some("base"))
        )
        .is_err());
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, Some("unknown")))
                .is_err()
        );
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, Some("9999"))).is_err()
        );
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, Some("0"))).is_err()
        );
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, Some("-1"))).is_err()
        );
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, Some("1,,2"))).is_err()
        );

        let base =
            enqueue_in_store_with_options(&store, &repo, &args, &opts(Some("base"), None)).unwrap();
        assert!(
            enqueue_in_store_with_options(&store, &repo, &args, &opts(Some("base"), None)).is_err()
        );

        let failed =
            enqueue_in_store_with_options(&store, &repo, &args, &opts(None, None)).unwrap();
        store.mark_queue_job_running(failed, "failed.log").unwrap();
        store
            .finish_queue_job(failed, "failed", Some("boom"))
            .unwrap();
        let err = enqueue_in_store_with_options(
            &store,
            &repo,
            &args,
            &opts(None, Some(&format!("{base},{failed}"))),
        )
        .unwrap_err();
        assert!(err.to_string().contains("did not complete (failed)"));

        let cancelled = enqueue_in_store_default(&store, &repo, &args).unwrap();
        store.cancel_queue_job(cancelled).unwrap();
        assert!(enqueue_in_store_with_options(
            &store,
            &repo,
            &args,
            &opts(None, Some(&cancelled.to_string()))
        )
        .is_err());
    }

    #[test]
    fn retry_preserves_dependencies_and_label_only_when_unique() {
        let (dir, store) = open_test_store();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let dep = enqueue_in_store_default(&store, &repo, &["history".into()]).unwrap();
        let failed = enqueue_in_store_with_options(
            &store,
            &repo,
            &["--dry-run".into(), "goal".into()],
            &opts(Some("build"), Some(&dep.to_string())),
        )
        .unwrap();
        store.mark_queue_job_running(failed, "f.log").unwrap();
        store
            .finish_queue_job(failed, "failed", Some("boom"))
            .unwrap();

        let retry_id = retry_in_store(&store, failed).unwrap();
        let retried = store.get_queue_job(retry_id).unwrap().unwrap();
        assert_eq!(retried.retried_from_job_id, Some(failed));
        assert_eq!(retried.label.as_deref(), Some("build"));
        assert_eq!(
            retried.depends_on_json.as_deref(),
            Some(format!("[{dep}]").as_str())
        );

        assert!(store.delete_queue_job(retry_id).unwrap());
        let _active = enqueue_in_store_with_options(
            &store,
            &repo,
            &["history".into()],
            &opts(Some("build"), None),
        )
        .unwrap();
        let retry_again = retry_in_store(&store, failed).unwrap();
        let retried_again = store.get_queue_job(retry_again).unwrap().unwrap();
        assert_eq!(retried_again.label, None);
        assert_eq!(
            retried_again.depends_on_json.as_deref(),
            Some(format!("[{dep}]").as_str())
        );
    }

    #[test]
    fn format_queue_job_renders_label_and_after() {
        let job = QueueJob {
            id: 9,
            repo_path: "/tmp/demo".into(),
            args_json: r#"["complete","--dry-run"]"#.into(),
            status: "pending".into(),
            log_path: None,
            run_id: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            started_at: None,
            finished_at: None,
            last_error: None,
            retried_from_job_id: None,
            label: Some("build".into()),
            depends_on_json: Some("[1,2]".into()),
        };
        let line = format_queue_job(&job);
        assert!(line.contains("label=build"));
        assert!(line.contains("after=1,2"));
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
