use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flow::cli::queue::QueueLock;
use flow::store::RunStore;
use tempfile::TempDir;

/// Serializes tests that touch the process-wide queue shutdown flag.
static SHUTDOWN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        self.enqueue_with_options(cwd, None, None, trailing)
    }

    fn enqueue_with_options(
        &self,
        cwd: &Path,
        label: Option<&str>,
        after: Option<&str>,
        trailing: &[&str],
    ) -> i64 {
        let mut args = vec!["enqueue"];
        if let Some(label) = label {
            args.push("--label");
            args.push(label);
        }
        if let Some(after) = after {
            args.push("--after");
            args.push(after);
        }
        args.push("--");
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
        vec![
            "--dry-run",
            "--max-steps",
            "3",
            "--profile",
            "agy",
            "ship",
            "--bump",
            "auto"
        ]
    );

    let list_out = env.flow(&env.repo_a, &["queue"]);
    assert!(list_out.status.success());
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        stdout.contains(" ID   STATUS    REPO        GOAL"),
        "missing column header: {stdout}"
    );
    assert!(stdout.contains("#1"), "missing id: {stdout}");
    assert!(stdout.contains("pending"), "missing status: {stdout}");
    assert!(stdout.contains("repo-a"), "missing repo basename: {stdout}");
    assert!(stdout.contains("ship"), "goal was not extracted: {stdout}");
    assert!(
        !stdout.contains(&fs::canonicalize(&env.repo_a).unwrap().display().to_string()),
        "full repo path leaked into compact row: {stdout}"
    );
    assert!(
        stdout.contains("Summary: pending=1 running=0 failed=0 interrupted=0 done=0 cancelled=0"),
        "unexpected summary: {stdout}"
    );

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
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(stdout.contains(&format!("#{id}")), "missing id: {stdout}");
    assert!(stdout.contains("cancelled"), "missing status: {stdout}");
    assert!(
        stdout.contains("cancelled=1"),
        "unexpected summary: {stdout}"
    );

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
fn enqueue_writes_banner_to_stderr_and_stdout_is_numeric_id() {
    let env = TestEnv::new();

    let out = env.flow(&env.repo_a, &["enqueue", "--", "history"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // stdout must stay machine-readable: only the numeric job id.
    assert!(
        stdout.trim().parse::<i64>().is_ok(),
        "stdout is not a bare job id: {stdout:?}"
    );
    assert!(
        !stdout.contains("flow v"),
        "banner leaked into stdout: {stdout:?}"
    );
    // The startup banner belongs on stderr for enqueue.
    assert!(
        stderr.contains("flow v") && stderr.contains("queue"),
        "banner missing from stderr: {stderr:?}"
    );
}

#[test]
fn queue_list_cancel_and_remove_write_banner_to_stdout() {
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["history"]);

    let list = env.flow(&env.repo_a, &["queue"]);
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("flow v") && list_out.contains("queue"),
        "banner missing from list stdout: {list_out:?}"
    );

    let cancel = env.flow(&env.repo_a, &["queue", "cancel", &id.to_string()]);
    assert!(cancel.status.success());
    let cancel_out = String::from_utf8_lossy(&cancel.stdout);
    assert!(
        cancel_out.contains("flow v"),
        "banner missing from cancel stdout: {cancel_out:?}"
    );

    let id2 = env.enqueue(&env.repo_a, &["history"]);
    let remove = env.flow(&env.repo_a, &["queue", "remove", &id2.to_string()]);
    assert!(remove.status.success());
    let remove_out = String::from_utf8_lossy(&remove.stdout);
    assert!(
        remove_out.contains("flow v"),
        "banner missing from remove stdout: {remove_out:?}"
    );
}

#[test]
fn queue_remove_deletes_row_and_log_and_honors_force_and_keep_log() {
    let env = TestEnv::new();
    let store = env.open_store();

    // Done job with a log file: plain remove deletes the row and the log.
    let id1 = env.enqueue(&env.repo_a, &["history"]);
    let run1 = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(run1.status.success());
    let log1 = store
        .get_queue_job(id1)
        .unwrap()
        .unwrap()
        .log_path
        .expect("log path");
    assert!(Path::new(&log1).exists(), "log file was not created");

    let rm1 = env.flow(&env.repo_a, &["queue", "remove", &id1.to_string()]);
    assert!(
        rm1.status.success(),
        "remove failed: {}",
        String::from_utf8_lossy(&rm1.stderr)
    );
    assert!(store.get_queue_job(id1).unwrap().is_none());
    assert!(!Path::new(&log1).exists(), "log file was not deleted");

    // --keep-log keeps the log file but still removes the row.
    let id2 = env.enqueue(&env.repo_a, &["history"]);
    let run2 = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(run2.status.success());
    let log2 = store
        .get_queue_job(id2)
        .unwrap()
        .unwrap()
        .log_path
        .expect("log path");
    let rm2 = env.flow(
        &env.repo_a,
        &["queue", "remove", &id2.to_string(), "--keep-log"],
    );
    assert!(rm2.status.success());
    assert!(store.get_queue_job(id2).unwrap().is_none());
    assert!(
        Path::new(&log2).exists(),
        "--keep-log should preserve the log"
    );

    // Running jobs are refused without --force, removed with it.
    let id3 = env.enqueue(&env.repo_a, &["history"]);
    store
        .mark_queue_job_running(id3, "/tmp/flow-test-running.log")
        .unwrap();
    let rm3 = env.flow(&env.repo_a, &["queue", "remove", &id3.to_string()]);
    assert!(!rm3.status.success());
    assert!(
        String::from_utf8_lossy(&rm3.stderr).contains("--force"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&rm3.stderr)
    );
    let rm3f = env.flow(
        &env.repo_a,
        &["queue", "remove", &id3.to_string(), "--force"],
    );
    assert!(rm3f.status.success());
    assert!(store.get_queue_job(id3).unwrap().is_none());

    // Unknown ids fail.
    let missing = env.flow(&env.repo_a, &["queue", "remove", "99999"]);
    assert!(!missing.status.success());
}

#[test]
fn queue_list_supports_status_limit_and_quiet_run() {
    let env = TestEnv::new();
    let id1 = env.enqueue(&env.repo_a, &["history"]);
    let id2 = env.enqueue(&env.repo_b, &["history"]);
    let id3 = env.enqueue(&env.repo_b, &["history"]);

    // Nothing is done yet: --status done matches no jobs.
    let done = env.flow(&env.repo_a, &["queue", "--status", "done"]);
    assert!(done.status.success());
    assert!(String::from_utf8_lossy(&done.stdout).contains("No queued jobs"));

    let run = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(run.status.success());

    // --status done lists all three completed jobs plus the global summary line.
    let done = env.flow(&env.repo_a, &["queue", "--status", "done"]);
    assert!(done.status.success());
    let out = String::from_utf8_lossy(&done.stdout);
    let plain = strip_ansi(&out);
    let lines: Vec<&str> = plain.lines().collect();
    for id in [id1, id2, id3] {
        assert!(row_for_id(&lines, id).contains("done"));
    }
    assert!(
        plain.contains("Summary: pending=0 running=0 failed=0 interrupted=0 done=3 cancelled=0")
    );

    // --limit caps rows (newest first), while the summary counts the whole queue.
    let limited = env.flow(&env.repo_a, &["queue", "--limit", "2"]);
    assert!(limited.status.success());
    let plain = strip_ansi(&String::from_utf8_lossy(&limited.stdout));
    let lines: Vec<&str> = plain.lines().collect();
    assert!(row_for_id(&lines, id3).contains("done"));
    assert!(row_for_id(&lines, id2).contains("done"));
    assert!(!lines.iter().any(|line| line.contains(&format!("#{id1}"))));
    assert!(
        plain.contains("Summary: pending=0 running=0 failed=0 interrupted=0 done=3 cancelled=0")
    );

    // Cancelled jobs are visible via --status cancelled only.
    let id4 = env.enqueue(&env.repo_a, &["history"]);
    let cancel = env.flow(&env.repo_a, &["queue", "cancel", &id4.to_string()]);
    assert!(cancel.status.success());
    let cancelled = env.flow(&env.repo_a, &["queue", "--status", "cancelled"]);
    assert!(cancelled.status.success());
    let plain = strip_ansi(&String::from_utf8_lossy(&cancelled.stdout));
    let lines: Vec<&str> = plain.lines().collect();
    assert!(row_for_id(&lines, id4).contains("cancelled"));
    assert!(!lines.iter().any(|line| line.contains(&format!("#{id1}"))));

    // --quiet suppresses the banner and per-job lines while still executing.
    let id5 = env.enqueue(&env.repo_a, &["history"]);
    let quiet = env.flow(&env.repo_a, &["queue", "run", "--quiet"]);
    assert!(
        quiet.status.success(),
        "quiet run failed: {}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let qout = String::from_utf8_lossy(&quiet.stdout);
    assert!(
        !qout.contains("flow v"),
        "banner leaked with --quiet: {qout:?}"
    );
    assert!(
        !qout.contains("[queue #"),
        "job lines leaked with --quiet: {qout:?}"
    );

    let store = env.open_store();
    assert_eq!(store.get_queue_job(id5).unwrap().unwrap().status, "done");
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
        stdout.contains(&format!("▶ #{id} · repo-a · --dry-run")),
        "unexpected stdout: {stdout}"
    );
    assert!(
        !stdout.contains(&fs::canonicalize(&env.repo_a).unwrap().display().to_string()),
        "full repo path leaked into compact start line: {stdout}"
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
fn queue_run_clicolor_force_preserves_ansi_in_parent_and_log() {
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
        stdout_log.contains("Next:") && stdout_log.contains("task-color"),
        "unexpected stdout log: {stdout_log}"
    );
    assert!(
        stdout_log.contains("\x1b[1;35mNext:\x1b[0m"),
        "missing ANSI in stdout log: {stdout_log}"
    );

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
    assert!(
        stderr_log.contains("\x1b[33mwarn: "),
        "missing ANSI in stderr log: {stderr_log}"
    );
}

#[cfg(unix)]
#[test]
fn queue_run_preserves_raw_ansi_in_log_without_tty_and_honors_no_color() {
    let env = TestEnv::new();

    let colored_id = env.enqueue(&env.repo_a, &["context", "check"]);
    let colored_out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        colored_out.status.success(),
        "queue run failed: {}",
        String::from_utf8_lossy(&colored_out.stderr)
    );
    let colored_job = env.open_store().get_queue_job(colored_id).unwrap().unwrap();
    assert_eq!(colored_job.status, "done");
    let colored_log = fs::read_to_string(colored_job.log_path.unwrap()).unwrap();
    assert!(
        colored_log.contains("\x1b[33mwarn: "),
        "expected ANSI in child log without a TTY: {colored_log:?}"
    );

    let plain_id = env.enqueue(&env.repo_a, &["context", "check"]);
    let plain_out = env.flow_with_env(&env.repo_a, &["queue", "run"], &[("NO_COLOR", "1")]);
    assert!(
        plain_out.status.success(),
        "queue run with NO_COLOR failed: {}",
        String::from_utf8_lossy(&plain_out.stderr)
    );
    let plain_job = env.open_store().get_queue_job(plain_id).unwrap().unwrap();
    assert_eq!(plain_job.status, "done");
    let plain_log = fs::read_to_string(plain_job.log_path.unwrap()).unwrap();
    assert!(
        plain_log.contains("warn: "),
        "expected warn text in NO_COLOR log: {plain_log:?}"
    );
    assert!(
        !plain_log.contains('\x1b'),
        "NO_COLOR leaked ANSI into child log: {plain_log:?}"
    );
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

#[test]
fn execute_job_rejects_stale_snapshot_when_job_was_cancelled() {
    use flow::cli::queue::execute_job;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["history"]);

    let store = env.open_store();
    let snapshot = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(snapshot.status, "pending");

    assert!(store.cancel_queue_job(id).unwrap());

    let logs_dir = env.state_dir.join("queue-logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let ok = execute_job(&store, &logs_dir, Path::new("/bin/sh"), &snapshot, true, 0).unwrap();
    assert!(!ok);

    let job = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "cancelled");
    assert_eq!(job.last_error, None);
}

#[test]
fn tee_stream_single_writer_interleaving_keeps_intact_raw_ansi_lines() {
    use std::io::{self, Read};
    use std::sync::{Arc, Barrier, Mutex};

    use flow::cli::queue::tee_stream;

    struct LineChunkReader {
        data: Vec<u8>,
        pos: usize,
        line_len: usize,
    }

    impl Read for LineChunkReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let remaining = &self.data[self.pos..];
            let n = remaining.len().min(self.line_len).min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    let line_len = "\x1b[1;36mstdout-0000\x1b[0m\n".len();
    assert_eq!(line_len, "\x1b[1;31mstderr-0000\x1b[0m\n".len());

    let mut stdout_payload = Vec::new();
    let mut stderr_payload = Vec::new();
    let mut expected = Vec::new();
    for i in 0..200 {
        stdout_payload.extend_from_slice(format!("\x1b[1;36mstdout-{i:04}\x1b[0m\n").as_bytes());
        stderr_payload.extend_from_slice(format!("\x1b[1;31mstderr-{i:04}\x1b[0m\n").as_bytes());
        expected.push(format!("\x1b[1;36mstdout-{i:04}\x1b[0m"));
        expected.push(format!("\x1b[1;31mstderr-{i:04}\x1b[0m"));
    }

    let log = Arc::new(Mutex::new(Vec::<u8>::new()));
    let barrier = Arc::new(Barrier::new(2));

    let stdout_log = log.clone();
    let stdout_barrier = barrier.clone();
    let stdout_data = stdout_payload.clone();
    let stdout_thread = std::thread::spawn(move || {
        let mut parent = Vec::new();
        stdout_barrier.wait();
        tee_stream(
            LineChunkReader {
                data: stdout_data,
                pos: 0,
                line_len,
            },
            &mut parent,
            &stdout_log,
        )
        .unwrap();
        parent
    });

    let stderr_log = log.clone();
    let stderr_data = stderr_payload.clone();
    let stderr_thread = std::thread::spawn(move || {
        let mut parent = Vec::new();
        barrier.wait();
        tee_stream(
            LineChunkReader {
                data: stderr_data,
                pos: 0,
                line_len,
            },
            &mut parent,
            &stderr_log,
        )
        .unwrap();
        parent
    });

    assert_eq!(stdout_thread.join().unwrap(), stdout_payload);
    assert_eq!(stderr_thread.join().unwrap(), stderr_payload);

    let log_bytes = log.lock().unwrap().clone();
    assert!(log_bytes.contains(&0x1b), "ANSI missing from shared log");
    let log_text = String::from_utf8(log_bytes).unwrap();
    let mut lines: Vec<&str> = log_text.lines().collect();
    lines.sort_unstable();
    expected.sort();
    let expected_refs: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(lines, expected_refs);
    // Independently confirm every recorded line is exactly one raw ANSI line.
    let mut raw_lines: Vec<Vec<u8>> = stdout_payload
        .split(|b| *b == b'\n')
        .chain(stderr_payload.split(|b| *b == b'\n'))
        .filter(|line| !line.is_empty())
        .map(|line| line.to_vec())
        .collect();
    raw_lines.sort();
    let observed: Vec<Vec<u8>> = lines.iter().map(|l| l.as_bytes().to_vec()).collect();
    assert_eq!(observed, raw_lines);
}

#[cfg(unix)]
#[test]
fn job_timeout_kills_sleeping_job_and_marks_it_failed() {
    use std::time::{Duration, Instant};

    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["-c", "sleep 60"]);
    let store = env.open_store();

    let timeout = Duration::from_secs(1);
    let started = Instant::now();
    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        timeout.as_secs(),
        1,
    )
    .unwrap();
    assert!(
        started.elapsed() < timeout + Duration::from_secs(1),
        "timed-out job took too long: {:?}",
        started.elapsed()
    );

    let job = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "failed");
    assert!(
        job.last_error
            .as_deref()
            .unwrap_or("")
            .contains("timed out"),
        "unexpected last_error: {:?}",
        job.last_error
    );
}

#[cfg(unix)]
#[test]
fn watch_shutdown_finishes_inflight_job_and_leaves_next_pending() {
    use std::time::Duration;

    use flow::cli::queue::{
        request_shutdown, reset_shutdown_flag, run_queue_with_exe_options, shutdown_requested,
    };

    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            reset_shutdown_flag();
        }
    }

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let _guard = ShutdownGuard;
    reset_shutdown_flag();
    assert!(!shutdown_requested());

    let env = TestEnv::new();
    let marker = env.state_dir.join("inflight-finished");
    let script = format!("sleep 1; echo done > '{}'", marker.display());
    let id1 = env.enqueue(&env.repo_a, &["-c", &script]);
    let id2 = env.enqueue(&env.repo_a, &["-c", "echo should-not-run"]);

    let store = env.open_store();
    let signaler_store = store.clone();
    let signaler = std::thread::spawn(move || {
        // Request shutdown only once the first job is actually in flight.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if signaler_store
                .get_queue_job(id1)
                .unwrap()
                .map(|j| j.status == "running")
                .unwrap_or(false)
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "first job never entered running state"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        request_shutdown();
    });

    let watch_store = store.clone();
    let state_dir = env.state_dir.clone();
    let watcher = std::thread::spawn(move || {
        run_queue_with_exe_options(
            &watch_store,
            &state_dir,
            Path::new("/bin/sh"),
            true,
            false,
            true,
            0,
            1,
        )
    });

    signaler.join().unwrap();
    watcher.join().unwrap().unwrap();

    let j1 = store.get_queue_job(id1).unwrap().unwrap();
    assert_eq!(j1.status, "done");
    assert_eq!(j1.last_error, None);
    assert!(marker.exists(), "in-flight job was killed before finishing");
    assert!(fs::read_to_string(marker).unwrap().contains("done"));

    let j2 = store.get_queue_job(id2).unwrap().unwrap();
    assert_eq!(j2.status, "pending");
}

#[cfg(unix)]
#[test]
fn watch_shutdown_still_enforces_job_timeout_on_hung_job() {
    use std::time::{Duration, Instant};

    use flow::cli::queue::{
        request_shutdown, reset_shutdown_flag, run_queue_with_exe_options, shutdown_requested,
    };

    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            reset_shutdown_flag();
        }
    }

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let _guard = ShutdownGuard;
    reset_shutdown_flag();
    assert!(!shutdown_requested());

    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["-c", "sleep 60"]);

    let store = env.open_store();
    let signaler_store = store.clone();
    let signaler = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if signaler_store
                .get_queue_job(id)
                .unwrap()
                .map(|j| j.status == "running")
                .unwrap_or(false)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "hung job never entered running state"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        request_shutdown();
    });

    let timeout = Duration::from_secs(1);
    let started = Instant::now();
    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        true,
        false,
        true,
        timeout.as_secs(),
        1,
    )
    .unwrap();
    signaler.join().unwrap();

    assert!(
        started.elapsed() < timeout + Duration::from_secs(1),
        "hung job took too long under shutdown + timeout: {:?}",
        started.elapsed()
    );

    let job = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "failed");
    assert!(
        job.last_error
            .as_deref()
            .unwrap_or("")
            .contains("timed out"),
        "unexpected last_error: {:?}",
        job.last_error
    );
}

fn row_for_id<'a>(lines: &[&'a str], id: i64) -> &'a str {
    let needle = format!("#{id}");
    lines
        .iter()
        .copied()
        .find(|line| line.contains(&needle))
        .unwrap_or_else(|| panic!("row for {needle} not found in {lines:?}"))
}

fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn queue_list_table_aligns_rows_and_extracts_goals() {
    let env = TestEnv::new();
    let id1 = env.enqueue(
        &env.repo_a,
        &[
            "-y",
            "--dry-run",
            "--max-steps",
            "3",
            "--profile",
            "agy",
            "ship the feature",
        ],
    );
    let id2 = env.enqueue(
        &env.repo_b,
        &[
            "-w",
            "default",
            "--bump",
            "patch",
            "--plan-profile",
            "fast",
            "a very long free-form goal description that must be truncated at a word boundary",
        ],
    );

    let out = env.flow(&env.repo_a, &["queue"]);
    assert!(out.status.success());
    let plain = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    let lines: Vec<&str> = plain.lines().collect();
    let header_idx = lines
        .iter()
        .position(|l| {
            *l == " ID   STATUS    REPO        GOAL                                        AGE"
        })
        .expect("expected exact column header");
    let row1 = row_for_id(&lines, id1);
    let row2 = row_for_id(&lines, id2);

    assert_eq!(header_idx, 1, "header should follow the startup banner");
    assert!(row1.contains("pending"));
    assert!(row1.contains("repo-a"));
    assert!(row1.contains("ship the feature"));
    assert!(row2.contains("pending"));
    assert!(row2.contains("repo-b"));
    // Columns start at fixed offsets and AGE is a compact relative duration.
    let header = lines[header_idx];
    let long_goal =
        "a very long free-form goal description that must be truncated at a word boundary";
    let goal_start = header.find("GOAL").unwrap();
    let goal_end = header.find("AGE").unwrap();
    let rendered_goal: String = row2
        .chars()
        .skip(goal_start)
        .take(goal_end - goal_start)
        .collect();
    let rendered_goal = rendered_goal.trim();
    assert!(
        rendered_goal.ends_with('…'),
        "goal should be truncated with an ellipsis: {row2:?}"
    );
    assert_eq!(rendered_goal.matches('…').count(), 1);
    assert!(
        rendered_goal.chars().count() <= 44,
        "goal exceeds column width: {rendered_goal:?}"
    );
    let prefix = rendered_goal.trim_end_matches('…');
    assert!(
        long_goal.starts_with(prefix)
            && !long_goal[prefix.len()..].starts_with(|c: char| c.is_alphanumeric()),
        "goal must truncate at a word boundary: {rendered_goal:?}"
    );
    for row in [row1, row2] {
        assert_eq!(
            header.find("STATUS"),
            row.find("pending").or_else(|| row.find("running"))
        );
        assert_eq!(
            header.find("REPO"),
            row.find("repo-a").or_else(|| row.find("repo-b"))
        );
        assert_eq!(
            header.find("GOAL"),
            row.find("ship").or_else(|| row.find("a very"))
        );
        let age_start = header.find("AGE").unwrap();
        let age_cell: String = row.chars().skip(age_start).collect();
        assert!(age_cell.trim().ends_with('s'));
    }
    assert!(!plain.contains(&fs::canonicalize(&env.repo_a).unwrap().display().to_string()));
}

#[test]
fn queue_list_uses_distinct_status_colors_and_honors_no_color() {
    let env = TestEnv::new();

    // done and failed
    let done_id = env.enqueue(&env.repo_a, &["history"]);
    let failed_id = env.enqueue(&env.repo_a, &["queue", "cancel", "99999"]);
    assert!(env.flow(&env.repo_a, &["queue", "run"]).status.success());
    assert_eq!(
        env.open_store()
            .get_queue_job(done_id)
            .unwrap()
            .unwrap()
            .status,
        "done"
    );
    assert_eq!(
        env.open_store()
            .get_queue_job(failed_id)
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );

    // cancelled
    let cancelled_id = env.enqueue(&env.repo_a, &["history"]);
    assert!(env
        .flow(&env.repo_a, &["queue", "cancel", &cancelled_id.to_string()])
        .status
        .success());

    // interrupted (via stale running recovery)
    let interrupted_id = env.enqueue(&env.repo_a, &["history"]);
    assert!(env
        .open_store()
        .mark_queue_job_running(interrupted_id, "stale.log")
        .unwrap());
    assert!(env.flow(&env.repo_a, &["queue", "run"]).status.success());
    assert_eq!(
        env.open_store()
            .get_queue_job(interrupted_id)
            .unwrap()
            .unwrap()
            .status,
        "interrupted"
    );

    // pending and running
    let pending_id = env.enqueue(&env.repo_a, &["history"]);
    let running_id = env.enqueue(&env.repo_b, &["history"]);
    assert!(env
        .open_store()
        .mark_queue_job_running(running_id, "inflight.log")
        .unwrap());
    assert!(pending_id != running_id);

    let forced = env.flow_with_env(&env.repo_a, &["queue"], &[("CLICOLOR_FORCE", "1")]);
    assert!(forced.status.success());
    let colored = String::from_utf8_lossy(&forced.stdout);
    let expected = [
        ("pending", "\x1b[33mpending \x1b[0m"),
        ("running", "\x1b[36mrunning \x1b[0m"),
        ("interrupted", "\x1b[1;33minterrupted\x1b[0m"),
        ("failed", "\x1b[1;31mfailed  \x1b[0m"),
        ("done", "\x1b[1;32mdone    \x1b[0m"),
        ("cancelled", "\x1b[2mcancelled\x1b[0m"),
    ];
    let mut codes = std::collections::HashSet::new();
    for (status, cell) in expected {
        assert!(
            colored.contains(cell),
            "missing colored {status}: {colored:?}"
        );
        codes.insert(cell.split('m').next().unwrap().trim_start_matches('\x1b'));
    }
    assert_eq!(codes.len(), 6, "status colors must be distinct");
    assert!(
        colored.contains("\x1b[1;35m ID   STATUS"),
        "header must be accent-colored"
    );
    assert!(
        colored.contains("pending=\x1b[33m1\x1b[0m")
            && colored.contains("running=\x1b[36m1\x1b[0m")
            && colored.contains("failed=\x1b[1;31m1\x1b[0m")
            && colored.contains("interrupted=\x1b[1;33m1\x1b[0m")
            && colored.contains("done=\x1b[1;32m1\x1b[0m")
            && colored.contains("cancelled=\x1b[2m1\x1b[0m"),
        "summary counts should use status colors: {colored:?}"
    );

    let plain_out = env.flow_with_env(
        &env.repo_a,
        &["queue"],
        &[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")],
    );
    assert!(plain_out.status.success());
    let plain = String::from_utf8_lossy(&plain_out.stdout);
    assert!(!plain.contains('\x1b'), "NO_COLOR leaked ANSI: {plain:?}");
    assert!(plain.contains(" ID   STATUS    REPO        GOAL"));
    assert!(
        plain.contains("Summary: pending=1 running=1 failed=1 interrupted=1 done=1 cancelled=1")
    );
}

#[test]
fn queue_list_verbose_shows_full_paths_timestamps_and_log() {
    let env = TestEnv::new();
    fs::write(env.repo_a.join("PLAN.md"), "- [ ] task-verbose\n").unwrap();
    let id = env.enqueue(&env.repo_a, &["--dry-run", "verbose goal"]);
    assert!(env.flow(&env.repo_a, &["queue", "run"]).status.success());

    let out = env.flow(&env.repo_a, &["queue", "--verbose"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let full_path = fs::canonicalize(&env.repo_a).unwrap().display().to_string();
    assert!(stdout.contains(&format!("#{id} [done] {full_path}")));
    assert!(stdout.contains("created="));
    assert!(stdout.contains("finished="));
    assert!(stdout.contains("log="));
    assert!(!stdout.contains(" ID   STATUS    REPO"));
    assert!(
        stdout.contains("Summary: pending=0 running=0 failed=0 interrupted=0 done=1 cancelled=0")
    );
}

#[test]
fn queue_list_orders_active_jobs_first_with_global_summary() {
    let env = TestEnv::new();
    let done = env.enqueue(&env.repo_a, &["history"]);
    assert!(env.flow(&env.repo_a, &["queue", "run"]).status.success());
    let failed = env.enqueue(&env.repo_a, &["queue", "cancel", "99999"]);
    assert!(env.flow(&env.repo_a, &["queue", "run"]).status.success());
    let pending1 = env.enqueue(&env.repo_a, &["history"]);
    let pending2 = env.enqueue(&env.repo_b, &["history"]);
    assert!(done < failed && failed < pending1 && pending1 < pending2);

    let out = env.flow(&env.repo_a, &["queue", "--limit", "2"]);
    assert!(out.status.success());
    let plain = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    let lines: Vec<&str> = plain.lines().collect();
    let row_start = lines
        .iter()
        .position(|l| l.starts_with(" ID   STATUS"))
        .expect("header");
    assert!(lines[row_start + 1].contains(&format!("#{pending2}")));
    assert!(lines[row_start + 2].contains(&format!("#{pending1}")));
    assert!(
        plain.contains("Summary: pending=2 running=0 failed=1 interrupted=0 done=1 cancelled=0")
    );
}

#[cfg(unix)]
#[test]
fn execute_job_persists_child_pid_pgid_and_keeps_cancelled_status() {
    use std::time::{Duration, Instant};

    use flow::cli::queue::execute_job;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let id = env.enqueue(&env.repo_a, &["-c", "sleep 30"]);
    let store = env.open_store();
    let snapshot = store.get_queue_job(id).unwrap().unwrap();
    let logs_dir = env.state_dir.join("queue-logs");
    fs::create_dir_all(&logs_dir).unwrap();

    let worker_store = store.clone();
    let worker = std::thread::spawn(move || {
        execute_job(
            &worker_store,
            &logs_dir,
            Path::new("/bin/sh"),
            &snapshot,
            true,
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
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(store.cancel_running_execution(id).unwrap());
    assert!(!worker.join().unwrap().unwrap());
    let job = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(job.status, "cancelled");
    assert_eq!(job.last_error, None);
}

#[cfg(unix)]
fn spawn_detached_sh(script: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(script)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().expect("spawn detached sh")
}

#[cfg(unix)]
fn setup_stop_env(env: &TestEnv) -> (i64, flow::store::RunRecord) {
    let store = env.open_store();
    let id = env.enqueue(&env.repo_a, &["history"]);
    assert!(store.mark_queue_job_running(id, "/tmp/stop.log").unwrap());
    let run = store
        .create_run(
            "repo-a",
            &env.repo_a.display().to_string(),
            None,
            "full",
            "running",
        )
        .unwrap();
    store.link_queue_job_run(id, &run.id).unwrap();
    (id, run)
}

#[cfg(unix)]
#[test]
fn flow_queue_stop_gracefully_cancels_running_job_and_linked_run() {
    let env = TestEnv::new();
    let (id, run) = setup_stop_env(&env);
    let store = env.open_store();
    let marker = env.state_dir.join("term-received");
    let script = format!(
        "trap 'echo stopped > \"{}\"; exit 0' TERM; sleep 30 & wait $!",
        marker.display()
    );
    let mut child = spawn_detached_sh(&script);
    let pid = child.id() as i32;
    store.set_queue_job_process(id, pid, pid).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));

    let stop = env.flow(&env.repo_a, &["queue", "stop", &id.to_string()]);
    assert!(
        stop.status.success(),
        "queue stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(
        child.wait().unwrap().success(),
        "child did not exit cleanly"
    );
    assert!(marker.exists(), "SIGTERM trap did not run");
    assert_eq!(
        store.get_queue_job(id).unwrap().unwrap().status,
        "cancelled"
    );
    assert_eq!(store.get_run(&run.id).unwrap().unwrap().status, "cancelled");
}

#[cfg(unix)]
#[test]
fn flow_queue_stop_escalates_to_sigkill_and_reconciles_orphan() {
    use std::time::Duration;

    let env = TestEnv::new();
    let (id, run) = setup_stop_env(&env);
    let store = env.open_store();
    let mut child = spawn_detached_sh("trap '' TERM; sleep 30 & wait $!");
    let pid = child.id() as i32;
    store.set_queue_job_process(id, pid, pid).unwrap();
    std::thread::sleep(Duration::from_millis(150));

    let stop = env.flow(&env.repo_a, &["queue", "stop", &id.to_string()]);
    assert!(
        stop.status.success(),
        "queue stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let status = child.wait().unwrap();
    assert!(!status.success(), "SIGTERM-ignoring child survived stop");
    assert_eq!(
        store.get_queue_job(id).unwrap().unwrap().status,
        "cancelled"
    );
    assert_eq!(store.get_run(&run.id).unwrap().unwrap().status, "cancelled");
}

#[cfg(unix)]
#[test]
fn watch_sigint_finishes_inflight_job_and_leaves_next_pending() {
    use std::time::{Duration, Instant};

    use flow::cli::queue::{
        install_sigint_handler, reset_shutdown_flag, run_queue_with_exe_options,
    };

    struct SigintGuard;
    impl Drop for SigintGuard {
        fn drop(&mut self) {
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
            }
            reset_shutdown_flag();
        }
    }

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let _guard = SigintGuard;
    reset_shutdown_flag();
    install_sigint_handler();

    let env = TestEnv::new();
    let marker = env.state_dir.join("inflight-finished");
    let script = format!("sleep 1; echo done > '{}'", marker.display());
    let id1 = env.enqueue(&env.repo_a, &["-c", &script]);
    let id2 = env.enqueue(&env.repo_a, &["-c", "echo should-not-run"]);
    let store = env.open_store();

    let signaler_store = store.clone();
    let signaler = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if signaler_store
                .get_queue_job(id1)
                .unwrap()
                .map(|j| j.status == "running")
                .unwrap_or(false)
            {
                break;
            }
            assert!(Instant::now() < deadline, "first job never entered running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    });

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        true,
        false,
        true,
        0,
        1,
    )
    .unwrap();
    signaler.join().unwrap();

    let j1 = store.get_queue_job(id1).unwrap().unwrap();
    assert_eq!(j1.status, "done", "last_error={:?}", j1.last_error);
    assert!(marker.exists(), "in-flight job was killed by SIGINT");
    assert_eq!(store.get_queue_job(id2).unwrap().unwrap().status, "pending");
}

fn assert_json_without_banner(output: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("flow v") && !stdout.contains('\u{1b}'),
        "ANSI banner leaked into json stdout: {stdout:?}"
    );
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid json output: {e}; stdout={stdout:?}"))
}

fn assert_queue_job_json_fields(job: &serde_json::Value) {
    for key in [
        "id",
        "status",
        "repo_path",
        "args_json",
        "log_path",
        "run_id",
        "retried_from_job_id",
        "created_at",
        "started_at",
        "finished_at",
        "last_error",
        "label",
        "depends_on_json",
    ] {
        assert!(
            job.get(key).is_some(),
            "missing queue job field {key}: {job}"
        );
    }
}

#[test]
fn queue_retry_creates_pending_row_with_verbatim_args_and_preserves_original() {
    let env = TestEnv::new();
    let raw_args = vec![
        "--dry-run".to_string(),
        "ship $(touch should-not-exist) && echo 'retry-marker' | cat > d".to_string(),
        "trailing; arg | with metachars".to_string(),
    ];
    let raw_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    let id = env.enqueue(&env.repo_a, &raw_refs);

    let store = env.open_store();
    let logs_dir = env.state_dir.join("queue-logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let log_path = logs_dir.join(format!("{id}.log"));
    fs::write(
        &log_path,
        "Would run /plan for: ship $(touch should-not-exist) && echo 'retry-marker' | cat > d trailing; arg | with metachars\n",
    )
    .unwrap();
    store
        .mark_queue_job_running(id, &log_path.display().to_string())
        .unwrap();
    store
        .finish_queue_job(id, "failed", Some("simulated failure"))
        .unwrap();
    let original = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(original.status, "failed");
    let log = fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("Would run /plan for: ship $(touch should-not-exist) && echo 'retry-marker' | cat > d trailing; arg | with metachars"),
        "log was: {log}"
    );
    assert!(!env.repo_a.join("should-not-exist").exists());

    let retry_out = env.flow(&env.repo_a, &["queue", "retry", &id.to_string()]);
    assert!(
        retry_out.status.success(),
        "retry failed: {}",
        String::from_utf8_lossy(&retry_out.stderr)
    );
    let retry_stdout = String::from_utf8_lossy(&retry_out.stdout);
    let new_id = retry_stdout
        .trim()
        .parse::<i64>()
        .expect("retry stdout must be a bare numeric id");
    assert!(new_id > id);
    assert!(
        !retry_stdout.contains("flow v"),
        "banner leaked: {retry_stdout:?}"
    );
    assert!(
        String::from_utf8_lossy(&retry_out.stderr).contains("flow v"),
        "retry banner missing from stderr"
    );

    let retried = store.get_queue_job(new_id).unwrap().unwrap();
    assert_eq!(retried.status, "pending");
    assert_eq!(retried.repo_path, original.repo_path);
    assert_eq!(retried.args_json, original.args_json);
    let mut expected_args = raw_args.clone();
    expected_args.extend(["--bump".to_string(), "auto".to_string()]);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&retried.args_json).unwrap(),
        expected_args
    );
    assert_eq!(retried.retried_from_job_id, Some(id));
    assert_eq!(retried.log_path, None);
    assert_eq!(retried.run_id, None);
    assert_eq!(retried.finished_at, None);

    let unchanged = store.get_queue_job(id).unwrap().unwrap();
    assert_eq!(unchanged.status, "failed");
    assert_eq!(unchanged.log_path, Some(log_path.display().to_string()));
    assert_eq!(unchanged.finished_at, original.finished_at);
    assert_eq!(unchanged.retried_from_job_id, None);
    assert!(Path::new(&log_path).exists());
    assert_eq!(fs::read_to_string(&log_path).unwrap(), log);

    let json = assert_json_without_banner(&env.flow(&env.repo_a, &["queue", "--json"]));
    assert_eq!(json["schema_version"], 1);
    let jobs = json["jobs"].as_array().expect("jobs array");
    assert_eq!(jobs.len(), 2);
    let original_json = jobs.iter().find(|j| j["id"] == id).unwrap();
    let retried_json = jobs.iter().find(|j| j["id"] == new_id).unwrap();
    assert_queue_job_json_fields(original_json);
    assert_queue_job_json_fields(retried_json);
    assert_eq!(
        original_json["retried_from_job_id"],
        serde_json::Value::Null
    );
    assert_eq!(retried_json["retried_from_job_id"], id);
    assert_eq!(retried_json["status"], "pending");
}

#[test]
fn queue_retry_refuses_pending_running_and_unknown_ids() {
    let env = TestEnv::new();
    let store = env.open_store();

    let pending_args = vec![
        "--dry-run".to_string(),
        "ship $(touch retry-pwned) && echo 'hi' | cat".to_string(),
    ];
    let pending_refs: Vec<&str> = pending_args.iter().map(String::as_str).collect();
    let pending_id = env.enqueue(&env.repo_a, &pending_refs);
    let refused = env.flow(&env.repo_a, &["queue", "retry", &pending_id.to_string()]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("cannot be retried"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );

    let cancel = env.flow(&env.repo_a, &["queue", "cancel", &pending_id.to_string()]);
    assert!(cancel.status.success());
    let retry_cancelled = env.flow(&env.repo_a, &["queue", "retry", &pending_id.to_string()]);
    assert!(
        retry_cancelled.status.success(),
        "retry of cancelled job failed: {}",
        String::from_utf8_lossy(&retry_cancelled.stderr)
    );
    let cancelled_retry_id = String::from_utf8_lossy(&retry_cancelled.stdout)
        .trim()
        .parse::<i64>()
        .unwrap();
    let retried = store.get_queue_job(cancelled_retry_id).unwrap().unwrap();
    assert_eq!(retried.status, "pending");
    assert_eq!(retried.retried_from_job_id, Some(pending_id));
    let mut expected_pending_args = pending_args.clone();
    expected_pending_args.extend(["--bump".to_string(), "auto".to_string()]);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&retried.args_json).unwrap(),
        expected_pending_args
    );
    assert!(!env.repo_a.join("retry-pwned").exists());

    let running_id = env.enqueue(&env.repo_a, &["history"]);
    assert!(store
        .mark_queue_job_running(running_id, "/tmp/retry-running.log")
        .unwrap());
    let refused_running = env.flow(&env.repo_a, &["queue", "retry", &running_id.to_string()]);
    assert!(!refused_running.status.success());
    assert_eq!(
        store.get_queue_job(running_id).unwrap().unwrap().status,
        "running"
    );

    let failed_id = env.enqueue(&env.repo_a, &["history"]);
    assert!(store
        .mark_queue_job_running(failed_id, "/tmp/retry-failed.log")
        .unwrap());
    store
        .finish_queue_job(failed_id, "failed", Some("boom"))
        .unwrap();
    let retry_failed = env.flow(&env.repo_a, &["queue", "retry", &failed_id.to_string()]);
    assert!(
        retry_failed.status.success(),
        "retry of failed job failed: {}",
        String::from_utf8_lossy(&retry_failed.stderr)
    );
    let failed_retry_id = String::from_utf8_lossy(&retry_failed.stdout)
        .trim()
        .parse::<i64>()
        .unwrap();
    assert_eq!(
        store
            .get_queue_job(failed_retry_id)
            .unwrap()
            .unwrap()
            .retried_from_job_id,
        Some(failed_id)
    );

    let done_id = env.enqueue(&env.repo_a, &["history"]);
    let store = env.open_store();
    store
        .mark_queue_job_running(done_id, "/tmp/retry-done.log")
        .unwrap();
    store.finish_queue_job(done_id, "done", None).unwrap();
    let refused_done = env.flow(&env.repo_a, &["queue", "retry", &done_id.to_string()]);
    assert!(!refused_done.status.success());
    assert!(
        String::from_utf8_lossy(&refused_done.stderr).contains("cannot be retried (status: done)"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&refused_done.stderr)
    );

    let missing = env.flow(&env.repo_a, &["queue", "retry", "99999"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("not found"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
}

#[test]
fn json_read_commands_emit_schema_v1_stable_fields_without_banner() {
    let env = TestEnv::new();
    let store = env.open_store();
    let color = [("CLICOLOR_FORCE", "1")];

    let done_id = env.enqueue(&env.repo_a, &["--dry-run", "history-json-marker"]);
    let run_out = env.flow(&env.repo_a, &["queue", "run"]);
    assert!(
        run_out.status.success(),
        "queue run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let pending_id = env.enqueue(&env.repo_a, &["--dry-run", "json-pending"]);

    let run = store
        .create_run(
            "repo-a",
            &env.repo_a.display().to_string(),
            Some("json history goal"),
            "dry_run",
            "completed",
        )
        .unwrap();
    let phase_id = store
        .record_phase_start(&run.id, "step", "native:local")
        .unwrap();
    store
        .record_phase_timings(
            phase_id,
            &flow::store::PhaseTimings {
                pack_ms: 11,
                llm_ttft_ms: 22,
                llm_total_ms: 33,
                tools_ms: 44,
                verify_ms: 55,
                git_ms: 66,
                human_wait_ms: 77,
            },
        )
        .unwrap();
    store.record_phase_usage(phase_id, 10, 2, 3, 4).unwrap();
    store.record_phase_end(phase_id, "completed", 0).unwrap();

    let queue_json =
        assert_json_without_banner(&env.flow_with_env(&env.repo_a, &["queue", "--json"], &color));
    assert_eq!(queue_json["schema_version"], 1);
    let jobs = queue_json["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        assert_queue_job_json_fields(job);
    }
    assert_eq!(
        jobs.iter().find(|j| j["id"] == done_id).unwrap()["status"],
        "done"
    );
    assert_eq!(
        jobs.iter().find(|j| j["id"] == pending_id).unwrap()["status"],
        "pending"
    );

    let filtered = assert_json_without_banner(&env.flow_with_env(
        &env.repo_a,
        &["queue", "list", "--json", "--status", "pending"],
        &color,
    ));
    assert_eq!(filtered["schema_version"], 1);
    let filtered_jobs = filtered["jobs"].as_array().unwrap();
    assert_eq!(filtered_jobs.len(), 1);
    assert_eq!(filtered_jobs[0]["id"], pending_id);
    assert_queue_job_json_fields(&filtered_jobs[0]);

    let history_json =
        assert_json_without_banner(&env.flow_with_env(&env.repo_a, &["history", "--json"], &color));
    assert_eq!(history_json["schema_version"], 1);
    let runs = history_json["runs"].as_array().unwrap();
    let json_run = runs.iter().find(|r| r["id"] == run.id).unwrap();
    assert_eq!(json_run["project"], "repo-a");
    assert_eq!(json_run["status"], "completed");
    assert_eq!(json_run["mode"], "dry_run");
    for key in [
        "pack_ms",
        "llm_ttft_ms",
        "llm_total_ms",
        "tools_ms",
        "verify_ms",
        "git_ms",
        "human_wait_ms",
    ] {
        assert!(
            json_run["timings"].get(key).is_some(),
            "missing timings.{key}"
        );
    }
    assert_eq!(json_run["timings"]["pack_ms"], 11);
    assert_eq!(json_run["timings"]["human_wait_ms"], 77);
    for key in [
        "prompt_tokens",
        "cached_tokens",
        "completion_tokens",
        "reasoning_tokens",
    ] {
        assert!(json_run["usage"].get(key).is_some(), "missing usage.{key}");
    }
    assert_eq!(json_run["usage"]["prompt_tokens"], 10);
    assert_eq!(json_run["usage"]["reasoning_tokens"], 4);

    let config_json = assert_json_without_banner(&env.flow_with_env(
        &env.repo_a,
        &["config", "show", "--json"],
        &color,
    ));
    assert_eq!(config_json["schema_version"], 1);
    for key in [
        "providers",
        "profiles",
        "workflows",
        "active_workflow_name",
        "active_profile_name",
        "project_name",
        "available_names",
    ] {
        assert!(config_json.get(key).is_some(), "missing config field {key}");
    }
    let names = &config_json["available_names"];
    assert_eq!(
        names["profiles"],
        serde_json::json!(["agy", "local-fast", "local-native"])
    );
    assert_eq!(
        names["workflows"],
        serde_json::json!(["agy", "hybrid", "local"])
    );
}

#[cfg(unix)]
#[test]
fn queue_slots_two_different_repos_overlap() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let start_a = env.state_dir.join("start-a");
    let start_b = env.state_dir.join("start-b");
    let done_a = env.state_dir.join("done-a");
    let done_b = env.state_dir.join("done-b");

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
    let id_a = env.enqueue(&env.repo_a, &["-c", &script_a]);
    let id_b = env.enqueue(&env.repo_b, &["-c", &script_b]);

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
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
        assert_eq!(job.status, "done", "last_error={:?}", job.last_error);
    }
    assert!(done_a.exists(), "repo-a job did not overlap repo-b job");
    assert!(done_b.exists(), "repo-b job did not overlap repo-a job");
}

#[cfg(unix)]
#[test]
fn queue_slots_two_jobs_same_repo_never_overlap() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let events = env.state_dir.join("events.log");
    let first_end = env.state_dir.join("first-end");
    let second_start = env.state_dir.join("second-start");

    let script_first = format!(
        "echo first-start >> '{}'; sleep 0.2; [ -f '{}' ] && exit 9; echo first-end >> '{}'; echo done > '{}'",
        events.display(),
        second_start.display(),
        events.display(),
        first_end.display()
    );
    let script_second = format!(
        "echo second-start >> '{}'; echo done > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; echo second-end >> '{}'",
        events.display(),
        second_start.display(),
        first_end.display(),
        events.display()
    );
    let first = env.enqueue(&env.repo_a, &["-c", &script_first]);
    let second = env.enqueue(&env.repo_a, &["-c", &script_second]);

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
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
    let sequence = fs::read_to_string(events).unwrap();
    assert_eq!(
        sequence.lines().collect::<Vec<_>>(),
        vec!["first-start", "first-end", "second-start", "second-end"]
    );
}

#[cfg(unix)]
#[test]
fn queue_slots_one_stays_sequential_fifo() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let events = env.state_dir.join("events.log");

    let mut ids = Vec::new();
    for (i, repo) in [&env.repo_a, &env.repo_b, &env.repo_a].iter().enumerate() {
        let n = i + 1;
        let script = format!(
            "echo start-{n} >> '{}'; sleep 0.1; echo end-{n} >> '{}'",
            events.display(),
            events.display()
        );
        ids.push(env.enqueue(repo, &["-c", &script]));
    }

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        0,
        1,
    )
    .unwrap();

    for id in ids {
        assert_eq!(store.get_queue_job(id).unwrap().unwrap().status, "done");
    }
    let sequence = fs::read_to_string(events).unwrap();
    assert_eq!(
        sequence.lines().collect::<Vec<_>>(),
        vec!["start-1", "end-1", "start-2", "end-2", "start-3", "end-3"]
    );
}

#[cfg(unix)]
#[test]
fn queue_parallel_slots_shutdown_finishes_inflight_and_leaves_pending() {
    use std::time::{Duration, Instant};

    use flow::cli::queue::{
        request_shutdown, reset_shutdown_flag, run_queue_with_exe_options, shutdown_requested,
    };

    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            reset_shutdown_flag();
        }
    }

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let _guard = ShutdownGuard;
    reset_shutdown_flag();
    assert!(!shutdown_requested());

    let env = TestEnv::new();
    let store = env.open_store();
    let marker_a = env.state_dir.join("done-a");
    let marker_b = env.state_dir.join("done-b");
    let script_a = format!("sleep 1; echo done > '{}'", marker_a.display());
    let script_b = format!("sleep 1; echo done > '{}'", marker_b.display());
    let id_a = env.enqueue(&env.repo_a, &["-c", &script_a]);
    let id_b = env.enqueue(&env.repo_b, &["-c", &script_b]);
    let id_pending = env.enqueue(&env.repo_a, &["-c", "echo should-not-run"]);

    let signaler_store = store.clone();
    let signaler = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let running = [id_a, id_b].iter().all(|id| {
                signaler_store
                    .get_queue_job(*id)
                    .unwrap()
                    .is_some_and(|j| j.status == "running")
            });
            if running {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "both in-flight jobs never entered running state"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        request_shutdown();
    });

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        true,
        false,
        true,
        0,
        2,
    )
    .unwrap();
    signaler.join().unwrap();

    assert_eq!(store.get_queue_job(id_a).unwrap().unwrap().status, "done");
    assert_eq!(store.get_queue_job(id_b).unwrap().unwrap().status, "done");
    assert!(marker_a.exists(), "in-flight job a was killed on shutdown");
    assert!(marker_b.exists(), "in-flight job b was killed on shutdown");
    assert_eq!(
        store.get_queue_job(id_pending).unwrap().unwrap().status,
        "pending"
    );
}

#[test]
fn queue_run_rejects_invalid_slots_and_accepts_valid_slots() {
    let env = TestEnv::new();
    for invalid in ["0", "5"] {
        let out = env.flow(&env.repo_a, &["queue", "run", "--slots", invalid]);
        assert!(!out.status.success(), "--slots {invalid} was accepted");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--slots must be between 1 and 4")
                && stderr.contains("usage: flow queue run --slots <1..4>"),
            "unexpected stderr for --slots {invalid}: {stderr}"
        );
    }

    let id_a = env.enqueue(&env.repo_a, &["history"]);
    let id_b = env.enqueue(&env.repo_b, &["history"]);
    let out = env.flow(&env.repo_a, &["queue", "run", "--slots", "2", "--quiet"]);
    assert!(
        out.status.success(),
        "queue run --slots 2 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let store = env.open_store();
    assert_eq!(store.get_queue_job(id_a).unwrap().unwrap().status, "done");
    assert_eq!(store.get_queue_job(id_b).unwrap().unwrap().status, "done");
}

fn parse_timestamp(value: &str) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(value).expect("valid RFC3339 timestamp")
}

fn assert_ran_after(dependent: &flow::store::QueueJob, dependency_finished: Option<&str>) {
    let started = parse_timestamp(dependent.started_at.as_deref().expect("started_at"));
    let finished = parse_timestamp(dependency_finished.expect("dependency finished_at"));
    // Allow small CLOCK_REALTIME jitter between threads; strict ordering is
    // enforced by the marker files each dependency writes before exiting.
    assert!(
        started + chrono::Duration::seconds(1) >= finished,
        "dependent started ({started}) before dependency finished ({finished})"
    );
}

#[cfg(unix)]
#[test]
fn dependency_after_two_ids_waits_for_both_done() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let dep_a_done = env.state_dir.join("dep-a-done");
    let dep_b_done = env.state_dir.join("dep-b-done");
    let dependent_done = env.state_dir.join("dependent-done");

    let script_a = format!("sleep 0.1; echo done > '{}'", dep_a_done.display());
    let script_b = format!("sleep 0.25; echo done > '{}'", dep_b_done.display());
    let script_dependent = format!(
        "[ -f '{}' ] || exit 9; [ -f '{}' ] || exit 9; echo done > '{}'",
        dep_a_done.display(),
        dep_b_done.display(),
        dependent_done.display()
    );

    let id_a = env.enqueue_with_options(&env.repo_a, Some("root-a"), None, &["-c", &script_a]);
    let id_b = env.enqueue_with_options(&env.repo_b, Some("root-b"), None, &["-c", &script_b]);
    let id_dependent = env.enqueue_with_options(
        &env.repo_a,
        Some("combined"),
        Some(&format!("{id_a},{id_b}")),
        &["-c", &script_dependent],
    );

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        0,
        2,
    )
    .unwrap();

    for id in [id_a, id_b, id_dependent] {
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(
            job.status, "done",
            "job #{id} last_error={:?}",
            job.last_error
        );
    }
    let dep_a = store.get_queue_job(id_a).unwrap().unwrap();
    let dep_b = store.get_queue_job(id_b).unwrap().unwrap();
    let dependent = store.get_queue_job(id_dependent).unwrap().unwrap();
    assert_eq!(
        dependent.depends_on_json.as_deref(),
        Some(format!("[{id_a},{id_b}]").as_str())
    );
    assert_ran_after(&dependent, dep_a.finished_at.as_deref());
    assert_ran_after(&dependent, dep_b.finished_at.as_deref());
    assert!(dependent_done.exists());
}

#[cfg(unix)]
#[test]
fn dependency_failure_propagation_including_transitive_dependents() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();

    let root = env.enqueue_with_options(&env.repo_a, Some("bad-root"), None, &["-c", "exit 7"]);
    let child = env.enqueue_with_options(
        &env.repo_a,
        Some("child"),
        Some(&root.to_string()),
        &["-c", "echo should-not-run"],
    );
    let grandchild = env.enqueue_with_options(
        &env.repo_b,
        Some("grandchild"),
        Some("child"),
        &["-c", "echo should-not-run"],
    );
    let unrelated = env.enqueue(&env.repo_b, &["-c", "echo unrelated-ok"]);

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        0,
        1,
    )
    .unwrap();

    assert_eq!(store.get_queue_job(root).unwrap().unwrap().status, "failed");
    let child_job = store.get_queue_job(child).unwrap().unwrap();
    assert_eq!(child_job.status, "failed");
    assert_eq!(
        child_job.last_error.as_deref(),
        Some(format!("dependency #{root} did not complete (failed)").as_str())
    );
    let grandchild_job = store.get_queue_job(grandchild).unwrap().unwrap();
    assert_eq!(grandchild_job.status, "failed");
    assert_eq!(
        grandchild_job.last_error.as_deref(),
        Some(format!("dependency #{child} did not complete (failed)").as_str())
    );
    assert_eq!(
        store.get_queue_job(unrelated).unwrap().unwrap().status,
        "done"
    );
}

#[test]
fn queue_graph_rejects_cycles_and_submits_nothing() {
    let env = TestEnv::new();
    let plan_path = env.state_dir.join("cycle.json");
    fs::write(
        &plan_path,
        format!(
            r#"{{"schema_version": 1, "nodes": [
              {{"label": "a", "repo": "{}", "args": ["history"], "after": ["b"]}},
              {{"label": "b", "repo": "{}", "args": ["history"], "after": ["a"]}}
            ]}}"#,
            env.repo_a.display(),
            env.repo_b.display()
        ),
    )
    .unwrap();

    for cmd in [
        vec!["queue", "graph", plan_path.to_str().unwrap()],
        vec!["enqueue", "--graph", plan_path.to_str().unwrap()],
    ] {
        let out = env.flow(env._dir.path(), &cmd);
        assert!(!out.status.success(), "cycle accepted by {cmd:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("dependency cycle"),
            "unexpected stderr for {cmd:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(env
        .open_store()
        .list_queue_jobs(usize::MAX)
        .unwrap()
        .is_empty());
}

#[test]
fn label_resolves_to_id_in_after_and_queue_graph() {
    let env = TestEnv::new();
    let store = env.open_store();
    let base = env.enqueue_with_options(&env.repo_a, Some("base"), None, &["history"]);
    let by_label =
        env.enqueue_with_options(&env.repo_a, Some("by-label"), Some("base"), &["history"]);
    let mixed = env.enqueue_with_options(
        &env.repo_a,
        None,
        Some(&format!("base,{by_label},{base}")),
        &["history"],
    );
    assert_eq!(
        store
            .get_queue_job(by_label)
            .unwrap()
            .unwrap()
            .depends_on_json
            .as_deref(),
        Some(format!("[{base}]").as_str())
    );
    assert_eq!(
        store
            .get_queue_job(mixed)
            .unwrap()
            .unwrap()
            .depends_on_json
            .as_deref(),
        Some(format!("[{base},{by_label}]").as_str())
    );

    let plan_path = env.state_dir.join("plan.json");
    fs::write(
        &plan_path,
        format!(
            r#"{{"schema_version": 1, "nodes": [
              {{"label": "g1", "repo": "{}", "args": ["history"], "after": ["base", {by_label}]}},
              {{"label": "g2", "repo": "{}", "args": ["history"], "after": ["g1", "base"]}}
            ]}}"#,
            env.repo_a.display(),
            env.repo_b.display()
        ),
    )
    .unwrap();
    let out = env.flow(
        env._dir.path(),
        &["queue", "graph", plan_path.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "graph failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mapping: std::collections::BTreeMap<&str, i64> = stdout
        .lines()
        .map(|line| {
            let (label, id) = line.split_once(" -> ").expect("label -> id line");
            (label, id.parse::<i64>().expect("numeric id"))
        })
        .collect();
    let g1 = mapping["g1"];
    let g2 = mapping["g2"];
    assert_eq!(
        store
            .get_queue_job(g1)
            .unwrap()
            .unwrap()
            .depends_on_json
            .as_deref(),
        Some(format!("[{base},{by_label}]").as_str())
    );
    assert_eq!(
        store
            .get_queue_job(g2)
            .unwrap()
            .unwrap()
            .depends_on_json
            .as_deref(),
        Some(format!("[{base},{g1}]").as_str())
    );
}

#[cfg(unix)]
#[test]
fn blocked_pending_job_does_not_consume_slot_while_another_repo_proceeds() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let repo_c = env._dir.path().join("repo-c");
    fs::create_dir_all(&repo_c).unwrap();

    let blocker_done = env.state_dir.join("blocker-done");
    let other_done = env.state_dir.join("other-done");
    let dependent_done = env.state_dir.join("dependent-done");

    // `blocker` cannot finish until `other` starts on repo-c. If `dependent`
    // (which is blocked on `blocker`) consumed a slot, `other` would never start.
    let script_blocker = format!(
        "i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; echo done > '{}'",
        other_done.display(),
        blocker_done.display()
    );
    let script_other = format!("echo done > '{}'", other_done.display());
    let script_dependent = format!(
        "[ -f '{}' ] || exit 9; [ -f '{}' ] || exit 9; echo done > '{}'",
        blocker_done.display(),
        other_done.display(),
        dependent_done.display()
    );

    let blocker =
        env.enqueue_with_options(&env.repo_b, Some("blocker"), None, &["-c", &script_blocker]);
    let dependent = env.enqueue_with_options(
        &env.repo_a,
        Some("dependent"),
        Some("blocker"),
        &["-c", &script_dependent],
    );
    let other = env.enqueue(&repo_c, &["-c", &script_other]);
    assert!(blocker < dependent && dependent < other);

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        0,
        2,
    )
    .unwrap();

    for id in [blocker, dependent, other] {
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(
            job.status, "done",
            "job #{id} last_error={:?}",
            job.last_error
        );
    }
    assert!(dependent_done.exists());
}

#[cfg(unix)]
#[test]
fn queue_slots_two_with_dependencies() {
    use flow::cli::queue::run_queue_with_exe_options;

    let _shutdown_lock = SHUTDOWN_TEST_LOCK.lock().unwrap();
    let env = TestEnv::new();
    let store = env.open_store();
    let start_a = env.state_dir.join("start-a");
    let start_b = env.state_dir.join("start-b");
    let join_done = env.state_dir.join("join-done");

    let script_a = format!(
        "echo start > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; true",
        start_a.display(),
        start_b.display()
    );
    let script_b = format!(
        "echo start > '{}'; i=0; while [ ! -f '{}' ]; do sleep 0.05; i=$((i+1)); [ $i -gt 60 ] && exit 9; done; true",
        start_b.display(),
        start_a.display()
    );
    let root_a = env.enqueue_with_options(&env.repo_a, Some("root-a"), None, &["-c", &script_a]);
    let root_b = env.enqueue_with_options(&env.repo_b, Some("root-b"), None, &["-c", &script_b]);
    let join = env.enqueue_with_options(
        &env.repo_a,
        Some("join"),
        Some(&format!("{root_a},{root_b}")),
        &["-c", &format!("echo done > '{}'", join_done.display())],
    );

    run_queue_with_exe_options(
        &store,
        &env.state_dir,
        Path::new("/bin/sh"),
        false,
        false,
        true,
        0,
        2,
    )
    .unwrap();

    for id in [root_a, root_b, join] {
        let job = store.get_queue_job(id).unwrap().unwrap();
        assert_eq!(
            job.status, "done",
            "job #{id} last_error={:?}",
            job.last_error
        );
    }
    assert!(
        start_a.exists() && start_b.exists(),
        "roots did not overlap"
    );
    assert!(join_done.exists());
    let join_job = store.get_queue_job(join).unwrap().unwrap();
    assert_ran_after(
        &join_job,
        store
            .get_queue_job(root_a)
            .unwrap()
            .unwrap()
            .finished_at
            .as_deref(),
    );
    assert_ran_after(
        &join_job,
        store
            .get_queue_job(root_b)
            .unwrap()
            .unwrap()
            .finished_at
            .as_deref(),
    );
}

#[test]
fn queue_retry_preserves_dependencies_and_label_rules() {
    let env = TestEnv::new();
    let store = env.open_store();
    let dep = env.enqueue(&env.repo_a, &["history"]);
    store.mark_queue_job_running(dep, "dep.log").unwrap();
    store.finish_queue_job(dep, "done", None).unwrap();

    let failed = env.enqueue_with_options(
        &env.repo_a,
        Some("build"),
        Some(&dep.to_string()),
        &["history"],
    );
    store.mark_queue_job_running(failed, "failed.log").unwrap();
    store
        .finish_queue_job(failed, "failed", Some("boom"))
        .unwrap();

    let out = env.flow(&env.repo_a, &["queue", "retry", &failed.to_string()]);
    assert!(
        out.status.success(),
        "retry failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let retry_id = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<i64>()
        .unwrap();
    let retried = store.get_queue_job(retry_id).unwrap().unwrap();
    assert_eq!(retried.status, "pending");
    assert_eq!(retried.retried_from_job_id, Some(failed));
    assert_eq!(retried.label.as_deref(), Some("build"));
    assert_eq!(
        retried.depends_on_json.as_deref(),
        Some(format!("[{dep}]").as_str())
    );

    assert!(store.delete_queue_job(retry_id).unwrap());
    let _active = env.enqueue_with_options(&env.repo_a, Some("build"), None, &["history"]);
    let out = env.flow(&env.repo_a, &["queue", "retry", &failed.to_string()]);
    assert!(
        out.status.success(),
        "second retry failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let retry2_id = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<i64>()
        .unwrap();
    let retried2 = store.get_queue_job(retry2_id).unwrap().unwrap();
    assert_eq!(retried2.label, None);
    assert_eq!(
        retried2.depends_on_json.as_deref(),
        Some(format!("[{dep}]").as_str())
    );
}

#[test]
fn queue_verbose_renders_label_and_after_and_json_exposes_them() {
    let env = TestEnv::new();
    let base = env.enqueue_with_options(&env.repo_a, Some("base"), None, &["--dry-run", "first"]);
    let dependent = env.enqueue_with_options(
        &env.repo_a,
        Some("ship"),
        Some("base"),
        &["--dry-run", "second"],
    );

    let plain = env.flow(&env.repo_a, &["queue"]);
    assert!(plain.status.success());
    let plain_stdout = String::from_utf8_lossy(&plain.stdout);
    assert!(!plain_stdout.contains("label="));
    assert!(!plain_stdout.contains("after="));

    let verbose = env.flow(&env.repo_a, &["queue", "--verbose"]);
    assert!(verbose.status.success());
    let verbose_stdout = String::from_utf8_lossy(&verbose.stdout);
    assert!(
        verbose_stdout.contains("label=base"),
        "stdout={verbose_stdout}"
    );
    assert!(
        verbose_stdout.contains("label=ship"),
        "stdout={verbose_stdout}"
    );
    assert!(
        verbose_stdout.contains(&format!("after={base}")),
        "stdout={verbose_stdout}"
    );

    let json = assert_json_without_banner(&env.flow(&env.repo_a, &["queue", "--json"]));
    assert_eq!(json["schema_version"], 1);
    let jobs = json["jobs"].as_array().unwrap();
    for job in jobs {
        assert_queue_job_json_fields(job);
    }
    let dep_json = jobs.iter().find(|j| j["id"] == dependent).unwrap();
    assert_eq!(dep_json["label"], "ship");
    assert_eq!(dep_json["depends_on_json"], format!("[{base}]"));
}

#[test]
fn enqueue_graph_has_parity_with_queue_graph() {
    let env_enqueue = TestEnv::new();
    let env_queue = TestEnv::new();
    let env_json = TestEnv::new();

    for env in [&env_enqueue, &env_queue, &env_json] {
        fs::create_dir_all(env.repo_a.join("part-1")).unwrap();
        fs::create_dir_all(env.repo_a.join("part-2")).unwrap();
        let plan = format!(
            r#"{{"schema_version": 1, "nodes": [
              {{"label": "first", "repo": "{}", "args": ["--dry-run", "first"]}},
              {{"label": "second", "repo": "{}", "args": ["history"], "after": ["first"]}}
            ]}}"#,
            env.repo_a.join("part-1").display(),
            env.repo_a.join("part-2").display()
        );
        fs::write(env.state_dir.join("plan.json"), plan).unwrap();
    }

    let plan_enqueue = env_enqueue.state_dir.join("plan.json");
    let plan_queue = env_queue.state_dir.join("plan.json");
    let plan_json = env_json.state_dir.join("plan.json");

    let out_enqueue = env_enqueue.flow(
        &env_enqueue.repo_a,
        &["enqueue", "--graph", plan_enqueue.to_str().unwrap()],
    );
    assert!(
        out_enqueue.status.success(),
        "enqueue --graph failed: {}",
        String::from_utf8_lossy(&out_enqueue.stderr)
    );
    let out_queue = env_queue.flow(
        &env_queue.repo_a,
        &["queue", "graph", plan_queue.to_str().unwrap()],
    );
    assert!(
        out_queue.status.success(),
        "queue graph failed: {}",
        String::from_utf8_lossy(&out_queue.stderr)
    );
    let enqueue_stdout = String::from_utf8_lossy(&out_enqueue.stdout);
    let queue_stdout = String::from_utf8_lossy(&out_queue.stdout);
    assert_eq!(enqueue_stdout, queue_stdout);
    assert_eq!(enqueue_stdout, "first -> 1\nsecond -> 2\n");
    assert!(String::from_utf8_lossy(&out_enqueue.stderr).contains("flow v"));

    let json_out = assert_json_without_banner(&env_json.flow(
        &env_json.repo_a,
        &["queue", "graph", plan_json.to_str().unwrap(), "--json"],
    ));
    assert_eq!(json_out["schema_version"], 1);
    assert_eq!(json_out["mapping"]["first"], 1);
    assert_eq!(json_out["mapping"]["second"], 2);

    for env in [&env_enqueue, &env_queue, &env_json] {
        let store = env.open_store();
        let jobs = store.list_queue_jobs(usize::MAX).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].label.as_deref(), Some("second"));
        assert_eq!(jobs[0].depends_on_json.as_deref(), Some("[1]"));
        assert_eq!(jobs[1].label.as_deref(), Some("first"));
        assert_eq!(jobs[1].depends_on_json, None);
    }
}

/// Synthetic monorepo inside the test's TempDir: `commons/ant` and the nested
/// `flowstate` repo live under a root marked with `AGENTS.md`, while
/// `sibling-repo` sits outside that monorepo root.
struct Monorepo {
    root: PathBuf,
    ant: PathBuf,
    flowstate: PathBuf,
    sibling: PathBuf,
}

impl Monorepo {
    fn new(env: &TestEnv) -> Self {
        let base = env._dir.path();
        let root = base.join("monorepo");
        let ant = root.join("commons").join("ant");
        let flowstate = root.join("flowstate");
        let sibling = base.join("sibling-repo");
        for dir in [&ant, &flowstate, &sibling] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(root.join("AGENTS.md"), "# monorepo\n").unwrap();
        fs::write(flowstate.join("AGENTS.md"), "# flowstate\n").unwrap();
        Self {
            root,
            ant,
            flowstate,
            sibling,
        }
    }

    fn write_plan(&self, env: &TestEnv, name: &str, nodes: &[(&str, &Path)]) -> PathBuf {
        let json_nodes: Vec<serde_json::Value> = nodes
            .iter()
            .map(|(label, repo)| {
                serde_json::json!({
                    "label": label,
                    "repo": repo.display().to_string(),
                    "args": ["history"]
                })
            })
            .collect();
        let plan = serde_json::json!({ "schema_version": 1, "nodes": json_nodes });
        let path = env.state_dir.join(name);
        fs::write(&path, plan.to_string()).unwrap();
        path
    }
}

fn graph_job_repos_by_label(env: &TestEnv) -> std::collections::HashMap<String, String> {
    env.open_store()
        .list_queue_jobs(usize::MAX)
        .unwrap()
        .into_iter()
        .map(|job| (job.label.expect("labeled node"), job.repo_path))
        .collect()
}

#[test]
fn queue_graph_from_nested_monorepo_repo_accepts_cross_repo_plan() {
    for (subcmd, graph_flag) in [("queue", "graph"), ("enqueue", "--graph")] {
        let env = TestEnv::new();
        let mono = Monorepo::new(&env);
        let plan = mono.write_plan(
            &env,
            "cross-repo.json",
            &[("ant", &mono.ant), ("flow", &mono.flowstate)],
        );
        let out = env.flow(
            &mono.flowstate,
            &[subcmd, graph_flag, plan.to_str().unwrap()],
        );
        assert!(
            out.status.success(),
            "{subcmd} {graph_flag} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("ant -> 1") && stdout.contains("flow -> 2"),
            "unexpected mapping for {subcmd} {graph_flag}: {stdout}"
        );

        let by_label = graph_job_repos_by_label(&env);
        assert_eq!(by_label.len(), 2);
        assert_eq!(
            by_label["ant"],
            fs::canonicalize(&mono.ant).unwrap().display().to_string()
        );
        assert_eq!(
            by_label["flow"],
            fs::canonicalize(&mono.flowstate)
                .unwrap()
                .display()
                .to_string()
        );
    }
}

#[test]
fn queue_graph_from_nested_monorepo_repo_rejects_etc() {
    let env = TestEnv::new();
    let mono = Monorepo::new(&env);
    let plan = mono.write_plan(
        &env,
        "etc.json",
        &[("etc", Path::new("/etc")), ("flow", &mono.flowstate)],
    );
    let plan_str = plan.to_str().unwrap();

    for cmd in [
        vec!["queue", "graph", plan_str],
        vec!["enqueue", "--graph", plan_str],
    ] {
        let out = env.flow(&mono.flowstate, &cmd);
        assert!(!out.status.success(), "accepted /etc via {cmd:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("outside allowed roots"),
            "unexpected stderr for {cmd:?}: {stderr}"
        );
    }
    assert!(env
        .open_store()
        .list_queue_jobs(usize::MAX)
        .unwrap()
        .is_empty());
}

#[test]
fn queue_graph_explicit_allow_root_restricts_and_second_root_admits_sibling() {
    for (subcmd, graph_flag) in [("queue", "graph"), ("enqueue", "--graph")] {
        let env = TestEnv::new();
        let mono = Monorepo::new(&env);
        let plan = mono.write_plan(
            &env,
            "sibling.json",
            &[("ant", &mono.ant), ("sibling", &mono.sibling)],
        );
        let plan_str = plan.to_str().unwrap();
        let mono_str = mono.root.to_str().unwrap();
        let flowstate_str = mono.flowstate.to_str().unwrap();
        let sibling_str = mono.sibling.to_str().unwrap();

        // Explicit --allow-root overrides ancestor monorepo discovery.
        let narrow = env.flow(
            &mono.flowstate,
            &[subcmd, graph_flag, plan_str, "--allow-root", flowstate_str],
        );
        assert!(
            !narrow.status.success(),
            "{subcmd} {graph_flag} ignored --allow-root restriction"
        );
        assert!(
            String::from_utf8_lossy(&narrow.stderr).contains("outside allowed roots"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&narrow.stderr)
        );

        // One explicit root restricts to that root only: sibling is rejected.
        let one_root = env.flow(
            &mono.flowstate,
            &[subcmd, graph_flag, plan_str, "--allow-root", mono_str],
        );
        assert!(
            !one_root.status.success(),
            "{subcmd} {graph_flag} accepted sibling with one root"
        );
        assert!(
            String::from_utf8_lossy(&one_root.stderr).contains("outside allowed roots"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&one_root.stderr)
        );

        // A second --allow-root admits the otherwise-rejected sibling repo.
        let two_roots = env.flow(
            &mono.flowstate,
            &[
                subcmd,
                graph_flag,
                plan_str,
                "--allow-root",
                mono_str,
                "--allow-root",
                sibling_str,
            ],
        );
        assert!(
            two_roots.status.success(),
            "{subcmd} {graph_flag} with two roots failed: stdout={} stderr={}",
            String::from_utf8_lossy(&two_roots.stdout),
            String::from_utf8_lossy(&two_roots.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&two_roots.stdout),
            "ant -> 1\nsibling -> 2\n"
        );

        let by_label = graph_job_repos_by_label(&env);
        assert_eq!(by_label.len(), 2);
        assert_eq!(
            by_label["ant"],
            fs::canonicalize(&mono.ant).unwrap().display().to_string()
        );
        assert_eq!(
            by_label["sibling"],
            fs::canonicalize(&mono.sibling)
                .unwrap()
                .display()
                .to_string()
        );
    }
}
