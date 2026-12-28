//! Run/phase/event/artifact persistence (runs.db domain: runs).
//!
//! Split out of the former monolithic `store/mod.rs`; the public `RunStore`
//! facade and its re-exports are unchanged (see `super`).

use chrono::Utc;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{map_sql, RunStore};
use crate::error::FlowError;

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

impl RunStore {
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
