use std::env;

use std::str::FromStr;

use clap::Parser;

use flow::cli;
use flow::cli::args::{Cli, Commands, QueueAction};
use flow::cli::loop_cmd::LoopArgs;
use flow::config::{
    apply_phase_profile_overrides, apply_profile_override, apply_workflow_override,
    default_global_config_path, init_project_config, load_resolved_config, resolve_routing_for_run,
    setup_global_config, timeout_sec_for_phase, upgrade_global_config, RoutingTier,
};
use flow::doctor::run_doctor;
use flow::engine::plan::archive_plan_to_spec;
use flow::engine::{WorkflowMode, WorkflowOptions};
use flow::error::{ExitCode, FlowError};
use flow::integrations::version::parse_bump_request;
use flow::runners::PhaseKind;
use flow::ui::color;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let code = run(cli).await;
    std::process::exit(code as i32);
}

async fn run(cli: Cli) -> ExitCode {
    if let Err(err) = dispatch(cli).await {
        eprintln!("Error: {err}");
        return err.exit_code();
    }
    ExitCode::Ok
}

async fn dispatch(parsed: Cli) -> Result<(), FlowError> {
    let cwd = env::current_dir()?;
    let global_path = default_global_config_path();

    match parsed.command {
        Some(Commands::Setup { force, upgrade }) => {
            let target = global_path.ok_or_else(|| {
                FlowError::Config("could not determine global config directory".into())
            })?;
            if upgrade {
                let (path, notes) = upgrade_global_config(&target)?;
                println!("Upgraded global config: {}", path.display());
                for note in notes {
                    println!("  - {note}");
                }
            } else {
                let created = setup_global_config(&target, force)?;
                println!("Created global config: {}", created.display());
            }
            Ok(())
        }
        Some(Commands::Init { force }) => {
            let created = init_project_config(&cwd, force)?;
            println!("Initialized {}", created.display());
            Ok(())
        }
        Some(Commands::Context { action }) => cli::context::run(global_path.as_deref(), action),
        Some(Commands::Config { action }) => cli::config::run(global_path.as_deref(), &cwd, action),
        Some(Commands::Doctor) => {
            let resolved = load_resolved_config(global_path.as_deref(), &cwd)?;
            run_doctor(&resolved).await
        }
        Some(Commands::History { json }) => cli::history::run(global_path.as_deref(), &cwd, json),
        Some(Commands::Stats { days, json }) => {
            cli::stats::run(global_path.as_deref(), &cwd, days, json)
        }
        Some(Commands::Benchmark { action }) => {
            cli::benchmark::run(global_path.as_deref(), &cwd, action)
        }
        Some(Commands::Enqueue {
            label,
            after,
            graph,
            allow_root,
            args,
        }) => {
            if let Some(plan) = graph {
                cli::graph::submit_graph_plan(
                    global_path.as_deref(),
                    &cwd,
                    &plan,
                    &allow_root,
                    false,
                )?;
            } else {
                cli::queue::enqueue_with_options(
                    global_path.as_deref(),
                    &cwd,
                    &args,
                    &cli::queue::EnqueueOptions { label, after },
                )?;
            }
            Ok(())
        }
        Some(Commands::Queue {
            action,
            status,
            limit,
            verbose,
            json,
        }) => match action {
            None => cli::queue::list(
                global_path.as_deref(),
                &cwd,
                status.as_deref(),
                limit.unwrap_or(cli::queue::DEFAULT_LIST_LIMIT),
                verbose,
                json,
            ),
            Some(QueueAction::List {
                status,
                limit,
                verbose,
                json,
            }) => cli::queue::list(
                global_path.as_deref(),
                &cwd,
                status.as_deref(),
                limit.unwrap_or(cli::queue::DEFAULT_LIST_LIMIT),
                verbose,
                json,
            ),
            Some(QueueAction::Run {
                watch,
                stop_on_fail,
                quiet,
                job_timeout,
                slots,
            }) => {
                cli::queue::install_sigint_handler();
                tokio::task::spawn_blocking(move || {
                    cli::queue::run_queue_with_options(
                        global_path.as_deref(),
                        &cwd,
                        watch,
                        stop_on_fail,
                        quiet,
                        job_timeout,
                        slots,
                    )
                })
                .await
                .map_err(|e| FlowError::Runner(format!("queue runner task failed: {e}")))?
            }
            Some(QueueAction::Cancel { id }) => {
                cli::queue::cancel(global_path.as_deref(), &cwd, id)
            }
            Some(QueueAction::Stop { id }) => cli::queue::stop(global_path.as_deref(), &cwd, id),
            Some(QueueAction::Graph {
                plan,
                allow_root,
                json,
            }) => {
                cli::graph::submit_graph_plan(
                    global_path.as_deref(),
                    &cwd,
                    &plan,
                    &allow_root,
                    json,
                )?;
                Ok(())
            }
            Some(QueueAction::Retry { id }) => {
                cli::queue::retry(global_path.as_deref(), &cwd, id)?;
                Ok(())
            }
            Some(QueueAction::Remove {
                id,
                force,
                keep_log,
            }) => cli::queue::remove(global_path.as_deref(), &cwd, id, force, keep_log),
        },
        Some(Commands::Analyze {
            query,
            out,
            profile,
            graph,
            max_turns,
        }) => {
            cli::analyze::run_with_options(
                global_path.as_deref(),
                &cwd,
                query,
                out,
                profile,
                graph,
                max_turns,
            )
            .await
        }
        Some(Commands::Craft { idea, profile }) => {
            cli::craft::run(global_path.as_deref(), cwd, idea, profile).await
        }
        Some(Commands::Archive { keep }) => {
            match archive_plan_to_spec(&cwd, keep)? {
                Some(spec_path) => {
                    let rel = spec_path.strip_prefix(&cwd).unwrap_or(&spec_path);
                    println!(
                        "{}",
                        color::ok(&format!("✓ Archived specification: {}", rel.display()))
                    );
                }
                None => {
                    println!("{}", color::dim("No PLAN.md found to archive."));
                }
            }
            Ok(())
        }
        Some(Commands::Loop {
            max_steps,
            time_budget,
            token_budget,
            complete,
            dry_run,
            workflow,
            profile,
            step_profile,
        }) => {
            cli::loop_cmd::run(
                global_path.as_deref(),
                cwd,
                LoopArgs {
                    max_steps,
                    time_budget,
                    token_budget,
                    complete,
                    dry_run,
                    workflow,
                    profile,
                    step_profile,
                },
            )
            .await
        }
        Some(Commands::Complete { bump, yes, profile }) => {
            cli::complete::run(global_path.as_deref(), cwd, bump, yes, profile).await
        }
        None => {
            if parsed.args.is_empty() && !parsed.resume && !parsed.dry_run {
                use clap::CommandFactory;
                Cli::command().print_help().map_err(FlowError::Io)?;
                println!();
                return Ok(());
            }
            let mut resolved = load_resolved_config(global_path.as_deref(), &cwd)?;
            let tier_override = parsed
                .tier
                .as_deref()
                .map(RoutingTier::from_str)
                .transpose()?;
            let goal_preview = if parsed.args.is_empty() {
                None
            } else {
                Some(parsed.args.join(" "))
            };
            apply_workflow_override(&mut resolved, parsed.workflow.clone())?;
            apply_profile_override(&mut resolved, parsed.profile.clone())?;
            if let Some(decision) = resolve_routing_for_run(
                &mut resolved,
                tier_override,
                goal_preview.as_deref(),
                parsed.profile.as_deref(),
                parsed.workflow.as_deref(),
            )? {
                println!(
                    "{}",
                    color::dim(&format!(
                        "routing: {} -> {} ({})",
                        decision.tier, decision.target, decision.reason
                    ))
                );
            }
            apply_phase_profile_overrides(
                &mut resolved,
                parsed.plan_profile.clone(),
                parsed.step_profile.clone(),
            )?;
            let (mode, goal, max_steps) = if parsed.dry_run {
                (
                    WorkflowMode::DryRun,
                    Some(parsed.args.join(" ")).filter(|s| !s.is_empty()),
                    parsed
                        .max_steps
                        .unwrap_or(resolved.active_profile.max_steps),
                )
            } else if parsed.resume {
                (
                    WorkflowMode::LoopOnly,
                    None,
                    parsed
                        .max_steps
                        .unwrap_or(resolved.active_profile.max_steps),
                )
            } else {
                let g = parsed.args.join(" ");
                (
                    WorkflowMode::PlanAndLoop,
                    if g.is_empty() { None } else { Some(g) },
                    parsed
                        .max_steps
                        .unwrap_or(resolved.active_profile.max_steps),
                )
            };

            let opts = WorkflowOptions {
                mode,
                goal,
                plan_only: parsed.plan_only,
                yes: parsed.yes,
                run_complete: parsed.complete,
                max_steps,
                repo_dir: cwd,
                timeout_sec: timeout_sec_for_phase(&resolved, PhaseKind::Step),
                time_budget_sec: parsed.time_budget,
                token_budget: parsed.token_budget,
            };
            let parsed_bump = parsed.bump.as_deref().map(parse_bump_request).transpose()?;
            cli::execute_workflow_with_bump(opts, &resolved, parsed_bump).await
        }
    }
}
