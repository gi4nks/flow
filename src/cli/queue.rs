use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::config::{expand_tilde, load_resolved_config};
use crate::error::FlowError;
use crate::store::{QueueJob, RunStore};

use super::write_stdout_line;

pub const FLOW_QUEUE_JOB_ID_ENV: &str = "FLOW_QUEUE_JOB_ID";
const DEFAULT_LIST_LIMIT: usize = 20;
const ELIGIBLE_SCAN_LIMIT: usize = 1000;
const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(1);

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

pub fn enqueue(global_path: Option<&Path>, cwd: &Path, args: &[String]) -> Result<i64, FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let id = enqueue_in_store(&store, cwd, args)?;
    write_stdout_line(&id.to_string())?;
    Ok(id)
}

pub fn enqueue_in_store(store: &RunStore, cwd: &Path, args: &[String]) -> Result<i64, FlowError> {
    if args.is_empty() {
        return Err(FlowError::Usage(
            "no flow arguments provided; usage: flow enqueue -- <flow args...>".into(),
        ));
    }
    let repo_dir = fs::canonicalize(cwd)
        .map_err(|e| FlowError::Usage(format!("invalid repo path '{}': {e}", cwd.display())))?;
    if !repo_dir.is_dir() {
        return Err(FlowError::Usage(format!(
            "repo path is not a directory: {}",
            repo_dir.display()
        )));
    }
    let args_json = serde_json::to_string(args)
        .map_err(|e| FlowError::Usage(format!("failed to serialize args: {e}")))?;
    store.enqueue_job(&repo_dir.display().to_string(), &args_json)
}

pub fn list(global_path: Option<&Path>, cwd: &Path) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    let jobs = store.list_queue_jobs(DEFAULT_LIST_LIMIT)?;
    if jobs.is_empty() {
        write_stdout_line(&format!(
            "No queued jobs recorded in {}.",
            db_path.display()
        ))?;
    } else {
        for job in &jobs {
            write_stdout_line(&format_queue_job(job))?;
        }
    }
    Ok(())
}

pub fn cancel(global_path: Option<&Path>, cwd: &Path, id: i64) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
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

pub fn run_queue(
    global_path: Option<&Path>,
    cwd: &Path,
    watch: bool,
    stop_on_fail: bool,
) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let state_dir = state_dir_for_db(&db_path);
    let store = RunStore::open(&db_path)?;
    let exe = std::env::current_exe()
        .map_err(|e| FlowError::Runner(format!("failed to resolve current executable: {e}")))?;
    run_queue_with_exe(&store, &state_dir, &exe, watch, stop_on_fail)
}

pub fn run_queue_with_exe(
    store: &RunStore,
    state_dir: &Path,
    exe: &Path,
    watch: bool,
    stop_on_fail: bool,
) -> Result<(), FlowError> {
    let _lock = QueueLock::try_acquire(&state_dir.join("queue.lock"))?;
    let recovered = store.mark_running_queue_interrupted()?;
    if recovered > 0 {
        let _ = write_stdout_line(&format!(
            "Recovered {recovered} stale running queue job(s) as interrupted."
        ));
    }

    let logs_dir = state_dir.join("queue-logs");
    fs::create_dir_all(&logs_dir)?;

    let mut failed_repos: HashSet<String> = HashSet::new();
    loop {
        let maybe_job = next_eligible_pending_job(store, &failed_repos)?;
        let Some(job) = maybe_job else {
            if watch {
                std::thread::sleep(WATCH_POLL_INTERVAL);
                continue;
            }
            break;
        };

        let ok = execute_job(store, &logs_dir, exe, &job)?;
        if !ok && stop_on_fail {
            failed_repos.insert(job.repo_path);
        }
    }

    Ok(())
}

fn next_eligible_pending_job(
    store: &RunStore,
    failed_repos: &HashSet<String>,
) -> Result<Option<QueueJob>, FlowError> {
    if failed_repos.is_empty() {
        return store.next_pending_job();
    }
    let mut jobs = store.list_queue_jobs(ELIGIBLE_SCAN_LIMIT)?;
    jobs.reverse();
    Ok(jobs
        .into_iter()
        .find(|j| j.status == "pending" && !failed_repos.contains(&j.repo_path)))
}

fn execute_job(
    store: &RunStore,
    logs_dir: &Path,
    exe: &Path,
    job: &QueueJob,
) -> Result<bool, FlowError> {
    let args: Vec<String> = match serde_json::from_str(&job.args_json) {
        Ok(a) => a,
        Err(e) => {
            store.finish_queue_job(job.id, "failed", Some(&format!("invalid args_json: {e}")))?;
            return Ok(false);
        }
    };

    let log_path = logs_dir.join(format!("{}.log", job.id));
    let log_file = File::create(&log_path)?;
    let stderr_file = log_file.try_clone()?;

    store.mark_queue_job_running(job.id, &log_path.display().to_string())?;

    let status = Command::new(exe)
        .args(&args)
        .current_dir(&job.repo_path)
        .env(FLOW_QUEUE_JOB_ID_ENV, job.id.to_string())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file))
        .status();

    match status {
        Ok(s) if s.success() => {
            store.finish_queue_job(job.id, "done", None)?;
            Ok(true)
        }
        Ok(s) => {
            let err = format!("exit status: {s}");
            store.finish_queue_job(job.id, "failed", Some(&err))?;
            Ok(false)
        }
        Err(e) => {
            let err = format!("spawn error: {e}");
            store.finish_queue_job(job.id, "failed", Some(&err))?;
            Ok(false)
        }
    }
}

pub fn format_queue_job(job: &QueueJob) -> String {
    let cmd = serde_json::from_str::<Vec<String>>(&job.args_json)
        .map(|args| args.join(" "))
        .unwrap_or_else(|_| job.args_json.clone());
    let short_cmd = if cmd.chars().count() > 80 {
        format!("{}...", cmd.chars().take(77).collect::<String>())
    } else {
        cmd
    };

    let mut parts = vec![format!(
        "#{} [{}] {} — {}",
        job.id, job.status, job.repo_path, short_cmd
    )];
    if let Some(run_id) = &job.run_id {
        parts.push(format!("run={run_id}"));
    }
    if let Some(log_path) = &job.log_path {
        parts.push(format!("log={log_path}"));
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

    #[test]
    fn enqueue_rejects_empty_args_and_invalid_repo() {
        let (dir, store) = open_test_store();
        assert!(enqueue_in_store(&store, dir.path(), &[]).is_err());
        let missing = dir.path().join("does-not-exist");
        assert!(enqueue_in_store(&store, &missing, &["history".into()]).is_err());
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
        let id = enqueue_in_store(&store, &repo, &args).unwrap();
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
    fn cancel_handles_pending_missing_and_non_pending() {
        let (dir, store) = open_test_store();
        let id = enqueue_in_store(&store, dir.path(), &["history".into()]).unwrap();
        cancel_in_store(&store, id).unwrap();
        assert_eq!(
            store.get_queue_job(id).unwrap().unwrap().status,
            "cancelled"
        );
        assert!(cancel_in_store(&store, id).is_err());
        assert!(cancel_in_store(&store, 9999).is_err());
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

        let stale = enqueue_in_store(&store, &repo_a, &["-c".into(), "exit 0".into()]).unwrap();
        store.mark_queue_job_running(stale, "old.log").unwrap();

        // Job 1 (repo A): fails
        let j1 = enqueue_in_store(
            &store,
            &repo_a,
            &["-c".into(), "echo fail-a $FLOW_QUEUE_JOB_ID; exit 3".into()],
        )
        .unwrap();
        // Job 2 (repo A): should be skipped due to --stop-on-fail scoped to repo A
        let j2 = enqueue_in_store(
            &store,
            &repo_a,
            &["-c".into(), "echo should-not-run".into()],
        )
        .unwrap();
        // Job 3 (repo B): should still run and succeed
        let j3 = enqueue_in_store(
            &store,
            &repo_b,
            &["-c".into(), "echo ok-b $FLOW_QUEUE_JOB_ID; pwd".into()],
        )
        .unwrap();

        run_queue_with_exe(&store, dir.path(), Path::new("/bin/sh"), false, true).unwrap();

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
}
