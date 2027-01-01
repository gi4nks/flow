//! Queue-job persistence, dependency graph, and claim logic (ADR 014/018).
//!
//! Split out of the former monolithic `store/mod.rs`; the public `RunStore`
//! facade and its re-exports are unchanged (see `super`).

use std::collections::{BTreeMap, HashSet};

use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{map_sql, RunStore, QUEUE_COLUMNS};
use crate::error::FlowError;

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

impl RunStore {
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
        self.claim_next_pending_job_where(exclude_repos, |_| true)
    }

    /// Atomically claims the oldest eligible pending job that passes `can_claim`
    /// (used by the parallel queue coordinator to enforce per-provider
    /// `max_concurrent_jobs` caps alongside per-repo exclusivity, ADR 026).
    pub fn claim_next_pending_job_where<F>(
        &self,
        exclude_repos: &HashSet<String>,
        mut can_claim: F,
    ) -> Result<Option<QueueJob>, FlowError>
    where
        F: FnMut(&QueueJob) -> bool,
    {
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
            if !eligible || !can_claim(&job) {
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
