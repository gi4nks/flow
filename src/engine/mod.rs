pub mod plan;
pub mod plan_io;
pub mod router;
pub mod state;
pub mod verify_extract;

pub use plan_io::tick_task_line;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::config::{effective_max_turns_for_profile, HookConfig, HooksConfig, ProjectConfig};
use crate::context::packer::{pack_context, PackRequest};
use crate::context::skills::{select_skills, stage_selected_skills, SkillIndex};
use crate::engine::plan::{
    format_plan_resplit_feedback, parse_plan, should_resplit_plan, validate_plan, PlanDocument,
    PlanTask,
};
use crate::engine::router::PhaseRouter;
use crate::engine::state::RunControlState;
use crate::error::FlowError;
use crate::hooks::{run_hook_with_context, HookContext};
use crate::integrations::deploy::execute_complete_pipeline_with_cache;
use crate::integrations::git::{
    commit_code_changes_with_snapshot, ensure_workflow_branch, has_dirty_code_changes_async,
    head_sha, is_git_repo, last_commit_subjects, revert_plan_working_tree_async, status_snapshot,
    GitStatusSnapshot,
};
use crate::integrations::version::BumpRequest;
use crate::prompts;
use crate::runners::{PhaseKind, PhaseRequest, PhaseRunner, RunEvent, ToolAccess};
use crate::store::{format_phase_timings, PhaseTimings, RunStore};
use crate::ui::console::{bash_matches_verify, format_task_line, spawn_console_renderer};
use crate::ui::{
    color, format_duration, format_phase_banner, format_startup_header_with_details,
    format_subphase_banner, now_timestamp,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowMode {
    PlanAndLoop,
    LoopOnly,
    CompleteOnly,
    DryRun,
}

#[derive(Debug, Clone)]
pub struct WorkflowOptions {
    pub mode: WorkflowMode,
    pub goal: Option<String>,
    pub plan_only: bool,
    pub yes: bool,
    pub run_complete: bool,
    pub max_steps: usize,
    pub repo_dir: PathBuf,
    pub timeout_sec: u64,
    pub time_budget_sec: Option<u64>,
    pub token_budget: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ContextOptions {
    pub max_prompt_tokens: usize,
    pub max_files_per_step: usize,
    pub max_chars_per_file: Option<usize>,
    pub max_skills_per_step: usize,
    pub pinned_skills: Vec<String>,
    pub skills_root: Option<PathBuf>,
    pub hooks: HooksConfig,
    pub project_config: ProjectConfig,
    pub project_name: String,
    /// Optional thinking/reasoning override for the `PLAN` phase (ADR 025).
    pub plan_thinking: Option<String>,
    pub step_thinking: String,
    /// Enables Post-PLAN per-task thinking refinement when `profile = "auto"` (ADR 025).
    pub auto_step_refinement: bool,
    pub bump: Option<BumpRequest>,
    pub usage_totals: Option<std::sync::Arc<std::sync::Mutex<crate::runners::usage::TokenUsage>>>,
    pub time_budget_sec: Option<u64>,
    pub token_budget: Option<u64>,
    /// Optional `run_id` used to record `repair_iterations` (verify→fix retries)
    /// against the running phase in the RunStore.
    pub run_id: Option<String>,
    /// Path to the RunStore SQLite DB (used to record repair iterations).
    pub db_path: Option<std::path::PathBuf>,
    /// Shared open RunStore handle reused across the entire run.
    pub store: Option<RunStore>,
    /// Active profile name recorded on per-phase rows.
    pub profile_name: Option<String>,
    /// Pre-resolved startup detail line from the CLI's `ResolvedConfig`, so
    /// phase headers reflect CLI overrides without replaying them from the
    /// project config.
    pub startup_details: Option<String>,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            max_prompt_tokens: 28_000,
            max_files_per_step: 3,
            max_chars_per_file: None,
            max_skills_per_step: 3,
            pinned_skills: Vec::new(),
            skills_root: None,
            hooks: HooksConfig::default(),
            project_config: ProjectConfig::default(),
            project_name: "project".to_string(),
            plan_thinking: None,
            step_thinking: "minimal".to_string(),
            auto_step_refinement: false,
            bump: None,
            usage_totals: None,
            time_budget_sec: None,
            token_budget: None,
            run_id: None,
            db_path: None,
            store: None,
            profile_name: None,
            startup_details: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowOutcome {
    DryRun { remaining: usize },
    PlanOnly { remaining: usize },
    Completed { steps_run: usize, remaining: usize },
    CompletedWithDeploy { steps_run: usize },
}

pub async fn run_workflow(
    opts: WorkflowOptions,
    runner: &dyn PhaseRunner,
) -> Result<WorkflowOutcome, FlowError> {
    let plan_path = opts.repo_dir.join("PLAN.md");
    let ctx_opts = ContextOptions::default();

    if opts.mode == WorkflowMode::DryRun {
        return handle_dry_run(&opts, &plan_path);
    }

    if opts.mode == WorkflowMode::CompleteOnly {
        run_complete_phase(&opts, &ctx_opts, runner, None).await?;
        return Ok(WorkflowOutcome::CompletedWithDeploy { steps_run: 0 });
    }

    let is_repo = is_git_repo(&opts.repo_dir);
    let mut skill_index = SkillIndex::new();

    if opts.mode == WorkflowMode::PlanAndLoop {
        let outcome = run_plan_phase(
            &opts,
            &ctx_opts,
            runner,
            &plan_path,
            is_repo,
            &mut skill_index,
        )
        .await?;
        if let Some(early) = outcome {
            return Ok(early);
        }
    }

    run_loop_and_handoff(
        &opts,
        &ctx_opts,
        runner,
        runner,
        &plan_path,
        is_repo,
        &mut skill_index,
    )
    .await
}

pub async fn run_workflow_with_router(
    opts: WorkflowOptions,
    ctx_opts: ContextOptions,
    router: &PhaseRouter,
) -> Result<WorkflowOutcome, FlowError> {
    let plan_path = opts.repo_dir.join("PLAN.md");

    if opts.mode == WorkflowMode::DryRun {
        return handle_dry_run(&opts, &plan_path);
    }

    if opts.mode == WorkflowMode::CompleteOnly {
        run_complete_phase(
            &opts,
            &ctx_opts,
            router.for_phase(PhaseKind::Complete),
            None,
        )
        .await?;
        return Ok(WorkflowOutcome::CompletedWithDeploy { steps_run: 0 });
    }

    let is_repo = is_git_repo(&opts.repo_dir);
    let mut skill_index = SkillIndex::new();

    if opts.mode == WorkflowMode::PlanAndLoop {
        if let Some(early) = run_plan_phase(
            &opts,
            &ctx_opts,
            router.for_phase(PhaseKind::Plan),
            &plan_path,
            is_repo,
            &mut skill_index,
        )
        .await?
        {
            return Ok(early);
        }
    }

    run_loop_and_handoff(
        &opts,
        &ctx_opts,
        router.for_phase(PhaseKind::Step),
        router.for_phase(PhaseKind::Complete),
        &plan_path,
        is_repo,
        &mut skill_index,
    )
    .await
}

pub fn router_from_single(runner: Arc<dyn PhaseRunner>) -> PhaseRouter {
    PhaseRouter::single(runner)
}

fn handle_dry_run(opts: &WorkflowOptions, plan_path: &Path) -> Result<WorkflowOutcome, FlowError> {
    if !plan_path.is_file() {
        println!("Dry run: no PLAN.md in {}.", opts.repo_dir.display());
        if let Some(goal) = &opts.goal {
            println!("Would run /plan for: {goal}");
        }
        return Ok(WorkflowOutcome::DryRun { remaining: 0 });
    }
    let doc = PlanDocument::from_file(plan_path)?;
    let remaining = doc.count_remaining();
    println!(
        "Dry run: {remaining} unchecked task(s) in PLAN.md (max_steps={}).",
        opts.max_steps
    );
    if let Some(next) = doc.next_task() {
        println!(
            "{} {}",
            color::step("Next:"),
            format_task_line(&next.raw_line)
        );
    }
    Ok(WorkflowOutcome::DryRun { remaining })
}

async fn run_plan_phase(
    opts: &WorkflowOptions,
    ctx_opts: &ContextOptions,
    plan_runner: &dyn PhaseRunner,
    plan_path: &Path,
    is_repo: bool,
    skill_index: &mut SkillIndex,
) -> Result<Option<WorkflowOutcome>, FlowError> {
    let goal = opts.goal.as_deref().ok_or_else(|| {
        FlowError::Usage("provide a goal or use 'loop' with an existing PLAN.md".into())
    })?;
    let phase_id = start_phase_row(ctx_opts, "plan");
    let max_turns =
        effective_max_turns_for_profile(ctx_opts.profile_name.as_deref(), &ctx_opts.project_config);
    let mut timings = PhaseTimings::default();
    let mode_label = ctx_opts
        .project_config
        .workflow
        .as_deref()
        .or(ctx_opts.project_config.profile.as_deref())
        .unwrap_or("default");
    println!(
        "{}",
        color::banner(&format_startup_header_with_details(
            mode_label,
            &ctx_opts.project_name,
            ctx_opts.startup_details.as_deref(),
        ))
    );
    if ctx_opts.project_config.git.auto_branch && is_repo {
        let git_started = Instant::now();
        let base_branch = ctx_opts
            .project_config
            .git
            .branch
            .as_deref()
            .unwrap_or("main");
        if let Some(branch) = ensure_workflow_branch(
            &opts.repo_dir,
            goal,
            base_branch,
            &ctx_opts.project_config.git.branch_prefix,
        )? {
            println!("{}", color::ok(&format!("✓ Workflow branch: {branch}")));
        }
        timings.git_ms += git_started.elapsed().as_millis() as u64;
    }
    println!(
        "{}",
        color::banner(&format_phase_banner("[1/3] PLAN", None))
    );
    let plan_started = Instant::now();
    let pack_started = Instant::now();
    let template = prompts::load_prompt("plan")?;
    let granularity_hint = if ctx_opts.max_files_per_step <= 3 {
        "fits within a single lean session"
    } else {
        "groups cohesive multi-file changes into fewer, larger tasks up to the file limit"
    };
    let rendered = template
        .replace(
            "{{MAX_FILES_PER_STEP}}",
            &ctx_opts.max_files_per_step.max(1).to_string(),
        )
        .replace("{{PLAN_GRANULARITY}}", granularity_hint);
    // Invoke memory_cmd hook to inject historical context before the goal.
    let hook_ctx = HookContext {
        repo_dir: Some(&opts.repo_dir),
        command: None,
        goal: Some(goal),
    };
    let memory_outcome = run_hook_with_context(&ctx_opts.hooks.memory_cmd, &hook_ctx).await;
    let historical_context = if memory_outcome.allowed && !memory_outcome.output.trim().is_empty() {
        Some(format!(
            "## Historical Context\n{}",
            memory_outcome.output.trim()
        ))
    } else {
        None
    };
    let prompt = crate::context::layer::render_prompt_with_context(
        &opts.repo_dir,
        &ctx_opts.project_config.context,
        &rendered,
        historical_context.as_deref(),
        goal,
    )
    .await;
    timings.pack_ms += pack_started.elapsed().as_millis() as u64;

    let (staged_dir, disable_defaults) = stage_skills_for_query(ctx_opts, goal, skill_index)?;
    let skills_path = staged_dir.as_ref().map(|d| d.path().to_path_buf());
    let started_clean = !has_dirty_code_changes_async(&opts.repo_dir).await?;
    let llm_started = Instant::now();
    let plan_thinking = ctx_opts.plan_thinking.as_deref().unwrap_or("");
    let stats = invoke_phase(
        plan_runner,
        PhaseKind::Plan,
        prompt.clone(),
        opts,
        skills_path.clone(),
        disable_defaults,
        plan_thinking,
        Some(max_turns),
    )
    .await?;
    timings.llm_total_ms += llm_started.elapsed().as_millis() as u64;
    timings.llm_ttft_ms += stats.llm_ttft_ms;
    timings.tools_ms += stats.tools_ms;
    record_usage(ctx_opts, &stats);
    let mut total_stats = stats;
    let plan_has_tasks = plan_path.is_file()
        && plan_io::read_plan(plan_path)
            .map(|doc| doc.count_remaining() > 0)
            .unwrap_or(false);
    let mut reverted_plan_edits = false;
    if !plan_has_tasks || (started_clean && has_dirty_code_changes_async(&opts.repo_dir).await?) {
        if started_clean {
            revert_plan_working_tree_async(&opts.repo_dir).await?;
            for transient in ["PLAN.md", "PROGRESS.md"] {
                if let Err(e) = std::fs::remove_file(opts.repo_dir.join(transient)) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(e.into());
                    }
                }
            }
            reverted_plan_edits = true;
        }
        eprintln!(
            "{}",
            color::warn(if reverted_plan_edits {
                "Warning: /plan produced invalid output or modified files; reverted plan-phase edits and retrying once..."
            } else {
                "Warning: /plan produced invalid output; retrying once..."
            })
        );
        let retry_prompt = format!(
            "{prompt}\n\nIMPORTANT: PLAN phase may ONLY create PLAN.md in the repository root. Do NOT edit, create, or delete any other file and do NOT run mutating commands. Write 2-5 unchecked tasks (`- [ ] **T1**: ... | Files: ... | Verify: ...`) in PLAN.md and stop immediately."
        );
        let retry_llm_started = Instant::now();
        let retry_stats = invoke_phase(
            plan_runner,
            PhaseKind::Plan,
            retry_prompt,
            opts,
            skills_path.clone(),
            disable_defaults,
            plan_thinking,
            Some(max_turns),
        )
        .await?;
        timings.llm_total_ms += retry_llm_started.elapsed().as_millis() as u64;
        timings.llm_ttft_ms += retry_stats.llm_ttft_ms;
        timings.tools_ms += retry_stats.tools_ms;
        record_usage(ctx_opts, &retry_stats);
        total_stats.prompt_tokens += retry_stats.prompt_tokens;
        total_stats.cached_tokens += retry_stats.cached_tokens;
        total_stats.completion_tokens += retry_stats.completion_tokens;
        total_stats.reasoning_tokens += retry_stats.reasoning_tokens;
    }
    println!(
        "{}",
        color::dim(&format!(
            "✓ PLAN finished in {}",
            format_duration(plan_started.elapsed())
        ))
    );

    if !plan_path.is_file() {
        finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "failed", 1);
        return Err(FlowError::Runner(
            "/plan did not produce PLAN.md in repository".into(),
        ));
    }
    let mut doc = plan_io::read_plan(plan_path)?;
    let mut remaining = doc.count_remaining();
    if remaining == 0 {
        finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "failed", 1);
        let message = if reverted_plan_edits {
            "/plan did not produce unchecked tasks in PLAN.md (accidental plan-phase edits were reverted)"
        } else {
            "/plan did not produce unchecked tasks in PLAN.md"
        };
        return Err(FlowError::Runner(message.into()));
    }
    plan_io::ensure_progress_initialized(&opts.repo_dir, goal, &doc);

    println!(
        "{}",
        color::step(&format_subphase_banner(&format!(
            "Generated PLAN.md ({remaining} tasks)"
        )))
    );
    for task in doc.tasks.iter().filter(|t| !t.done) {
        println!("{}", format_task_line(&task.raw_line));
    }
    let mut gate_warnings = validate_plan(&doc, ctx_opts.max_files_per_step);
    let gate_mode = ctx_opts.project_config.plan_gate_mode.as_deref();
    let actionable_warnings = plan::resplit_warnings(&gate_warnings);
    let initial_warning_count = actionable_warnings.len();

    // Post-PLAN re-split gate (G5): at most ONE extra PLAN round that feeds
    // actionable density warnings back to the planner so it can rewrite
    // PLAN.md into atomic tasks. No loops, no extra files, no new command.
    if should_resplit_plan(&gate_warnings, gate_mode) {
        eprintln!(
            "{}",
            color::warn(&format!(
                "Plan Gate: {} warning(s) — requesting one automatic re-split round",
                actionable_warnings.len()
            ))
        );
        let resplit_prompt = format!(
            "{prompt}\n\n{}",
            format_plan_resplit_feedback(&actionable_warnings, ctx_opts.max_files_per_step)
        );
        let resplit_started = Instant::now();
        let resplit_stats = invoke_phase(
            plan_runner,
            PhaseKind::Plan,
            resplit_prompt,
            opts,
            skills_path.clone(),
            disable_defaults,
            plan_thinking,
            Some(max_turns),
        )
        .await?;
        timings.llm_total_ms += resplit_started.elapsed().as_millis() as u64;
        timings.llm_ttft_ms += resplit_stats.llm_ttft_ms;
        timings.tools_ms += resplit_stats.tools_ms;
        record_usage(ctx_opts, &resplit_stats);
        total_stats.prompt_tokens += resplit_stats.prompt_tokens;
        total_stats.cached_tokens += resplit_stats.cached_tokens;
        total_stats.completion_tokens += resplit_stats.completion_tokens;
        total_stats.reasoning_tokens += resplit_stats.reasoning_tokens;

        // Re-parse and re-validate exactly once.
        doc = plan_io::read_plan(plan_path)?;
        remaining = doc.count_remaining();
        gate_warnings = validate_plan(&doc, ctx_opts.max_files_per_step);
        if gate_warnings.is_empty() {
            println!(
                "{}",
                color::ok(&format!(
                    "✓ Plan Gate: re-split resolved {initial_warning_count} warning(s)"
                ))
            );
        }
    }

    if gate_warnings.is_empty() {
        if initial_warning_count == 0 {
            println!(
                "{}",
                color::ok("✓ Plan Gate: all tasks concrete & verifiable")
            );
        }
    } else {
        for w in &gate_warnings {
            eprintln!("{}", color::warn(&format!("Plan Gate warning: {w}")));
        }
        if gate_mode.is_some_and(|m| m.eq_ignore_ascii_case("block")) {
            finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "failed", 1);
            return Err(FlowError::PolicyDenied(format!(
                "Plan Gate blocked plan with {} warning(s) (plan_gate_mode = \"block\")",
                gate_warnings.len()
            )));
        }
    }
    drop(staged_dir);
    println!();

    let post_plan_ctx = HookContext {
        repo_dir: Some(&opts.repo_dir),
        command: None,
        goal: Some(goal),
    };
    let post_plan = run_hook_with_context(&ctx_opts.hooks.post_plan, &post_plan_ctx).await;
    if !post_plan.allowed {
        finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "failed", 1);
        return Err(FlowError::PolicyDenied(format!(
            "post_plan hook blocked the workflow: {}",
            post_plan.message.unwrap_or_default()
        )));
    }
    if let Some(msg) = &post_plan.message {
        eprintln!("{}", color::warn(&format!("post_plan hook: {msg}")));
    }

    if opts.plan_only {
        finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "completed", 0);
        println!("Plan-only mode: stopping after /plan.");
        return Ok(Some(WorkflowOutcome::PlanOnly { remaining }));
    }

    if !opts.yes {
        let wait_started = Instant::now();
        print!(
            "{}",
            color::warn("Press Enter to start step loop (or Ctrl+C to abort)... ")
        );
        let _ = io::stdout().flush();
        tokio::task::spawn_blocking(|| {
            let mut buf = String::new();
            io::stdin().read_line(&mut buf)
        })
        .await
        .map_err(|e| FlowError::Runner(format!("stdin task join error: {e}")))??;
        timings.human_wait_ms += wait_started.elapsed().as_millis() as u64;
    }

    finish_phase_row(ctx_opts, phase_id, &total_stats, &timings, "completed", 0);
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn run_loop_and_handoff(
    opts: &WorkflowOptions,
    ctx_opts: &ContextOptions,
    step_runner: &dyn PhaseRunner,
    complete_runner: &dyn PhaseRunner,
    plan_path: &Path,
    is_repo: bool,
    skill_index: &mut SkillIndex,
) -> Result<WorkflowOutcome, FlowError> {
    if !plan_path.is_file() {
        return Err(FlowError::Usage(format!(
            "PLAN.md not found in {}",
            opts.repo_dir.display()
        )));
    }

    let max_turns =
        effective_max_turns_for_profile(ctx_opts.profile_name.as_deref(), &ctx_opts.project_config);
    let step_prompt = prompts::load_prompt("step")?;
    // Ensure any retained warm session starts fresh for this step loop (ADR 024).
    step_runner.reset_session();
    let mut stalled = false;
    let mut steps_run = 0;
    let mut total_turns = 0usize;
    let mut total_prompt_tokens = 0u64;
    let mut total_cached_tokens = 0u64;
    let mut total_completion_tokens = 0u64;
    let mut total_reasoning_tokens = 0u64;
    let mut total_tools = 0usize;
    let mut loop_timings = PhaseTimings::default();
    let loop_started = Instant::now();
    let mut prev_step_elapsed: Option<Duration> = None;
    let mut last_verify_failure: Option<String> = None;
    let mut last_verify_outcome: Option<String> = None;
    let mut last_verified_gate: Option<(String, String)> = None;
    let mut retry_state: Option<(String, u8)> = None;
    let mut handoff_reason: Option<String> = None;
    const MAX_TASK_RETRIES: u8 = 2;

    let plan_path_owned = plan_path.to_path_buf();
    let initial_raw =
        tokio::task::spawn_blocking(move || std::fs::read_to_string(&plan_path_owned))
            .await
            .map_err(|e| FlowError::Runner(format!("plan read task join error: {e}")))??;
    let mut cached_plan: (String, PlanDocument) = {
        let doc = parse_plan(&initial_raw);
        (initial_raw, doc)
    };

    println!(
        "{}",
        color::banner(&format_phase_banner(
            &format!("[2/3] STEP LOOP (max {})", opts.max_steps),
            None
        ))
    );
    for i in 1..=opts.max_steps {
        if let Some(budget_sec) = ctx_opts.time_budget_sec {
            let elapsed = loop_started.elapsed().as_secs();
            if elapsed > budget_sec {
                eprintln!(
                    "{}",
                    color::warn(&format!(
                        "Time budget exceeded: {elapsed}s elapsed > {budget_sec}s (--time-budget); stopping step loop."
                    ))
                );
                return Err(FlowError::BudgetExceeded(format!(
                    "time budget of {budget_sec}s exceeded ({elapsed}s elapsed)"
                )));
            }
        }
        if let Some(budget_tokens) = ctx_opts.token_budget {
            if let Some(totals) = &ctx_opts.usage_totals {
                let used = totals.lock().map(|u| u.total_tokens()).unwrap_or(0);
                if used > budget_tokens {
                    eprintln!(
                        "{}",
                        color::warn(&format!(
                            "Token budget exceeded: {used} tokens accumulated > {budget_tokens} (--token-budget); stopping step loop."
                        ))
                    );
                    return Err(FlowError::BudgetExceeded(format!(
                        "token budget of {budget_tokens} exceeded ({used} tokens accumulated)"
                    )));
                }
            }
        }
        let before = cached_plan.1.count_remaining();
        if before == 0 {
            break;
        }
        let step_started = Instant::now();
        let step_phase_id = start_phase_row(ctx_opts, "step");
        let mut step_timings = PhaseTimings::default();
        let next_owned = cached_plan.1.next_task().cloned();
        let next = next_owned.as_ref();
        if ctx_opts.project_config.git.auto_commit_step && is_repo {
            let git_started = Instant::now();
            let snapshot = status_snapshot(&opts.repo_dir, is_repo)?;
            if snapshot.has_code_changes {
                let subjects = last_commit_subjects(&opts.repo_dir, 5);
                if let Some(last_done) = cached_plan.1.tasks.iter().rev().find(|t| t.done) {
                    let done_id = last_done.id.as_deref().unwrap_or("task");
                    let marker = format!("feat(flow): {done_id}");
                    if !subjects.iter().any(|s| s.starts_with(&marker)) {
                        let msg = format!("feat(flow): {done_id} — {}", last_done.title);
                        match commit_code_changes_with_snapshot(
                            &opts.repo_dir,
                            &msg,
                            ctx_opts.project_config.git.step_no_verify,
                            &snapshot,
                        ) {
                            Ok(Some(sha)) => {
                                println!(
                                    "{}",
                                    color::ok(&format!("✓ Reconciled commit for {done_id}: {sha}"))
                                );
                            }
                            Ok(None) => {}
                            Err(e) => {
                                eprintln!(
                                    "{}",
                                    color::warn(&format!(
                                        "Warning: reconciled auto-commit skipped for {done_id}: {e}"
                                    ))
                                );
                            }
                        }
                    } else if let Some(t) = next {
                        let next_id = t.id.as_deref().unwrap_or("task");
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Recovered dirty working tree for pending task {next_id}"
                            ))
                        );
                    }
                } else if let Some(t) = next {
                    let next_id = t.id.as_deref().unwrap_or("task");
                    eprintln!(
                        "{}",
                        color::warn(&format!(
                            "Recovered dirty working tree for pending task {next_id}"
                        ))
                    );
                }
            }
            step_timings.git_ms += git_started.elapsed().as_millis() as u64;
        }

        let prev_note = prev_step_elapsed
            .map(|d| format!(" | prev step: {}", format_duration(d)))
            .unwrap_or_default();
        println!(
            "{}",
            color::step(&format_subphase_banner(&format!(
                "Step {i}/{} (remaining: {before}) [{}]{prev_note}",
                opts.max_steps,
                now_timestamp()
            )))
        );
        if let Some(t) = next {
            println!("{} {}", color::step("Next:"), format_task_line(&t.raw_line));
        }

        let pack_started = Instant::now();
        let verify_feedback = last_verify_failure.take();
        let step_rules = next.and_then(|t| {
            crate::context::layer::format_step_rules(
                &opts.repo_dir,
                &ctx_opts.project_config.context,
                &t.files,
            )
        });
        let combined_extra = match (step_rules, verify_feedback) {
            (Some(rules), Some(fb)) => Some(format!("{rules}\n\n{fb}")),
            (Some(rules), None) => Some(rules),
            (None, Some(fb)) => Some(fb),
            (None, None) => None,
        };
        let packed = pack_context(&PackRequest {
            base_prompt: &step_prompt,
            repo_dir: &opts.repo_dir,
            task: next,
            progress_tail_lines: 25,
            max_prompt_tokens: ctx_opts.max_prompt_tokens,
            max_files_per_step: ctx_opts.max_files_per_step,
            max_chars_per_file: ctx_opts.max_chars_per_file,
            extra_context: combined_extra.as_deref(),
        });
        for w in &packed.warnings {
            eprintln!("Context warning: {w}");
        }
        step_timings.pack_ms += pack_started.elapsed().as_millis() as u64;

        let query = next.map(|t| t.title.as_str()).unwrap_or("");
        let (staged_dir, disable_defaults) = stage_skills_for_query(ctx_opts, query, skill_index)?;
        let skills_path = staged_dir.as_ref().map(|d| d.path().to_path_buf());
        let pre_step_snapshot = status_snapshot(&opts.repo_dir, is_repo)?;
        let llm_started = Instant::now();
        let effective_step_thinking = if ctx_opts.auto_step_refinement {
            if let Some(task) = next {
                let refined = crate::config::refine_step_thinking_for_task(
                    &ctx_opts.step_thinking,
                    task,
                    ctx_opts.project_config.min_tier,
                );
                if refined != ctx_opts.step_thinking {
                    println!(
                        "{}",
                        color::dim(&format!(
                            "routing(step): thinking '{}' -> '{}' ({} files)",
                            ctx_opts.step_thinking,
                            refined,
                            task.files.len()
                        ))
                    );
                }
                refined
            } else {
                ctx_opts.step_thinking.clone()
            }
        } else {
            ctx_opts.step_thinking.clone()
        };
        let stats = invoke_phase(
            step_runner,
            PhaseKind::Step,
            packed.prompt,
            opts,
            skills_path,
            disable_defaults,
            &effective_step_thinking,
            Some(max_turns),
        )
        .await?;
        step_timings.llm_total_ms += llm_started.elapsed().as_millis() as u64;
        step_timings.llm_ttft_ms += stats.llm_ttft_ms;
        step_timings.tools_ms += stats.tools_ms;
        drop(staged_dir);
        let step_elapsed = step_started.elapsed();
        prev_step_elapsed = Some(step_elapsed);
        steps_run += 1;
        total_turns += stats.turns;
        total_tools += stats.tool_calls;
        total_prompt_tokens += stats.prompt_tokens;
        total_cached_tokens += stats.cached_tokens;
        total_completion_tokens += stats.completion_tokens;
        total_reasoning_tokens += stats.reasoning_tokens;
        record_usage(ctx_opts, &stats);
        println!(
            "{}",
            color::dim(&format!(
                "✓ Step {i} finished in {} ({} turns, {} tools)",
                format_duration(step_elapsed),
                stats.turns,
                stats.tool_calls
            ))
        );
        if let Some(reason) = &stats.abort_reason {
            step_runner.reset_session();
            eprintln!(
                "{}",
                color::warn(&format!("Step {i} stopped early by guardrail: {reason}"))
            );
        }

        let exceeded_turn_cap = stats.turns > max_turns;
        // Re-read PLAN.md only after agent execution (external mutation boundary).
        let plan_path_owned = plan_path.to_path_buf();
        let after_raw =
            tokio::task::spawn_blocking(move || std::fs::read_to_string(&plan_path_owned))
                .await
                .map_err(|e| FlowError::Runner(format!("plan read task join error: {e}")))??;
        let after_doc = parse_plan(&after_raw);
        let mut after = after_doc.count_remaining();
        cached_plan = (after_raw, after_doc);
        let mut retry_on_verify_failure = false;
        let mut verify_passed_cmd: Option<String> = None;
        if after >= before {
            if let Some(reason) = &stats.abort_reason {
                // Guardrail aborted the step early: never auto-verify or tick
                // the task done, since the agent did not finish its work.
                let task_label = next
                    .and_then(|t| t.id.as_deref())
                    .unwrap_or_else(|| next.map(|t| t.title.as_str()).unwrap_or("task"))
                    .to_string();
                let attempts_used = match &retry_state {
                    Some((lbl, count)) if lbl == &task_label => *count,
                    _ => 0,
                };
                if attempts_used < MAX_TASK_RETRIES {
                    let next_attempt = attempts_used + 1;
                    retry_state = Some((task_label.clone(), next_attempt));
                    record_phase_repair(ctx_opts, step_phase_id);
                    last_verify_failure = Some(format!(
                        "Previous attempt was stopped early by a guardrail: {reason}. Do not repeat the same tool calls; apply the required edits to the repository files instead, then run Verify."
                    ));
                    retry_on_verify_failure = true;
                    eprintln!(
                        "{}",
                        color::warn(&format!(
                            "Retrying task ({next_attempt}/{MAX_TASK_RETRIES}) after guardrail abort with feedback..."
                        ))
                    );
                } else {
                    eprintln!(
                        "{}",
                        color::warn(&format!(
                            "Step {i} stopped early by guardrail ({reason}) and retries are exhausted; stopping and recording handoff."
                        ))
                    );
                    plan_io::append_progress_diagnostic(
                        &opts.repo_dir,
                        next,
                        &format!(
                            "Stopped step: guardrail abort after {MAX_TASK_RETRIES} retries: {reason}. Split this task before resuming."
                        ),
                    );
                    handoff_reason = Some(format!("guardrail abort: {reason}"));
                    stalled = true;
                    add_timings(&mut loop_timings, &step_timings);
                    finish_phase_row(ctx_opts, step_phase_id, &stats, &step_timings, "failed", 1);
                    break;
                }
            } else if let Some(verify_cmd) = next.and_then(|t| t.verify.as_deref()) {
                let already_verified = !stats.edited_after_bash
                    && stats
                        .last_bash_ok_cmd
                        .as_deref()
                        .is_some_and(|c| bash_matches_verify(c, verify_cmd));
                let verify_started = Instant::now();
                let (verified, err_output) = if already_verified {
                    (true, String::new())
                } else {
                    run_step_verify(&opts.repo_dir, verify_cmd, Some(&ctx_opts.hooks.pre_exec))
                        .await
                };
                step_timings.verify_ms += verify_started.elapsed().as_millis() as u64;
                if verified {
                    retry_state = None;
                    verify_passed_cmd = Some(verify_cmd.to_string());
                    last_verify_outcome = Some(format!("passed: `{verify_cmd}`"));
                    if stats.max_turns_reached {
                        println!(
                            "{}",
                            color::ok(&format!(
                                "✓ Step {i} hit max_tool_turns ({}), but Verify passed; completing task.",
                                stats.max_turns_limit.unwrap_or(max_turns)
                            ))
                        );
                    }
                    // Tick against the current on-disk PLAN.md, not a possibly
                    // stale cached raw string (agent or --resume may have updated it),
                    // so the remaining task count always decreases on Verify pass.
                    let status_msg = if already_verified {
                        format!("✓ Verify already passed in step; marked task done in PLAN.md & PROGRESS.md ({verify_cmd})")
                    } else {
                        format!("✓ Auto-verify passed; marked task done in PLAN.md & PROGRESS.md ({verify_cmd})")
                    };
                    if mark_verified_task_done(
                        &opts.repo_dir,
                        plan_path,
                        &mut cached_plan,
                        next,
                        verify_cmd,
                        &status_msg,
                    ) {
                        after = cached_plan.1.count_remaining();
                    }
                } else {
                    let task_label = next
                        .and_then(|t| t.id.as_deref())
                        .unwrap_or_else(|| next.map(|t| t.title.as_str()).unwrap_or("task"))
                        .to_string();
                    let attempts_used = match &retry_state {
                        Some((lbl, count)) if lbl == &task_label => *count,
                        _ => 0,
                    };
                    let compact_diag = if !err_output.is_empty() {
                        crate::engine::verify_extract::extract_verify_diagnostics(
                            &err_output,
                            ctx_opts.project_config.verify.error_profile.as_deref(),
                        )
                    } else {
                        String::new()
                    };
                    last_verify_outcome = Some(format!("failed: `{verify_cmd}`"));
                    if stats.max_turns_reached {
                        let limit = stats.max_turns_limit.unwrap_or(max_turns);
                        add_timings(&mut loop_timings, &step_timings);
                        finish_phase_row(
                            ctx_opts,
                            step_phase_id,
                            &stats,
                            &step_timings,
                            "failed",
                            1,
                        );
                        let detail = if compact_diag.is_empty() {
                            String::new()
                        } else {
                            format!("\n{compact_diag}")
                        };
                        return Err(FlowError::Runner(format!(
                            "native runner exceeded max_tool_turns ({limit}); Verify `{verify_cmd}` failed{detail}"
                        )));
                    }
                    if !compact_diag.is_empty() {
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Verify failed for '{verify_cmd}':\n{compact_diag}"
                            ))
                        );
                    } else {
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Task '{task_label}' made no file changes and did not satisfy Verify '{verify_cmd}'."
                            ))
                        );
                    }
                    if !exceeded_turn_cap && attempts_used < MAX_TASK_RETRIES {
                        let next_attempt = attempts_used + 1;
                        retry_state = Some((task_label.clone(), next_attempt));
                        record_phase_repair(ctx_opts, step_phase_id);
                        last_verify_failure = Some(if !compact_diag.is_empty() {
                            format!(
                                "Previous attempt failed Verify `{verify_cmd}`:\n```\n{compact_diag}\n```\nFix the issue and make sure Verify passes."
                            )
                        } else {
                            format!(
                                "Previous attempt made no file changes and did not satisfy Verify `{verify_cmd}`. Read any truncated target files with offset/limit, apply the required edits, and run Verify."
                            )
                        });
                        retry_on_verify_failure = true;
                        step_runner.reset_session();
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Retrying task ({next_attempt}/{MAX_TASK_RETRIES}) with error feedback..."
                            ))
                        );
                    }
                }
            } else if stats.max_turns_reached {
                // No Verify: command to salvage the step; fail closed with the
                // original max_tool_turns error after recording the failed phase.
                let limit = stats.max_turns_limit.unwrap_or(max_turns);
                add_timings(&mut loop_timings, &step_timings);
                finish_phase_row(ctx_opts, step_phase_id, &stats, &step_timings, "failed", 1);
                return Err(FlowError::Runner(format!(
                    "native runner exceeded max_tool_turns ({limit})"
                )));
            }
        }
        if exceeded_turn_cap && stats.abort_reason.is_none() {
            if after < before {
                eprintln!(
                    "{}",
                    color::warn(&format!(
                        "Step {i} exceeded max_turns_per_step ({} > {max_turns}), but Verify passed; keeping task completed.",
                        stats.turns
                    ))
                );
            } else {
                eprintln!(
                    "{}",
                    color::warn(&format!(
                        "Step {i} exceeded max_turns_per_step ({} > {max_turns}) without passing Verify; stopping and recording handoff.",
                        stats.turns
                    ))
                );
                plan_io::append_progress_diagnostic(
                    &opts.repo_dir,
                    next,
                    &format!(
                        "Stopped step: turn cap exceeded ({} > max_turns_per_step={max_turns}) without passing Verify. Split this task before resuming.",
                        stats.turns
                    ),
                );
                handoff_reason = Some(format!(
                    "turn cap exceeded ({} > max_turns_per_step={max_turns})",
                    stats.turns
                ));
                stalled = true;
                add_timings(&mut loop_timings, &step_timings);
                finish_phase_row(ctx_opts, step_phase_id, &stats, &step_timings, "failed", 1);
                break;
            }
        }
        if retry_on_verify_failure {
            add_timings(&mut loop_timings, &step_timings);
            finish_phase_row(ctx_opts, step_phase_id, &stats, &step_timings, "failed", 1);
            continue;
        }
        if after >= before && stats.abort_reason.is_none() {
            let post_step_snapshot = status_snapshot(&opts.repo_dir, is_repo)?;
            if let Some(verify_cmd) =
                stalled_step_verify_cmd(next, &pre_step_snapshot, &post_step_snapshot)
            {
                let verify_started = Instant::now();
                let (verified, _) =
                    run_step_verify(&opts.repo_dir, verify_cmd, Some(&ctx_opts.hooks.pre_exec))
                        .await;
                step_timings.verify_ms += verify_started.elapsed().as_millis() as u64;
                if verified
                    && mark_verified_task_done(
                        &opts.repo_dir,
                        plan_path,
                        &mut cached_plan,
                        next,
                        verify_cmd,
                        &format!(
                            "✓ Step {i} made code changes and deterministic Verify passed; marked task done in PLAN.md & PROGRESS.md ({verify_cmd})"
                        ),
                    )
                {
                    after = cached_plan.1.count_remaining();
                    verify_passed_cmd = Some(verify_cmd.to_string());
                    last_verify_outcome = Some(format!("passed: `{verify_cmd}`"));
                } else {
                    eprintln!(
                        "{}",
                        color::warn(&format!(
                            "Step {i} deterministic Verify failed for '{verify_cmd}'; failing closed."
                        ))
                    );
                }
            }
            if after >= before {
                eprintln!(
                    "{}",
                    color::warn(&format!(
                        "Warning: task count did not decrease (before={before}, after={after}). Triggering handoff."
                    ))
                );
                handoff_reason = Some(format!(
                    "task count did not decrease (before={before}, after={after})"
                ));
                stalled = true;
                add_timings(&mut loop_timings, &step_timings);
                finish_phase_row(ctx_opts, step_phase_id, &stats, &step_timings, "failed", 1);
                break;
            }
        }

        if ctx_opts.project_config.git.auto_commit_step && is_repo {
            let git_started = Instant::now();
            if let Some(t) = next {
                let task_id = t.id.as_deref().unwrap_or("task");
                let msg = format!("feat(flow): {task_id} — {}", t.title);
                match status_snapshot(&opts.repo_dir, is_repo).and_then(|snap| {
                    commit_code_changes_with_snapshot(
                        &opts.repo_dir,
                        &msg,
                        ctx_opts.project_config.git.step_no_verify,
                        &snap,
                    )
                }) {
                    Ok(Some(sha)) => {
                        println!("{}", color::ok(&format!("✓ Committed {task_id}: {sha}")));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Warning: auto-commit skipped for {task_id}: {e}"
                            ))
                        );
                    }
                }
            }
            step_timings.git_ms += git_started.elapsed().as_millis() as u64;
        }

        if let Some(cmd) = verify_passed_cmd {
            if is_repo {
                if let Some(sha) = head_sha(&opts.repo_dir) {
                    last_verified_gate = Some((cmd, sha));
                }
            }
        }

        add_timings(&mut loop_timings, &step_timings);
        finish_phase_row(
            ctx_opts,
            step_phase_id,
            &stats,
            &step_timings,
            "completed",
            0,
        );
    }

    let timing_note = format_phase_timings(&loop_timings)
        .map(|t| format!(" [{t}]"))
        .unwrap_or_default();
    println!(
        "{}",
        color::dim(&format!(
            "✓ STEP LOOP summary: {steps_run} step(s), {total_turns} turn(s), {total_tools} tool(s) in {}{timing_note}",
            format_duration(loop_started.elapsed())
        ))
    );
    if total_prompt_tokens + total_completion_tokens > 0 {
        println!(
            "{}",
            color::dim(&crate::ui::format_usage_line(
                total_prompt_tokens,
                total_cached_tokens,
                total_completion_tokens,
                total_reasoning_tokens
            ))
        );
    }

    let remaining_before_handoff = cached_plan.1.count_remaining();
    if !stalled && remaining_before_handoff == 0 {
        println!(
            "{}",
            color::banner(&format_phase_banner(
                "[3/3] HANDOFF",
                Some("skipped — all tasks completed")
            ))
        );
    } else {
        let handoff_prev = prev_step_elapsed.map(|d| format!("prev step: {}", format_duration(d)));
        println!(
            "{}",
            color::banner(&format_phase_banner(
                "[3/3] HANDOFF",
                handoff_prev.as_deref()
            ))
        );
        let handoff_started = Instant::now();
        let handoff_phase_id = start_phase_row(ctx_opts, "handoff");
        let reason = handoff_reason.unwrap_or_else(|| {
            format!(
                "paused after max_steps={} ({remaining_before_handoff} remaining)",
                opts.max_steps
            )
        });
        let git_snap = if is_repo {
            status_snapshot(&opts.repo_dir, true).ok()
        } else {
            None
        };
        let repo_owned = opts.repo_dir.clone();
        let plan_clone = cached_plan.1.clone();
        let reason_clone = reason.clone();
        let verify_clone = last_verify_outcome.clone();
        let _ = tokio::task::spawn_blocking(move || {
            write_deterministic_handoff(
                &repo_owned,
                &plan_clone,
                &reason_clone,
                git_snap.as_ref(),
                verify_clone.as_deref(),
            );
        })
        .await;
        let empty_stats = RunControlState::default();
        let handoff_timings = PhaseTimings::default();
        finish_phase_row(
            ctx_opts,
            handoff_phase_id,
            &empty_stats,
            &handoff_timings,
            "completed",
            0,
        );
        println!(
            "{}",
            color::dim(&format!(
                "✓ HANDOFF snapshot written deterministically in {}",
                format_duration(handoff_started.elapsed())
            ))
        );
    }

    if stalled {
        return Err(FlowError::Stalled);
    }

    let final_remaining = cached_plan.1.count_remaining();
    if final_remaining == 0 {
        println!(
            "{}",
            color::ok("Done: all tasks completed and handoff recorded in PROGRESS.md.")
        );
        if opts.run_complete {
            run_complete_phase(
                opts,
                ctx_opts,
                complete_runner,
                last_verified_gate
                    .as_ref()
                    .map(|(c, h)| (c.as_str(), h.as_str())),
            )
            .await?;
            return Ok(WorkflowOutcome::CompletedWithDeploy { steps_run });
        }
    } else {
        println!(
            "{}",
            color::warn(&format!(
                "Paused after {} step(s) (remaining: {final_remaining}). Resume with: flow loop",
                opts.max_steps
            ))
        );
    }

    Ok(WorkflowOutcome::Completed {
        steps_run,
        remaining: final_remaining,
    })
}

async fn run_complete_phase(
    opts: &WorkflowOptions,
    ctx_opts: &ContextOptions,
    complete_runner: &dyn PhaseRunner,
    last_verified_gate: Option<(&str, &str)>,
) -> Result<(), FlowError> {
    println!(
        "{}",
        color::banner(&format_phase_banner(
            "COMPLETE",
            Some("verify + commit + merge + push + deploy + health")
        ))
    );
    let complete_started = Instant::now();
    let max_turns =
        effective_max_turns_for_profile(ctx_opts.profile_name.as_deref(), &ctx_opts.project_config);
    let complete_phase_id = start_phase_row(ctx_opts, "complete");
    let mut complete_timings = PhaseTimings::default();
    let mut total_stats = RunControlState::default();
    let pre_complete_ctx = HookContext {
        repo_dir: Some(&opts.repo_dir),
        command: None,
        goal: opts.goal.as_deref(),
    };
    let pre_complete = run_hook_with_context(&ctx_opts.hooks.pre_complete, &pre_complete_ctx).await;
    if !pre_complete.allowed {
        finish_phase_row(
            ctx_opts,
            complete_phase_id,
            &total_stats,
            &complete_timings,
            "failed",
            1,
        );
        return Err(FlowError::PolicyDenied(format!(
            "pre_complete hook blocked the workflow: {}",
            pre_complete.message.unwrap_or_default()
        )));
    }
    if let Some(msg) = &pre_complete.message {
        eprintln!("{}", color::warn(&format!("pre_complete hook: {msg}")));
    }

    let has_declarative_pipeline = ctx_opts.project_config.verify.gate.is_some()
        || ctx_opts.project_config.deploy.cmd.is_some()
        || ctx_opts.project_config.deploy.health_url.is_some()
        || ctx_opts.project_config.git.remote.is_some();

    if has_declarative_pipeline {
        let push_enabled = ctx_opts.project_config.git.remote.is_some();
        const MAX_COMPLETE_REPAIRS: usize = 2;
        let mut repair_attempt = 0usize;
        loop {
            let pipeline_started = Instant::now();
            let res = execute_complete_pipeline_with_cache(
                &opts.repo_dir,
                &ctx_opts.project_config,
                push_enabled,
                ctx_opts.bump.clone(),
                opts.goal.as_deref(),
                opts.yes,
                last_verified_gate.map(|(c, _)| c),
                last_verified_gate.map(|(_, h)| h),
            )
            .await;
            complete_timings.verify_ms += pipeline_started.elapsed().as_millis() as u64;
            match res {
                Ok(()) => break,
                Err(err) => {
                    let err_msg = err.to_string();
                    let is_verify_fail = err_msg.contains("integration error (verify)");
                    if is_verify_fail && repair_attempt < MAX_COMPLETE_REPAIRS {
                        repair_attempt += 1;
                        record_phase_repair(ctx_opts, complete_phase_id);
                        eprintln!(
                            "{}",
                            color::warn(&format!(
                                "Verify gate failed; attempting targeted auto-repair step ({repair_attempt}/{MAX_COMPLETE_REPAIRS})..."
                            ))
                        );
                        let compact = crate::engine::verify_extract::extract_verify_diagnostics(
                            &err_msg,
                            ctx_opts.project_config.verify.error_profile.as_deref(),
                        );
                        let repair_prompt = build_repair_prompt(&compact, &opts.repo_dir)?;
                        let llm_started = Instant::now();
                        let repair_stats = invoke_phase(
                            complete_runner,
                            PhaseKind::Step,
                            repair_prompt,
                            opts,
                            None,
                            true,
                            &ctx_opts.step_thinking,
                            Some(max_turns),
                        )
                        .await?;
                        complete_timings.llm_total_ms += llm_started.elapsed().as_millis() as u64;
                        complete_timings.llm_ttft_ms += repair_stats.llm_ttft_ms;
                        complete_timings.tools_ms += repair_stats.tools_ms;
                        record_usage(ctx_opts, &repair_stats);
                        total_stats.prompt_tokens += repair_stats.prompt_tokens;
                        total_stats.cached_tokens += repair_stats.cached_tokens;
                        total_stats.completion_tokens += repair_stats.completion_tokens;
                        total_stats.reasoning_tokens += repair_stats.reasoning_tokens;
                    } else {
                        finish_phase_row(
                            ctx_opts,
                            complete_phase_id,
                            &total_stats,
                            &complete_timings,
                            "failed",
                            1,
                        );
                        return Err(err);
                    }
                }
            }
        }
    } else {
        let complete_prompt = prompts::load_prompt("complete")?;
        let llm_started = Instant::now();
        let stats = invoke_phase(
            complete_runner,
            PhaseKind::Complete,
            complete_prompt,
            opts,
            None,
            true,
            &ctx_opts.step_thinking,
            Some(max_turns),
        )
        .await?;
        complete_timings.llm_total_ms += llm_started.elapsed().as_millis() as u64;
        complete_timings.llm_ttft_ms += stats.llm_ttft_ms;
        complete_timings.tools_ms += stats.tools_ms;
        record_usage(ctx_opts, &stats);
        total_stats = stats;
    }

    finish_phase_row(
        ctx_opts,
        complete_phase_id,
        &total_stats,
        &complete_timings,
        "completed",
        0,
    );
    println!(
        "{}",
        color::dim(&format!(
            "✓ COMPLETE finished in {}",
            format_duration(complete_started.elapsed())
        ))
    );

    Ok(())
}

fn start_phase_row(ctx_opts: &ContextOptions, name: &str) -> Option<i64> {
    let run_id = ctx_opts.run_id.as_deref()?;
    let runner = ctx_opts.profile_name.as_deref().unwrap_or("default");
    if let Some(store) = &ctx_opts.store {
        return store.record_phase_start(run_id, name, runner).ok();
    }
    None
}

fn finish_phase_row(
    ctx_opts: &ContextOptions,
    phase_id: Option<i64>,
    stats: &RunControlState,
    timings: &PhaseTimings,
    status: &str,
    exit_code: i32,
) {
    let (Some(store), Some(pid)) = (&ctx_opts.store, phase_id) else {
        return;
    };
    if stats.prompt_tokens + stats.cached_tokens + stats.completion_tokens + stats.reasoning_tokens
        > 0
    {
        let _ = store.record_phase_usage(
            pid,
            stats.prompt_tokens,
            stats.cached_tokens,
            stats.completion_tokens,
            stats.reasoning_tokens,
        );
    }
    let _ = store.record_phase_timings(pid, timings);
    let _ = store.record_phase_end(pid, status, exit_code);
}

/// Extracts repository file paths referenced in verify diagnostic output so the
/// auto-repair step can be given compact snippets instead of rediscovering files.
fn extract_repair_file_refs(diagnostic: &str) -> Vec<String> {
    const EXTS: [&str; 14] = [
        "rs", "ts", "tsx", "js", "mjs", "py", "go", "java", "kt", "swift", "c", "cpp", "h", "toml",
    ];
    let mut refs: Vec<String> = Vec::new();
    for token in diagnostic.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '"' | '\'' | ',' | '(' | ')' | '[' | ']' | ':' | '{' | '}'
            )
    }) {
        let token = token.trim_start_matches("./");
        let has_ext = token
            .rsplit_once('.')
            .is_some_and(|(_, ext)| EXTS.contains(&ext));
        if token.contains('/')
            && has_ext
            && token.chars().count() > 4
            && !refs.iter().any(|r| r == token)
        {
            refs.push(token.to_string());
        }
    }
    refs
}

/// Builds the auto-repair prompt for a failed verify gate, pre-loading compact
/// snippets of the files referenced in the diagnostics via the shared packer so
/// the model does not waste turns rediscovering them.
fn build_repair_prompt(diagnostic: &str, repo_dir: &Path) -> Result<String, FlowError> {
    let base = prompts::load_prompt("repair")?;
    let refs = extract_repair_file_refs(diagnostic);
    let mut prompt = if refs.is_empty() {
        base.trim_end().to_string()
    } else {
        let task = PlanTask {
            done: false,
            id: None,
            title: "repair".to_string(),
            files: refs,
            verify: None,
            raw_line: "Repair the failing verify gate using the referenced file snippets below."
                .to_string(),
        };
        let req = PackRequest {
            base_prompt: &base,
            repo_dir,
            task: Some(&task),
            progress_tail_lines: 0,
            max_prompt_tokens: 32_000,
            max_files_per_step: 6,
            max_chars_per_file: Some(2_000),
            extra_context: None,
        };
        pack_context(&req).prompt
    };
    prompt.push_str(&format!("\n\n## Error Output\n```\n{diagnostic}\n```\n"));
    Ok(prompt)
}

fn record_phase_repair(ctx_opts: &ContextOptions, phase_id: Option<i64>) {
    if let (Some(store), Some(pid)) = (&ctx_opts.store, phase_id) {
        let _ = store.increment_repair_iterations(pid);
    } else if let (Some(run_id), Some(db_path)) = (&ctx_opts.run_id, &ctx_opts.db_path) {
        if let Ok(store) = RunStore::open(db_path) {
            let _ = store.increment_running_phase_repair(run_id);
        }
    }
}

fn add_timings(acc: &mut PhaseTimings, delta: &PhaseTimings) {
    acc.pack_ms += delta.pack_ms;
    acc.llm_ttft_ms += delta.llm_ttft_ms;
    acc.llm_total_ms += delta.llm_total_ms;
    acc.tools_ms += delta.tools_ms;
    acc.verify_ms += delta.verify_ms;
    acc.git_ms += delta.git_ms;
    acc.human_wait_ms += delta.human_wait_ms;
}

fn write_deterministic_handoff(
    repo_dir: &Path,
    plan_doc: &PlanDocument,
    reason: &str,
    git_snapshot: Option<&GitStatusSnapshot>,
    last_verify_outcome: Option<&str>,
) {
    let progress_path = repo_dir.join("PROGRESS.md");
    let completed_count = plan_doc.tasks.iter().filter(|t| t.done).count();
    let remaining: Vec<String> = plan_doc
        .tasks
        .iter()
        .filter(|t| !t.done)
        .map(|t| match &t.id {
            Some(id) => format!("- [ ] {id}: {}", t.title),
            None => format!("- [ ] {}", t.title),
        })
        .collect();
    let mut entry = format!(
        "\n## HANDOFF [{}]\n- **Reason**: {reason}\n- **Completed tasks**: {completed_count}\n- **Remaining tasks**: {}\n",
        now_timestamp(),
        remaining.len()
    );
    if let Some(verify) = last_verify_outcome {
        entry.push_str(&format!("- **Last verify**: {verify}\n"));
    }
    if let Some(snap) = git_snapshot {
        if !snap.paths.is_empty() {
            entry.push_str(&format!(
                "- **Modified files**: {}\n",
                snap.paths.join(", ")
            ));
        }
    }
    if !remaining.is_empty() {
        entry.push_str(&remaining.join("\n"));
        entry.push('\n');
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&progress_path)
    {
        let _ = f.write_all(entry.as_bytes());
    }
}

/// Accumulate the token usage of a phase invocation into `ctx_opts.usage_totals`.
fn record_usage(ctx_opts: &ContextOptions, stats: &RunControlState) {
    if let Some(totals) = &ctx_opts.usage_totals {
        if let Ok(mut u) = totals.lock() {
            u.add_assign_counts(
                stats.prompt_tokens,
                stats.cached_tokens,
                stats.completion_tokens,
                stats.reasoning_tokens,
            );
        }
    }
}

fn stage_skills_for_query(
    ctx_opts: &ContextOptions,
    query: &str,
    skill_index: &mut SkillIndex,
) -> Result<(Option<tempfile::TempDir>, bool), FlowError> {
    let Some(root) = &ctx_opts.skills_root else {
        return Ok((None, false));
    };
    let all_skills = skill_index.scan_cached(root).unwrap_or(&[]);
    let chosen = select_skills(
        all_skills,
        query,
        &ctx_opts.pinned_skills,
        ctx_opts.max_skills_per_step,
    );
    let staged = stage_selected_skills(&chosen)?;
    Ok((staged, true))
}

#[allow(clippy::too_many_arguments)]
async fn invoke_phase(
    runner: &dyn PhaseRunner,
    phase: PhaseKind,
    prompt: String,
    opts: &WorkflowOptions,
    skills_dir: Option<PathBuf>,
    disable_default_skills: bool,
    step_thinking: &str,
    max_turns: Option<usize>,
) -> Result<RunControlState, FlowError> {
    let (tx, mut rx) = mpsc::channel::<RunEvent>(512);
    let (ui_tx, ui_rx) = mpsc::channel::<RunEvent>(512);
    let (abort_tx, abort_rx) = tokio::sync::oneshot::channel::<String>();
    let effective_turn_cap = crate::runners::native::resolve_max_tool_turns(max_turns);
    let ui_task = spawn_console_renderer(ui_rx);
    let state_task = tokio::spawn(async move {
        let mut state = RunControlState::default();
        let mut abort_tx = Some(abort_tx);
        while let Some(ev) = rx.recv().await {
            state.on_event(&ev);
            let _ = ui_tx.send(ev).await;
            if abort_tx.is_some() {
                if let Some(reason) = state.check_abort(effective_turn_cap) {
                    state.abort_reason = Some(reason.clone());
                    let _ = ui_tx
                        .send(RunEvent::Info(format!(
                            "guardrail triggered: {reason}; stopping runner early"
                        )))
                        .await;
                    if let Some(sender) = abort_tx.take() {
                        let _ = sender.send(reason);
                    }
                    break;
                }
                if let Some(reason) = state.check_repeat_failing_verify() {
                    state.abort_reason = Some(reason.clone());
                    let _ = ui_tx
                        .send(RunEvent::Info(format!(
                            "guardrail triggered: {reason}; stopping runner early"
                        )))
                        .await;
                    if let Some(sender) = abort_tx.take() {
                        let _ = sender.send(reason);
                    }
                    break;
                }
            }
        }
        state
    });
    let (thinking, disable_extensions, disable_mcp, tool_access) = match phase {
        PhaseKind::Step => {
            let t = if step_thinking.trim().is_empty() {
                None
            } else {
                Some(step_thinking.to_string())
            };
            (t, true, true, ToolAccess::Full)
        }
        PhaseKind::Plan => {
            let t = if step_thinking.trim().is_empty() {
                None
            } else {
                Some(step_thinking.to_string())
            };
            (t, true, true, ToolAccess::PlanOnly)
        }
        PhaseKind::Handoff => (Some("off".to_string()), true, true, ToolAccess::Full),
        PhaseKind::Triage | PhaseKind::Complete => (None, false, false, ToolAccess::Full),
    };
    let req = PhaseRequest {
        phase,
        prompt,
        repo_dir: opts.repo_dir.clone(),
        skills_dir,
        disable_default_skills,
        disable_extensions,
        disable_mcp,
        tool_access,
        thinking,
        timeout_sec: opts.timeout_sec,
        max_turns,
    };
    let aborted = tokio::select! {
        res = runner.run(req, tx) => {
            let stats = state_task.await.unwrap_or_default();
            let _ = ui_task.await;
            return res.map(|_| stats);
        }
        Ok(reason) = abort_rx => reason,
    };
    let mut stats = state_task.await.unwrap_or_default();
    let _ = ui_task.await;
    if stats.abort_reason.is_none() {
        stats.abort_reason = Some(aborted);
    }
    Ok(stats)
}

/// Maximum bytes retained from each of stdout and stderr of the verify
/// command before truncation.
const VERIFY_OUTPUT_CAP: usize = 32 * 1024;

/// Wall-clock timeout for verify commands run by [`run_step_verify`].
const VERIFY_TIMEOUT: Duration = Duration::from_secs(300);

/// Run a verify command with an explicit timeout and capped output.
///
/// When a `pre_exec` [`HookConfig`] is provided the command is gated through
/// the hook first (same semantics as the `run_cmd` tool); a denied verify
/// fails closed. The child is spawned via `tokio::process::Command` with
/// `kill_on_drop`, and stdout/stderr are drained concurrently on the Tokio
/// runtime, each capped at [`VERIFY_OUTPUT_CAP`] bytes.
///
/// Returns `(verified, error_tail)` where `error_tail` is empty on success
/// and otherwise the (capped) combined output or failure reason.
pub async fn run_step_verify(
    repo_dir: &Path,
    cmd: &str,
    pre_exec: Option<&HookConfig>,
) -> (bool, String) {
    // Gate through the pre_exec hook first when configured.
    if let Some(hook) = pre_exec {
        let ctx = HookContext {
            repo_dir: Some(repo_dir),
            command: Some(cmd),
            goal: None,
        };
        let outcome = run_hook_with_context(hook, &ctx).await;
        if !outcome.allowed {
            return (
                false,
                format!(
                    "verify blocked by pre_exec hook: {}",
                    outcome.message.as_deref().unwrap_or("hook denied")
                ),
            );
        }
    }

    let mut child = match tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (false, format!("failed to spawn verify command: {e}")),
    };

    let stdout_fut = crate::runners::tools::drain_limited(child.stdout.take(), VERIFY_OUTPUT_CAP);
    let stderr_fut = crate::runners::tools::drain_limited(child.stderr.take(), VERIFY_OUTPUT_CAP);
    let wait_fut = child.wait();

    let joined = async { (stdout_fut.await, stderr_fut.await, wait_fut.await) };
    let (stdout, stderr, status) = match tokio::time::timeout(VERIFY_TIMEOUT, joined).await {
        Ok(res) => res,
        Err(_elapsed) => {
            return (
                false,
                format!(
                    "verify command timed out after {}s",
                    VERIFY_TIMEOUT.as_secs()
                ),
            )
        }
    };
    let status = match status {
        Ok(s) => s,
        Err(e) => return (false, format!("failed to wait for verify command: {e}")),
    };

    if status.success() {
        return (true, String::new());
    }

    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let combined = format!("{stdout}\n{stderr}");
    (false, combined.trim().to_string())
}

/// Return the target task's Verify command only when a stalled step has both
/// an executable Verify command and code changes relative to the pre-step
/// git status snapshot. Otherwise the step must fail closed.
fn stalled_step_verify_cmd<'a>(
    task: Option<&'a PlanTask>,
    pre_step: &GitStatusSnapshot,
    post_step: &GitStatusSnapshot,
) -> Option<&'a str> {
    let cmd = task.and_then(|t| t.verify.as_deref())?;
    if cmd.trim().is_empty() {
        return None;
    }
    let prior_paths: Vec<&str> = pre_step
        .paths
        .iter()
        .map(|entry| status_snapshot_path(entry))
        .collect();
    let has_new_code_changes = post_step.paths.iter().any(|entry| {
        let path = status_snapshot_path(entry);
        path != "PLAN.md" && path != "PROGRESS.md" && !prior_paths.contains(&path)
    });
    has_new_code_changes.then_some(cmd)
}

fn status_snapshot_path(entry: &str) -> &str {
    entry.get(3..).unwrap_or(entry).trim()
}

/// Tick the target task in the on-disk PLAN.md and record its Verify entry in
/// PROGRESS.md after a passing deterministic Verify run.
fn mark_verified_task_done(
    repo_dir: &Path,
    plan_path: &Path,
    cached_plan: &mut (String, PlanDocument),
    next: Option<&PlanTask>,
    verify_cmd: &str,
    status_msg: &str,
) -> bool {
    let fresh_plan_raw =
        std::fs::read_to_string(plan_path).unwrap_or_else(|_| cached_plan.0.clone());
    let Ok((new_raw, new_doc)) = plan_io::tick_task_in_doc(plan_path, &fresh_plan_raw, next) else {
        return false;
    };
    let next_label = new_doc
        .next_task()
        .and_then(|t| t.id.as_deref().map(str::to_string))
        .unwrap_or_else(|| "done".to_string());
    *cached_plan = (new_raw, new_doc);
    plan_io::append_progress_entry_with_next(repo_dir, next, verify_cmd, &next_label);
    println!("{}", color::ok(status_msg));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::native::split_system_user_prompt;
    use crate::runners::{BoxFuture, PhaseResult};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[test]
    fn build_repair_prompt_without_refs_places_diagnostic_in_user_turn() {
        let dir = tempfile::tempdir().unwrap();
        let diagnostic = "verify gate failed (exit 101)\nassertion `left == right` failed";
        let prompt = build_repair_prompt(diagnostic, dir.path()).unwrap();

        let (sys, user) = split_system_user_prompt(&prompt);
        let sys = sys.expect("expected static system prefix");
        assert!(sys.contains("Fix ONLY the root cause"));
        assert!(sys.contains("re-run at least the targeted test/check that failed"));
        assert!(!sys.contains("\n## Error Output\n```"));
        assert!(!sys.contains(diagnostic));
        assert!(user.starts_with("## Error Output\n```\n"));
        assert!(user.contains(diagnostic));
    }

    #[test]
    fn build_repair_prompt_with_refs_packs_snippets_and_keeps_error_in_user_turn() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/failing.rs"), "pub fn broken() {}\n").unwrap();
        let diagnostic = "error: src/failing.rs:3:5 assertion failed";
        let prompt = build_repair_prompt(diagnostic, dir.path()).unwrap();

        let (sys, user) = split_system_user_prompt(&prompt);
        let sys = sys.expect("expected static system prefix");
        assert!(sys.contains("Fix ONLY the root cause"));
        assert!(sys.contains("re-run at least the targeted test/check that failed"));
        assert!(sys.contains("## File: src/failing.rs"));
        assert!(sys.contains("pub fn broken() {}"));
        assert!(!sys.contains("\n## Error Output\n```"));
        assert!(user.contains("## Active Task\n"));
        assert!(user.contains("\n## Error Output\n```\n"));
        assert!(user.contains(diagnostic));
    }

    struct MockPlanRunner {
        plans: Mutex<Vec<String>>,
        calls: AtomicUsize,
    }

    impl PhaseRunner for MockPlanRunner {
        fn name(&self) -> &str {
            "mock-plan"
        }

        fn run<'a>(
            &'a self,
            req: PhaseRequest,
            _events: mpsc::Sender<RunEvent>,
        ) -> BoxFuture<'a, Result<PhaseResult, FlowError>> {
            Box::pin(async move {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let plans = self.plans.lock().unwrap();
                let plan = plans[n.min(plans.len() - 1)].clone();
                std::fs::write(req.repo_dir.join("PLAN.md"), plan).unwrap();
                Ok(PhaseResult {
                    exit_code: 0,
                    output_text: String::new(),
                })
            })
        }
    }

    fn dense_plan() -> String {
        "# Plan\n\n## Goal\nTest goal\n\n## Tasks\n\n- [ ] **T1**: Dense task | Files: src/a.rs, src/b.rs, src/c.rs, src/d.rs | Verify: cargo test --lib\n".to_string()
    }

    fn clean_plan() -> String {
        "# Plan\n\n## Goal\nTest goal\n\n## Tasks\n\n- [ ] **T1**: Small task | Files: src/a.rs | Verify: cargo test --lib\n".to_string()
    }

    async fn run_plan_phase_with(
        runner: &MockPlanRunner,
        repo_dir: &Path,
        plan_gate_mode: Option<&str>,
    ) -> Result<Option<WorkflowOutcome>, FlowError> {
        let project_config = ProjectConfig {
            plan_gate_mode: plan_gate_mode.map(str::to_string),
            ..ProjectConfig::default()
        };
        let opts = WorkflowOptions {
            mode: WorkflowMode::PlanAndLoop,
            goal: Some("Test goal".to_string()),
            plan_only: true,
            yes: true,
            run_complete: false,
            max_steps: 5,
            repo_dir: repo_dir.to_path_buf(),
            timeout_sec: 60,
            time_budget_sec: None,
            token_budget: None,
        };
        let ctx_opts = ContextOptions {
            project_config,
            ..ContextOptions::default()
        };
        run_plan_phase(
            &opts,
            &ctx_opts,
            runner,
            &repo_dir.join("PLAN.md"),
            false,
            &mut SkillIndex::new(),
        )
        .await
    }

    #[tokio::test]
    async fn plan_gate_resplits_once_when_warnings_and_default_mode() {
        let dir = tempfile::tempdir().unwrap();
        let runner = MockPlanRunner {
            plans: Mutex::new(vec![dense_plan(), clean_plan()]),
            calls: AtomicUsize::new(0),
        };
        let outcome = run_plan_phase_with(&runner, dir.path(), None)
            .await
            .expect("default mode should not block");
        assert!(matches!(
            outcome,
            Some(WorkflowOutcome::PlanOnly { remaining: 1 })
        ));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn plan_gate_block_mode_denies_after_one_resplit() {
        let dir = tempfile::tempdir().unwrap();
        let runner = MockPlanRunner {
            plans: Mutex::new(vec![dense_plan(), dense_plan()]),
            calls: AtomicUsize::new(0),
        };
        let outcome = run_plan_phase_with(&runner, dir.path(), Some("BLOCK")).await;
        assert!(matches!(outcome, Err(FlowError::PolicyDenied(_))));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn plan_gate_block_mode_succeeds_when_resplit_cleans_plan() {
        let dir = tempfile::tempdir().unwrap();
        let runner = MockPlanRunner {
            plans: Mutex::new(vec![dense_plan(), clean_plan()]),
            calls: AtomicUsize::new(0),
        };
        let outcome = run_plan_phase_with(&runner, dir.path(), Some("BLOCK"))
            .await
            .expect("block mode should pass after a clean re-split");
        assert!(matches!(
            outcome,
            Some(WorkflowOutcome::PlanOnly { remaining: 1 })
        ));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn plan_gate_no_resplit_when_plan_clean() {
        let dir = tempfile::tempdir().unwrap();
        let runner = MockPlanRunner {
            plans: Mutex::new(vec![clean_plan()]),
            calls: AtomicUsize::new(0),
        };
        let outcome = run_plan_phase_with(&runner, dir.path(), None)
            .await
            .expect("clean plan should succeed");
        assert!(matches!(
            outcome,
            Some(WorkflowOutcome::PlanOnly { remaining: 1 })
        ));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn plan_gate_resplit_bounded_to_one_round() {
        let dir = tempfile::tempdir().unwrap();
        let runner = MockPlanRunner {
            plans: Mutex::new(vec![dense_plan()]),
            calls: AtomicUsize::new(0),
        };
        let outcome = run_plan_phase_with(&runner, dir.path(), None)
            .await
            .expect("default mode should not block");
        assert!(matches!(
            outcome,
            Some(WorkflowOutcome::PlanOnly { remaining: 1 })
        ));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn stalled_step_verify_cmd_requires_verify_and_new_code_changes() {
        let parse_task = |md: &str| parse_plan(md).tasks.remove(0);
        let task = parse_task(
            "- [ ] **T1**: Add feature | Files: src/a.rs | Verify: `cargo test engine`\n",
        );
        let no_verify = parse_task("- [ ] **T1**: Add feature | Files: src/a.rs\n");
        let pre = GitStatusSnapshot::clean();
        let post = GitStatusSnapshot {
            has_code_changes: true,
            paths: vec![" M src/a.rs".into(), " M PLAN.md".into()],
        };

        assert_eq!(
            stalled_step_verify_cmd(Some(&task), &pre, &post),
            Some("cargo test engine")
        );
        assert_eq!(stalled_step_verify_cmd(Some(&no_verify), &pre, &post), None);
        assert_eq!(stalled_step_verify_cmd(None, &pre, &post), None);

        // No code changes relative to the pre-step snapshot (even with dirty code).
        assert_eq!(stalled_step_verify_cmd(Some(&task), &post, &post), None);

        // PLAN.md/PROGRESS.md-only edits are not code changes.
        let plan_only = GitStatusSnapshot {
            has_code_changes: false,
            paths: vec![" M PLAN.md".into(), " M PROGRESS.md".into()],
        };
        assert_eq!(stalled_step_verify_cmd(Some(&task), &pre, &plan_only), None);

        // Pre-existing code changes do not count as step code changes.
        let same_path_new_status = GitStatusSnapshot {
            has_code_changes: true,
            paths: vec!["M  src/a.rs".into()],
        };
        assert_eq!(
            stalled_step_verify_cmd(Some(&task), &post, &same_path_new_status),
            None
        );
    }
}
