use std::fs;
use std::path::PathBuf;

use flow::cli::queue::FLOW_QUEUE_JOB_ID_ENV;
use flow::config::{CompleteConfig, ProjectConfig};
use flow::integrations::deploy::{execute_complete_pipeline_with_cache, record_spec_artifact};
use flow::integrations::version::BumpRequest;
use flow::store::RunStore;
use tempfile::TempDir;

/// Serializes tests that mutate process-wide environment variables.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard {
    previous_job_id: Option<String>,
    previous_config: Option<String>,
}

impl EnvGuard {
    fn new() -> Self {
        Self {
            previous_job_id: std::env::var(FLOW_QUEUE_JOB_ID_ENV).ok(),
            previous_config: std::env::var("FLOW_CONFIG").ok(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore_env(FLOW_QUEUE_JOB_ID_ENV, self.previous_job_id.as_deref());
        restore_env("FLOW_CONFIG", self.previous_config.as_deref());
    }
}

fn restore_env(key: &str, value: Option<&str>) {
    match value {
        Some(v) => std::env::set_var(key, v),
        None => std::env::remove_var(key),
    }
}

struct TestEnv {
    _dir: TempDir,
    db_path: PathBuf,
    repo: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state").join("runs.db");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        Self {
            _dir: dir,
            db_path,
            repo,
        }
    }

    fn store(&self) -> RunStore {
        RunStore::open(&self.db_path).unwrap()
    }
}

#[test]
fn record_spec_artifact_records_relative_pointer_with_no_sha() {
    let _guard = ENV_LOCK.blocking_lock();
    let _env = EnvGuard::new();
    std::env::remove_var(FLOW_QUEUE_JOB_ID_ENV);

    let test = TestEnv::new();
    let store = test.store();
    let run = store
        .create_run(
            "app",
            &test.repo.display().to_string(),
            None,
            "complete",
            "running",
        )
        .unwrap();
    let spec = test.repo.join("docs/specs/2026-12-26-01-test.md");

    record_spec_artifact(&store, &test.repo, &spec).unwrap();

    let artifacts = store.list_artifacts(&run.id).unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].kind, "spec");
    assert_eq!(artifacts[0].url_or_path, "docs/specs/2026-12-26-01-test.md");
    assert_eq!(artifacts[0].sha256, None);
    assert_eq!(artifacts[0].run_id, run.id);
}

#[test]
fn record_spec_artifact_prefers_flow_queue_job_id() {
    let _guard = ENV_LOCK.blocking_lock();
    let _env = EnvGuard::new();

    let test = TestEnv::new();
    let store = test.store();
    let latest = store
        .create_run(
            "app",
            &test.repo.display().to_string(),
            None,
            "complete",
            "running",
        )
        .unwrap();
    let queued = store
        .create_run(
            "app",
            &test.repo.display().to_string(),
            None,
            "complete",
            "running",
        )
        .unwrap();
    let job_id = store
        .enqueue_job(&test.repo.display().to_string(), "[]")
        .unwrap();
    store.link_queue_job_run(job_id, &queued.id).unwrap();
    std::env::set_var(FLOW_QUEUE_JOB_ID_ENV, job_id.to_string());

    let spec = test.repo.join("docs/specs/2026-12-26-01-queued.md");
    record_spec_artifact(&store, &test.repo, &spec).unwrap();

    let queued_artifacts = store.list_artifacts(&queued.id).unwrap();
    assert_eq!(queued_artifacts.len(), 1);
    assert_eq!(queued_artifacts[0].kind, "spec");
    assert_eq!(
        queued_artifacts[0].url_or_path,
        "docs/specs/2026-12-26-01-queued.md"
    );
    assert_eq!(queued_artifacts[0].sha256, None);
    assert!(store.list_artifacts(&latest.id).unwrap().is_empty());
}

#[test]
fn record_spec_artifact_does_not_duplicate_on_second_call() {
    let _guard = ENV_LOCK.blocking_lock();
    let _env = EnvGuard::new();
    std::env::remove_var(FLOW_QUEUE_JOB_ID_ENV);

    let test = TestEnv::new();
    let store = test.store();
    let run = store
        .create_run(
            "app",
            &test.repo.display().to_string(),
            None,
            "complete",
            "running",
        )
        .unwrap();
    let spec = test.repo.join("docs/specs/2026-12-26-01-repeat.md");

    record_spec_artifact(&store, &test.repo, &spec).unwrap();
    record_spec_artifact(&store, &test.repo, &spec).unwrap();

    let artifacts = store.list_artifacts(&run.id).unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(
        artifacts[0].url_or_path,
        "docs/specs/2026-12-26-01-repeat.md"
    );
}

#[test]
fn record_spec_artifact_skips_when_no_run_exists() {
    let _guard = ENV_LOCK.blocking_lock();
    let _env = EnvGuard::new();
    std::env::remove_var(FLOW_QUEUE_JOB_ID_ENV);

    let test = TestEnv::new();
    let store = test.store();
    let spec = test.repo.join("docs/specs/2026-12-26-01-orphan.md");

    record_spec_artifact(&store, &test.repo, &spec).unwrap();
    assert!(store
        .latest_run_for_repo(&test.repo.display().to_string())
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn complete_archive_step_records_spec_pointer() {
    let _guard = ENV_LOCK.lock().await;
    let _env = EnvGuard::new();
    std::env::remove_var(FLOW_QUEUE_JOB_ID_ENV);

    let test = TestEnv::new();
    fs::write(test.repo.join("PLAN.md"), "# Goal\n\nSpec pointer test\n").unwrap();
    let config_path = test._dir.path().join("config.toml");
    fs::write(
        &config_path,
        format!("[state]\ndb_path = \"{}\"\n", test.db_path.display()),
    )
    .unwrap();
    std::env::set_var("FLOW_CONFIG", &config_path);

    let store = test.store();
    let run = store
        .create_run(
            "app",
            &test.repo.display().to_string(),
            None,
            "complete",
            "running",
        )
        .unwrap();

    let project = ProjectConfig {
        complete: CompleteConfig {
            steps: vec!["archive".to_string()],
        },
        ..Default::default()
    };
    execute_complete_pipeline_with_cache(
        &test.repo,
        &project,
        false,
        Some(BumpRequest::Skip),
        None,
        true,
        None,
        None,
    )
    .await
    .unwrap();

    let artifacts = store.list_artifacts(&run.id).unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].kind, "spec");
    assert_eq!(artifacts[0].sha256, None);
    assert!(
        artifacts[0].url_or_path.starts_with("docs/specs/"),
        "unexpected spec path: {}",
        artifacts[0].url_or_path
    );
    assert!(test.repo.join(&artifacts[0].url_or_path).is_file());
}
