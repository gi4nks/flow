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

    // --status done lists all three completed jobs plus the summary line.
    let done = env.flow(&env.repo_a, &["queue", "--status", "done"]);
    assert!(done.status.success());
    let out = String::from_utf8_lossy(&done.stdout);
    assert!(out.contains(&format!("#{id1} [done]")));
    assert!(out.contains(&format!("#{id2} [done]")));
    assert!(out.contains(&format!("#{id3} [done]")));
    assert!(out.contains("Summary: pending=0 running=0 failed=0 interrupted=0 done=3 cancelled=0"));

    // --limit caps rows (newest first).
    let limited = env.flow(&env.repo_a, &["queue", "--limit", "2"]);
    assert!(limited.status.success());
    let out = String::from_utf8_lossy(&limited.stdout);
    assert!(out.contains(&format!("#{id3} [done]")));
    assert!(out.contains(&format!("#{id2} [done]")));
    assert!(!out.contains(&format!("#{id1} [done]")));
    assert!(out.contains("done=2"));

    // Cancelled jobs are visible via --status cancelled only.
    let id4 = env.enqueue(&env.repo_a, &["history"]);
    let cancel = env.flow(&env.repo_a, &["queue", "cancel", &id4.to_string()]);
    assert!(cancel.status.success());
    let cancelled = env.flow(&env.repo_a, &["queue", "--status", "cancelled"]);
    assert!(cancelled.status.success());
    let out = String::from_utf8_lossy(&cancelled.stdout);
    assert!(out.contains(&format!("#{id4} [cancelled]")));
    assert!(!out.contains(&format!("#{id1} [done]")));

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
    assert_eq!(job.status, "failed");
    assert_eq!(
        job.last_error.as_deref(),
        Some("job is no longer pending (cancelled?)")
    );
}

#[test]
fn tee_stream_single_writer_interleaving_keeps_intact_ansi_stripped_lines() {
    use std::io::{self, Read};
    use std::sync::{Arc, Barrier, Mutex};

    use flow::cli::queue::{strip_ansi, tee_stream};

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
        expected.push(format!("stdout-{i:04}"));
        expected.push(format!("stderr-{i:04}"));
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
    assert!(!log_bytes.contains(&0x1b), "ANSI leaked into shared log");
    let log_text = String::from_utf8(log_bytes).unwrap();
    let mut lines: Vec<&str> = log_text.lines().collect();
    lines.sort_unstable();
    expected.sort();
    let expected_refs: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(lines, expected_refs);
    // Independently confirm every recorded line is exactly strip_ansi of a raw line.
    let mut raw_lines: Vec<Vec<u8>> = stdout_payload
        .split(|b| *b == b'\n')
        .chain(stderr_payload.split(|b| *b == b'\n'))
        .filter(|line| !line.is_empty())
        .map(strip_ansi)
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
