pub mod analyze;
pub mod args;
pub mod benchmark;
pub mod complete;
pub mod config;
pub mod context;
pub mod craft;
pub mod graph;
pub mod history;
pub mod json_output;
pub mod loop_cmd;
pub mod queue;
pub mod stats;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::config::{
    effective_max_turns_for_profile, expand_tilde, max_prompt_tokens_for_phase, provider_for_phase,
    startup_details, ResolvedConfig, DEFAULT_MAX_FILES_PER_STEP,
};
use crate::context::budget::ContextBudget;
use crate::context::skills::default_skills_root;
use crate::engine::router::PhaseRouter;
use crate::engine::{run_workflow_with_router, ContextOptions, WorkflowMode, WorkflowOptions};
use crate::error::FlowError;
use crate::integrations::version::BumpRequest;
use crate::runners::usage::TokenUsage;
use crate::runners::{PhaseKind, PhaseRequest, ToolAccess};
use crate::store::{RunParams, RunStore};
use crate::ui::console::spawn_console_renderer;

/// Write a line to stdout, tolerating a closed pipe (e.g. `flow history | head`)
/// instead of panicking on BrokenPipe.
pub fn write_stdout_line(line: &str) -> Result<(), FlowError> {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    match writeln!(handle, "{line}") {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(FlowError::Io(e)),
    }
}

pub async fn execute_workflow(
    opts: WorkflowOptions,
    resolved: &ResolvedConfig,
) -> Result<(), FlowError> {
    execute_workflow_with_bump(opts, resolved, None).await
}

pub async fn execute_workflow_with_bump(
    opts: WorkflowOptions,
    resolved: &ResolvedConfig,
    bump: Option<BumpRequest>,
) -> Result<(), FlowError> {
    let proj_name = resolved.project_name.clone();
    let router = PhaseRouter::from_config(resolved)?;
    let mut ctx_opts = context_options_from(resolved);
    ctx_opts.bump = bump;
    ctx_opts.time_budget_sec = opts.time_budget_sec;
    ctx_opts.token_budget = opts.token_budget;

    let mode_label = match opts.mode {
        WorkflowMode::PlanAndLoop => "plan_and_loop",
        WorkflowMode::LoopOnly => "loop",
        WorkflowMode::CompleteOnly => "complete",
        WorkflowMode::DryRun => "dry_run",
    };
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path).ok();
    let run_id = store
        .as_ref()
        .and_then(|s| {
            s.create_run(
                &proj_name,
                &opts.repo_dir.display().to_string(),
                opts.goal.as_deref(),
                mode_label,
                "running",
            )
            .ok()
        })
        .map(|r| r.id);

    if let (Some(s), Some(id)) = (store.as_ref(), run_id.as_deref()) {
        if let Ok(raw_job_id) = std::env::var(queue::FLOW_QUEUE_JOB_ID_ENV) {
            if let Ok(job_id) = raw_job_id.trim().parse::<i64>() {
                let _ = s.link_queue_job_run(job_id, id);
            }
        }
        let provider = provider_for_phase(resolved, PhaseKind::Step);
        let run_params = RunParams {
            temperature: provider.map(|p| p.temperature),
            top_p: provider.map(|p| p.top_p),
            max_tokens: provider.map(|p| p.max_tokens as i64),
            thinking_token_budget: None,
            stream: None,
            max_turns: Some(effective_max_turns_for_profile(
                Some(&resolved.active_profile_name),
                &resolved.project,
            ) as i64),
            time_budget_seconds: opts.time_budget_sec.map(|v| v as i64),
            token_budget: opts.token_budget.map(|v| v as i64),
            token_budget_seconds: None,
        };
        let _ = s.set_run_params(id, &run_params);
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_handler =
        spawn_cancellation_handler(store.clone(), run_id.clone(), Arc::clone(&cancel_flag));

    let usage_totals = std::sync::Arc::new(std::sync::Mutex::new(TokenUsage::default()));
    ctx_opts.usage_totals = Some(std::sync::Arc::clone(&usage_totals));
    ctx_opts.run_id = run_id.clone();
    ctx_opts.db_path = Some(db_path.clone());
    ctx_opts.store = store.clone();
    ctx_opts.profile_name = Some(resolved.active_profile_name.clone());

    let res = run_workflow_with_router(opts, ctx_opts, &router).await;

    if !cancel_flag.load(Ordering::SeqCst) {
        if let (Some(s), Some(id)) = (store.as_ref(), run_id.as_deref()) {
            let final_status = match &res {
                Ok(_) => "completed",
                Err(FlowError::Stalled) => "stalled",
                Err(err) => {
                    let seq = s
                        .list_events_since(id, 0)
                        .map(|v| v.last().map(|e| e.seq + 1).unwrap_or(1))
                        .unwrap_or(1);
                    let payload = serde_json::json!({ "error": err.to_string() }).to_string();
                    let _ = s.append_event(id, seq, "run_failed", &payload);
                    "failed"
                }
            };
            let _ = s.update_run_status(id, final_status);
            if let Ok(summary) = s.phase_summary(id) {
                if !summary.is_empty() {
                    println!(
                        "{}",
                        crate::ui::color::dim(&format!("Run summary: {summary}"))
                    );
                }
            }
        }
    }
    if let Some(handler) = cancel_handler {
        handler.abort();
    }

    res.map(|_| ())
}

/// Listen for SIGINT/SIGTERM while a workflow is running. SQLite updates happen
/// inside the async task (never in a POSIX signal handler), then the process
/// exits with code 143 so the queue worker sees a clean cancellation.
fn spawn_cancellation_handler(
    store: Option<RunStore>,
    run_id: Option<String>,
    flag: Arc<AtomicBool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let job_id = std::env::var(queue::FLOW_QUEUE_JOB_ID_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok());
    if run_id.is_none() && job_id.is_none() {
        return None;
    }
    let store = store?;
    let handle = tokio::runtime::Handle::try_current().ok()?;

    Some(handle.spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let (Ok(mut sigint), Ok(mut sigterm)) = (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
            ) else {
                return;
            };
            let exit_code = tokio::select! {
                _ = sigint.recv() => 130,  // 128 + SIGINT(2)
                _ = sigterm.recv() => 143, // 128 + SIGTERM(15)
            };
            flag.store(true, Ordering::SeqCst);
            if let Some(id) = run_id.as_deref() {
                let _ = store.update_run_status(id, "cancelled");
            }
            if let Some(job_id) = job_id {
                let _ = store.finish_queue_job(job_id, "cancelled", None);
            }
            std::process::exit(exit_code);
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_err() {
                return;
            }
            flag.store(true, Ordering::SeqCst);
            if let Some(id) = run_id.as_deref() {
                let _ = store.update_run_status(id, "cancelled");
            }
            if let Some(job_id) = job_id {
                let _ = store.finish_queue_job(job_id, "cancelled", None);
            }
            std::process::exit(130);
        }
    }))
}

pub fn context_options_from(cfg: &ResolvedConfig) -> ContextOptions {
    let provider_prompt_tokens = max_prompt_tokens_for_phase(cfg, PhaseKind::Step);
    let step_provider = provider_for_phase(cfg, PhaseKind::Step);
    let effective_context_window = cfg
        .active_profile
        .context_window
        .or_else(|| step_provider.map(|p| p.context_window).filter(|&w| w > 0));
    let budget = effective_context_window.map(ContextBudget::for_window);
    let max_prompt_tokens = cfg
        .active_profile
        .max_prompt_tokens
        .or(budget.map(|b| b.max_prompt_tokens))
        .unwrap_or(provider_prompt_tokens);
    let max_files_per_step = match budget {
        Some(b) if cfg.active_profile.max_files_per_step == DEFAULT_MAX_FILES_PER_STEP => {
            b.max_files_per_step
        }
        _ => cfg.active_profile.max_files_per_step,
    };
    let max_chars_per_file = cfg
        .active_profile
        .max_chars_per_file
        .or(budget.map(|b| b.max_chars_per_file));
    let mut project_config = cfg.project.clone();
    project_config.context = project_config
        .context
        .with_profile_cap(cfg.active_profile.max_context_tokens);
    let plan_thinking = crate::config::profile_for_phase(cfg, PhaseKind::Plan)
        .plan_thinking
        .clone();
    let auto_step_refinement = cfg
        .project
        .profile
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("auto"));
    ContextOptions {
        max_prompt_tokens,
        max_files_per_step,
        max_chars_per_file,
        max_skills_per_step: cfg.active_profile.max_skills_per_step,
        pinned_skills: cfg.project.pinned_skills.clone(),
        skills_root: default_skills_root(),
        hooks: cfg.global.hooks.clone(),
        project_config,
        project_name: cfg.project_name.clone(),
        plan_thinking,
        step_thinking: cfg.active_profile.step_thinking.clone(),
        auto_step_refinement,
        bump: None,
        usage_totals: None,
        time_budget_sec: None,
        token_budget: None,
        run_id: None,
        db_path: None,
        store: None,
        profile_name: None,
        startup_details: Some(startup_details(cfg, PhaseKind::Step)),
    }
}

pub async fn run_readonly_prompt(
    router: &PhaseRouter,
    repo_dir: &Path,
    prompt: String,
    timeout_sec: u64,
) -> Result<String, FlowError> {
    run_readonly_prompt_with_render(router, repo_dir, prompt, timeout_sec, true, None, None).await
}

pub async fn run_readonly_prompt_with_turns(
    router: &PhaseRouter,
    repo_dir: &Path,
    prompt: String,
    timeout_sec: u64,
    max_turns: Option<usize>,
    thinking: Option<String>,
) -> Result<String, FlowError> {
    run_readonly_prompt_with_render(
        router,
        repo_dir,
        prompt,
        timeout_sec,
        true,
        max_turns,
        thinking,
    )
    .await
}

/// Same read-only `PhaseRequest`, but suppresses stdout event rendering so a
/// caller can emit machine-readable output on stdout.
pub async fn run_readonly_prompt_silent(
    router: &PhaseRouter,
    repo_dir: &Path,
    prompt: String,
    timeout_sec: u64,
) -> Result<String, FlowError> {
    run_readonly_prompt_with_render(router, repo_dir, prompt, timeout_sec, false, None, None).await
}

pub async fn run_readonly_prompt_silent_with_turns(
    router: &PhaseRouter,
    repo_dir: &Path,
    prompt: String,
    timeout_sec: u64,
    max_turns: Option<usize>,
    thinking: Option<String>,
) -> Result<String, FlowError> {
    run_readonly_prompt_with_render(
        router,
        repo_dir,
        prompt,
        timeout_sec,
        false,
        max_turns,
        thinking,
    )
    .await
}

async fn run_readonly_prompt_with_render(
    router: &PhaseRouter,
    repo_dir: &Path,
    prompt: String,
    timeout_sec: u64,
    render: bool,
    max_turns: Option<usize>,
    thinking: Option<String>,
) -> Result<String, FlowError> {
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let render_handle = if render {
        Some(spawn_console_renderer(rx))
    } else {
        drop(rx);
        None
    };
    let result = router
        .for_phase(PhaseKind::Plan)
        .run(
            PhaseRequest {
                phase: PhaseKind::Plan,
                prompt,
                repo_dir: repo_dir.to_path_buf(),
                skills_dir: None,
                disable_default_skills: true,
                disable_extensions: true,
                disable_mcp: true,
                tool_access: ToolAccess::ReadOnly,
                thinking,
                timeout_sec,
                max_turns,
            },
            tx,
        )
        .await?;
    if let Some(handle) = render_handle {
        let _ = handle.await;
    }
    Ok(result.output_text)
}

#[cfg(test)]
mod tests {
    use crate::config::{apply_workflow_override, load_resolved_config};
    use tempfile::TempDir;

    #[test]
    fn custom_workflow_requires_non_none_global_config_path() {
        let dir = TempDir::new().unwrap();
        let custom_cfg = dir.path().join("custom-config.toml");
        std::fs::write(
            &custom_cfg,
            "[workflows.custom-step]\nplan = \"local-fast\"\nstep = \"local-fast\"\ntriage = \"local-fast\"\nhandoff = \"local-fast\"\ncomplete = \"local-fast\"\n",
        )
        .unwrap();
        let mut with_path = load_resolved_config(Some(&custom_cfg), dir.path()).unwrap();
        apply_workflow_override(&mut with_path, Some("custom-step".into())).unwrap();
        assert_eq!(
            with_path.active_workflow_name.as_deref(),
            Some("custom-step")
        );

        let mut with_default = load_resolved_config(None, dir.path()).unwrap();
        assert!(apply_workflow_override(&mut with_default, Some("custom-step".into())).is_err());
    }

    #[test]
    fn context_options_inherits_provider_context_window_for_auto_budget() {
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[providers.big]\ntype = \"openai-compat\"\nbase_url = \"http://127.0.0.1:8080/v1\"\nmodel = \"m\"\ncontext_window = 524288\ncache_prompt = true\n\n[profiles.local-fast]\nrunner = \"native:big\"\nstep_thinking = \"off\"\nstep_session = \"auto\"\n",
        )
        .unwrap();
        let resolved = load_resolved_config(Some(&cfg_path), dir.path()).unwrap();
        let opts = super::context_options_from(&resolved);
        assert_eq!(opts.max_prompt_tokens, 65_000);
        assert_eq!(opts.max_files_per_step, 10);
        assert_eq!(opts.max_chars_per_file, Some(32_000));
    }
}
