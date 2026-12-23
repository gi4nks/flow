use std::fs;

use flow::cli::execute_workflow;
use flow::config::{Config, ProjectConfig, ResolvedConfig};
use flow::engine::{WorkflowMode, WorkflowOptions};
use flow::store::RunStore;
use tempfile::tempdir;

async fn assert_recorded_max_turns(
    max_steps: usize,
    max_turns_per_step: Option<usize>,
    expected: i64,
) {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");

    let plan = "## Goal\nRun params test\n\n- [ ] **T1**: Test task\n";
    fs::write(repo.join("PLAN.md"), plan).expect("write plan");

    let db_path = dir.path().join("runs.db");

    let mut global = Config::default();
    global.state.db_path = db_path.to_str().expect("db path").into();

    let provider = global.providers.get_mut("local").expect("local provider");
    provider.api_key_env = None;
    provider.base_url = "http://127.0.0.1:1/v1".into();

    let mut profile = global.profiles["local-fast"].clone();
    profile.max_steps = max_steps;

    let resolved = ResolvedConfig {
        global,
        project: ProjectConfig {
            max_turns_per_step,
            ..ProjectConfig::default()
        },
        active_workflow_name: None,
        active_workflow: None,
        active_profile_name: "local-fast".into(),
        active_profile: profile,
        project_name: "run-params-test".into(),
    };

    let opts = WorkflowOptions {
        mode: WorkflowMode::DryRun,
        goal: None,
        plan_only: false,
        yes: false,
        run_complete: false,
        max_steps,
        repo_dir: repo.clone(),
        timeout_sec: 5,
        time_budget_sec: None,
        token_budget: None,
    };

    execute_workflow(opts, &resolved).await.expect("dry run");

    let store = RunStore::open(&db_path).expect("open store");
    let runs = store.list_runs(10).expect("list runs");

    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "completed");
    assert_eq!(runs[0].mode, "dry_run");

    let params = store
        .get_run_params(&runs[0].id)
        .expect("read params")
        .expect("run params");

    assert_eq!(
        fs::read_to_string(repo.join("PLAN.md")).expect("read plan"),
        plan
    );

    assert_eq!(
        params.max_turns,
        Some(expected),
        "max_steps={max_steps}, max_turns_per_step={max_turns_per_step:?}"
    );
}

#[tokio::test]
async fn records_default_max_turns() {
    assert_recorded_max_turns(4, None, 25).await;
}

#[tokio::test]
async fn records_configured_max_turns_below_default() {
    assert_recorded_max_turns(3, Some(7), 7).await;
}

#[tokio::test]
async fn records_configured_max_turns_above_default() {
    assert_recorded_max_turns(5, Some(40), 40).await;
}

#[tokio::test]
async fn records_clamped_max_turns() {
    assert_recorded_max_turns(6, Some(150), 100).await;
}

#[tokio::test]
async fn records_explicit_zero_max_turns() {
    assert_recorded_max_turns(8, Some(0), 0).await;
}
