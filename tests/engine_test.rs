use std::fs;
use std::sync::{Arc, Mutex};

use flow::engine::plan::parse_plan;
use flow::engine::{
    run_step_verify, run_workflow, tick_task_line, WorkflowMode, WorkflowOptions, WorkflowOutcome,
};
use flow::error::FlowError;
use flow::runners::{BoxFuture, PhaseKind, PhaseRequest, PhaseResult, PhaseRunner, RunEvent};
use tempfile::tempdir;
use tokio::sync::mpsc;

#[derive(Clone)]
struct MockRunner {
    calls: Arc<Mutex<Vec<PhaseKind>>>,
    stall_on_step: Option<usize>,
    step_counter: Arc<Mutex<usize>>,
}

impl MockRunner {
    fn new(stall_on_step: Option<usize>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            stall_on_step,
            step_counter: Arc::new(Mutex::new(0)),
        }
    }

    fn recorded_calls(&self) -> Vec<PhaseKind> {
        self.calls.lock().expect("lock").clone()
    }
}

impl PhaseRunner for MockRunner {
    fn name(&self) -> &str {
        "mock"
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            self.calls.lock().expect("lock").push(req.phase);
            let _ = events.send(RunEvent::TextDelta("ok".into())).await;
            let plan_path = req.repo_dir.join("PLAN.md");

            match req.phase {
                PhaseKind::Plan => {
                    fs::write(
                        &plan_path,
                        "## Goal\nTest\n\n- [ ] **T1**: One\n- [ ] **T2**: Two\n- [ ] **T3**: Three\n",
                    )?;
                }
                PhaseKind::Step => {
                    let mut count = self.step_counter.lock().expect("lock");
                    *count += 1;
                    if self.stall_on_step != Some(*count) {
                        let content = fs::read_to_string(&plan_path)?;
                        let updated = content.replacen("- [ ] ", "- [x] ", 1);
                        fs::write(&plan_path, updated)?;
                    }
                }
                PhaseKind::Handoff | PhaseKind::Complete | PhaseKind::Triage => {}
            }

            Ok(PhaseResult {
                exit_code: 0,
                output_text: "ok".into(),
            })
        })
    }
}

#[test]
fn safe_resolve_path_blocks_symlink_escape_via_existing_ancestor() {
    use flow::runners::tools::safe_resolve_path;

    let repo = tempdir().expect("repo tempdir");
    let outside = tempdir().expect("outside tempdir");
    std::os::unix::fs::symlink(outside.path(), repo.path().join("link")).expect("symlink");

    // Existing file behind the symlinked ancestor must be rejected.
    fs::write(outside.path().join("secret.txt"), "secret").expect("write");
    let err = safe_resolve_path(repo.path(), "link/secret.txt").expect_err("must reject");
    assert!(matches!(err, FlowError::PolicyDenied(_)), "got: {err:?}");

    // Missing file under the symlinked ancestor must be rejected too.
    let err = safe_resolve_path(repo.path(), "link/new/file.txt").expect_err("must reject");
    assert!(matches!(err, FlowError::PolicyDenied(_)), "got: {err:?}");

    // Legitimate paths still resolve.
    fs::create_dir_all(repo.path().join("src")).expect("mkdir");
    let ok = safe_resolve_path(repo.path(), "src/new.rs").expect("resolve");
    assert!(ok.starts_with(fs::canonicalize(repo.path()).unwrap()));
}

#[tokio::test]
async fn run_step_verify_reports_success_and_failure_without_gate() {
    let dir = tempdir().expect("tempdir");

    let (ok, err) = run_step_verify(dir.path(), "echo fine", None).await;
    assert!(ok);
    assert!(err.is_empty());

    let (ok, err) = run_step_verify(dir.path(), "echo boom >&2; exit 3", None).await;
    assert!(!ok);
    assert!(err.contains("boom"), "got: {err}");
}

#[tokio::test]
async fn run_step_verify_preserves_output_beyond_1500_chars_for_diagnostics() {
    let dir = tempdir().expect("tempdir");
    // Emit an error marker near the top followed by >2000 chars of trailing noise.
    let cmd = "echo 'error[E0308]: mismatched types at top'; i=0; while [ $i -lt 120 ]; do echo \"trailing noise line number $i padding padding\"; i=$((i+1)); done; exit 1";
    let (ok, err) = run_step_verify(dir.path(), cmd, None).await;
    assert!(!ok);
    assert!(
        err.len() > 1500,
        "expected full bounded output, got len={}",
        err.len()
    );
    assert!(
        err.contains("error[E0308]: mismatched types at top"),
        "expected leading error preserved, got len={}",
        err.len()
    );
    let compact = flow::engine::verify_extract::extract_verify_diagnostics(&err, Some("cargo"));
    assert!(compact.contains("error[E0308]: mismatched types at top"));
}

#[tokio::test]
async fn plan_phase_uses_readonly_tool_access_and_tail_goal() {
    use flow::runners::ToolAccess;

    #[derive(Clone)]
    struct InspectPlanRunner {
        seen_access: Arc<Mutex<Option<ToolAccess>>>,
        seen_prompt: Arc<Mutex<String>>,
    }

    impl PhaseRunner for InspectPlanRunner {
        fn name(&self) -> &str {
            "inspect-plan"
        }

        fn run<'a>(
            &'a self,
            req: PhaseRequest,
            _events: mpsc::Sender<RunEvent>,
        ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
            Box::pin(async move {
                *self.seen_access.lock().expect("lock") = Some(req.tool_access);
                *self.seen_prompt.lock().expect("lock") = req.prompt;
                fs::write(req.repo_dir.join("PLAN.md"), "- [ ] **T1**: Only task\n")?;
                Ok(PhaseResult {
                    exit_code: 0,
                    output_text: "ok".into(),
                })
            })
        }
    }

    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());
    let seen_access = Arc::new(Mutex::new(None));
    let seen_prompt = Arc::new(Mutex::new(String::new()));
    let runner = InspectPlanRunner {
        seen_access: Arc::clone(&seen_access),
        seen_prompt: Arc::clone(&seen_prompt),
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.mode = WorkflowMode::PlanAndLoop;
    opts.plan_only = true;
    opts.goal = Some("UNIQUE_TAIL_GOAL_MARKER".into());
    let router = flow::engine::router_from_single(Arc::new(runner));
    let outcome = flow::engine::run_workflow_with_router(
        opts,
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("plan only");
    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 1 });
    assert_eq!(
        *seen_access.lock().expect("lock"),
        Some(ToolAccess::PlanOnly)
    );
    let prompt = seen_prompt.lock().expect("lock").clone();
    let files_pos = prompt
        .find("## Repository Files")
        .expect("repo files section");
    let goal_pos = prompt.find("UNIQUE_TAIL_GOAL_MARKER").expect("goal marker");
    assert!(
        goal_pos > files_pos,
        "goal should appear after Repository Files"
    );
}

#[tokio::test]
async fn workflow_records_distinct_phase_rows_and_timings_in_reused_store() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("runs.db");
    let store = flow::store::RunStore::open(&db_path).expect("open store");
    let run = store
        .create_run(
            "proj",
            &dir.path().display().to_string(),
            Some("g"),
            "plan_and_loop",
            "running",
        )
        .expect("create run");

    let runner = UsageTrackingRunner::new();
    let ctx = flow::engine::ContextOptions {
        run_id: Some(run.id.clone()),
        db_path: Some(db_path),
        store: Some(store.clone()),
        profile_name: Some("test-profile".into()),
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.mode = WorkflowMode::PlanAndLoop;
    opts.max_steps = 1;
    let router = flow::engine::router_from_single(Arc::new(runner));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect("run");
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 1,
            remaining: 2
        }
    );

    let phases = store.list_phases(&run.id).expect("list phases");
    let names: Vec<&str> = phases.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["plan", "step", "handoff"]);
    assert_eq!(phases[0].prompt_tokens, 10);
    assert_eq!(phases[1].completion_tokens, 2);
}

#[tokio::test]
async fn full_cycle_completes_all_steps_and_skips_llm_handoff() {
    let dir = tempdir().expect("tempdir");
    let runner = MockRunner::new(None);
    let opts = WorkflowOptions {
        mode: WorkflowMode::PlanAndLoop,
        goal: Some("Build feature".into()),
        plan_only: false,
        yes: true,
        run_complete: false,
        max_steps: 10,
        repo_dir: dir.path().to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    };

    let outcome = run_workflow(opts, &runner)
        .await
        .expect("workflow should complete");

    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 3,
            remaining: 0
        }
    );
    assert_eq!(
        runner.recorded_calls(),
        vec![
            PhaseKind::Plan,
            PhaseKind::Step,
            PhaseKind::Step,
            PhaseKind::Step,
        ]
    );
}

#[tokio::test]
async fn stall_guard_triggers_handoff_and_returns_stalled() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("PLAN.md"),
        "- [ ] **T1**: One\n- [ ] **T2**: Two\n",
    )
    .expect("write");
    let runner = MockRunner::new(Some(2));
    let opts = WorkflowOptions {
        mode: WorkflowMode::LoopOnly,
        goal: None,
        plan_only: false,
        yes: true,
        run_complete: false,
        max_steps: 10,
        repo_dir: dir.path().to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    };

    let err = run_workflow(opts, &runner).await.expect_err("should stall");
    assert!(matches!(err, FlowError::Stalled));
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Step, PhaseKind::Step]
    );
    let progress = fs::read_to_string(dir.path().join("PROGRESS.md")).expect("PROGRESS.md");
    assert!(progress.contains("## HANDOFF"));
    assert!(progress.contains("- **Remaining tasks**: 1"));
}

#[tokio::test]
async fn max_steps_pauses_cleanly_with_remaining_tasks_and_handoff() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("PLAN.md"),
        "- [ ] **T1**: 1\n- [ ] **T2**: 2\n- [ ] **T3**: 3\n- [ ] **T4**: 4\n",
    )
    .expect("write");
    let runner = MockRunner::new(None);
    let opts = WorkflowOptions {
        mode: WorkflowMode::LoopOnly,
        goal: None,
        plan_only: false,
        yes: true,
        run_complete: false,
        max_steps: 2,
        repo_dir: dir.path().to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    };

    let outcome = run_workflow(opts, &runner)
        .await
        .expect("should pause cleanly");
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 2,
            remaining: 2
        }
    );
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Step, PhaseKind::Step]
    );
    let progress = fs::read_to_string(dir.path().join("PROGRESS.md")).expect("PROGRESS.md");
    assert!(progress.contains("## HANDOFF"));
    assert!(progress.contains("max_steps=2"));
    assert!(progress.contains("- **Remaining tasks**: 2"));
}

#[tokio::test]
async fn plan_only_and_dry_run_never_invoke_step() {
    let dir = tempdir().expect("tempdir");
    let runner = MockRunner::new(None);

    let plan_only_opts = WorkflowOptions {
        mode: WorkflowMode::PlanAndLoop,
        goal: Some("Only plan".into()),
        plan_only: true,
        yes: true,
        run_complete: false,
        max_steps: 10,
        repo_dir: dir.path().to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    };
    let res1 = run_workflow(plan_only_opts, &runner)
        .await
        .expect("plan only");
    assert_eq!(res1, WorkflowOutcome::PlanOnly { remaining: 3 });
    assert_eq!(runner.recorded_calls(), vec![PhaseKind::Plan]);

    let dry_opts = WorkflowOptions {
        mode: WorkflowMode::DryRun,
        goal: None,
        plan_only: false,
        yes: true,
        run_complete: false,
        max_steps: 10,
        repo_dir: dir.path().to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    };
    let res2 = run_workflow(dry_opts, &runner).await.expect("dry run");
    assert_eq!(res2, WorkflowOutcome::DryRun { remaining: 3 });
    assert_eq!(runner.recorded_calls(), vec![PhaseKind::Plan]);
}

// ---------------------------------------------------------------------------
// T10: usage_totals accumulation across PLAN retry, HANDOFF, and
// COMPLETE auto-repair retry tokens.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct UsageTrackingRunner {
    calls: Arc<Mutex<Vec<PhaseKind>>>,
    plan_calls: Arc<Mutex<usize>>,
    /// Number of leading Plan invocations that fail to write PLAN.md.
    skip_first_plans: usize,
    step_counter: Arc<Mutex<usize>>,
    /// When set, the COMPLETE auto-repair step creates this file.
    repair_flag: Option<std::path::PathBuf>,
}

impl UsageTrackingRunner {
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            plan_calls: Arc::new(Mutex::new(0)),
            skip_first_plans: 0,
            step_counter: Arc::new(Mutex::new(0)),
            repair_flag: None,
        }
    }

    fn recorded_calls(&self) -> Vec<PhaseKind> {
        self.calls.lock().expect("lock").clone()
    }
}

impl PhaseRunner for UsageTrackingRunner {
    fn name(&self) -> &str {
        "usage-tracking-mock"
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            self.calls.lock().expect("lock").push(req.phase);
            let (prompt, cached, completion, reasoning) = match req.phase {
                PhaseKind::Plan => (10, 1, 5, 2),
                PhaseKind::Step => {
                    if req.prompt.contains("verify gate failed") {
                        // Auto-repair step for the COMPLETE phase.
                        if let Some(flag) = &self.repair_flag {
                            std::fs::write(flag, b"fixed").expect("write repair flag");
                        }
                        (7, 0, 3, 0)
                    } else {
                        let mut count = self.step_counter.lock().expect("lock");
                        *count += 1;
                        let plan_path = req.repo_dir.join("PLAN.md");
                        let content = std::fs::read_to_string(&plan_path)?;
                        std::fs::write(&plan_path, content.replacen("- [ ] ", "- [x] ", 1))?;
                        (0, 0, 2, 0)
                    }
                }
                PhaseKind::Handoff => (0, 0, 0, 3),
                PhaseKind::Complete => (5, 0, 0, 0),
                PhaseKind::Triage => (0, 0, 0, 0),
            };
            let _ = events
                .send(RunEvent::Usage {
                    prompt_tokens: prompt,
                    cached_tokens: cached,
                    completion_tokens: completion,
                    reasoning_tokens: reasoning,
                })
                .await;

            if req.phase == PhaseKind::Plan {
                let mut n = self.plan_calls.lock().expect("lock");
                *n += 1;
                if *n > self.skip_first_plans {
                    std::fs::write(
                        req.repo_dir.join("PLAN.md"),
                        "- [ ] **T1**: One\n- [ ] **T2**: Two\n- [ ] **T3**: Three\n",
                    )?;
                }
            }

            Ok(PhaseResult {
                exit_code: 0,
                output_text: "ok".into(),
            })
        })
    }
}

fn usage_runner_opts(dir: &std::path::Path) -> WorkflowOptions {
    WorkflowOptions {
        mode: WorkflowMode::LoopOnly,
        goal: Some("Goal".into()),
        plan_only: false,
        yes: true,
        run_complete: false,
        max_steps: 10,
        repo_dir: dir.to_path_buf(),
        timeout_sec: 10,
        time_budget_sec: None,
        token_budget: None,
    }
}

#[tokio::test]
async fn plan_retry_usage_is_accumulated_into_totals() {
    let dir = tempdir().expect("tempdir");
    let mut runner = UsageTrackingRunner::new();
    runner.skip_first_plans = 1; // first /plan fails to write PLAN.md

    let totals = Arc::new(Mutex::new(flow::runners::usage::TokenUsage::default()));
    let ctx = flow::engine::ContextOptions {
        usage_totals: Some(Arc::clone(&totals)),
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.mode = WorkflowMode::PlanAndLoop;
    opts.plan_only = true;

    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect("plan retry should succeed");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 3 });
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Plan, PhaseKind::Plan]
    );
    let u = totals.lock().expect("lock");
    // Two PLAN invocations: (10, 1, 5, 2) each.
    assert_eq!(
        (
            u.prompt_tokens,
            u.cached_tokens,
            u.completion_tokens,
            u.reasoning_tokens
        ),
        (20, 2, 10, 4)
    );
}

#[tokio::test]
async fn handoff_usage_is_accumulated_into_totals() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("PLAN.md"),
        "- [ ] **T1**: One\n- [ ] **T2**: Two\n",
    )
    .expect("write");
    let runner = UsageTrackingRunner::new();

    let totals = Arc::new(Mutex::new(flow::runners::usage::TokenUsage::default()));
    let ctx = flow::engine::ContextOptions {
        usage_totals: Some(Arc::clone(&totals)),
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 1;

    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect("should pause cleanly");

    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 1,
            remaining: 1
        }
    );
    assert_eq!(runner.recorded_calls(), vec![PhaseKind::Step]);
    let u = totals.lock().expect("lock");
    // Step (0,0,2,0); deterministic handoff skips LLM session.
    assert_eq!(
        (
            u.prompt_tokens,
            u.cached_tokens,
            u.completion_tokens,
            u.reasoning_tokens
        ),
        (0, 0, 2, 0)
    );
    let progress = fs::read_to_string(dir.path().join("PROGRESS.md")).expect("PROGRESS.md");
    assert!(progress.contains("## HANDOFF"));
}

#[tokio::test]
async fn complete_auto_repair_step_usage_is_accumulated_into_totals() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(dir.path().join("PLAN.md"), "- [ ] **T1**: One\n").expect("write");
    let mut runner = UsageTrackingRunner::new();
    runner.repair_flag = Some(dir.path().join("repaired.flag"));

    let mut project_config = flow::config::ProjectConfig::default();
    project_config.verify.gate = Some("test -f repaired.flag".to_string());
    project_config.complete.steps = vec!["verify".to_string()];

    let totals = Arc::new(Mutex::new(flow::runners::usage::TokenUsage::default()));
    let ctx = flow::engine::ContextOptions {
        usage_totals: Some(Arc::clone(&totals)),
        project_config,
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.run_complete = true;

    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect("auto-repair should fix the verify gate");

    assert_eq!(
        outcome,
        WorkflowOutcome::CompletedWithDeploy { steps_run: 1 }
    );
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Step, PhaseKind::Step]
    );
    let u = totals.lock().expect("lock");
    // Task step (0,0,2,0) + auto-repair step (7,0,3,0).
    assert_eq!(
        (
            u.prompt_tokens,
            u.cached_tokens,
            u.completion_tokens,
            u.reasoning_tokens
        ),
        (7, 0, 5, 0)
    );
}

#[test]
fn tick_task_line_ticks_only_the_matching_task() {
    let md = "\
## Tasks
- [x] **T1**: Already done
- [ ] **T2**: Current task
- [ ] **T3**: Other task
- [ ] T4: No bold id
";
    let doc = parse_plan(md);
    let current = doc
        .tasks
        .iter()
        .find(|t| t.id.as_deref() == Some("T2"))
        .expect("T2");
    let ticked = tick_task_line(md, current);

    assert!(ticked.contains("- [x] **T2**: Current task"));
    // Other unchecked tasks remain untouched, and T1 stays done.
    assert!(ticked.contains("- [x] **T1**: Already done"));
    assert!(ticked.contains("- [ ] **T3**: Other task"));
    assert!(ticked.contains("- [ ] T4: No bold id"));
    assert_eq!(ticked.matches("- [x] ").count(), 2);
    assert_eq!(ticked.matches("- [ ] ").count(), 2);
    // Trailing newline preserved.
    assert!(ticked.ends_with("- [ ] T4: No bold id\n"));
}

#[test]
fn tick_task_line_without_id_matches_title() {
    let md = "- [ ] T4: No bold id\n- [ ] **T5**: Another\n";
    let doc = parse_plan(md);
    let current = doc.tasks.first().expect("first task");
    let ticked = tick_task_line(md, current);
    assert!(ticked.starts_with("- [x] T4: No bold id"));
    assert!(ticked.contains("- [ ] **T5**: Another"));
}

// ---------------------------------------------------------------------------
// plan_io persistence & dirty working tree recovery regression tests
// ---------------------------------------------------------------------------

fn init_git_repo(dir: &std::path::Path) {
    let run = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("invoke git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    fs::write(dir.join("README.md"), "# Test repo\n").expect("write README");
    run(&["add", "README.md"]);
    run(&["commit", "-m", "chore: initial commit"]);
}

fn git_commit_subjects(dir: &std::path::Path) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["log", "--format=%s"])
        .output()
        .expect("git log");
    assert!(out.status.success(), "git log failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn plan_io_persistence_round_trips_on_disk() {
    use flow::engine::plan_io;

    let dir = tempdir().expect("tempdir");
    let plan_path = dir.path().join("PLAN.md");
    let progress_path = dir.path().join("PROGRESS.md");
    let initial_plan = "\
## Tasks
- [ ] **T1**: First task
- [ ] **T2**: Second task
";
    fs::write(&plan_path, initial_plan).expect("write PLAN.md");

    let doc = plan_io::read_plan(&plan_path).expect("read PLAN.md");
    plan_io::ensure_progress_initialized(dir.path(), "Persist\n  plan state", &doc);
    let progress = fs::read_to_string(&progress_path).expect("read PROGRESS.md");
    assert!(progress.contains("Persist plan state"));
    assert!(progress.contains("Next task: T1"));

    // Existing non-empty PROGRESS.md must not be overwritten.
    plan_io::ensure_progress_initialized(dir.path(), "Different goal", &doc);
    let progress_after = fs::read_to_string(&progress_path).expect("re-read PROGRESS.md");
    assert_eq!(progress_after, progress);

    // tick_task_line written to disk marks only T1.
    let t1 = doc.next_task().expect("T1");
    let updated_plan = tick_task_line(&fs::read_to_string(&plan_path).expect("read"), t1);
    fs::write(&plan_path, &updated_plan).expect("write updated PLAN.md");
    let on_disk = fs::read_to_string(&plan_path).expect("read on disk");
    assert!(on_disk.contains("- [x] **T1**: First task"));
    assert!(on_disk.contains("- [ ] **T2**: Second task"));

    // append_progress_entry records completion and advances Next task to T2.
    plan_io::append_progress_entry(dir.path(), Some(t1), "cargo test --lib");
    let progress_entry = fs::read_to_string(&progress_path).expect("read PROGRESS.md");
    assert!(progress_entry.contains("T1 — First task"));
    assert!(progress_entry.contains("`cargo test --lib` passed"));
    assert!(progress_entry.contains("Next task: T2"));

    // append_progress_diagnostic appends a guardrail note.
    let t2 = parse_plan(&on_disk).next_task().cloned().expect("T2");
    plan_io::append_progress_diagnostic(dir.path(), Some(&t2), "verify timed out");
    let progress_diag = fs::read_to_string(&progress_path).expect("read PROGRESS.md");
    assert!(progress_diag.contains("T2 — Second task"));
    assert!(progress_diag.contains("- **Guardrail**: verify timed out"));
}

#[tokio::test]
async fn dirty_tree_reconciles_uncommitted_prior_done_task() {
    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());
    fs::write(
        dir.path().join("PLAN.md"),
        "- [x] **T1**: Done before crash\n- [ ] **T2**: Next task\n",
    )
    .expect("write PLAN.md");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), "pub fn done() {}\n").expect("write src/lib.rs");

    let mut project_config = flow::config::ProjectConfig::default();
    project_config.git.auto_commit_step = true;
    project_config.git.step_no_verify = true;

    let ctx = flow::engine::ContextOptions {
        project_config,
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 1;

    let runner = MockRunner::new(None);
    let router = flow::engine::router_from_single(Arc::new(runner));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect("workflow should complete T2");
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 1,
            remaining: 0
        }
    );

    let subjects = git_commit_subjects(dir.path());
    assert!(
        subjects
            .iter()
            .any(|s| s.starts_with("feat(flow): T1 — Done before crash")),
        "expected reconciled T1 commit in {subjects:?}"
    );
}

#[tokio::test]
async fn pre_exec_hook_sees_flow_hook_cmd_in_verify() {
    // Test that a pre_exec hook can observe the command being run via
    // FLOW_HOOK_CMD environment variable. We use run_step_verify with a
    // hook that echoes the environment variable to a file. The command
    // should be visible to the hook.
    let dir = tempdir().expect("tempdir");

    // Create a hook script that checks if FLOW_HOOK_CMD is set and writes it to a file.
    let hook_script = dir.path().join("test_hook.sh");
    let output_file = dir.path().join("hook_output.txt");
    fs::write(
        &hook_script,
        format!(
            r#"#!/bin/sh
if [ -n "$FLOW_HOOK_CMD" ]; then
  echo "HOOK_SEES_CMD=$FLOW_HOOK_CMD" > {}
  exit 0
else
  echo "ERROR: FLOW_HOOK_CMD not set" > {}
  exit 1
fi
"#,
            output_file.display(),
            output_file.display()
        ),
    )
    .expect("write hook script");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_script).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_script, perms).expect("chmod");
    }

    let hook_config = flow::config::HookConfig {
        command: hook_script.to_string_lossy().to_string(),
        mode: flow::config::HookMode::Enforce,
        timeout_sec: 5,
        max_output_bytes: 1024,
        fail_open: false,
    };

    let verify_cmd = "echo 'verify command ran'";

    let (success, _output) = run_step_verify(dir.path(), verify_cmd, Some(&hook_config)).await;

    // The hook should have seen FLOW_HOOK_CMD and exited 0, so verify should succeed.
    assert!(success, "verify should succeed when hook sees the command");

    // Check that the hook wrote the expected output to the file.
    let hook_output = fs::read_to_string(&output_file).expect("read hook output");
    assert!(
        hook_output.contains("HOOK_SEES_CMD=") && hook_output.contains(verify_cmd),
        "expected hook to see command, got: {hook_output}"
    );
}

#[tokio::test]
async fn memory_cmd_hook_injects_historical_context_into_plan_prompt() {
    // Test that a memory_cmd hook's non-empty stdout is injected into the
    // plan prompt as a "## Historical Context" section before the goal.
    #[derive(Clone)]
    struct PromptCapturingRunner {
        seen_prompt: Arc<Mutex<String>>,
    }

    impl PhaseRunner for PromptCapturingRunner {
        fn name(&self) -> &str {
            "prompt-capturing"
        }

        fn run<'a>(
            &'a self,
            req: PhaseRequest,
            _events: mpsc::Sender<RunEvent>,
        ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
            Box::pin(async move {
                *self.seen_prompt.lock().expect("lock") = req.prompt;
                fs::write(req.repo_dir.join("PLAN.md"), "- [ ] **T1**: Task one\n")?;
                Ok(PhaseResult {
                    exit_code: 0,
                    output_text: "ok".into(),
                })
            })
        }
    }

    let dir = tempdir().expect("tempdir");

    // Create a memory_cmd hook that outputs historical context.
    let memory_script = dir.path().join("memory_cmd.sh");
    fs::write(
        &memory_script,
        r#"#!/bin/sh
echo "Previous session: worked on feature X"
echo "Note: tests passing"
"#,
    )
    .expect("write memory script");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&memory_script)
            .expect("metadata")
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&memory_script, perms).expect("chmod");
    }

    let hooks_config = flow::config::HooksConfig {
        memory_cmd: flow::config::HookConfig {
            command: memory_script.to_string_lossy().to_string(),
            mode: flow::config::HookMode::Observe,
            timeout_sec: 5,
            max_output_bytes: 2048,
            fail_open: true,
        },
        ..Default::default()
    };

    let seen_prompt = Arc::new(Mutex::new(String::new()));
    let runner = PromptCapturingRunner {
        seen_prompt: Arc::clone(&seen_prompt),
    };

    let ctx_opts = flow::engine::ContextOptions {
        hooks: hooks_config,
        ..Default::default()
    };

    let mut opts = usage_runner_opts(dir.path());
    opts.mode = WorkflowMode::PlanAndLoop;
    opts.plan_only = true;
    opts.goal = Some("Complete feature Y".into());

    let router = flow::engine::router_from_single(Arc::new(runner));
    let outcome = flow::engine::run_workflow_with_router(opts, ctx_opts, &router)
        .await
        .expect("workflow with memory hook");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 1 });

    let prompt = seen_prompt.lock().expect("lock").clone();

    // The prompt should contain the "## Historical Context" section.
    assert!(
        prompt.contains("## Historical Context"),
        "expected Historical Context section, got: {prompt}"
    );

    // The prompt should contain the memory output.
    assert!(
        prompt.contains("Previous session: worked on feature X"),
        "expected memory output in prompt"
    );
    assert!(
        prompt.contains("Note: tests passing"),
        "expected memory output in prompt"
    );

    // The Historical Context should appear before the goal/Requirement section.
    let hist_pos = prompt.find("## Historical Context").expect("hist section");
    let goal_pos = prompt.find("Complete feature Y").expect("goal");
    assert!(
        hist_pos < goal_pos,
        "Historical Context should appear before goal"
    );
}

#[tokio::test]
async fn dirty_tree_for_pending_task_skips_reconcile_commit() {
    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/done.rs"), "pub fn done() {}\n").expect("write done.rs");
    let add = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["add", "src/done.rs"])
        .status()
        .expect("git add");
    assert!(add.success());
    let commit = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["commit", "-m", "feat(flow): T1 — Already committed"])
        .status()
        .expect("git commit");
    assert!(commit.success());

    fs::write(
        dir.path().join("PLAN.md"),
        "- [x] **T1**: Already committed\n- [ ] **T2**: Pending task\n",
    )
    .expect("write PLAN.md");
    // Uncommitted work belongs to pending T2 (T1 is already in git log).
    fs::write(dir.path().join("src/pending.rs"), "pub fn wip() {}\n").expect("write pending.rs");

    let mut project_config = flow::config::ProjectConfig::default();
    project_config.git.auto_commit_step = true;
    project_config.git.step_no_verify = true;

    let ctx = flow::engine::ContextOptions {
        project_config,
        ..Default::default()
    };
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 1;

    // Stall on step 1 so T2 is not committed either; verifies no duplicate T1 reconcile commit.
    let runner = MockRunner::new(Some(1));
    let router = flow::engine::router_from_single(Arc::new(runner));
    let err = flow::engine::run_workflow_with_router(opts, ctx, &router)
        .await
        .expect_err("should stall on pending T2");
    assert!(matches!(err, FlowError::Stalled));

    let subjects = git_commit_subjects(dir.path());
    let t1_commits = subjects
        .iter()
        .filter(|s| s.starts_with("feat(flow): T1"))
        .count();
    assert_eq!(
        t1_commits, 1,
        "expected no duplicate reconciled T1 commit, got: {subjects:?}"
    );
    assert!(
        dir.path().join("src/pending.rs").is_file(),
        "pending task file should remain in working tree"
    );
}

#[tokio::test]
async fn guardrail_abort_skips_auto_verify_and_stalls_after_retries() {
    struct LoopingRunner;

    impl PhaseRunner for LoopingRunner {
        fn name(&self) -> &str {
            "looping-mock"
        }

        fn run<'a>(
            &'a self,
            req: PhaseRequest,
            events: mpsc::Sender<RunEvent>,
        ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
            Box::pin(async move {
                // Simulate an agent that already wrote the expected file (so the
                // task's Verify command would pass on the unchanged repo), then
                // gets stuck repeating identical read_file calls until the
                // tool-call loop guardrail aborts the step.
                std::fs::write(req.repo_dir.join("done.txt"), "ok\n").expect("write done.txt");
                loop {
                    for _ in 0..4 {
                        let _ = events
                            .send(RunEvent::ToolStart {
                                tool: "read_file".into(),
                                hint: Some("src/engine/mod.rs".into()),
                            })
                            .await;
                        let _ = events
                            .send(RunEvent::ToolEnd {
                                tool: "read_file".into(),
                                is_error: false,
                                message: None,
                            })
                            .await;
                    }
                    tokio::task::yield_now().await;
                }
            })
        }
    }

    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("PLAN.md"),
        "# Plan\n\n- [ ] **T1**: Create done.txt | Files: `done.txt` | Verify: `test -f done.txt`\n",
    )
    .expect("write PLAN.md");

    let mut opts = usage_runner_opts(dir.path());
    // Enough steps for MAX_TASK_RETRIES (2) guardrail-abort retries to exhaust.
    opts.max_steps = 5;
    let router = flow::engine::router_from_single(Arc::new(LoopingRunner));
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        flow::engine::run_workflow_with_router(
            opts,
            flow::engine::ContextOptions::default(),
            &router,
        ),
    )
    .await
    .expect("circuit breaker must stop infinite loop promptly")
    .expect_err("guardrail abort must not auto-verify; run should stall");
    assert!(matches!(err, FlowError::Stalled), "got: {err:?}");

    // The Verify command would pass (done.txt exists), but the guardrail-aborted
    // step must NOT be auto-verified or ticked done in PLAN.md.
    assert!(
        dir.path().join("done.txt").is_file(),
        "verify command would pass on the unchanged repo"
    );
    let plan = fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md");
    assert!(
        plan.contains("- [ ] **T1**"),
        "task must remain unticked after guardrail abort, got:\n{plan}"
    );
    assert!(
        !plan.contains("- [x] **T1**"),
        "task must not be ticked done after guardrail abort, got:\n{plan}"
    );
}

/// Simulates the native runner hitting max_tool_turns during STEP: it emits
/// `RunEvent::MaxTurnsReached` and returns `Ok(PhaseResult)` without ticking
/// PLAN.md, exactly as the native runner does for STEP phases.
#[derive(Clone)]
struct MaxTurnsStepRunner {
    /// Optional artifact written on the first STEP so a Verify command can pass.
    artifact: Option<&'static str>,
    max_turns: usize,
    step_count: Arc<Mutex<usize>>,
}

impl MaxTurnsStepRunner {
    fn new(artifact: Option<&'static str>, max_turns: usize) -> Self {
        Self {
            artifact,
            max_turns,
            step_count: Arc::new(Mutex::new(0)),
        }
    }
}

impl PhaseRunner for MaxTurnsStepRunner {
    fn name(&self) -> &str {
        "max-turns-mock"
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            if req.phase != PhaseKind::Step {
                return Ok(PhaseResult {
                    exit_code: 0,
                    output_text: "ok".into(),
                });
            }
            let step = {
                let mut count = self.step_count.lock().expect("lock");
                *count += 1;
                *count
            };
            if step == 1 {
                if let Some(artifact) = self.artifact {
                    fs::write(req.repo_dir.join(artifact), "ok\n")?;
                }
                for _ in 0..self.max_turns {
                    let _ = events.send(RunEvent::TurnStart).await;
                }
                let _ = events
                    .send(RunEvent::Usage {
                        prompt_tokens: 10,
                        cached_tokens: 0,
                        completion_tokens: 2,
                        reasoning_tokens: 0,
                    })
                    .await;
                let _ = events
                    .send(RunEvent::MaxTurnsReached {
                        max_turns: self.max_turns,
                    })
                    .await;
                Ok(PhaseResult {
                    exit_code: 0,
                    output_text: format!(
                        "native runner exceeded max_tool_turns ({})",
                        self.max_turns
                    ),
                })
            } else {
                let content = fs::read_to_string(req.repo_dir.join("PLAN.md"))?;
                fs::write(
                    req.repo_dir.join("PLAN.md"),
                    content.replacen("- [ ] ", "- [x] ", 1),
                )?;
                Ok(PhaseResult {
                    exit_code: 0,
                    output_text: "ok".into(),
                })
            }
        })
    }
}

#[tokio::test]
async fn max_turns_reached_with_passing_verify_ticks_task_and_continues() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("PLAN.md"),
        concat!(
            "# Plan\n\n",
            "- [ ] **T1**: Create done.txt | Files: `done.txt` | Verify: `test -f done.txt`\n",
            "- [ ] **T2**: Create second.txt | Files: `second.txt`\n",
        ),
    )
    .expect("write PLAN.md");

    let runner = Arc::new(MaxTurnsStepRunner::new(Some("done.txt"), 3));
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 2;
    let router = flow::engine::router_from_single(Arc::clone(&runner) as Arc<dyn PhaseRunner>);
    let outcome = flow::engine::run_workflow_with_router(
        opts,
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("passing Verify should salvage a max_tool_turns STEP");
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed {
            steps_run: 2,
            remaining: 0
        }
    );
    assert_eq!(*runner.step_count.lock().expect("lock"), 2);
    let plan = fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md");
    assert!(plan.contains("- [x] **T1**"), "T1 must be ticked: {plan}");
    assert!(plan.contains("- [x] **T2**"), "T2 must be ticked: {plan}");
    let progress = fs::read_to_string(dir.path().join("PROGRESS.md")).expect("read PROGRESS.md");
    assert!(
        progress.contains("test -f done.txt"),
        "PROGRESS.md should record the verified command: {progress}"
    );
}

#[tokio::test]
async fn max_turns_reached_with_failing_verify_fails_closed_with_tail() {
    let dir = tempdir().expect("tempdir");
    let verify_cmd = "echo MAX_TURNS_VERIFY_TAIL_MARKER >&2; exit 1";
    fs::write(
        dir.path().join("PLAN.md"),
        format!("# Plan\n\n- [ ] **T1**: Implement feature | Verify: `{verify_cmd}`\n"),
    )
    .expect("write PLAN.md");

    let runner = Arc::new(MaxTurnsStepRunner::new(None, 3));
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 1;
    let router = flow::engine::router_from_single(runner);
    let err = flow::engine::run_workflow_with_router(
        opts,
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect_err("failing Verify must surface the original max_tool_turns error");
    match err {
        FlowError::Runner(msg) => {
            assert!(msg.contains("max_tool_turns (3)"), "got: {msg}");
            assert!(msg.contains("MAX_TURNS_VERIFY_TAIL_MARKER"), "got: {msg}");
        }
        other => panic!("expected FlowError::Runner, got: {other:?}"),
    }
    let plan = fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md");
    assert!(
        plan.contains("- [ ] **T1**"),
        "task must remain unticked after failed Verify: {plan}"
    );
}

#[tokio::test]
async fn max_turns_reached_without_verify_fails_closed() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("PLAN.md"),
        "# Plan\n\n- [ ] **T1**: Implement feature without verify\n",
    )
    .expect("write PLAN.md");

    let runner = Arc::new(MaxTurnsStepRunner::new(None, 3));
    let mut opts = usage_runner_opts(dir.path());
    opts.max_steps = 1;
    let router = flow::engine::router_from_single(runner);
    let err = flow::engine::run_workflow_with_router(
        opts,
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect_err("missing Verify must surface the original max_tool_turns error");
    match err {
        FlowError::Runner(msg) => {
            assert!(msg.contains("max_tool_turns (3)"), "got: {msg}");
        }
        other => panic!("expected FlowError::Runner, got: {other:?}"),
    }
    let plan = fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md");
    assert!(
        plan.contains("- [ ] **T1**"),
        "task must remain unticked without Verify: {plan}"
    );
}

// ---------------------------------------------------------------------------
// T3: PLAN phase hardening — deterministic retry with strict no-edit
// instruction, revert of accidental plan-phase edits on a clean start, and
// preservation of pre-existing user work on a dirty start.
// ---------------------------------------------------------------------------

const PLAN_STRICT_RETRY_INSTRUCTION: &str = "IMPORTANT: PLAN phase may ONLY create PLAN.md in the repository root. Do NOT edit, create, or delete any other file and do NOT run mutating commands.";

#[derive(Clone)]
struct PlanAbuseRunner {
    calls: Arc<Mutex<Vec<PhaseKind>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    plan_calls: Arc<Mutex<usize>>,
    /// First PLAN call writes a zero-task PLAN.md instead of omitting it.
    first_writes_zero_task_plan: bool,
    /// First PLAN call mutates a tracked file and creates an untracked source file.
    first_mutates_source: bool,
    /// Every PLAN call produces a zero-task PLAN.md.
    persist_zero_task_plan: bool,
    /// First PLAN call already writes a valid unchecked-task PLAN.md.
    valid_on_first_call: bool,
    /// Whether the accidental source mutation existed at the start of each PLAN call.
    mutation_present_per_call: Arc<Mutex<Vec<bool>>>,
}

impl PlanAbuseRunner {
    fn new(first_writes_zero_task_plan: bool, first_mutates_source: bool) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            prompts: Arc::new(Mutex::new(Vec::new())),
            plan_calls: Arc::new(Mutex::new(0)),
            first_writes_zero_task_plan,
            first_mutates_source,
            persist_zero_task_plan: false,
            valid_on_first_call: false,
            mutation_present_per_call: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn recorded_calls(&self) -> Vec<PhaseKind> {
        self.calls.lock().expect("lock").clone()
    }

    fn recorded_prompts(&self) -> Vec<String> {
        self.prompts.lock().expect("lock").clone()
    }
}

impl PhaseRunner for PlanAbuseRunner {
    fn name(&self) -> &str {
        "plan-abuse-mock"
    }

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        _events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
        Box::pin(async move {
            self.calls.lock().expect("lock").push(req.phase);
            if req.phase != PhaseKind::Plan {
                return Ok(PhaseResult {
                    exit_code: 0,
                    output_text: "ok".into(),
                });
            }
            self.prompts.lock().expect("lock").push(req.prompt);
            let mut n = self.plan_calls.lock().expect("lock");
            *n += 1;
            let call = *n;
            drop(n);

            let plan_path = req.repo_dir.join("PLAN.md");
            let mutated_path = req.repo_dir.join("src/implemented.rs");
            let source_path = req.repo_dir.join("src/lib.rs");
            self.mutation_present_per_call
                .lock()
                .expect("lock")
                .push(mutated_path.exists());
            if (call == 1 || self.persist_zero_task_plan) && self.first_mutates_source {
                let mut source = fs::read_to_string(&source_path)?;
                source.push_str("\npub fn implemented_during_plan() {}\n");
                fs::write(&source_path, source)?;
                fs::write(&mutated_path, "pub fn implemented_during_plan() {}\n")?;
            }
            if self.persist_zero_task_plan || (call == 1 && !self.valid_on_first_call) {
                if self.first_writes_zero_task_plan || self.persist_zero_task_plan {
                    fs::write(
                        &plan_path,
                        "# Plan\n\n- [x] **T1**: Already implemented during PLAN\n",
                    )?;
                } else {
                    let _ = fs::remove_file(&plan_path);
                }
            } else {
                fs::write(
                    &plan_path,
                    "- [ ] **T1**: First task\n- [ ] **T2**: Second task\n",
                )?;
            }

            Ok(PhaseResult {
                exit_code: 0,
                output_text: "ok".into(),
            })
        })
    }
}

fn init_git_repo_with_source(dir: &std::path::Path) {
    init_git_repo(dir);
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    fs::write(dir.join("src/lib.rs"), "pub fn base() {}\n").expect("write src/lib.rs");
    let run = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("invoke git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["add", "src/lib.rs"]);
    run(&["commit", "-m", "chore: add source"]);
}

fn plan_only_opts(dir: &std::path::Path) -> WorkflowOptions {
    let mut opts = usage_runner_opts(dir);
    opts.mode = WorkflowMode::PlanAndLoop;
    opts.plan_only = true;
    opts.goal = Some("Harden plan phase".into());
    opts
}

#[tokio::test]
async fn plan_retry_reverts_accidental_mutations_and_appends_strict_instruction() {
    let dir = tempdir().expect("tempdir");
    init_git_repo_with_source(dir.path());
    let runner = PlanAbuseRunner::new(true, true);
    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(
        plan_only_opts(dir.path()),
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("strict retry should produce a valid plan");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 2 });
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Plan, PhaseKind::Plan]
    );
    let prompts = runner.recorded_prompts();
    assert_eq!(prompts.len(), 2);
    assert!(
        !prompts[0].contains(PLAN_STRICT_RETRY_INSTRUCTION),
        "first PLAN prompt must not contain retry instruction"
    );
    assert!(
        prompts[1].contains(PLAN_STRICT_RETRY_INSTRUCTION),
        "retry prompt must contain strict no-edit instruction"
    );
    assert_eq!(
        *runner.mutation_present_per_call.lock().expect("lock"),
        vec![false, false],
        "accidental mutations must be reverted before retry"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/lib.rs")).expect("read src/lib.rs"),
        "pub fn base() {}\n"
    );
    assert!(!dir.path().join("src/implemented.rs").exists());
    let plan = fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md");
    assert!(plan.contains("- [ ] **T1**: First task"));
}

#[tokio::test]
async fn plan_retry_without_plan_md_reverts_accidental_mutations() {
    let dir = tempdir().expect("tempdir");
    init_git_repo_with_source(dir.path());
    let runner = PlanAbuseRunner::new(false, true);
    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(
        plan_only_opts(dir.path()),
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("missing PLAN.md should trigger strict retry");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 2 });
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Plan, PhaseKind::Plan]
    );
    assert!(runner.recorded_prompts()[1].contains(PLAN_STRICT_RETRY_INSTRUCTION));
    assert_eq!(
        *runner.mutation_present_per_call.lock().expect("lock"),
        vec![false, false]
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/lib.rs")).expect("read src/lib.rs"),
        "pub fn base() {}\n"
    );
    assert!(!dir.path().join("src/implemented.rs").exists());
}

#[tokio::test]
async fn dirty_start_plan_retry_preserves_user_work_and_skips_cleanup() {
    let dir = tempdir().expect("tempdir");
    init_git_repo_with_source(dir.path());
    fs::write(dir.path().join("README.md"), "# User work in progress\n").expect("write");
    fs::write(dir.path().join("user_work.txt"), "pre-existing\n").expect("write");

    let runner = PlanAbuseRunner::new(true, true);
    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(
        plan_only_opts(dir.path()),
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("dirty-start plan retry should recover");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 2 });
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Plan, PhaseKind::Plan]
    );
    assert!(runner.recorded_prompts()[1].contains(PLAN_STRICT_RETRY_INSTRUCTION));
    assert_eq!(
        *runner.mutation_present_per_call.lock().expect("lock"),
        vec![false, true],
        "no cleanup should run on a dirty start"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("README.md")).expect("read README.md"),
        "# User work in progress\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("user_work.txt")).expect("read user_work.txt"),
        "pre-existing\n"
    );
    assert!(fs::read_to_string(dir.path().join("src/lib.rs"))
        .expect("read src/lib.rs")
        .contains("implemented_during_plan"));
    assert!(dir.path().join("src/implemented.rs").exists());
}

#[tokio::test]
async fn dirty_start_with_valid_plan_skips_cleanup_and_retry() {
    let dir = tempdir().expect("tempdir");
    init_git_repo_with_source(dir.path());
    fs::write(dir.path().join("README.md"), "# User work in progress\n").expect("write");

    let mut runner = PlanAbuseRunner::new(true, true);
    runner.valid_on_first_call = true;
    let router = flow::engine::router_from_single(Arc::new(runner.clone()));
    let outcome = flow::engine::run_workflow_with_router(
        plan_only_opts(dir.path()),
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect("valid plan should succeed without retry");

    assert_eq!(outcome, WorkflowOutcome::PlanOnly { remaining: 2 });
    assert_eq!(runner.recorded_calls(), vec![PhaseKind::Plan]);
    assert_eq!(
        fs::read_to_string(dir.path().join("README.md")).expect("read README.md"),
        "# User work in progress\n",
        "pre-existing dirty work must not be reverted"
    );
    assert!(fs::read_to_string(dir.path().join("src/lib.rs"))
        .expect("read src/lib.rs")
        .contains("implemented_during_plan"));
    assert!(dir.path().join("src/implemented.rs").exists());
}

#[tokio::test]
async fn persistent_zero_task_plan_fails_closed_with_revert_note() {
    let dir = tempdir().expect("tempdir");
    init_git_repo_with_source(dir.path());
    let mut runner = PlanAbuseRunner::new(true, true);
    runner.persist_zero_task_plan = true;
    let router = flow::engine::router_from_single(Arc::new(runner.clone()));

    let err = flow::engine::run_workflow_with_router(
        plan_only_opts(dir.path()),
        flow::engine::ContextOptions::default(),
        &router,
    )
    .await
    .expect_err("persistent zero-task PLAN.md must fail closed");
    match err {
        FlowError::Runner(msg) => {
            assert!(
                msg.contains("did not produce unchecked tasks in PLAN.md"),
                "got: {msg}"
            );
            assert!(
                msg.contains("accidental plan-phase edits were reverted"),
                "got: {msg}"
            );
        }
        other => panic!("expected FlowError::Runner, got: {other:?}"),
    }
    assert_eq!(
        runner.recorded_calls(),
        vec![PhaseKind::Plan, PhaseKind::Plan]
    );
    assert!(runner.recorded_prompts()[1].contains(PLAN_STRICT_RETRY_INSTRUCTION));
    assert_eq!(
        *runner.mutation_present_per_call.lock().expect("lock"),
        vec![false, false],
        "accidental mutations must be reverted before the retry"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("PLAN.md")).expect("read PLAN.md"),
        "# Plan\n\n- [x] **T1**: Already implemented during PLAN\n"
    );
}
