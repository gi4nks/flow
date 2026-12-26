use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::FlowError;

const SCHEMA_SQL: &str = include_str!("schema.sql");
pub const SCHEMA_VERSION: i32 = 6;

const QUEUE_COLUMNS: &str = "id, repo_path, args_json, status, log_path, run_id,
        created_at, started_at, finished_at, last_error, retried_from_job_id,
        label, depends_on_json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunRecord {
    pub id: String,
    pub project: String,
    pub repo_path: String,
    pub goal: Option<String>,
    pub mode: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RunParams {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<i64>,
    pub thinking_token_budget: Option<i64>,
    pub stream: Option<bool>,
    pub max_turns: Option<i64>,
    pub time_budget_seconds: Option<i64>,
    pub token_budget: Option<i64>,
    pub token_budget_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventRecord {
    pub id: i64,
    pub run_id: String,
    pub seq: i64,
    pub kind: String,
    pub payload_json: String,
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRecord {
    pub id: i64,
    pub run_id: String,
    pub kind: String,
    pub url_or_path: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueJob {
    pub id: i64,
    pub repo_path: String,
    pub args_json: String,
    pub status: String,
    pub log_path: Option<String>,
    pub run_id: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub last_error: Option<String>,
    pub retried_from_job_id: Option<i64>,
    pub label: Option<String>,
    pub depends_on_json: Option<String>,
}

/// One node of an atomic graph submission. `after` entries refer either to
/// `label`s of nodes in the same submission or to existing numeric job IDs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GraphJobNode {
    pub label: Option<String>,
    pub repo_path: String,
    pub args_json: String,
    pub after: Vec<String>,
}

/// Parse the JSON array of dependency job IDs stored in `queue.depends_on_json`.
pub fn parse_depends_on_ids(depends_on_json: Option<&str>) -> Result<Vec<i64>, FlowError> {
    let Some(raw) = depends_on_json else {
        return Ok(Vec::new());
    };
    let ids: Vec<i64> = serde_json::from_str(raw)
        .map_err(|e| FlowError::Usage(format!("invalid depends_on_json '{raw}': {e}")))?;
    if ids.iter().any(|id| *id <= 0) {
        return Err(FlowError::Usage(format!(
            "invalid depends_on_json '{raw}': dependency ids must be positive"
        )));
    }
    Ok(ids)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseTimings {
    pub pack_ms: u64,
    pub llm_ttft_ms: u64,
    pub llm_total_ms: u64,
    pub tools_ms: u64,
    pub verify_ms: u64,
    pub git_ms: u64,
    pub human_wait_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunHistoryEntry {
    pub run: RunRecord,
    pub phase_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseRecord {
    pub id: i64,
    pub run_id: String,
    pub name: String,
    pub runner: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
    pub prompt_tokens: i64,
    pub cached_tokens: i64,
    pub completion_tokens: i64,
    pub reasoning_tokens: i64,
    pub repair_iterations: i64,
    pub pack_ms: i64,
    pub llm_ttft_ms: i64,
    pub llm_total_ms: i64,
    pub tools_ms: i64,
    pub verify_ms: i64,
    pub git_ms: i64,
    pub human_wait_ms: i64,
}

/// Run-level read-only projection for model-centric `flow stats` analytics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatsRunRow {
    pub id: String,
    pub status: String,
    pub phase_runner: Option<String>,
    pub queue_args_json: Option<String>,
}

/// Phase usage/timings projection with its parent run id for model-centric `flow stats`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatsPhaseUsageRow {
    pub run_id: String,
    pub name: String,
    pub runner: String,
    pub status: String,
    pub prompt_tokens: i64,
    pub cached_tokens: i64,
    pub completion_tokens: i64,
    pub reasoning_tokens: i64,
    pub llm_ttft_ms: i64,
    pub llm_total_ms: i64,
}

/// Strictly read-only snapshot of runs and their phase usage for `flow stats`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub runs: Vec<StatsRunRow>,
    pub phases: Vec<StatsPhaseUsageRow>,
}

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

    pub fn create_run(
        &self,
        project: &str,
        repo_path: &str,
        goal: Option<&str>,
        mode: &str,
        status: &str,
    ) -> Result<RunRecord, FlowError> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, project, repo_path, goal, mode, status, now, now],
        )
        .map_err(|e| FlowError::Runner(format!("sqlite insert run: {e}")))?;
        Ok(RunRecord {
            id,
            project: project.to_string(),
            repo_path: repo_path.to_string(),
            goal: goal.map(ToString::to_string),
            mode: mode.to_string(),
            status: status.to_string(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn update_run_status(&self, run_id: &str, status: &str) -> Result<(), FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE runs SET status = ?1, updated_at = ?2
             WHERE id = ?3 AND status = 'running'",
            params![status, now, run_id],
        )
        .map_err(|e| FlowError::Runner(format!("sqlite update run: {e}")))?;
        Ok(())
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project, repo_path, goal, mode, status, created_at, updated_at
                 FROM runs WHERE id = ?1",
            )
            .map_err(|e| FlowError::Runner(format!("sqlite prepare get_run: {e}")))?;
        let mut rows = stmt
            .query(params![run_id])
            .map_err(|e| FlowError::Runner(format!("sqlite query get_run: {e}")))?;
        if let Some(row) = rows
            .next()
            .map_err(|e| FlowError::Runner(format!("sqlite row get_run: {e}")))?
        {
            Ok(Some(RunRecord {
                id: row.get(0).map_err(map_sql)?,
                project: row.get(1).map_err(map_sql)?,
                repo_path: row.get(2).map_err(map_sql)?,
                goal: row.get(3).map_err(map_sql)?,
                mode: row.get(4).map_err(map_sql)?,
                status: row.get(5).map_err(map_sql)?,
                created_at: row.get(6).map_err(map_sql)?,
                updated_at: row.get(7).map_err(map_sql)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project, repo_path, goal, mode, status, created_at, updated_at
                 FROM runs ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(RunRecord {
                    id: row.get(0)?,
                    project: row.get(1)?,
                    repo_path: row.get(2)?,
                    goal: row.get(3)?,
                    mode: row.get(4)?,
                    status: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(map_sql)?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn latest_run_for_repo(&self, repo_path: &str) -> Result<Option<RunRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project, repo_path, goal, mode, status, created_at, updated_at
                 FROM runs WHERE repo_path = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            )
            .map_err(map_sql)?;
        let mut rows = stmt.query(params![repo_path]).map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            Ok(Some(RunRecord {
                id: row.get(0).map_err(map_sql)?,
                project: row.get(1).map_err(map_sql)?,
                repo_path: row.get(2).map_err(map_sql)?,
                goal: row.get(3).map_err(map_sql)?,
                mode: row.get(4).map_err(map_sql)?,
                status: row.get(5).map_err(map_sql)?,
                created_at: row.get(6).map_err(map_sql)?,
                updated_at: row.get(7).map_err(map_sql)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn record_phase_start(
        &self,
        run_id: &str,
        name: &str,
        runner: &str,
    ) -> Result<i64, FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO phases (run_id, name, runner, status, started_at)
             VALUES (?1, ?2, ?3, 'running', ?4)",
            params![run_id, name, runner, now],
        )
        .map_err(map_sql)?;
        Ok(conn.last_insert_rowid())
    }

    pub fn record_phase_end(
        &self,
        phase_id: i64,
        status: &str,
        exit_code: i32,
    ) -> Result<(), FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE phases SET status = ?1, finished_at = ?2, exit_code = ?3 WHERE id = ?4",
            params![status, now, exit_code, phase_id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn append_event(
        &self,
        run_id: &str,
        seq: i64,
        kind: &str,
        payload_json: &str,
    ) -> Result<(), FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO events (run_id, seq, kind, payload_json, ts)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, seq, kind, payload_json, now],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn list_events_since(
        &self,
        run_id: &str,
        after_seq: i64,
    ) -> Result<Vec<EventRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, run_id, seq, kind, payload_json, ts
                 FROM events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq ASC",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![run_id, after_seq], |row| {
                Ok(EventRecord {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    seq: row.get(2)?,
                    kind: row.get(3)?,
                    payload_json: row.get(4)?,
                    ts: row.get(5)?,
                })
            })
            .map_err(map_sql)?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn add_artifact(
        &self,
        run_id: &str,
        kind: &str,
        url_or_path: &str,
        sha256: Option<&str>,
    ) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO artifacts (run_id, kind, url_or_path, sha256) VALUES (?1, ?2, ?3, ?4)",
            params![run_id, kind, url_or_path, sha256],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn list_artifacts(&self, run_id: &str) -> Result<Vec<ArtifactRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, run_id, kind, url_or_path, sha256 FROM artifacts WHERE run_id = ?1",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok(ArtifactRecord {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    kind: row.get(2)?,
                    url_or_path: row.get(3)?,
                    sha256: row.get(4)?,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn list_phases(&self, run_id: &str) -> Result<Vec<PhaseRecord>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, run_id, name, runner, status, started_at, finished_at, exit_code,
                        prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens,
                        repair_iterations,
                        pack_ms, llm_ttft_ms, llm_total_ms, tools_ms, verify_ms, git_ms,
                        human_wait_ms
                 FROM phases WHERE run_id = ?1 ORDER BY id ASC",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok(PhaseRecord {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    name: row.get(2)?,
                    runner: row.get(3)?,
                    status: row.get(4)?,
                    started_at: row.get(5)?,
                    finished_at: row.get(6)?,
                    exit_code: row.get(7)?,
                    prompt_tokens: row.get(8)?,
                    cached_tokens: row.get(9)?,
                    completion_tokens: row.get(10)?,
                    reasoning_tokens: row.get(11)?,
                    repair_iterations: row.get(12)?,
                    pack_ms: row.get(13)?,
                    llm_ttft_ms: row.get(14)?,
                    llm_total_ms: row.get(15)?,
                    tools_ms: row.get(16)?,
                    verify_ms: row.get(17)?,
                    git_ms: row.get(18)?,
                    human_wait_ms: row.get(19)?,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn phase_summary(&self, run_id: &str) -> Result<String, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT name, COUNT(*), SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END)
                 FROM phases WHERE run_id = ?1 GROUP BY name ORDER BY MIN(id)",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                let name: String = row.get(0)?;
                let total: i64 = row.get(1)?;
                let ok: i64 = row.get(2)?;
                Ok(format_phase_count(&name, total, ok))
            })
            .map_err(map_sql)?;
        let mut parts = Vec::new();
        for r in rows {
            parts.push(r.map_err(map_sql)?);
        }
        if let Ok((p, c, o, r, timings)) = conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens),0), COALESCE(SUM(cached_tokens),0),
                    COALESCE(SUM(completion_tokens),0), COALESCE(SUM(reasoning_tokens),0),
                    COALESCE(SUM(pack_ms),0), COALESCE(SUM(llm_ttft_ms),0),
                    COALESCE(SUM(llm_total_ms),0), COALESCE(SUM(tools_ms),0),
                    COALESCE(SUM(verify_ms),0), COALESCE(SUM(git_ms),0),
                    COALESCE(SUM(human_wait_ms),0)
             FROM phases WHERE run_id = ?1",
            params![run_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                    row.get::<_, i64>(3)? as u64,
                    PhaseTimings {
                        pack_ms: row.get::<_, i64>(4)? as u64,
                        llm_ttft_ms: row.get::<_, i64>(5)? as u64,
                        llm_total_ms: row.get::<_, i64>(6)? as u64,
                        tools_ms: row.get::<_, i64>(7)? as u64,
                        verify_ms: row.get::<_, i64>(8)? as u64,
                        git_ms: row.get::<_, i64>(9)? as u64,
                        human_wait_ms: row.get::<_, i64>(10)? as u64,
                    },
                ))
            },
        ) {
            append_usage_and_timings(&mut parts, p, c, o, r, &timings);
        }
        Ok(parts.join(" "))
    }

    pub fn list_runs_with_summaries(
        &self,
        limit: usize,
    ) -> Result<Vec<RunHistoryEntry>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "WITH recent AS (
                     SELECT id, project, repo_path, goal, mode, status, created_at, updated_at
                     FROM runs
                     ORDER BY created_at DESC
                     LIMIT ?1
                 ),
                 phase_counts AS (
                     SELECT run_id, name,
                            COUNT(*) AS total,
                            SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END) AS ok,
                            MIN(id) AS first_id
                     FROM phases
                     WHERE run_id IN (SELECT id FROM recent)
                     GROUP BY run_id, name
                 ),
                 phase_totals AS (
                     SELECT run_id,
                            COALESCE(SUM(prompt_tokens), 0) AS prompt_tokens,
                            COALESCE(SUM(cached_tokens), 0) AS cached_tokens,
                            COALESCE(SUM(completion_tokens), 0) AS completion_tokens,
                            COALESCE(SUM(reasoning_tokens), 0) AS reasoning_tokens,
                            COALESCE(SUM(pack_ms), 0) AS pack_ms,
                            COALESCE(SUM(llm_ttft_ms), 0) AS llm_ttft_ms,
                            COALESCE(SUM(llm_total_ms), 0) AS llm_total_ms,
                            COALESCE(SUM(tools_ms), 0) AS tools_ms,
                            COALESCE(SUM(verify_ms), 0) AS verify_ms,
                            COALESCE(SUM(git_ms), 0) AS git_ms,
                            COALESCE(SUM(human_wait_ms), 0) AS human_wait_ms
                     FROM phases
                     WHERE run_id IN (SELECT id FROM recent)
                     GROUP BY run_id
                 )
                 SELECT r.id, r.project, r.repo_path, r.goal, r.mode, r.status,
                        r.created_at, r.updated_at,
                        pc.name, pc.total, pc.ok,
                        COALESCE(pt.prompt_tokens, 0), COALESCE(pt.cached_tokens, 0),
                        COALESCE(pt.completion_tokens, 0), COALESCE(pt.reasoning_tokens, 0),
                        COALESCE(pt.pack_ms, 0), COALESCE(pt.llm_ttft_ms, 0),
                        COALESCE(pt.llm_total_ms, 0), COALESCE(pt.tools_ms, 0),
                        COALESCE(pt.verify_ms, 0), COALESCE(pt.git_ms, 0),
                        COALESCE(pt.human_wait_ms, 0)
                 FROM recent r
                 LEFT JOIN phase_counts pc ON pc.run_id = r.id
                 LEFT JOIN phase_totals pt ON pt.run_id = r.id
                 ORDER BY r.created_at DESC, pc.first_id ASC",
            )
            .map_err(map_sql)?;

        let mut entries: Vec<RunHistoryEntry> = Vec::new();
        let mut current_parts: Vec<String> = Vec::new();
        let mut current_usage: (u64, u64, u64, u64, PhaseTimings) =
            (0, 0, 0, 0, PhaseTimings::default());

        let mut rows = stmt.query(params![limit as i64]).map_err(map_sql)?;
        while let Some(row) = rows.next().map_err(map_sql)? {
            let run_id: String = row.get(0).map_err(map_sql)?;
            let is_new = entries.last().map(|e| e.run.id != run_id).unwrap_or(true);

            if is_new {
                if let Some(last) = entries.last_mut() {
                    append_usage_and_timings(
                        &mut current_parts,
                        current_usage.0,
                        current_usage.1,
                        current_usage.2,
                        current_usage.3,
                        &current_usage.4,
                    );
                    last.phase_summary = current_parts.join(" ");
                    current_parts.clear();
                }
                entries.push(RunHistoryEntry {
                    run: RunRecord {
                        id: run_id,
                        project: row.get(1).map_err(map_sql)?,
                        repo_path: row.get(2).map_err(map_sql)?,
                        goal: row.get(3).map_err(map_sql)?,
                        mode: row.get(4).map_err(map_sql)?,
                        status: row.get(5).map_err(map_sql)?,
                        created_at: row.get(6).map_err(map_sql)?,
                        updated_at: row.get(7).map_err(map_sql)?,
                    },
                    phase_summary: String::new(),
                });
                current_usage = (
                    row.get::<_, i64>(11).map_err(map_sql)? as u64,
                    row.get::<_, i64>(12).map_err(map_sql)? as u64,
                    row.get::<_, i64>(13).map_err(map_sql)? as u64,
                    row.get::<_, i64>(14).map_err(map_sql)? as u64,
                    PhaseTimings {
                        pack_ms: row.get::<_, i64>(15).map_err(map_sql)? as u64,
                        llm_ttft_ms: row.get::<_, i64>(16).map_err(map_sql)? as u64,
                        llm_total_ms: row.get::<_, i64>(17).map_err(map_sql)? as u64,
                        tools_ms: row.get::<_, i64>(18).map_err(map_sql)? as u64,
                        verify_ms: row.get::<_, i64>(19).map_err(map_sql)? as u64,
                        git_ms: row.get::<_, i64>(20).map_err(map_sql)? as u64,
                        human_wait_ms: row.get::<_, i64>(21).map_err(map_sql)? as u64,
                    },
                );
            }

            if let Some(name) = row.get::<_, Option<String>>(8).map_err(map_sql)? {
                let total: i64 = row.get(9).map_err(map_sql)?;
                let ok: i64 = row.get(10).map_err(map_sql)?;
                current_parts.push(format_phase_count(&name, total, ok));
            }
        }

        if let Some(last) = entries.last_mut() {
            append_usage_and_timings(
                &mut current_parts,
                current_usage.0,
                current_usage.1,
                current_usage.2,
                current_usage.3,
                &current_usage.4,
            );
            last.phase_summary = current_parts.join(" ");
        }

        Ok(entries)
    }

    pub fn record_phase_timings(
        &self,
        phase_id: i64,
        timings: &PhaseTimings,
    ) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE phases
             SET pack_ms = pack_ms + ?1,
                 llm_ttft_ms = llm_ttft_ms + ?2,
                 llm_total_ms = llm_total_ms + ?3,
                 tools_ms = tools_ms + ?4,
                 verify_ms = verify_ms + ?5,
                 git_ms = git_ms + ?6,
                 human_wait_ms = human_wait_ms + ?7
             WHERE id = ?8",
            params![
                timings.pack_ms as i64,
                timings.llm_ttft_ms as i64,
                timings.llm_total_ms as i64,
                timings.tools_ms as i64,
                timings.verify_ms as i64,
                timings.git_ms as i64,
                timings.human_wait_ms as i64,
                phase_id
            ],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn record_phase_usage(
        &self,
        phase_id: i64,
        prompt_tokens: u64,
        cached_tokens: u64,
        completion_tokens: u64,
        reasoning_tokens: u64,
    ) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE phases
             SET prompt_tokens = prompt_tokens + ?1,
                 cached_tokens = cached_tokens + ?2,
                 completion_tokens = completion_tokens + ?3,
                 reasoning_tokens = reasoning_tokens + ?4
             WHERE id = ?5",
            params![
                prompt_tokens as i64,
                cached_tokens as i64,
                completion_tokens as i64,
                reasoning_tokens as i64,
                phase_id
            ],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn set_run_params(&self, run_id: &str, params: &RunParams) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE runs
             SET temperature = ?2,
                 top_p = ?3,
                 max_tokens = ?4,
                 thinking_token_budget = ?5,
                 stream = ?6,
                 max_turns = ?7,
                 time_budget_seconds = ?8,
                 token_budget = ?9,
                 token_budget_seconds = ?10
             WHERE id = ?1",
            params![
                run_id,
                params.temperature,
                params.top_p,
                params.max_tokens,
                params.thinking_token_budget,
                params.stream.map(i64::from),
                params.max_turns,
                params.time_budget_seconds,
                params.token_budget,
                params.token_budget_seconds,
            ],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn get_run_params(&self, run_id: &str) -> Result<Option<RunParams>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT temperature, top_p, max_tokens, thinking_token_budget, stream,
                        max_turns, time_budget_seconds, token_budget, token_budget_seconds
                 FROM runs WHERE id = ?1",
            )
            .map_err(map_sql)?;
        let mut rows = stmt.query(params![run_id]).map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            Ok(Some(RunParams {
                temperature: row.get(0).map_err(map_sql)?,
                top_p: row.get(1).map_err(map_sql)?,
                max_tokens: row.get(2).map_err(map_sql)?,
                thinking_token_budget: row.get(3).map_err(map_sql)?,
                stream: row
                    .get::<_, Option<i64>>(4)
                    .map_err(map_sql)?
                    .map(|v| v != 0),
                max_turns: row.get(5).map_err(map_sql)?,
                time_budget_seconds: row.get(6).map_err(map_sql)?,
                token_budget: row.get(7).map_err(map_sql)?,
                token_budget_seconds: row.get(8).map_err(map_sql)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn increment_repair_iterations(&self, phase_id: i64) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE phases SET repair_iterations = repair_iterations + 1 WHERE id = ?1",
            params![phase_id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    /// Increment `repair_iterations` for the currently running phase of `run_id`
    /// (used when a verify→fix retry is triggered during the step loop).
    pub fn increment_running_phase_repair(&self, run_id: &str) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE phases SET repair_iterations = repair_iterations + 1
             WHERE run_id = ?1 AND status = 'running'",
            params![run_id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn mark_running_interrupted(&self) -> Result<usize, FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE runs SET status = 'interrupted', updated_at = ?1
                 WHERE status IN ('running', 'waiting_approval')",
                params![now],
            )
            .map_err(map_sql)?;
        Ok(changed)
    }

    pub fn enqueue_job(&self, repo_path: &str, args_json: &str) -> Result<i64, FlowError> {
        self.insert_pending_job(None, repo_path, args_json, None, None)
    }

    /// Enqueue a job with an optional unique active `label` and a JSON array of
    /// dependency job IDs in `depends_on_json`.
    pub fn enqueue_job_with_deps(
        &self,
        repo_path: &str,
        args_json: &str,
        label: Option<&str>,
        depends_on_json: Option<&str>,
    ) -> Result<i64, FlowError> {
        self.insert_pending_job(None, repo_path, args_json, label, depends_on_json)
    }

    pub fn enqueue_retry_job(
        &self,
        retried_from_job_id: i64,
        repo_path: &str,
        args_json: &str,
    ) -> Result<i64, FlowError> {
        self.enqueue_retry_job_with_deps(retried_from_job_id, repo_path, args_json, None, None)
    }

    /// Enqueue a retry preserving its dependency array and, when still unique,
    /// its original label.
    pub fn enqueue_retry_job_with_deps(
        &self,
        retried_from_job_id: i64,
        repo_path: &str,
        args_json: &str,
        label: Option<&str>,
        depends_on_json: Option<&str>,
    ) -> Result<i64, FlowError> {
        self.insert_pending_job(
            Some(retried_from_job_id),
            repo_path,
            args_json,
            label,
            depends_on_json,
        )
    }

    fn insert_pending_job(
        &self,
        retried_from_job_id: Option<i64>,
        repo_path: &str,
        args_json: &str,
        label: Option<&str>,
        depends_on_json: Option<&str>,
    ) -> Result<i64, FlowError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql)?;
        if let Some(label) = label {
            let exists: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM queue
                     WHERE label = ?1 AND status IN ('pending', 'running')",
                    params![label],
                    |row| row.get(0),
                )
                .map_err(map_sql)?;
            if exists > 0 {
                return Err(FlowError::Usage(format!(
                    "active queue job with label '{label}' already exists"
                )));
            }
        }
        tx.execute(
            "INSERT INTO queue (repo_path, args_json, status, created_at, retried_from_job_id,
                                label, depends_on_json)
             VALUES (?1, ?2, 'pending', ?3, ?4, ?5, ?6)",
            params![
                repo_path,
                args_json,
                now,
                retried_from_job_id,
                label,
                depends_on_json
            ],
        )
        .map_err(map_sql)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(map_sql)?;
        Ok(id)
    }

    /// Labels currently owned by pending or running queue jobs.
    pub fn active_job_labels(&self) -> Result<HashSet<String>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT label FROM queue
                 WHERE label IS NOT NULL AND status IN ('pending', 'running')",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_sql)?;
        let mut out = HashSet::new();
        for r in rows {
            out.insert(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    /// Atomically submit every graph node in one `BEGIN IMMEDIATE` transaction,
    /// resolving `after` labels (both intra-graph and existing job labels) to IDs.
    /// Returns `(label, id)` pairs for labeled nodes in submission order.
    pub fn submit_graph_jobs(
        &self,
        nodes: &[GraphJobNode],
    ) -> Result<Vec<(String, i64)>, FlowError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql)?;
        let now = Utc::now().to_rfc3339();

        let mut labels = BTreeMap::new();
        for (idx, node) in nodes.iter().enumerate() {
            if let Some(label) = &node.label {
                if label.trim().is_empty() {
                    return Err(FlowError::Usage("graph node label cannot be empty".into()));
                }
                if label.parse::<i64>().is_ok() {
                    return Err(FlowError::Usage(format!(
                        "graph node label '{label}' cannot be numeric"
                    )));
                }
                if labels.insert(label.clone(), idx).is_some() {
                    return Err(FlowError::Usage(format!(
                        "duplicate graph node label '{label}'"
                    )));
                }
            }
        }
        let active_labels: HashSet<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT label FROM queue
                     WHERE label IS NOT NULL AND status IN ('pending', 'running')",
                )
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(map_sql)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sql)?;
            rows.into_iter().collect()
        };
        for label in labels.keys() {
            if active_labels.contains(label) {
                return Err(FlowError::Usage(format!(
                    "active queue job with label '{label}' already exists"
                )));
            }
        }

        let max_id: i64 = tx
            .query_row("SELECT COALESCE(MAX(id), 0) FROM queue", [], |row| {
                row.get(0)
            })
            .map_err(map_sql)?;
        let first_new_id = max_id + 1;
        let mut resolved: Vec<Vec<i64>> = Vec::with_capacity(nodes.len());
        for (idx, node) in nodes.iter().enumerate() {
            let own_id = first_new_id + idx as i64;
            let mut deps = Vec::new();
            for entry in &node.after {
                let dep_id = if let Some(&target_idx) = labels.get(entry) {
                    first_new_id + target_idx as i64
                } else {
                    entry.parse::<i64>().map_err(|_| {
                        FlowError::Usage(format!(
                            "unknown dependency '{entry}' in graph node '{}'",
                            node.label.as_deref().unwrap_or(&own_id.to_string())
                        ))
                    })?
                };
                if dep_id <= 0 {
                    return Err(FlowError::Usage(format!(
                        "invalid dependency id {dep_id} in graph node"
                    )));
                }
                if dep_id == own_id {
                    return Err(FlowError::Usage(format!(
                        "graph node '{}' cannot depend on itself",
                        node.label.as_deref().unwrap_or(&own_id.to_string())
                    )));
                }
                if dep_id < first_new_id {
                    let status: Option<String> = tx
                        .query_row(
                            "SELECT status FROM queue WHERE id = ?1",
                            params![dep_id],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(map_sql)?;
                    match status.as_deref() {
                        None => {
                            return Err(FlowError::Usage(format!(
                                "dependency job #{dep_id} not found"
                            )));
                        }
                        Some(s @ ("failed" | "cancelled" | "interrupted")) => {
                            return Err(FlowError::Usage(format!(
                                "dependency job #{dep_id} did not complete ({s})"
                            )));
                        }
                        _ => {}
                    }
                }
                if !deps.contains(&dep_id) {
                    deps.push(dep_id);
                }
            }
            deps.sort_unstable();
            resolved.push(deps);
        }

        detect_graph_cycles(nodes, &resolved, first_new_id)?;

        let mut mapping = Vec::new();
        for (idx, node) in nodes.iter().enumerate() {
            let id = first_new_id + idx as i64;
            let depends_on_json = if resolved[idx].is_empty() {
                None
            } else {
                Some(serde_json::to_string(&resolved[idx]).map_err(|e| {
                    FlowError::Usage(format!("failed to serialize dependencies: {e}"))
                })?)
            };
            tx.execute(
                "INSERT INTO queue (id, repo_path, args_json, status, created_at,
                                    label, depends_on_json)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?6)",
                params![
                    id,
                    node.repo_path,
                    node.args_json,
                    now,
                    node.label,
                    depends_on_json
                ],
            )
            .map_err(map_sql)?;
            if let Some(label) = &node.label {
                mapping.push((label.clone(), id));
            }
        }
        tx.commit().map_err(map_sql)?;
        Ok(mapping)
    }

    pub fn list_queue_jobs(&self, limit: usize) -> Result<Vec<QueueJob>, FlowError> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {QUEUE_COLUMNS} FROM queue ORDER BY id DESC LIMIT ?1");
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_queue_job)
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn get_queue_job(&self, id: i64) -> Result<Option<QueueJob>, FlowError> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {QUEUE_COLUMNS} FROM queue WHERE id = ?1");
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let mut rows = stmt.query(params![id]).map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            Ok(Some(row_to_queue_job(row).map_err(map_sql)?))
        } else {
            Ok(None)
        }
    }

    pub fn cancel_queue_job(&self, id: i64) -> Result<bool, FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE queue SET status = 'cancelled', finished_at = ?1
                 WHERE id = ?2 AND status = 'pending'",
                params![now, id],
            )
            .map_err(map_sql)?;
        Ok(changed > 0)
    }

    pub fn next_pending_job(&self) -> Result<Option<QueueJob>, FlowError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending' ORDER BY id ASC LIMIT 1"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let mut rows = stmt.query([]).map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            Ok(Some(row_to_queue_job(row).map_err(map_sql)?))
        } else {
            Ok(None)
        }
    }

    /// Atomically claim the lowest-id eligible pending job outside `exclude_repos`
    /// and mark it running. Dependency checks and failure propagation happen in
    /// the same `BEGIN IMMEDIATE` transaction.
    pub fn claim_next_pending_job(
        &self,
        exclude_repos: &HashSet<String>,
    ) -> Result<Option<QueueJob>, FlowError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql)?;
        propagate_failed_dependencies(&tx, &now)?;
        let (sql, excluded) = pending_candidates_query(exclude_repos);
        let candidates = {
            let mut stmt = tx.prepare(&sql).map_err(map_sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(excluded), row_to_queue_job)
                .map_err(map_sql)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sql)?
        };
        for mut job in candidates {
            let deps = parse_depends_on_ids(job.depends_on_json.as_deref())?;
            let mut eligible = true;
            for dep_id in deps {
                let status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM queue WHERE id = ?1",
                        params![dep_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql)?;
                if !matches!(status.as_deref(), Some("done")) {
                    eligible = false;
                    break;
                }
            }
            if !eligible {
                continue;
            }
            let changed = tx
                .execute(
                    "UPDATE queue SET status = 'running', started_at = ?1
                     WHERE id = ?2 AND status = 'pending'",
                    params![now, job.id],
                )
                .map_err(map_sql)?;
            if changed == 0 {
                continue;
            }
            job.status = "running".to_string();
            job.started_at = Some(now);
            tx.commit().map_err(map_sql)?;
            return Ok(Some(job));
        }
        tx.commit().map_err(map_sql)?;
        Ok(None)
    }

    /// Attach a log path to an already-claimed running job that has no log yet.
    pub fn attach_queue_job_log(&self, id: i64, log_path: &str) -> Result<bool, FlowError> {
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE queue SET log_path = ?1
                 WHERE id = ?2 AND status = 'running' AND log_path IS NULL",
                params![log_path, id],
            )
            .map_err(map_sql)?;
        Ok(changed > 0)
    }

    pub fn mark_queue_job_running(&self, id: i64, log_path: &str) -> Result<bool, FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE queue SET status = 'running', log_path = ?1, started_at = ?2
                 WHERE id = ?3 AND status = 'pending'",
                params![log_path, now, id],
            )
            .map_err(map_sql)?;
        Ok(changed > 0)
    }

    pub fn finish_queue_job(
        &self,
        id: i64,
        status: &str,
        last_error: Option<&str>,
    ) -> Result<(), FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE queue SET status = ?1, finished_at = ?2, last_error = ?3
             WHERE id = ?4 AND status = 'running'",
            params![status, now, last_error, id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn set_queue_job_process(&self, id: i64, pid: i32, pgid: i32) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE queue SET pid = ?1, pgid = ?2 WHERE id = ?3",
            params![pid, pgid, id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn get_queue_job_process(&self, id: i64) -> Result<Option<(i32, i32)>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT pid, pgid FROM queue WHERE id = ?1")
            .map_err(map_sql)?;
        let mut rows = stmt.query(params![id]).map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            let pid: Option<i32> = row.get(0).map_err(map_sql)?;
            let pgid: Option<i32> = row.get(1).map_err(map_sql)?;
            Ok(pid.zip(pgid))
        } else {
            Ok(None)
        }
    }

    pub fn is_queue_job_cancelled(&self, id: i64) -> Result<bool, FlowError> {
        let conn = self.lock_conn()?;
        let cancelled: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(CASE WHEN status = 'cancelled' THEN 1 ELSE 0 END), 0)
                 FROM queue WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        Ok(cancelled != 0)
    }

    pub fn record_queue_job_stale_error(&self, id: i64, err: &str) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE queue SET last_error = ?1 WHERE id = ?2 AND status = 'running'",
            params![err, id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn cancel_running_execution(&self, id: i64) -> Result<bool, FlowError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(map_sql)?;
        let run_id: Option<String> = tx
            .query_row(
                "SELECT run_id FROM queue WHERE id = ?1 AND status = 'running'",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(map_sql)?
            .flatten();
        let changed = tx
            .execute(
                "UPDATE queue SET status = 'cancelled', finished_at = ?1
                 WHERE id = ?2 AND status = 'running'",
                params![now, id],
            )
            .map_err(map_sql)?;
        if changed == 0 {
            return Ok(false);
        }
        if let Some(run_id) = run_id {
            tx.execute(
                "UPDATE runs SET status = 'cancelled', updated_at = ?1
                 WHERE id = ?2 AND status = 'running'",
                params![now, run_id],
            )
            .map_err(map_sql)?;
        }
        tx.commit().map_err(map_sql)?;
        Ok(true)
    }

    pub fn mark_running_queue_interrupted(&self) -> Result<usize, FlowError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE queue SET status = 'interrupted', finished_at = ?1
                 WHERE status = 'running'",
                params![now],
            )
            .map_err(map_sql)?;
        Ok(changed)
    }

    pub fn link_queue_job_run(&self, id: i64, run_id: &str) -> Result<(), FlowError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE queue SET run_id = ?1 WHERE id = ?2",
            params![run_id, id],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn queue_status_counts(&self) -> Result<Vec<(String, i64)>, FlowError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT status, COUNT(*) FROM queue GROUP BY status")
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn list_queue_jobs_filtered(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<QueueJob>, FlowError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {QUEUE_COLUMNS} FROM queue WHERE (?1 IS NULL OR status = ?1)
             ORDER BY CASE status WHEN 'pending' THEN 0 WHEN 'running' THEN 1 WHEN 'interrupted' THEN 2 WHEN 'failed' THEN 3 WHEN 'done' THEN 4 ELSE 5 END, id DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let rows = stmt
            .query_map(params![status, limit as i64], row_to_queue_job)
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn next_pending_job_excluding_repos<S, I>(
        &self,
        failed_repos: I,
    ) -> Result<Option<QueueJob>, FlowError>
    where
        S: AsRef<str>,
        I: IntoIterator<Item = S>,
    {
        let failed: HashSet<String> = failed_repos
            .into_iter()
            .map(|s| s.as_ref().to_string())
            .collect();
        if failed.is_empty() {
            return self.next_pending_job();
        }
        let (sql, excluded) = pending_job_query(&failed);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let mut rows = stmt
            .query(rusqlite::params_from_iter(excluded))
            .map_err(map_sql)?;
        if let Some(row) = rows.next().map_err(map_sql)? {
            Ok(Some(row_to_queue_job(row).map_err(map_sql)?))
        } else {
            Ok(None)
        }
    }

    pub fn remove_queue_job(&self, id: i64) -> Result<bool, FlowError> {
        let conn = self.lock_conn()?;
        let changed = conn
            .execute("DELETE FROM queue WHERE id = ?1", params![id])
            .map_err(map_sql)?;
        Ok(changed > 0)
    }

    pub fn delete_queue_job(&self, id: i64) -> Result<bool, FlowError> {
        self.remove_queue_job(id)
    }
}

fn pending_job_query(exclude_repos: &HashSet<String>) -> (String, Vec<String>) {
    let mut excluded: Vec<String> = exclude_repos.iter().cloned().collect();
    if excluded.is_empty() {
        return (
            format!(
                "SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending' ORDER BY id ASC LIMIT 1"
            ),
            Vec::new(),
        );
    }
    excluded.sort();
    let placeholders = (0..excluded.len())
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    (
        format!(
            "SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending' AND repo_path NOT IN ({placeholders})
             ORDER BY id ASC LIMIT 1"
        ),
        excluded,
    )
}

fn pending_candidates_query(exclude_repos: &HashSet<String>) -> (String, Vec<String>) {
    let mut excluded: Vec<String> = exclude_repos.iter().cloned().collect();
    if excluded.is_empty() {
        return (
            format!("SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending' ORDER BY id ASC"),
            Vec::new(),
        );
    }
    excluded.sort();
    let placeholders = (0..excluded.len())
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    (
        format!(
            "SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending'
             AND repo_path NOT IN ({placeholders}) ORDER BY id ASC"
        ),
        excluded,
    )
}

/// Fail pending jobs with a terminal non-`done` (or missing) dependency and
/// repeat until a fixed point so transitive descendants are failed too.
fn propagate_failed_dependencies(
    tx: &rusqlite::Transaction<'_>,
    now: &str,
) -> Result<usize, FlowError> {
    let mut total = 0;
    loop {
        let candidates = {
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT {QUEUE_COLUMNS} FROM queue WHERE status = 'pending' ORDER BY id ASC"
                ))
                .map_err(map_sql)?;
            let rows = stmt.query_map([], row_to_queue_job).map_err(map_sql)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sql)?
        };
        let mut changed = 0;
        for job in candidates {
            for dep_id in parse_depends_on_ids(job.depends_on_json.as_deref())? {
                let status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM queue WHERE id = ?1",
                        params![dep_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql)?;
                match status.as_deref() {
                    Some("done" | "pending" | "running") => continue,
                    other => {
                        let status_label = other.unwrap_or("missing");
                        let reason =
                            format!("dependency #{dep_id} did not complete ({status_label})");
                        changed += tx
                            .execute(
                                "UPDATE queue SET status = 'failed', finished_at = ?1,
                                 last_error = ?2 WHERE id = ?3 AND status = 'pending'",
                                params![now, reason, job.id],
                            )
                            .map_err(map_sql)?;
                        break;
                    }
                }
            }
        }
        total += changed;
        if changed == 0 {
            return Ok(total);
        }
    }
}

/// Reject cycles in a graph submission. Existing jobs (`id < first_new_id`) are
/// leaves; only intra-submission edges can close a cycle.
fn detect_graph_cycles(
    nodes: &[GraphJobNode],
    resolved: &[Vec<i64>],
    first_new_id: i64,
) -> Result<(), FlowError> {
    let mut deps_by_id = BTreeMap::new();
    let mut names = BTreeMap::new();
    for (idx, node) in nodes.iter().enumerate() {
        let id = first_new_id + idx as i64;
        deps_by_id.insert(id, resolved[idx].clone());
        names.insert(id, node.label.clone().unwrap_or_else(|| format!("#{id}")));
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Visiting,
        Done,
    }
    fn visit(
        id: i64,
        deps_by_id: &BTreeMap<i64, Vec<i64>>,
        names: &BTreeMap<i64, String>,
        states: &mut BTreeMap<i64, State>,
        path: &mut Vec<String>,
    ) -> Result<(), FlowError> {
        match states.get(&id) {
            Some(State::Done) => return Ok(()),
            Some(State::Visiting) => {
                let start = path.iter().position(|n| n == &names[&id]).unwrap_or(0);
                let mut cycle = path[start..].to_vec();
                cycle.push(names[&id].clone());
                return Err(FlowError::Usage(format!(
                    "dependency cycle detected: {}",
                    cycle.join(" -> ")
                )));
            }
            None => {}
        }
        states.insert(id, State::Visiting);
        path.push(names[&id].clone());
        if let Some(deps) = deps_by_id.get(&id) {
            for &dep in deps {
                if deps_by_id.contains_key(&dep) {
                    visit(dep, deps_by_id, names, states, path)?;
                }
            }
        }
        path.pop();
        states.insert(id, State::Done);
        Ok(())
    }
    let mut states = BTreeMap::new();
    let mut path = Vec::new();
    for id in deps_by_id.keys().copied() {
        visit(id, &deps_by_id, &names, &mut states, &mut path)?;
    }
    Ok(())
}

fn row_to_queue_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueueJob> {
    Ok(QueueJob {
        id: row.get(0)?,
        repo_path: row.get(1)?,
        args_json: row.get(2)?,
        status: row.get(3)?,
        log_path: row.get(4)?,
        run_id: row.get(5)?,
        created_at: row.get(6)?,
        started_at: row.get(7)?,
        finished_at: row.get(8)?,
        last_error: row.get(9)?,
        retried_from_job_id: row.get(10)?,
        label: row.get(11)?,
        depends_on_json: row.get(12)?,
    })
}

fn format_phase_count(name: &str, total: i64, ok: i64) -> String {
    if total == ok {
        format!("{name}:{total}")
    } else {
        format!("{name}:{ok}/{total}")
    }
}

pub fn format_phase_timings(timings: &PhaseTimings) -> Option<String> {
    let mut fields = Vec::new();
    if timings.pack_ms > 0 {
        fields.push(format!("pack:{}ms", timings.pack_ms));
    }
    if timings.llm_ttft_ms > 0 {
        fields.push(format!("ttft:{}ms", timings.llm_ttft_ms));
    }
    if timings.llm_total_ms > 0 {
        fields.push(format!("llm:{}ms", timings.llm_total_ms));
    }
    if timings.tools_ms > 0 {
        fields.push(format!("tools:{}ms", timings.tools_ms));
    }
    if timings.verify_ms > 0 {
        fields.push(format!("verify:{}ms", timings.verify_ms));
    }
    if timings.git_ms > 0 {
        fields.push(format!("git:{}ms", timings.git_ms));
    }
    if timings.human_wait_ms > 0 {
        fields.push(format!("wait:{}ms", timings.human_wait_ms));
    }
    if fields.is_empty() {
        None
    } else {
        Some(format!("t={}", fields.join(",")))
    }
}

fn append_usage_and_timings(
    parts: &mut Vec<String>,
    p: u64,
    c: u64,
    o: u64,
    r: u64,
    timings: &PhaseTimings,
) {
    if p + o > 0 {
        parts.push(crate::ui::format_usage_line(p, c, o, r).trim().to_string());
    }
    if let Some(t) = format_phase_timings(timings) {
        parts.push(t);
    }
}

fn map_sql(e: rusqlite::Error) -> FlowError {
    FlowError::Runner(format!("sqlite error: {e}"))
}

/// Strictly read-only snapshot of runs and phase usage for runs created within the last `days` days.
///
/// Opens the database once with `SQLITE_OPEN_READ_ONLY` so no migrations, indexes, or pragmas
/// can modify `runs.db`. The SQL `created_at >= ?1` predicate is a coarse lexical prefilter
/// (one day of margin covers RFC3339 offsets); the exact instant cutoff is applied in Rust
/// so `Z` and `+00:00` representations of the same instant are handled identically.
pub fn read_stats_snapshot_since(db_path: &Path, days: i64) -> Result<StatsSnapshot, FlowError> {
    if days <= 0 {
        return Err(FlowError::Usage("days must be greater than 0".into()));
    }
    let cutoff = Utc::now()
        .checked_sub_signed(Duration::days(days))
        .ok_or_else(|| FlowError::Usage("days cutoff overflow".into()))?;
    let coarse_cutoff = cutoff
        .checked_sub_signed(Duration::days(1))
        .ok_or_else(|| FlowError::Usage("days cutoff overflow".into()))?
        .to_rfc3339();

    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| FlowError::Config(format!("failed to open sqlite db read-only: {e}")))?;

    let mut runs_stmt = conn
        .prepare(
            "SELECT r.id, r.status,
                    (SELECT p.runner FROM phases p
                     WHERE p.run_id = r.id AND p.runner != ''
                     ORDER BY p.id LIMIT 1),
                    (SELECT q.args_json FROM queue q
                     WHERE q.run_id = r.id
                     ORDER BY q.id LIMIT 1),
                    r.created_at
             FROM runs r
             WHERE r.created_at >= ?1
             ORDER BY r.id",
        )
        .map_err(map_sql)?;
    let run_rows = runs_stmt
        .query_map(params![coarse_cutoff], |row| {
            Ok((
                StatsRunRow {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    phase_runner: row.get(2)?,
                    queue_args_json: row.get(3)?,
                },
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(map_sql)?;
    let mut runs = Vec::new();
    for row in run_rows {
        let (stats, created_at) = row.map_err(map_sql)?;
        let created_at = DateTime::parse_from_rfc3339(&created_at)
            .map_err(|e| FlowError::Runner(format!("invalid run created_at: {e}")))?;
        if created_at.with_timezone(&Utc) >= cutoff {
            runs.push(stats);
        }
    }

    let mut phases_stmt = conn
        .prepare(
            "SELECT p.run_id, p.name, p.runner, p.status,
                    p.prompt_tokens, p.cached_tokens, p.completion_tokens, p.reasoning_tokens,
                    p.llm_ttft_ms, p.llm_total_ms, r.created_at
             FROM phases p JOIN runs r ON p.run_id = r.id
             WHERE r.created_at >= ?1
             ORDER BY p.id",
        )
        .map_err(map_sql)?;
    let phase_rows = phases_stmt
        .query_map(params![coarse_cutoff], |row| {
            Ok((
                StatsPhaseUsageRow {
                    run_id: row.get(0)?,
                    name: row.get(1)?,
                    runner: row.get(2)?,
                    status: row.get(3)?,
                    prompt_tokens: row.get(4)?,
                    cached_tokens: row.get(5)?,
                    completion_tokens: row.get(6)?,
                    reasoning_tokens: row.get(7)?,
                    llm_ttft_ms: row.get(8)?,
                    llm_total_ms: row.get(9)?,
                },
                row.get::<_, String>(10)?,
            ))
        })
        .map_err(map_sql)?;
    let mut phases = Vec::new();
    for row in phase_rows {
        let (stats, created_at) = row.map_err(map_sql)?;
        let created_at = DateTime::parse_from_rfc3339(&created_at)
            .map_err(|e| FlowError::Runner(format!("invalid run created_at: {e}")))?;
        if created_at.with_timezone(&Utc) >= cutoff {
            phases.push(stats);
        }
    }

    Ok(StatsSnapshot { runs, phases })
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
