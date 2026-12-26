use std::collections::HashSet;

use flow::store::{PhaseTimings, RunParams, RunStore, SCHEMA_VERSION};
use rusqlite::Connection;
use tempfile::tempdir;

#[test]
fn store_migrations_events_pagination_and_interrupted_recovery() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("runs.db");

    // Open twice to verify idempotent migrations
    let store = RunStore::open(&db_path).expect("open 1");
    drop(store);
    let store = RunStore::open(&db_path).expect("open 2");

    let run = store
        .create_run("my-app", "/tmp/my-app", Some("Fix bug"), "full", "running")
        .expect("create run");
    let phase_id = store
        .record_phase_start(&run.id, "plan", "pi-dev")
        .expect("phase start");
    store
        .record_phase_end(phase_id, "completed", 0)
        .expect("phase end");

    store
        .append_event(&run.id, 1, "info", r#"{"msg":"one"}"#)
        .expect("ev1");
    store
        .append_event(&run.id, 2, "info", r#"{"msg":"two"}"#)
        .expect("ev2");
    store
        .append_event(&run.id, 3, "info", r#"{"msg":"three"}"#)
        .expect("ev3");

    let tail = store.list_events_since(&run.id, 1).expect("events since 1");
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0].seq, 2);
    assert_eq!(tail[1].seq, 3);

    store
        .add_artifact(
            &run.id,
            "picot",
            "http://localhost:3030/document/abc",
            Some("deadbeef"),
        )
        .expect("artifact");
    assert_eq!(store.list_artifacts(&run.id).expect("list").len(), 1);

    let changed = store.mark_running_interrupted().expect("mark interrupted");
    assert_eq!(changed, 1);
    let updated = store.get_run(&run.id).expect("get").expect("exists");
    assert_eq!(updated.status, "interrupted");
}

#[test]
fn store_run_params_and_repair_iterations() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("runs.db");
    let store = RunStore::open(&db_path).expect("open");

    let run = store
        .create_run("my-app", "/tmp/my-app", None, "full", "running")
        .expect("create run");

    // Backward-compatible: unset params read as all-None.
    let params = store
        .get_run_params(&run.id)
        .expect("params")
        .expect("exists");
    assert_eq!(params, RunParams::default());

    let params = RunParams {
        temperature: Some(0.2),
        top_p: Some(0.9),
        max_tokens: Some(4096),
        thinking_token_budget: Some(1024),
        stream: Some(true),
        max_turns: Some(10),
        time_budget_seconds: Some(600),
        token_budget: Some(32_768),
        token_budget_seconds: Some(1200),
    };
    store.set_run_params(&run.id, &params).expect("set params");

    let read = store
        .get_run_params(&run.id)
        .expect("params")
        .expect("exists");
    assert_eq!(read, params);

    let phase_id = store
        .record_phase_start(&run.id, "fix", "pi-dev")
        .expect("phase start");
    store.increment_repair_iterations(phase_id).expect("inc 1");
    store.increment_repair_iterations(phase_id).expect("inc 2");
    let phases = store.list_phases(&run.id).expect("list phases");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].repair_iterations, 2);
}

#[test]
fn store_phase_usage_accumulates() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("runs.db");
    let store = RunStore::open(&db_path).expect("open");

    let run = store
        .create_run(
            "usage-app",
            dir.path().to_str().unwrap(),
            None,
            "full",
            "running",
        )
        .expect("create run");
    let phase_id = store
        .record_phase_start(&run.id, "fix", "pi-dev")
        .expect("phase start");

    store
        .record_phase_usage(phase_id, 100, 40, 25, 10)
        .expect("usage 1");
    store
        .record_phase_usage(phase_id, 200, 60, 75, 5)
        .expect("usage 2");

    let phases = store.list_phases(&run.id).expect("list phases");
    assert_eq!(phases.len(), 1);
    let phase = &phases[0];
    assert_eq!(phase.prompt_tokens, 300);
    assert_eq!(phase.cached_tokens, 100);
    assert_eq!(phase.completion_tokens, 100);
    assert_eq!(phase.reasoning_tokens, 15);
}

#[test]
fn store_user_version_migration_and_pragmas() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy.db");

    // Seed a legacy v0 schema with user_version = 0 and no timing columns or idx_phases_run_id.
    {
        let conn = Connection::open(&db_path).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE runs (
                id TEXT PRIMARY KEY,
                project TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                goal TEXT,
                mode TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE phases (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                name TEXT NOT NULL,
                runner TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                exit_code INTEGER
            );
            INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
            VALUES ('legacy-1', 'old-app', '/tmp/old', 'Legacy goal', 'full', 'completed', '2025-01-01T00:00:00Z', '2025-01-01T00:01:00Z');
            INSERT INTO phases (run_id, name, runner, status, started_at, finished_at, exit_code)
            VALUES ('legacy-1', 'plan', 'pi-dev', 'completed', '2025-01-01T00:00:00Z', '2025-01-01T00:00:30Z', 0);
            PRAGMA user_version = 0;",
        )
        .expect("seed legacy");
    }

    // First open migrates to SCHEMA_VERSION and applies pragmas.
    let store = RunStore::open(&db_path).expect("open migrated");
    let phases = store.list_phases("legacy-1").expect("list legacy phases");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].prompt_tokens, 0);
    assert_eq!(phases[0].pack_ms, 0);
    assert_eq!(phases[0].llm_ttft_ms, 0);
    assert_eq!(phases[0].llm_total_ms, 0);
    assert_eq!(phases[0].tools_ms, 0);
    assert_eq!(phases[0].verify_ms, 0);
    assert_eq!(phases[0].git_ms, 0);
    assert_eq!(phases[0].human_wait_ms, 0);
    drop(store);

    // Reopen is idempotent and preserves user_version and index.
    let _store = RunStore::open(&db_path).expect("reopen migrated");
    let conn = Connection::open(&db_path).expect("inspect db");
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);

    let index_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_phases_run_id'",
            [],
            |row| row.get(0),
        )
        .expect("index check");
    assert_eq!(index_count, 1);
}

#[test]
fn store_phase_timings_accumulate() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("timings.db");
    let store = RunStore::open(&db_path).expect("open");

    let run = store
        .create_run(
            "timing-app",
            "/tmp/timing",
            Some("Measure"),
            "full",
            "running",
        )
        .expect("create run");
    let phase_id = store
        .record_phase_start(&run.id, "step", "native")
        .expect("phase start");

    store
        .record_phase_timings(
            phase_id,
            &PhaseTimings {
                pack_ms: 10,
                llm_ttft_ms: 40,
                llm_total_ms: 200,
                tools_ms: 30,
                verify_ms: 150,
                git_ms: 12,
                human_wait_ms: 500,
            },
        )
        .expect("timings 1");
    store
        .record_phase_timings(
            phase_id,
            &PhaseTimings {
                pack_ms: 5,
                llm_ttft_ms: 20,
                llm_total_ms: 100,
                tools_ms: 15,
                verify_ms: 50,
                git_ms: 8,
                human_wait_ms: 250,
            },
        )
        .expect("timings 2");

    let phases = store.list_phases(&run.id).expect("list phases");
    assert_eq!(phases.len(), 1);
    let p = &phases[0];
    assert_eq!(p.pack_ms, 15);
    assert_eq!(p.llm_ttft_ms, 60);
    assert_eq!(p.llm_total_ms, 300);
    assert_eq!(p.tools_ms, 45);
    assert_eq!(p.verify_ms, 200);
    assert_eq!(p.git_ms, 20);
    assert_eq!(p.human_wait_ms, 750);
}

#[test]
fn store_list_runs_with_summaries_matches_single_run_and_handles_empty() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("history.db");
    let store = RunStore::open(&db_path).expect("open");

    let run_empty = store
        .create_run("empty-app", "/tmp/empty", None, "plan", "completed")
        .expect("create empty run");
    let run_rich = store
        .create_run(
            "rich-app",
            "/tmp/rich",
            Some("Ship it"),
            "full",
            "completed",
        )
        .expect("create rich run");

    let p_plan = store
        .record_phase_start(&run_rich.id, "plan", "native")
        .expect("plan start");
    store
        .record_phase_usage(p_plan, 100, 50, 40, 0)
        .expect("plan usage");
    store
        .record_phase_end(p_plan, "completed", 0)
        .expect("plan end");

    let p_step1 = store
        .record_phase_start(&run_rich.id, "step", "native")
        .expect("step1 start");
    store
        .record_phase_timings(
            p_step1,
            &PhaseTimings {
                pack_ms: 12,
                llm_total_ms: 340,
                verify_ms: 90,
                ..PhaseTimings::default()
            },
        )
        .expect("step1 timings");
    store
        .record_phase_end(p_step1, "completed", 0)
        .expect("step1 end");

    let p_step2 = store
        .record_phase_start(&run_rich.id, "step", "native")
        .expect("step2 start");
    store
        .record_phase_end(p_step2, "failed", 1)
        .expect("step2 end");

    let entries = store.list_runs_with_summaries(20).expect("list summaries");
    assert_eq!(entries.len(), 2);

    for entry in &entries {
        let expected = store.phase_summary(&entry.run.id).expect("phase_summary");
        assert_eq!(
            entry.phase_summary, expected,
            "mismatch for {}",
            entry.run.id
        );
    }

    let empty_entry = entries
        .iter()
        .find(|e| e.run.id == run_empty.id)
        .expect("empty entry");
    assert_eq!(empty_entry.phase_summary, "");

    let rich_entry = entries
        .iter()
        .find(|e| e.run.id == run_rich.id)
        .expect("rich entry");
    assert!(rich_entry.phase_summary.contains("plan:1"));
    assert!(rich_entry.phase_summary.contains("step:1/2"));
    assert!(rich_entry
        .phase_summary
        .contains("t=pack:12ms,llm:340ms,verify:90ms"));
}

#[test]
fn store_queue_fifo_cancel_link_and_interrupted_recovery() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("queue.db");
    let store = RunStore::open(&db_path).expect("open");

    let id1 = store
        .enqueue_job("/repo/a", r#"["plan","first"]"#)
        .expect("enqueue 1");
    let id2 = store
        .enqueue_job("/repo/b", r#"["fix","second"]"#)
        .expect("enqueue 2");
    let id3 = store
        .enqueue_job("/repo/a", r#"["step"]"#)
        .expect("enqueue 3");
    assert!(id1 < id2 && id2 < id3);

    // FIFO returns oldest pending job first.
    let next = store.next_pending_job().expect("next").expect("exists");
    assert_eq!(next.id, id1);
    assert_eq!(next.repo_path, "/repo/a");
    assert_eq!(next.args_json, r#"["plan","first"]"#);
    assert_eq!(next.status, "pending");

    // Cancel pending job 2; cannot cancel non-pending later.
    assert!(store.cancel_queue_job(id2).expect("cancel id2"));
    assert!(!store.cancel_queue_job(id2).expect("cancel id2 twice"));
    let job2 = store.get_queue_job(id2).expect("get id2").expect("exists");
    assert_eq!(job2.status, "cancelled");
    assert!(job2.finished_at.is_some());

    // Mark job 1 running, link a run, then verify stale running recovery.
    assert!(store
        .mark_queue_job_running(id1, "/tmp/queue-logs/1.log")
        .expect("mark running"));
    assert!(!store.cancel_queue_job(id1).expect("cannot cancel running"));
    let run = store
        .create_run("a", "/repo/a", Some("first"), "plan", "running")
        .expect("create run");
    store.link_queue_job_run(id1, &run.id).expect("link run");

    let job1 = store.get_queue_job(id1).expect("get id1").expect("exists");
    assert_eq!(job1.status, "running");
    assert_eq!(job1.log_path.as_deref(), Some("/tmp/queue-logs/1.log"));
    assert_eq!(job1.run_id.as_deref(), Some(run.id.as_str()));
    assert!(job1.started_at.is_some());

    // Next pending skips running (id1) and cancelled (id2).
    let next = store.next_pending_job().expect("next").expect("exists");
    assert_eq!(next.id, id3);

    // Recover stale running jobs -> interrupted.
    let recovered = store
        .mark_running_queue_interrupted()
        .expect("recover running");
    assert_eq!(recovered, 1);
    let job1_after = store.get_queue_job(id1).expect("get id1").expect("exists");
    assert_eq!(job1_after.status, "interrupted");
    assert!(job1_after.finished_at.is_some());

    // Finish job 3 with error.
    assert!(store
        .mark_queue_job_running(id3, "/tmp/queue-logs/3.log")
        .expect("run id3"));
    store
        .finish_queue_job(id3, "failed", Some("exit code 1"))
        .expect("finish id3");
    let job3 = store.get_queue_job(id3).expect("get id3").expect("exists");
    assert_eq!(job3.status, "failed");
    assert_eq!(job3.last_error.as_deref(), Some("exit code 1"));
    assert!(job3.finished_at.is_some());

    assert!(store.next_pending_job().expect("none left").is_none());
    let jobs = store.list_queue_jobs(10).expect("list");
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0].id, id3);
    assert_eq!(jobs[1].id, id2);
    assert_eq!(jobs[2].id, id1);
}

#[test]
fn store_queue_helpers_remove_filtered_and_repo_exclusion() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("queue.db");
    let store = RunStore::open(&db_path).expect("open");

    let id1 = store
        .enqueue_job("/repo/a", r#"["history"]"#)
        .expect("enqueue 1");
    let id2 = store
        .enqueue_job("/repo/a", r#"["plan"]"#)
        .expect("enqueue 2");
    let id3 = store
        .enqueue_job("/repo/b", r#"["verify"]"#)
        .expect("enqueue 3");

    // Unfiltered listing returns everything, newest first.
    let all = store.list_queue_jobs_filtered(None, 10).expect("list all");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id, id3);
    assert_eq!(all[2].id, id1);

    // Limit caps rows.
    let capped = store
        .list_queue_jobs_filtered(None, 2)
        .expect("list capped");
    assert_eq!(capped.len(), 2);
    assert_eq!(capped[0].id, id3);
    assert_eq!(capped[1].id, id2);

    // Status filter matches only pending jobs so far.
    let pending = store
        .list_queue_jobs_filtered(Some("pending"), 10)
        .expect("list pending");
    assert_eq!(pending.len(), 3);
    let done = store
        .list_queue_jobs_filtered(Some("done"), 10)
        .expect("list done");
    assert!(done.is_empty());

    // Repo exclusion skips jobs whose repo already failed.
    let mut exclude = HashSet::new();
    exclude.insert("/repo/a".to_string());
    let next = store
        .next_pending_job_excluding_repos(&exclude)
        .expect("next excluding a")
        .expect("exists");
    assert_eq!(next.id, id3);
    assert_eq!(next.repo_path, "/repo/b");

    // Cancelling id2 makes it visible under the cancelled filter.
    assert!(store.cancel_queue_job(id2).expect("cancel id2"));
    let cancelled = store
        .list_queue_jobs_filtered(Some("cancelled"), 10)
        .expect("list cancelled");
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].id, id2);

    // remove_queue_job deletes the row exactly once.
    assert!(store.remove_queue_job(id1).expect("remove id1"));
    assert!(!store.remove_queue_job(id1).expect("remove id1 again"));
    assert!(store.get_queue_job(id1).expect("get id1").is_none());

    // delete_queue_job is the raw delete used by remove.
    assert!(store.delete_queue_job(id3).expect("delete id3"));
    assert!(!store.delete_queue_job(id3).expect("delete id3 again"));
    assert!(store.get_queue_job(id3).expect("get id3").is_none());

    // Remaining job is untouched.
    let remaining = store
        .list_queue_jobs_filtered(None, 10)
        .expect("list remaining");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, id2);
}

#[test]
fn store_v2_to_v3_migration_creates_queue_table() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v2.db");
    {
        let conn = Connection::open(&db_path).expect("open v2");
        conn.execute_batch(
            "CREATE TABLE runs (
                id TEXT PRIMARY KEY,
                project TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                goal TEXT,
                mode TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE phases (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                name TEXT NOT NULL,
                runner TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                exit_code INTEGER,
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cached_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                repair_iterations INTEGER NOT NULL DEFAULT 0,
                pack_ms INTEGER NOT NULL DEFAULT 0,
                llm_ttft_ms INTEGER NOT NULL DEFAULT 0,
                llm_total_ms INTEGER NOT NULL DEFAULT 0,
                tools_ms INTEGER NOT NULL DEFAULT 0,
                verify_ms INTEGER NOT NULL DEFAULT 0,
                git_ms INTEGER NOT NULL DEFAULT 0,
                human_wait_ms INTEGER NOT NULL DEFAULT 0
            );
            PRAGMA user_version = 2;",
        )
        .expect("seed v2");
    }

    let store = RunStore::open(&db_path).expect("migrate v2->v3");
    let id = store
        .enqueue_job("/repo/migrated", r#"["queue"]"#)
        .expect("enqueue after migration");
    assert!(id > 0);
    drop(store);

    let conn = Connection::open(&db_path).expect("inspect db");
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 5);
}

#[test]
fn store_queue_status_counts_and_active_first_ordering() {
    use std::collections::HashMap;

    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("counts.db");
    let store = RunStore::open(&db_path).expect("open");

    // Empty queue produces zero rows.
    assert!(store
        .queue_status_counts()
        .expect("empty counts")
        .is_empty());

    let mut ids = Vec::new();
    for i in 1..=8 {
        ids.push(
            store
                .enqueue_job(&format!("/repo/{i}"), r#"["step"]"#)
                .expect("enqueue"),
        );
    }
    let [id1, id2, id3, id4, id5, id6, id7, id8] = [
        ids[0], ids[1], ids[2], ids[3], ids[4], ids[5], ids[6], ids[7],
    ];

    assert!(store
        .mark_queue_job_running(id1, "/tmp/queue/1.log")
        .expect("run 1"));
    store.finish_queue_job(id1, "done", None).expect("finish 1");
    assert!(store
        .mark_queue_job_running(id3, "/tmp/queue/3.log")
        .expect("run 3"));
    store
        .finish_queue_job(id3, "failed", Some("exit code 1"))
        .expect("finish 3");
    assert!(store
        .mark_queue_job_running(id5, "/tmp/queue/5.log")
        .expect("run 5"));
    assert_eq!(
        store.mark_running_queue_interrupted().expect("interrupt 5"),
        1
    );
    assert!(store
        .mark_queue_job_running(id6, "/tmp/queue/6.log")
        .expect("run 6"));
    assert!(store.cancel_queue_job(id7).expect("cancel 7"));
    assert!(store
        .mark_queue_job_running(id8, "/tmp/queue/8.log")
        .expect("run 8"));
    store.finish_queue_job(id8, "done", None).expect("finish 8");

    // Counts cover the whole queue, independent of listing limits, and omit zero-count statuses.
    let counts: HashMap<String, i64> = store
        .queue_status_counts()
        .expect("counts")
        .into_iter()
        .collect();
    assert_eq!(counts.len(), 6);
    assert_eq!(counts.get("pending"), Some(&2));
    assert_eq!(counts.get("running"), Some(&1));
    assert_eq!(counts.get("interrupted"), Some(&1));
    assert_eq!(counts.get("failed"), Some(&1));
    assert_eq!(counts.get("done"), Some(&2));
    assert_eq!(counts.get("cancelled"), Some(&1));
    assert_eq!(counts.values().sum::<i64>(), 8);
    assert_eq!(counts.get("unknown"), None);
    assert_eq!(
        store.list_queue_jobs_filtered(None, 2).expect("page").len(),
        2
    );

    // Active-first ordering: pending, running, interrupted, failed, done, other;
    // id DESC within each status.
    let ordered = store.list_queue_jobs_filtered(None, 20).expect("ordered");
    let ordered_ids: Vec<i64> = ordered.iter().map(|j| j.id).collect();
    assert_eq!(ordered_ids, vec![id4, id2, id6, id5, id3, id8, id1, id7]);

    // Same-status filtering preserves id DESC.
    let done = store
        .list_queue_jobs_filtered(Some("done"), 20)
        .expect("done");
    let done_ids: Vec<i64> = done.iter().map(|j| j.id).collect();
    assert_eq!(done_ids, vec![id8, id1]);

    // A page keeps the active-first priority.
    let page = store.list_queue_jobs_filtered(None, 3).expect("page");
    let page_ids: Vec<i64> = page.iter().map(|j| j.id).collect();
    assert_eq!(page_ids, vec![id4, id2, id6]);
}

#[test]
fn store_status_guards_do_not_overwrite_cancelled_run_or_queue() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("guards.db");
    let store = RunStore::open(&db_path).expect("open");

    let run = store
        .create_run("app", "/repo/a", None, "full", "running")
        .expect("create run");
    store
        .update_run_status(&run.id, "cancelled")
        .expect("cancel run");
    store
        .update_run_status(&run.id, "completed")
        .expect("attempt overwrite");
    assert_eq!(
        store.get_run(&run.id).expect("get").unwrap().status,
        "cancelled"
    );

    let id = store
        .enqueue_job("/repo/a", r#"["history"]"#)
        .expect("enqueue");
    assert!(store
        .mark_queue_job_running(id, "/tmp/guards.log")
        .expect("mark running"));
    store
        .finish_queue_job(id, "cancelled", None)
        .expect("cancel queue");
    let before = store.get_queue_job(id).expect("get").unwrap();
    store
        .finish_queue_job(id, "done", Some("late worker"))
        .expect("attempt overwrite");
    let after = store.get_queue_job(id).expect("get").unwrap();
    assert_eq!(after.status, "cancelled");
    assert_eq!(after.finished_at, before.finished_at);
    assert_eq!(after.last_error, None);
    store
        .record_queue_job_stale_error(id, "stale snapshot")
        .expect("stale error");
    assert_eq!(
        store.get_queue_job(id).expect("get").unwrap().last_error,
        None
    );
}

#[test]
fn store_queue_job_process_persists_pid_and_pgid() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("process.db");
    let store = RunStore::open(&db_path).expect("open");

    let id = store
        .enqueue_job("/repo/a", r#"["history"]"#)
        .expect("enqueue");
    assert_eq!(store.get_queue_job_process(id).expect("none"), None);

    store
        .set_queue_job_process(id, 4321, 4321)
        .expect("set process");
    assert_eq!(
        store.get_queue_job_process(id).expect("get"),
        Some((4321, 4321))
    );
    assert_eq!(store.get_queue_job_process(999).expect("missing"), None);
}

#[test]
fn store_cancel_running_execution_reconciles_linked_run() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("reconcile.db");
    let store = RunStore::open(&db_path).expect("open");

    let id = store
        .enqueue_job("/repo/a", r#"["history"]"#)
        .expect("enqueue");
    assert!(store
        .mark_queue_job_running(id, "/tmp/reconcile.log")
        .expect("mark running"));
    let run = store
        .create_run("a", "/repo/a", None, "full", "running")
        .expect("create run");
    store.link_queue_job_run(id, &run.id).expect("link run");

    assert!(store
        .cancel_running_execution(id)
        .expect("cancel execution"));
    assert_eq!(
        store.get_queue_job(id).expect("get").unwrap().status,
        "cancelled"
    );
    assert_eq!(
        store.get_run(&run.id).expect("get").unwrap().status,
        "cancelled"
    );
    assert!(!store.cancel_running_execution(id).expect("cancel again"));
}

#[test]
fn store_enqueue_retry_job_records_source_and_migrates_v4_idempotently() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("retry.db");

    // Seed a v4 database with a pre-existing queue row lacking retried_from_job_id.
    {
        let conn = Connection::open(&db_path).expect("open v4");
        conn.execute_batch(
            r#"CREATE TABLE runs (
                id TEXT PRIMARY KEY,
                project TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                goal TEXT,
                mode TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE phases (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                name TEXT NOT NULL,
                runner TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                exit_code INTEGER
            );
            CREATE TABLE events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                ts TEXT NOT NULL
            );
            CREATE TABLE artifacts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                url_or_path TEXT NOT NULL,
                sha256 TEXT
            );
            CREATE TABLE queue (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                repo_path TEXT NOT NULL,
                args_json TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                log_path TEXT,
                run_id TEXT,
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                last_error TEXT,
                pid INTEGER,
                pgid INTEGER
            );
            INSERT INTO queue (repo_path, args_json, status, created_at)
            VALUES ('/repo/legacy', '["step"]', 'pending', '2025-01-01T00:00:00Z');
            PRAGMA user_version = 4;"#,
        )
        .expect("seed v4");
    }

    let store = RunStore::open(&db_path).expect("migrate v4->v5");
    let legacy = store.get_queue_job(1).expect("get legacy").expect("exists");
    assert_eq!(legacy.retried_from_job_id, None);

    let retry_id = store
        .enqueue_retry_job(1, "/repo/legacy", r#"["step"]"#)
        .expect("enqueue retry");
    let retry = store
        .get_queue_job(retry_id)
        .expect("get retry")
        .expect("exists");
    assert_eq!(retry.status, "pending");
    assert_eq!(retry.retried_from_job_id, Some(1));
    assert_eq!(retry.repo_path, "/repo/legacy");
    assert_eq!(retry.args_json, r#"["step"]"#);

    let regular_id = store
        .enqueue_job("/repo/other", r#"["plan"]"#)
        .expect("enqueue regular");
    assert_eq!(
        store
            .get_queue_job(regular_id)
            .expect("get regular")
            .unwrap()
            .retried_from_job_id,
        None
    );
    assert_eq!(
        store.next_pending_job().expect("next pending").unwrap().id,
        1
    );
    assert_eq!(
        store
            .list_queue_jobs_filtered(Some("pending"), 10)
            .expect("filtered")
            .len(),
        3
    );
    assert_eq!(
        store
            .next_pending_job_excluding_repos(["/repo/legacy"])
            .expect("excluding legacy")
            .unwrap()
            .id,
        regular_id
    );
    assert!(store
        .list_queue_jobs(10)
        .expect("list")
        .iter()
        .any(|job| job.id == retry_id && job.retried_from_job_id == Some(1)));

    drop(store);
    let _store = RunStore::open(&db_path).expect("reopen idempotent");
    let conn = Connection::open(&db_path).expect("inspect db");
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
}

#[test]
fn store_latest_run_for_repo_returns_newest_matching_run() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("latest.db");
    let store = RunStore::open(&db_path).expect("open");

    let older = store
        .create_run("a", "/repo/a", Some("older"), "plan", "completed")
        .expect("older");
    let other = store
        .create_run("b", "/repo/b", Some("other"), "plan", "completed")
        .expect("other");
    let newer = store
        .create_run("a", "/repo/a", Some("newer"), "full", "running")
        .expect("newer");
    drop(store);

    // Pin timestamps so the ordering is deterministic.
    let conn = Connection::open(&db_path).expect("open db");
    conn.execute(
        "UPDATE runs SET created_at = '2026-01-01T00:00:00Z' WHERE id = ?1",
        [older.id.as_str()],
    )
    .expect("pin older");
    conn.execute(
        "UPDATE runs SET created_at = '2026-01-02T00:00:00Z' WHERE id = ?1",
        [other.id.as_str()],
    )
    .expect("pin other");
    conn.execute(
        "UPDATE runs SET created_at = '2026-01-03T00:00:00Z' WHERE id = ?1",
        [newer.id.as_str()],
    )
    .expect("pin newer");
    drop(conn);

    let store = RunStore::open(&db_path).expect("reopen");
    let latest_a = store
        .latest_run_for_repo("/repo/a")
        .expect("latest a")
        .expect("exists");
    assert_eq!(latest_a.id, newer.id);
    assert_eq!(latest_a.goal.as_deref(), Some("newer"));
    let latest_b = store
        .latest_run_for_repo("/repo/b")
        .expect("latest b")
        .expect("exists");
    assert_eq!(latest_b.id, other.id);
    assert_eq!(
        store.latest_run_for_repo("/repo/c").expect("latest c"),
        None
    );

    // Equal created_at falls back to rowid DESC (later insert wins).
    let conn = Connection::open(&db_path).expect("open db again");
    conn.execute(
        "UPDATE runs SET created_at = '2026-01-01T00:00:00Z' WHERE id = ?1",
        [newer.id.as_str()],
    )
    .expect("tie timestamps");
    drop(conn);
    let tie_latest = store
        .latest_run_for_repo("/repo/a")
        .expect("tie latest a")
        .expect("exists");
    assert_eq!(tie_latest.id, newer.id);
}
