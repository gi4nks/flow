//! Read-only stats snapshot (ADR 017).
//!
//! Opens `runs.db` with `SQLITE_OPEN_READ_ONLY` so reporting can never mutate
//! state. Split out of the former monolithic `store/mod.rs`.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::map_sql;
use crate::error::FlowError;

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
