//! Clap CLI surface: `Cli`, `Commands`, and `QueueAction` definitions.
//!
//! Split out of the binary `main.rs` (ADR 012) so argument parsing is part of
//! the library, testable from the integration suite, and `main.rs` stays pure
//! wiring.

use clap::{Parser, Subcommand};

use super::{benchmark::BenchmarkAction, config::ConfigAction, context::ContextAction};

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

    /// Override profile name from config (e.g. local-fast, agy, auto)
    #[arg(long = "profile", value_name = "NAME")]
    pub profile: Option<String>,

    /// Select complexity tier via [routing] in config.toml ('fast', 'balanced', 'deep')
    #[arg(long = "tier", value_name = "TIER")]
    pub tier: Option<String>,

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
