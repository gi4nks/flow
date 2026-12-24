use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flow::cli::queue::QueueLock;
use flow::store::RunStore;
use tempfile::TempDir;

struct TestEnv {
    _dir: TempDir,
    state_dir: PathBuf,
    db_path: PathBuf,
    config_path: PathBuf,
    home_dir: PathBuf,
    repo_a: PathBuf,
    repo_b: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let state_dir = dir.path().join("state");
        let db_path = state_dir.join("runs.db");
        let config_dir = dir.path().join("config");
        let config_path = config_dir.join("config.toml");
        let home_dir = dir.path().join("home");
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");

        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let cfg = format!(
            "[state]\ndb_path = \"{}\"\n",
            db_path.display().to_string().replace('\\', "\\\\")
        );
        fs::write(&config_path, cfg).unwrap();

        Self {
            _dir: dir,
            state_dir,
            db_path,
            config_path,
            home_dir,
            repo_a,
            repo_b,
        }
    }

    fn flow(&self, cwd: &Path, args: &[&str]) -> Output {
        self.flow_with_env(cwd, args, &[])
    }

    fn flow_with_env(&self, cwd: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_flow"));
        cmd.current_dir(cwd)
            .env("FLOW_CONFIG", &self.config_path)
            .env("HOME", &self.home_dir)
            .env("XDG_CONFIG_HOME", self.config_path.parent().unwrap())
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("FORCE_COLOR");
        for (key, value) in extra {
            cmd.env(key, value);
        }
        cmd.args(args)
            .output()
            .expect("failed to execute flow binary")
    }

    fn enqueue(&self, cwd: &Path, trailing: &[&str]) -> i64 {
        let mut args = vec!["enqueue", "--"];
        args.extend_from_slice(trailing);
        let out = self.flow(cwd, &args);
        assert!(
            out.status.success(),
            "enqueue failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<i64>()
            .expect("enqueue did not print numeric job id")
    }

    fn open_store(&self) -> RunStore {
        RunStore::open(&self.db_path).unwrap()
    }
}

#[test]
fn enqueue_preserves_raw_args_and_queue_lists_jobs() {
    let env = TestEnv::new();

    let id1 = env.enqueue(
        &env.repo_a,
        &["--dry-run", "--max-steps", "3", "--profile", "agy", "ship"],
    );
    assert_eq!(id1, 1);

    let store = env.open_store();
    let job = store.get_queue_job(id1).unwrap().unwrap();
    assert_eq!(job.status, "pending");
    assert_eq!(
        job.repo_path,
        fs::canonicalize(&env.repo_a).unwrap().display().to_string()
    );
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&job.args_json).unwrap(),
        vec!["--dry-run", "--max-steps", "3", "--profile", "agy", "ship"]
    );

    let list_out = env.flow(&env.repo_a, &["queue"]);
    assert!(list_out.status.success());
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(stdout.contains("#1 [pending]"));
    assert!(stdout.contains("--dry-run --max-steps 3 --profile agy ship"));

    let empty_out = env.flow(&env.repo_a, &["enqueue", "--"]);
    assert!(!empty_out.status.success());
}

#[test]
fn queue_cancel_marks_pending_and_rejects_invalid_cancels() {
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["history"]);

    let cancel_out = env.flow(&env.repo_a, &["queue", "cancel", &id.to_string()]);
    assert!(
        cancel_out.status.success(),
        "cancel failed: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );

    let store = env.open_store();
    assert_eq!(
        store.get_queue_job(id).unwrap().unwrap().status,
        "cancelled"
    );

    let list_out = env.flow(&env.repo_a, &["queue"]);
    assert!(String::from_utf8_lossy(&list_out.stdout).contains(&format!("#{id} [cancelled]")));

    let repeat = env.flow(&env.repo_a, &["queue", "cancel", &id.to_string()]);
    assert!(!repeat.status.success());

    let missing = env.flow(&env.repo_a, &["queue", "cancel", "99999"]);
    assert!(!missing.status.success());
}

#[test]
fn queue_run_executes_fifo_and_writes_logs() {
    let env = TestEnv::new();
    let plan_a = "PLAN.md";
    fs::write(env.repo_a.join(plan_a), "- [ ] task-alpha\n").unwrap();
    fs::write(env.repo_b.join(plan_a), "- [ ] task-beta\n").unwrap();

    let id1 = env.enqueue(&env.repo_a, &["--dry-run"]);
    let id2 = env.enqueue(&env.repo_b, &["--dry-run"]);
    assert!(id1 < id2);

    let run_out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        run_out.status.success(),
        "queue run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    let store = env.open_store();
    let j1 = store.get_queue_job(id1).unwrap().unwrap();
    let j2 = store.get_queue_job(id2).unwrap().unwrap();
    assert_eq!(j1.status, "done");
    assert_eq!(j2.status, "done");
    assert!(j1.started_at.as_deref() <= j2.started_at.as_deref());

    let log1 = fs::read_to_string(j1.log_path.unwrap()).unwrap();
    let log2 = fs::read_to_string(j2.log_path.unwrap()).unwrap();
    assert!(log1.contains("task-alpha"), "log1 was: {log1}");
    assert!(log2.contains("task-beta"), "log2 was: {log2}");
}

#[test]
fn queue_run_recovers_stale_running_jobs_to_interrupted() {
    let env = TestEnv::new();
    let stale_id = env.enqueue(&env.repo_a, &["history"]);
    let fresh_id = env.enqueue(&env.repo_a, &["history"]);

    let store = env.open_store();
    assert!(store
        .mark_queue_job_running(stale_id, "/tmp/stale.log")
        .unwrap());

    let run_out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        run_out.status.success(),
        "queue run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(stdout.contains("Recovered 1 stale running queue job(s) as interrupted."));

    assert_eq!(
        store.get_queue_job(stale_id).unwrap().unwrap().status,
        "interrupted"
    );
    assert_eq!(
        store.get_queue_job(fresh_id).unwrap().unwrap().status,
        "done"
    );
}

#[test]
fn queue_run_respects_flock_contention() {
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["history"]);

    let lock_path = env.state_dir.join("queue.lock");
    let guard = QueueLock::try_acquire(&lock_path).unwrap();

    let blocked = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(!blocked.status.success());
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        stderr.contains("lock already held"),
        "unexpected stderr: {stderr}"
    );

    let store = env.open_store();
    assert_eq!(store.get_queue_job(id).unwrap().unwrap().status, "pending");

    drop(guard);

    let ok = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        ok.status.success(),
        "queue run after unlock failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(store.get_queue_job(id).unwrap().unwrap().status, "done");
}

#[test]
fn queue_run_stop_on_fail_is_scoped_per_repo() {
    let env = TestEnv::new();

    // Job 1 on repo A fails fast without touching network/LLM.
    let fail_a = env.enqueue(&env.repo_a, &["queue", "cancel", "99999"]);
    // Job 2 on repo A should remain pending because repo A already failed.
    let skipped_a = env.enqueue(&env.repo_a, &["history"]);
    // Job 3 on repo B should still execute and succeed.
    let ok_b = env.enqueue(&env.repo_b, &["history"]);

    let run_out = env.flow(&env.repo_a, &["queue", "run", "--stop-on-fail"]);
    assert!(
        run_out.status.success(),
        "queue run --stop-on-fail failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    let store = env.open_store();
    let j_fail = store.get_queue_job(fail_a).unwrap().unwrap();
    assert_eq!(j_fail.status, "failed");
    assert!(j_fail
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("exit status"));

    let j_skipped = store.get_queue_job(skipped_a).unwrap().unwrap();
    assert_eq!(j_skipped.status, "pending");

    let j_ok = store.get_queue_job(ok_b).unwrap().unwrap();
    assert_eq!(j_ok.status, "done");
}

#[test]
fn queue_run_prints_status_lines_and_mirrors_dry_run_stdout() {
    let env = TestEnv::new();
    fs::write(env.repo_a.join("PLAN.md"), "- [ ] task-live\n").unwrap();

    let id = env.enqueue(&env.repo_a, &["--dry-run"]);
    let out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        out.status.success(),
        "queue run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "[queue #{id}] {} — --dry-run",
            fs::canonicalize(&env.repo_a).unwrap().display()
        )),
        "unexpected stdout: {stdout}"
    );
    assert!(stdout.contains("Dry run: 1 unchecked task(s) in PLAN.md"));
    assert!(stdout.contains("task-live"));
    assert!(stdout.contains(&format!("[queue #{id}] done")));

    let job = env.open_store().get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "done");
    let log = fs::read_to_string(job.log_path.unwrap()).unwrap();
    assert!(log.contains("Dry run: 1 unchecked task(s) in PLAN.md"));
    assert!(log.contains("task-live"));
    assert!(!log.contains(&format!("[queue #{id}]")));
}

#[test]
fn queue_run_clicolor_force_preserves_ansi_in_parent_and_clean_log() {
    let env = TestEnv::new();
    fs::write(env.repo_a.join("PLAN.md"), "- [ ] task-color\n").unwrap();

    let stdout_id = env.enqueue(&env.repo_a, &["--dry-run"]);
    let stderr_id = env.enqueue(&env.repo_a, &["context", "check"]);

    let out = env.flow_with_env(&env.repo_a, &["queue", "run"], &[("CLICOLOR_FORCE", "1")]);
    assert!(out.status.success());

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("\x1b[1;35mNext:\x1b[0m"),
        "missing ANSI in parent stdout: {stdout}"
    );
    assert!(stdout.contains("task-color"));
    assert!(
        stderr.contains("\x1b[33mwarn: "),
        "missing ANSI in parent stderr: {stderr}"
    );
    assert!(stderr.contains("CONTEXT.md"));

    let store = env.open_store();
    let stdout_log = fs::read_to_string(
        store
            .get_queue_job(stdout_id)
            .unwrap()
            .unwrap()
            .log_path
            .unwrap(),
    )
    .unwrap();
    assert!(
        stdout_log.contains("Next:   [ ] task-color"),
        "unexpected stdout log: {stdout_log}"
    );
    assert!(!stdout_log.contains('\x1b'));

    let stderr_log = fs::read_to_string(
        store
            .get_queue_job(stderr_id)
            .unwrap()
            .unwrap()
            .log_path
            .unwrap(),
    )
    .unwrap();
    assert!(stderr_log.contains("warn: "));
    assert!(stderr_log.contains("CONTEXT.md"));
    assert!(!stderr_log.contains('\x1b'));
}

#[test]
fn queue_run_mirrors_stderr_to_parent_and_log() {
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["context", "check"]);

    let out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        out.status.success(),
        "queue run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warn: `CONTEXT.md` not found"),
        "missing stderr mirror: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("[queue #{id}] done")),
        "unexpected stdout: {stdout}"
    );

    let job = env.open_store().get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "done");
    let log = fs::read_to_string(job.log_path.unwrap()).unwrap();
    assert!(log.contains("warn: `CONTEXT.md` not found"));
}

#[test]
fn queue_run_quiet_suppresses_terminal_output_but_writes_log() {
    let env = TestEnv::new();
    fs::write(env.repo_a.join("PLAN.md"), "- [ ] task-quiet\n").unwrap();

    let id = env.enqueue(&env.repo_a, &["--dry-run"]);
    let out = env.flow(&env.repo_a, &["queue", "run", "--quiet"]);
    assert!(
        out.status.success(),
        "queue run --quiet failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(&format!("[queue #{id}]")), "{stdout}");
    assert!(!stdout.contains("Dry run:"), "{stdout}");
    assert!(!stdout.contains("task-quiet"), "{stdout}");
    assert!(!stderr.contains("task-quiet"), "{stderr}");

    let job = env.open_store().get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "done");
    let log = fs::read_to_string(job.log_path.unwrap()).unwrap();
    assert!(log.contains("Dry run: 1 unchecked task(s) in PLAN.md"));
    assert!(log.contains("task-quiet"));
}
