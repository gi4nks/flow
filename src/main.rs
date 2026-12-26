use std::env;

use clap::{Parser, Subcommand};

use flow::cli;
use flow::cli::benchmark::BenchmarkAction;
use flow::cli::config::ConfigAction;
use flow::cli::context::ContextAction;
use flow::cli::loop_cmd::LoopArgs;
use flow::config::{
    apply_phase_profile_overrides, apply_profile_override, apply_workflow_override,
    default_global_config_path, init_project_config, load_resolved_config, setup_global_config,
    timeout_sec_for_phase, upgrade_global_config,
};
use flow::doctor::run_doctor;
use flow::engine::plan::archive_plan_to_spec;
use flow::engine::{WorkflowMode, WorkflowOptions};
use flow::error::{ExitCode, FlowError};
use flow::integrations::version::parse_bump_request;
use flow::runners::PhaseKind;
use flow::ui::color;

#[derive(Debug, Parser)]
#[command(
    name = "flow",
    version,
    about = "Deterministic Rust orchestrator for local LLM coding workflows",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Goal string for plan + loop workflow
    pub args: Vec<String>,

    /// Skip confirmation pause after /plan
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,

    /// Skip /plan and resume existing PLAN.md
    #[arg(long = "resume")]
    pub resume: bool,

    /// Run only /plan and stop
    #[arg(long = "plan-only")]
    pub plan_only: bool,

    /// Also run /complete (push + deploy) after handoff
    #[arg(long = "complete")]
    pub complete: bool,

    /// Max micro-tasks per run (default: 10)
    #[arg(long = "max-steps", value_name = "N")]
    pub max_steps: Option<usize>,

    /// Time budget for the run in seconds
    #[arg(long = "time-budget", value_name = "SECONDS")]
    pub time_budget: Option<u64>,

    /// Token budget for the run
    #[arg(long = "token-budget", value_name = "TOKENS")]
    pub token_budget: Option<u64>,

    /// Show remaining tasks in PLAN.md without running agents
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Optional SemVer bump during complete ('auto', 'patch', 'minor', 'major', 'skip')
    #[arg(long = "bump", value_name = "LEVEL", num_args = 0..=1, default_missing_value = "auto")]
    pub bump: Option<String>,

    /// Override workflow name from config (e.g. local, hybrid)
    #[arg(short = 'w', long = "workflow", value_name = "NAME")]
    pub workflow: Option<String>,

    /// Override profile name from config (e.g. local-fast, agy)
    #[arg(long = "profile", value_name = "NAME")]
    pub profile: Option<String>,

    /// Override only the PLAN phase profile (e.g. local-fast)
    #[arg(long = "plan-profile", value_name = "NAME")]
    pub plan_profile: Option<String>,

    /// Override only the STEP phase profile and its sizing limits (e.g. local-fast)
    #[arg(long = "step-profile", value_name = "NAME")]
    pub step_profile: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Resume existing PLAN.md (Step Loop -> Handoff)
    Loop {
        /// Optional max steps limit
        max_steps: Option<usize>,
        /// Time budget for the loop in seconds
        #[arg(long = "time-budget", value_name = "SECONDS")]
        time_budget: Option<u64>,
        /// Token budget for the loop
        #[arg(long = "token-budget", value_name = "TOKENS")]
        token_budget: Option<u64>,
        #[arg(long)]
        complete: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Override workflow name (e.g. local, hybrid)
        #[arg(short = 'w', long = "workflow", value_name = "NAME")]
        workflow: Option<String>,
        /// Override profile name (e.g. local-fast, agy)
        #[arg(long)]
        profile: Option<String>,
        /// Override only the STEP phase profile and its sizing limits
        #[arg(long = "step-profile", value_name = "NAME")]
        step_profile: Option<String>,
    },
    /// Verify/commit (if needed), push, and deploy
    Complete {
        /// Optional SemVer bump ('auto', 'patch', 'minor', 'major', 'skip')
        #[arg(long = "bump", value_name = "LEVEL", num_args = 0..=1, default_missing_value = "auto")]
        bump: Option<String>,
        /// Accept automatic bump even when commit signals are ambiguous
        #[arg(short = 'y', long = "yes")]
        yes: bool,
        /// Override profile name (e.g. local-fast, agy)
        #[arg(long)]
        profile: Option<String>,
    },
    /// Create or upgrade global configuration (~/.config/flow/config.toml)
    Setup {
        /// Overwrite existing config.toml from scratch
        #[arg(long)]
        force: bool,
        /// Upgrade existing config.toml in-place preserving custom providers/profiles
        #[arg(long)]
        upgrade: bool,
    },
    /// Initialize .flow.toml in current repository
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Show resolved configuration
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Manage repository context layer (CONTEXT.md, ADRs, and .flow.toml rules)
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// Check dependencies, providers, and integrations
    Doctor,
    /// Show recent runs from local SQLite store
    History {
        /// Print runs as JSON instead of human-readable lines
        #[arg(long)]
        json: bool,
    },
    /// Show model-centric run and token-throughput statistics (read-only)
    Stats {
        /// Look back this many days (must be > 0)
        #[arg(
            long = "days",
            default_value_t = 30,
            allow_hyphen_values = true,
            value_parser = parse_days
        )]
        days: i64,
        /// Print stats as JSON instead of a human-readable table
        #[arg(long)]
        json: bool,
    },
    /// Run a strict read-only analysis of the current project
    Analyze {
        /// Analysis question or focus area
        query: String,
        /// Write the Markdown report to a local file
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Override profile name (e.g. local-fast, agy)
        #[arg(long)]
        profile: Option<String>,
        /// Emit a cross-repo graph plan JSON file instead of a Markdown report
        #[arg(long)]
        graph: bool,
        /// Cap tool-calling turns during read-only analysis (for faster runs)
        #[arg(long = "max-turns", value_name = "N")]
        max_turns: Option<usize>,
    },
    /// Refine a vague idea via 1-shot Q&A into a precise flow goal
    Craft {
        /// Initial rough idea or feature request
        idea: String,
        /// Override profile name (e.g. local-fast, agy)
        #[arg(long)]
        profile: Option<String>,
    },
    /// Archive PLAN.md and PROGRESS.md into docs/specs/YYYY-MM-DD-<slug>.md
    Archive {
        /// Keep PLAN.md and PROGRESS.md after archiving
        #[arg(long)]
        keep: bool,
    },
    /// Export benchmark manifest JSON or print the canonical schema example
    Benchmark {
        #[command(subcommand)]
        action: BenchmarkAction,
    },
    /// Enqueue a flow command into the persistent FIFO queue
    Enqueue {
        /// Optional unique label among active jobs
        #[arg(long)]
        label: Option<String>,
        /// Comma-separated dependency job IDs or known labels
        #[arg(long)]
        after: Option<String>,
        /// Atomically submit all nodes from a graph plan JSON file
        #[arg(long, value_name = "PLAN", conflicts_with_all = ["label", "after", "args"])]
        graph: Option<std::path::PathBuf>,
        /// Additional allowed root for graph plan paths (repeatable)
        #[arg(long = "allow-root")]
        allow_root: Vec<std::path::PathBuf>,
        /// Raw arguments to pass to `flow` (use `--` before flags)
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<String>,
    },
    /// Inspect, run, or cancel jobs in the persistent FIFO queue
    Queue {
        #[command(subcommand)]
        action: Option<QueueAction>,
        /// Filter jobs by status
        #[arg(long)]
        status: Option<String>,
        /// Maximum number of jobs to list
        #[arg(long)]
        limit: Option<usize>,
        /// Show full paths and timestamps
        #[arg(long)]
        verbose: bool,
        /// Print jobs as JSON (no banner)
        #[arg(long)]
        json: bool,
    },
}

fn parse_slots(value: &str) -> Result<usize, String> {
    let slots: usize = value
        .parse()
        .map_err(|_| format!("--slots must be an integer between 1 and 4 (got '{value}')"))?;
    if !(1..=4).contains(&slots) {
        return Err(format!(
            "--slots must be between 1 and 4 (got {slots}); usage: flow queue run --slots <1..4>"
        ));
    }
    Ok(slots)
}

fn parse_days(value: &str) -> Result<i64, String> {
    let days: i64 = value
        .parse()
        .map_err(|_| format!("--days must be > 0 (got '{value}'); expected a positive integer"))?;
    if days <= 0 {
        return Err(format!("--days must be > 0 (got {days})"));
    }
    Ok(days)
}

#[derive(Debug, Subcommand)]
pub enum QueueAction {
    /// Run queued jobs strictly FIFO
    Run {
        /// Keep polling for newly enqueued jobs
        #[arg(long)]
        watch: bool,
        /// Stop running further jobs for a repo after it fails
        #[arg(long = "stop-on-fail")]
        stop_on_fail: bool,
        /// Write output only to the job log file (no terminal mirroring)
        #[arg(long)]
        quiet: bool,
        /// Kill a job after this many seconds (0 = no timeout)
        #[arg(long = "job-timeout", value_name = "SECONDS", default_value_t = 0)]
        job_timeout: u64,
        /// Maximum number of jobs to run concurrently (1..=4, default: 1)
        #[arg(long = "slots", value_name = "N", default_value_t = 1, value_parser = parse_slots)]
        slots: usize,
    },
    /// List queued jobs (optionally filtered)
    List {
        /// Filter jobs by status
        #[arg(long)]
        status: Option<String>,
        /// Maximum number of jobs to list
        #[arg(long)]
        limit: Option<usize>,
        /// Show full paths and timestamps
        #[arg(long)]
        verbose: bool,
        /// Print jobs as JSON (no banner)
        #[arg(long)]
        json: bool,
    },
    /// Cancel a pending queued job by ID
    Cancel {
        /// Job ID to cancel
        id: i64,
    },
    /// Stop a running queued job by ID
    Stop {
        /// Job ID to stop
        id: i64,
    },
    /// Atomically submit a graph plan JSON file
    Graph {
        /// Path to the graph plan JSON file
        plan: std::path::PathBuf,
        /// Additional allowed root for graph plan paths (repeatable)
        #[arg(long = "allow-root")]
        allow_root: Vec<std::path::PathBuf>,
        /// Print the label -> id mapping as JSON (no banner)
        #[arg(long)]
        json: bool,
    },
    /// Re-enqueue a finished queued job by ID
    Retry {
        /// Job ID to retry
        id: i64,
    },
    /// Remove a queued job by ID
    Remove {
        /// Job ID to remove
        id: i64,
        /// Allow removing a running job
        #[arg(long)]
        force: bool,
        /// Keep the job log file
        #[arg(long = "keep-log")]
        keep_log: bool,
    },
}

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
                cli::queue::submit_graph_plan(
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
                cli::queue::submit_graph_plan(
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
            apply_workflow_override(&mut resolved, parsed.workflow.clone())?;
            apply_profile_override(&mut resolved, parsed.profile.clone())?;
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Commands, ConfigAction, QueueAction};

    #[test]
    fn cli_parses_top_level_profile_override() {
        let cli = Cli::try_parse_from([
            "flow",
            "--profile",
            "agy",
            "--plan-profile",
            "agy",
            "--step-profile",
            "local-fast",
            "test goal",
        ])
        .unwrap();
        assert_eq!(cli.profile.as_deref(), Some("agy"));
        assert_eq!(cli.plan_profile.as_deref(), Some("agy"));
        assert_eq!(cli.step_profile.as_deref(), Some("local-fast"));
        assert_eq!(cli.args, vec!["test goal"]);
    }

    #[test]
    fn cli_parses_resume_dry_run_and_subcommands() {
        let resumed = Cli::try_parse_from(["flow", "--resume", "--max-steps", "3"]).unwrap();
        assert!(resumed.command.is_none());
        assert!(resumed.resume);
        assert_eq!(resumed.max_steps, Some(3));

        let dry = Cli::try_parse_from(["flow", "--dry-run", "check plan"]).unwrap();
        assert!(dry.command.is_none());
        assert!(dry.dry_run);
        assert_eq!(dry.args, vec!["check plan"]);

        let loop_cmd = Cli::try_parse_from(["flow", "loop", "5", "--dry-run"]).unwrap();
        assert!(matches!(
            loop_cmd.command,
            Some(Commands::Loop {
                max_steps: Some(5),
                dry_run: true,
                ..
            })
        ));
    }

    #[test]
    fn cli_parses_enqueue_raw_args_and_queue_subcommands() {
        let enq = Cli::try_parse_from([
            "flow",
            "enqueue",
            "--",
            "--resume",
            "--max-steps",
            "3",
            "--profile",
            "agy",
            "ship feature",
        ])
        .unwrap();
        match enq.command {
            Some(Commands::Enqueue { args, .. }) => {
                assert_eq!(
                    args,
                    vec![
                        "--resume",
                        "--max-steps",
                        "3",
                        "--profile",
                        "agy",
                        "ship feature"
                    ]
                );
            }
            other => panic!("expected Enqueue, got {other:?}"),
        }

        let enq_help = Cli::try_parse_from(["flow", "enqueue", "--", "--help"]).unwrap();
        match enq_help.command {
            Some(Commands::Enqueue { args, .. }) => assert_eq!(args, vec!["--help"]),
            other => panic!("expected Enqueue, got {other:?}"),
        }

        let q_list = Cli::try_parse_from(["flow", "queue"]).unwrap();
        assert!(matches!(
            q_list.command,
            Some(Commands::Queue { action: None, .. })
        ));

        let q_cancel = Cli::try_parse_from(["flow", "queue", "cancel", "7"]).unwrap();
        assert!(matches!(
            q_cancel.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Cancel { id: 7 }),
                ..
            })
        ));

        let q_retry = Cli::try_parse_from(["flow", "queue", "retry", "7"]).unwrap();
        assert!(matches!(
            q_retry.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Retry { id: 7 }),
                ..
            })
        ));

        let q_run = Cli::try_parse_from([
            "flow",
            "queue",
            "run",
            "--watch",
            "--stop-on-fail",
            "--quiet",
        ])
        .unwrap();
        assert!(matches!(
            q_run.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Run {
                    watch: true,
                    stop_on_fail: true,
                    quiet: true,
                    job_timeout: 0,
                    slots: 1
                }),
                ..
            })
        ));

        let q_run_default = Cli::try_parse_from(["flow", "queue", "run"]).unwrap();
        assert!(matches!(
            q_run_default.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Run {
                    watch: false,
                    stop_on_fail: false,
                    quiet: false,
                    job_timeout: 0,
                    slots: 1
                }),
                ..
            })
        ));

        let q_run_timeout =
            Cli::try_parse_from(["flow", "queue", "run", "--job-timeout", "5"]).unwrap();
        assert!(matches!(
            q_run_timeout.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Run { job_timeout: 5, .. }),
                ..
            })
        ));
    }

    #[test]
    fn cli_parses_enqueue_dependency_flags_and_graph_submission() {
        let enq = Cli::try_parse_from([
            "flow",
            "enqueue",
            "--label",
            "ship",
            "--after",
            "1,base",
            "--",
            "--resume",
            "ship feature",
        ])
        .unwrap();
        match enq.command {
            Some(Commands::Enqueue {
                label,
                after,
                graph,
                allow_root,
                args,
            }) => {
                assert_eq!(label.as_deref(), Some("ship"));
                assert_eq!(after.as_deref(), Some("1,base"));
                assert!(graph.is_none());
                assert!(allow_root.is_empty());
                assert_eq!(args, vec!["--resume", "ship feature"]);
            }
            other => panic!("expected Enqueue, got {other:?}"),
        }

        let enq_graph = Cli::try_parse_from(["flow", "enqueue", "--graph", "plan.json"]).unwrap();
        match enq_graph.command {
            Some(Commands::Enqueue {
                label,
                after,
                graph,
                allow_root,
                args,
            }) => {
                assert!(label.is_none());
                assert!(after.is_none());
                assert_eq!(graph.as_deref(), Some(std::path::Path::new("plan.json")));
                assert!(allow_root.is_empty());
                assert!(args.is_empty());
            }
            other => panic!("expected Enqueue, got {other:?}"),
        }

        let enq_graph_roots = Cli::try_parse_from([
            "flow",
            "enqueue",
            "--graph",
            "plan.json",
            "--allow-root",
            "/srv/data/Projects/github/gi4nks",
            "--allow-root",
            "/tmp/opencode",
        ])
        .unwrap();
        match enq_graph_roots.command {
            Some(Commands::Enqueue { allow_root, .. }) => assert_eq!(
                allow_root,
                vec![
                    std::path::PathBuf::from("/srv/data/Projects/github/gi4nks"),
                    std::path::PathBuf::from("/tmp/opencode"),
                ]
            ),
            other => panic!("expected Enqueue, got {other:?}"),
        }

        assert!(
            Cli::try_parse_from(["flow", "enqueue", "--graph", "plan.json", "--label", "x"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["flow", "enqueue", "--label", "x", "--graph", "plan.json"])
                .is_err()
        );

        let q_graph =
            Cli::try_parse_from(["flow", "queue", "graph", "plan.json", "--json"]).unwrap();
        assert!(matches!(
            q_graph.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Graph { json: true, .. }),
                ..
            })
        ));
        match q_graph.command {
            Some(Commands::Queue {
                action:
                    Some(QueueAction::Graph {
                        plan, allow_root, ..
                    }),
                ..
            }) => {
                assert_eq!(plan, std::path::PathBuf::from("plan.json"));
                assert!(allow_root.is_empty());
            }
            other => panic!("expected QueueAction::Graph, got {other:?}"),
        }

        let q_graph_default = Cli::try_parse_from(["flow", "queue", "graph", "plan.json"]).unwrap();
        assert!(matches!(
            q_graph_default.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Graph {
                    json: false,
                    allow_root,
                    ..
                }),
                ..
            }) if allow_root.is_empty()
        ));

        let q_graph_roots = Cli::try_parse_from([
            "flow",
            "queue",
            "graph",
            "plan.json",
            "--allow-root",
            "/srv/data/Projects/github/gi4nks",
            "--allow-root",
            "/tmp/opencode",
        ])
        .unwrap();
        match q_graph_roots.command {
            Some(Commands::Queue {
                action: Some(QueueAction::Graph { allow_root, .. }),
                ..
            }) => assert_eq!(
                allow_root,
                vec![
                    std::path::PathBuf::from("/srv/data/Projects/github/gi4nks"),
                    std::path::PathBuf::from("/tmp/opencode"),
                ]
            ),
            other => panic!("expected QueueAction::Graph, got {other:?}"),
        }
    }

    #[test]
    fn cli_parses_queue_run_slots() {
        let q_slots = Cli::try_parse_from(["flow", "queue", "run", "--slots", "4"]).unwrap();
        assert!(matches!(
            q_slots.command,
            Some(Commands::Queue {
                action: Some(QueueAction::Run { slots: 4, .. }),
                ..
            })
        ));

        for invalid in ["0", "5"] {
            let err = Cli::try_parse_from(["flow", "queue", "run", "--slots", invalid])
                .expect_err("--slots outside 1..=4 must be rejected");
            let message = err.to_string();
            assert!(
                message.contains("--slots must be between 1 and 4"),
                "unexpected error for --slots {invalid}: {message}"
            );
            assert!(
                message.contains("usage:"),
                "error should include usage for --slots {invalid}: {message}"
            );
        }
    }

    #[test]
    fn cli_parses_json_read_flags() {
        let q = Cli::try_parse_from(["flow", "queue", "--json"]).unwrap();
        assert!(matches!(
            q.command,
            Some(Commands::Queue { json: true, .. })
        ));

        let q_list = Cli::try_parse_from(["flow", "queue", "list", "--json"]).unwrap();
        assert!(matches!(
            q_list.command,
            Some(Commands::Queue {
                action: Some(QueueAction::List { json: true, .. }),
                ..
            })
        ));

        let hist = Cli::try_parse_from(["flow", "history", "--json"]).unwrap();
        assert!(matches!(
            hist.command,
            Some(Commands::History { json: true })
        ));

        let cfg = Cli::try_parse_from(["flow", "config", "show", "--json"]).unwrap();
        assert!(matches!(
            cfg.command,
            Some(Commands::Config {
                action: Some(ConfigAction::Show { json: true, .. })
            })
        ));

        let stats = Cli::try_parse_from(["flow", "stats", "--json"]).unwrap();
        assert!(matches!(
            stats.command,
            Some(Commands::Stats {
                days: 30,
                json: true
            })
        ));
    }

    #[test]
    fn cli_parses_stats_days_and_rejects_invalid_values() {
        let default = Cli::try_parse_from(["flow", "stats"]).unwrap();
        assert!(matches!(
            default.command,
            Some(Commands::Stats {
                days: 30,
                json: false
            })
        ));

        let custom = Cli::try_parse_from(["flow", "stats", "--days", "7", "--json"]).unwrap();
        assert!(matches!(
            custom.command,
            Some(Commands::Stats {
                days: 7,
                json: true
            })
        ));

        for invalid in ["0", "-1", "-30", "abc", "1.5"] {
            let err = Cli::try_parse_from(["flow", "stats", "--days", invalid])
                .expect_err("--days must be a positive integer");
            let message = err.to_string();
            assert!(
                message.contains("--days must be > 0"),
                "unexpected error for --days {invalid}: {message}"
            );
        }
    }

    #[test]
    fn cli_parses_analyze_graph() {
        let default = Cli::try_parse_from(["flow", "analyze", "map repo dependencies"]).unwrap();
        match default.command {
            Some(Commands::Analyze {
                query,
                out,
                profile,
                graph,
                max_turns,
            }) => {
                assert_eq!(query, "map repo dependencies");
                assert!(out.is_none());
                assert!(profile.is_none());
                assert!(!graph);
                assert!(max_turns.is_none());
            }
            other => panic!("expected Analyze, got {other:?}"),
        }

        let with_graph = Cli::try_parse_from([
            "flow",
            "analyze",
            "plan cross-repo rollout",
            "--graph",
            "--out",
            "graph.json",
            "--profile",
            "agy",
            "--max-turns",
            "6",
        ])
        .unwrap();
        match with_graph.command {
            Some(Commands::Analyze {
                query,
                out,
                profile,
                graph,
                max_turns,
            }) => {
                assert_eq!(query, "plan cross-repo rollout");
                assert_eq!(out.as_deref(), Some(std::path::Path::new("graph.json")));
                assert_eq!(profile.as_deref(), Some("agy"));
                assert!(graph);
                assert_eq!(max_turns, Some(6));
            }
            other => panic!("expected Analyze, got {other:?}"),
        }
    }
}
