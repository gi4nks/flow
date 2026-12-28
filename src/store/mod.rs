use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::FlowError;

const SCHEMA_SQL: &str = include_str!("schema.sql");
pub const SCHEMA_VERSION: i32 = 6;

const QUEUE_COLUMNS: &str = "id, repo_path, args_json, status, log_path, run_id,
        created_at, started_at, finished_at, last_error, retried_from_job_id,
        label, depends_on_json";

mod queue;
mod runs;
mod stats;

pub use queue::{parse_depends_on_ids, GraphJobNode, QueueJob};
pub use runs::{
    format_phase_timings, ArtifactRecord, EventRecord, PhaseRecord, PhaseTimings, RunHistoryEntry,
    RunParams, RunRecord,
};
pub use stats::{read_stats_snapshot_since, StatsPhaseUsageRow, StatsRunRow, StatsSnapshot};

#[derive(Debug, Clone)]
pub struct RunStore {
    conn: Arc<Mutex<Connection>>,
}

impl RunStore {
    pub fn open(db_path: &Path) -> Result<Self, FlowError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)
            .map_err(|e| FlowError::Config(format!("failed to open sqlite db: {e}")))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| FlowError::Config(format!("failed to set WAL mode: {e}")))?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| FlowError::Config(format!("failed to set busy_timeout: {e}")))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| FlowError::Config(format!("failed to set synchronous mode: {e}")))?;

        let current_version: i32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| FlowError::Config(format!("failed to read user_version: {e}")))?;

        if current_version < SCHEMA_VERSION {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| FlowError::Config(format!("failed to migrate schema: {e}")))?;
            if current_version < 1 {
                for col in [
                    "prompt_tokens",
                    "cached_tokens",
                    "completion_tokens",
                    "reasoning_tokens",
                    "repair_iterations",
                ] {
                    let _ = conn.execute(
                        &format!("ALTER TABLE phases ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"),
                        [],
                    );
                }
                for col in [
                    "temperature REAL",
                    "top_p REAL",
                    "max_tokens INTEGER",
                    "thinking_token_budget INTEGER",
                    "stream INTEGER",
                    "max_turns INTEGER",
                    "time_budget_seconds INTEGER",
                    "token_budget INTEGER",
                    "token_budget_seconds INTEGER",
                ] {
                    let _ = conn.execute(&format!("ALTER TABLE runs ADD COLUMN {col}"), []);
                }
            }
            if current_version < 2 {
                for col in [
                    "pack_ms",
                    "llm_ttft_ms",
                    "llm_total_ms",
                    "tools_ms",
                    "verify_ms",
                    "git_ms",
                    "human_wait_ms",
                ] {
                    let _ = conn.execute(
                        &format!("ALTER TABLE phases ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"),
                        [],
                    );
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_phases_run_id ON phases(run_id)",
                    [],
                )
                .map_err(|e| {
                    FlowError::Config(format!("failed to create idx_phases_run_id: {e}"))
                })?;
            }
            if current_version < 4 {
                let mut stmt = conn.prepare("PRAGMA table_info(queue)").map_err(map_sql)?;
                let columns = stmt
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(map_sql)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql)?;
                for col in ["pid", "pgid"] {
                    if !columns.iter().any(|c| c == col) {
                        conn.execute(&format!("ALTER TABLE queue ADD COLUMN {col} INTEGER"), [])
                            .map_err(map_sql)?;
                    }
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_queue_status_repo_id ON queue(status, repo_path, id)",
                    [],
                )
                .map_err(|e| {
                    FlowError::Config(format!("failed to create idx_queue_status_repo_id: {e}"))
                })?;
            }
            if current_version < 5 {
                let mut stmt = conn.prepare("PRAGMA table_info(queue)").map_err(map_sql)?;
                let columns = stmt
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(map_sql)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql)?;
                if !columns.iter().any(|c| c == "retried_from_job_id") {
                    conn.execute(
                        "ALTER TABLE queue ADD COLUMN retried_from_job_id INTEGER",
                        [],
                    )
                    .map_err(map_sql)?;
                }
            }
            if current_version < 6 {
                let mut stmt = conn.prepare("PRAGMA table_info(queue)").map_err(map_sql)?;
                let columns = stmt
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(map_sql)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql)?;
                for (col, decl) in [("label", "TEXT"), ("depends_on_json", "TEXT")] {
                    if !columns.iter().any(|c| c == col) {
                        conn.execute(&format!("ALTER TABLE queue ADD COLUMN {col} {decl}"), [])
                            .map_err(map_sql)?;
                    }
                }
            }
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(|e| FlowError::Config(format!("failed to set user_version: {e}")))?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_runs_created_at ON runs(created_at)",
            [],
        )
        .map_err(|e| FlowError::Config(format!("failed to create idx_runs_created_at: {e}")))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, FlowError> {
        self.conn
            .lock()
            .map_err(|_| FlowError::Runner("sqlite store mutex poisoned".into()))
    }
}

fn map_sql(e: rusqlite::Error) -> FlowError {
    FlowError::Runner(format!("sqlite error: {e}"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::RunStore;

    #[test]
    fn claim_next_pending_job_fifo_and_attach_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = RunStore::open(&dir.path().join("runs.db")).expect("open");
        let first = store.enqueue_job("/repo/a", "[]").expect("enqueue 1");
        let second = store.enqueue_job("/repo/b", "[]").expect("enqueue 2");
        let third = store.enqueue_job("/repo/c", "[]").expect("enqueue 3");
        assert!(store.cancel_queue_job(third).expect("cancel 3"));

        let job = store
            .claim_next_pending_job(&HashSet::new())
            .expect("claim 1")
            .expect("has pending");
        assert_eq!(job.id, first);
        assert_eq!(job.status, "running");
        assert!(job.started_at.is_some());
        assert_eq!(job.log_path, None);

        // next_pending_job stays read-only.
        let peek = store.next_pending_job().expect("peek").expect("exists");
        assert_eq!(peek.id, second);
        assert_eq!(peek.status, "pending");

        assert!(store
            .attach_queue_job_log(first, "/tmp/queue-logs/1.log")
            .expect("attach log"));
        assert!(!store
            .attach_queue_job_log(first, "/tmp/queue-logs/again.log")
            .expect("attach log twice"));
        assert!(!store
            .attach_queue_job_log(second, "/tmp/queue-logs/2.log")
            .expect("attach log to pending"));
        assert!(!store
            .attach_queue_job_log(third, "/tmp/queue-logs/3.log")
            .expect("attach log to cancelled"));
        assert!(!store
            .mark_queue_job_running(first, "/tmp/queue-logs/override.log")
            .expect("mark running does not override"));

        let job = store
            .claim_next_pending_job(&HashSet::new())
            .expect("claim 2")
            .expect("has pending");
        assert_eq!(job.id, second);
        assert_eq!(job.status, "running");
        assert!(store
            .claim_next_pending_job(&HashSet::new())
            .expect("claim none")
            .is_none());
    }

    #[test]
    fn claim_next_pending_job_excludes_failed_and_in_flight_repos() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = RunStore::open(&dir.path().join("runs.db")).expect("open");
        let a1 = store.enqueue_job("/repo/a", "[]").expect("enqueue a1");
        let b1 = store.enqueue_job("/repo/b", "[]").expect("enqueue b1");
        let a2 = store.enqueue_job("/repo/a", "[]").expect("enqueue a2");
        let c1 = store.enqueue_job("/repo/c", "[]").expect("enqueue c1");
        assert!(store
            .mark_queue_job_running(a1, "/tmp/a1.log")
            .expect("running a1"));
        store
            .finish_queue_job(a1, "failed", Some("exit 1"))
            .expect("finish a1");

        let excluded = HashSet::from(["/repo/a".to_string(), "/repo/b".to_string()]);
        let job = store
            .claim_next_pending_job(&excluded)
            .expect("claim")
            .expect("eligible");
        assert_eq!(job.id, c1);
        assert_eq!(job.status, "running");
        assert!(job.started_at.is_some());

        assert!(store
            .next_pending_job_excluding_repos(["/repo/a", "/repo/b", "/repo/c"])
            .expect("peek")
            .is_none());
        let all = HashSet::from([
            "/repo/a".to_string(),
            "/repo/b".to_string(),
            "/repo/c".to_string(),
        ]);
        assert!(store
            .claim_next_pending_job(&all)
            .expect("claim none")
            .is_none());

        // b1 and a2 remain pending; a2 can be claimed once /repo/a is allowed again.
        let peek = store.next_pending_job().expect("peek").expect("exists");
        assert_eq!(peek.id, b1);
        assert_eq!(peek.status, "pending");
        let job = store
            .claim_next_pending_job(&HashSet::from(["/repo/b".to_string()]))
            .expect("claim a2")
            .expect("eligible");
        assert_eq!(job.id, a2);
    }

    #[test]
    fn claim_next_pending_job_concurrent_handles_never_duplicate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("runs.db");
        let seed = RunStore::open(&db_path).expect("open seed");
        let mut expected = Vec::new();
        for i in 0..24 {
            expected.push(
                seed.enqueue_job(&format!("/repo/{i}"), "[]")
                    .expect("enqueue"),
            );
        }
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let db_path = db_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                let store = RunStore::open(&db_path).expect("open worker");
                barrier.wait();
                let mut claimed = Vec::new();
                while let Some(job) = store
                    .claim_next_pending_job(&HashSet::new())
                    .expect("claim")
                {
                    assert_eq!(job.status, "running");
                    assert!(job.started_at.is_some());
                    claimed.push(job.id);
                }
                claimed
            }));
        }
        let mut all = Vec::new();
        for handle in handles {
            all.extend(handle.join().expect("join"));
        }
        all.sort_unstable();
        expected.sort_unstable();
        assert_eq!(all, expected);
    }

    #[test]
    fn claim_next_pending_job_returns_none_without_eligible_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = RunStore::open(&dir.path().join("runs.db")).expect("open");
        assert!(store
            .claim_next_pending_job(&HashSet::new())
            .expect("claim empty")
            .is_none());

        let id = store.enqueue_job("/repo/a", "[]").expect("enqueue");
        let excluded = HashSet::from(["/repo/a".to_string()]);
        assert!(store
            .claim_next_pending_job(&excluded)
            .expect("claim excluded")
            .is_none());

        assert!(store
            .mark_queue_job_running(id, "/tmp/a.log")
            .expect("mark"));
        assert!(store
            .claim_next_pending_job(&HashSet::new())
            .expect("claim running only")
            .is_none());
    }

    #[test]
    fn mark_queue_job_running_only_claims_pending() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = RunStore::open(&dir.path().join("runs.db")).expect("open");

        let pending_id = store.enqueue_job("/repo/a", "[]").expect("enqueue pending");
        let cancelled_id = store
            .enqueue_job("/repo/b", "[]")
            .expect("enqueue cancelled");
        assert!(store.cancel_queue_job(cancelled_id).expect("cancel"));

        assert!(!store
            .mark_queue_job_running(cancelled_id, "/tmp/cancelled.log")
            .expect("mark cancelled"));
        assert!(store
            .mark_queue_job_running(pending_id, "/tmp/pending.log")
            .expect("mark pending"));
        assert!(!store
            .mark_queue_job_running(pending_id, "/tmp/again.log")
            .expect("mark already running"));

        let job = store
            .get_queue_job(pending_id)
            .expect("get")
            .expect("exists");
        assert_eq!(job.status, "running");
        assert_eq!(job.log_path.as_deref(), Some("/tmp/pending.log"));
        assert!(job.started_at.is_some());
    }

    #[test]
    fn read_stats_snapshot_since_is_read_only_and_links_runs_queue_and_phases() {
        use chrono::{Duration, Utc};
        use rusqlite::{params, Connection, OpenFlags};

        use super::{read_stats_snapshot_since, StatsPhaseUsageRow, StatsRunRow, SCHEMA_VERSION};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("runs.db");
        let days = 7;
        let cutoff = Utc::now() - Duration::days(days);
        let in_z = (cutoff + Duration::minutes(5))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let in_plus = (cutoff + Duration::minutes(6)).to_rfc3339();
        let in_offset = (cutoff + Duration::hours(2))
            .format("%Y-%m-%dT%H:%M:%S-01:00")
            .to_string();
        let out_offset = (cutoff - Duration::hours(1))
            .format("%Y-%m-%dT%H:%M:%S+02:00")
            .to_string();
        let out_plus = (cutoff - Duration::days(2)).to_rfc3339();
        let out_old_z = (cutoff - Duration::days(40))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();

        {
            let store = RunStore::open(&db_path).expect("open v5 db");
            let conn = store.lock_conn().expect("lock conn");
            let version: i32 = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .expect("user_version");
            assert_eq!(version, SCHEMA_VERSION);

            for (id, status, created_at) in [
                ("r_in_z", "completed", in_z.as_str()),
                ("r_in_plus", "failed", in_plus.as_str()),
                ("r_in_offset", "running", in_offset.as_str()),
                ("r_out_offset", "cancelled", out_offset.as_str()),
                ("r_out_plus", "completed", out_plus.as_str()),
                ("r_out_old_z", "stalled", out_old_z.as_str()),
            ] {
                conn.execute(
                    "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
                     VALUES (?1, 'p', '/repo', NULL, 'complete', ?2, ?3, ?3)",
                    params![id, status, created_at],
                )
                .expect("insert run");
            }

            // r_in_z has an empty runner phase before its first non-empty runner.
            for (run_id, name, runner, status, p, c, o, r, ttft, total) in [
                ("r_in_z", "pack", "", "running", 0, 0, 0, 0, 0, 0),
                (
                    "r_in_z",
                    "plan",
                    "opencode",
                    "completed",
                    100,
                    40,
                    200,
                    50,
                    120,
                    1000,
                ),
                (
                    "r_in_z",
                    "step",
                    "local-fast",
                    "completed",
                    20,
                    10,
                    30,
                    0,
                    40,
                    300,
                ),
                (
                    "r_in_plus",
                    "step",
                    "agy",
                    "failed",
                    300,
                    150,
                    600,
                    0,
                    80,
                    500,
                ),
                ("r_in_offset", "verify", "", "running", 0, 0, 0, 0, 0, 0),
                (
                    "r_out_offset",
                    "plan",
                    "parmenide",
                    "completed",
                    999,
                    0,
                    999,
                    0,
                    999,
                    999,
                ),
                (
                    "r_out_plus",
                    "step",
                    "pi-dev",
                    "completed",
                    999,
                    0,
                    999,
                    0,
                    999,
                    999,
                ),
                (
                    "r_out_old_z",
                    "step",
                    "opencode",
                    "completed",
                    999,
                    0,
                    999,
                    0,
                    999,
                    999,
                ),
            ] {
                conn.execute(
                    "INSERT INTO phases (run_id, name, runner, status, started_at,
                                         prompt_tokens, cached_tokens, completion_tokens,
                                         reasoning_tokens, llm_ttft_ms, llm_total_ms)
                     VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00+00:00', ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![run_id, name, runner, status, p, c, o, r, ttft, total],
                )
                .expect("insert phase");
            }

            for (run_id, args_json) in [
                (Some("r_in_z"), "{\"profile\":\"opencode\"}"),
                (Some("r_in_z"), "{\"profile\":\"local-fast\"}"),
                (None, "{\"profile\":\"unlinked\"}"),
                (Some("r_in_offset"), "{\"profile\":\"native:parmenide\"}"),
                (Some("r_out_plus"), "{\"profile\":\"pi-dev\"}"),
            ] {
                conn.execute(
                    "INSERT INTO queue (repo_path, args_json, status, run_id, created_at)
                     VALUES ('/repo', ?1, 'done', ?2, '2026-01-01T00:00:00+00:00')",
                    params![args_json, run_id],
                )
                .expect("insert queue");
            }
        }

        let before = std::fs::read(&db_path).expect("read db before");
        let snapshot = read_stats_snapshot_since(&db_path, days).expect("read stats snapshot");
        assert_eq!(
            snapshot.runs,
            vec![
                StatsRunRow {
                    id: "r_in_offset".into(),
                    status: "running".into(),
                    phase_runner: None,
                    queue_args_json: Some("{\"profile\":\"native:parmenide\"}".into()),
                },
                StatsRunRow {
                    id: "r_in_plus".into(),
                    status: "failed".into(),
                    phase_runner: Some("agy".into()),
                    queue_args_json: None,
                },
                StatsRunRow {
                    id: "r_in_z".into(),
                    status: "completed".into(),
                    phase_runner: Some("opencode".into()),
                    queue_args_json: Some("{\"profile\":\"opencode\"}".into()),
                },
            ]
        );
        assert_eq!(
            snapshot.phases,
            vec![
                StatsPhaseUsageRow {
                    run_id: "r_in_z".into(),
                    name: "pack".into(),
                    runner: "".into(),
                    status: "running".into(),
                    prompt_tokens: 0,
                    cached_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    llm_ttft_ms: 0,
                    llm_total_ms: 0,
                },
                StatsPhaseUsageRow {
                    run_id: "r_in_z".into(),
                    name: "plan".into(),
                    runner: "opencode".into(),
                    status: "completed".into(),
                    prompt_tokens: 100,
                    cached_tokens: 40,
                    completion_tokens: 200,
                    reasoning_tokens: 50,
                    llm_ttft_ms: 120,
                    llm_total_ms: 1000,
                },
                StatsPhaseUsageRow {
                    run_id: "r_in_z".into(),
                    name: "step".into(),
                    runner: "local-fast".into(),
                    status: "completed".into(),
                    prompt_tokens: 20,
                    cached_tokens: 10,
                    completion_tokens: 30,
                    reasoning_tokens: 0,
                    llm_ttft_ms: 40,
                    llm_total_ms: 300,
                },
                StatsPhaseUsageRow {
                    run_id: "r_in_plus".into(),
                    name: "step".into(),
                    runner: "agy".into(),
                    status: "failed".into(),
                    prompt_tokens: 300,
                    cached_tokens: 150,
                    completion_tokens: 600,
                    reasoning_tokens: 0,
                    llm_ttft_ms: 80,
                    llm_total_ms: 500,
                },
                StatsPhaseUsageRow {
                    run_id: "r_in_offset".into(),
                    name: "verify".into(),
                    runner: "".into(),
                    status: "running".into(),
                    prompt_tokens: 0,
                    cached_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    llm_ttft_ms: 0,
                    llm_total_ms: 0,
                },
            ]
        );

        // Widening the window includes previously out-of-window runs/phases,
        // still excluding the 40-day-old Z run.
        let wider = read_stats_snapshot_since(&db_path, 30).expect("read stats 30d");
        assert_eq!(wider.runs.len(), 5);
        assert_eq!(wider.phases.len(), 7);
        assert!(wider.phases.iter().all(|p| p.run_id != "r_out_old_z"));
        assert!(wider.runs.iter().any(|r| r.id == "r_out_plus"
            && r.queue_args_json.as_deref() == Some("{\"profile\":\"pi-dev\"}")));
        assert!(read_stats_snapshot_since(&db_path, 0).is_err());
        assert!(read_stats_snapshot_since(&db_path, -1).is_err());

        let after = std::fs::read(&db_path).expect("read db after");
        assert_eq!(
            before, after,
            "read_stats_snapshot_since must not modify runs.db bytes"
        );

        let ro = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("read-only open");
        let version: i32 = ro
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, SCHEMA_VERSION);
    }
}
