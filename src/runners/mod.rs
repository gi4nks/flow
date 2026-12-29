pub mod budget;
pub mod cli;
pub mod native;
pub mod pidev;
pub mod sse;
pub mod tool_policy;
pub mod tools;
pub mod usage;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::error::FlowError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseKind {
    Plan,
    Step,
    Triage,
    Handoff,
    Complete,
}

impl std::fmt::Display for PhaseKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PhaseKind::Plan => write!(f, "plan"),
            PhaseKind::Step => write!(f, "step"),
            PhaseKind::Triage => write!(f, "triage"),
            PhaseKind::Handoff => write!(f, "handoff"),
            PhaseKind::Complete => write!(f, "complete"),
        }
    }
}

/// Semantic contract for tool access granted to a runner during a phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAccess {
    /// Full tool access (default).
    #[default]
    Full,
    /// Read-only tool access (no mutations, no shell side effects).
    ReadOnly,
    /// Planning tool access: read-only tools plus writing `PLAN.md` only.
    PlanOnly,
}

impl ToolAccess {
    /// Returns `true` when the phase grants only read-only tool access.
    pub fn is_read_only(&self) -> bool {
        matches!(self, ToolAccess::ReadOnly)
    }

    /// Returns `true` when the phase grants read-only tools plus writing `PLAN.md`.
    pub fn is_plan_only(&self) -> bool {
        matches!(self, ToolAccess::PlanOnly)
    }
}

#[derive(Debug, Clone)]
pub struct PhaseRequest {
    pub phase: PhaseKind,
    pub prompt: String,
    pub repo_dir: PathBuf,
    pub skills_dir: Option<PathBuf>,
    pub disable_default_skills: bool,
    pub disable_extensions: bool,
    pub disable_mcp: bool,
    /// Semantic tool access contract; adapters translate this to their own tool names/flags.
    pub tool_access: ToolAccess,
    pub thinking: Option<String>,
    pub timeout_sec: u64,
    /// Optional per-phase turn cap; runners fall back to their default when `None`.
    pub max_turns: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum RunEvent {
    TurnStart,
    Thinking,
    ToolStart {
        tool: String,
        hint: Option<String>,
    },
    ToolEnd {
        tool: String,
        is_error: bool,
        /// First line of the tool error message, when available.
        message: Option<String>,
    },
    TextDelta(String),
    Error(String),
    Info(String),
    /// Token usage reported by the model server for one request.
    Usage {
        prompt_tokens: u64,
        cached_tokens: u64,
        completion_tokens: u64,
        reasoning_tokens: u64,
    },
    /// Emitted when a runner's tool-turn loop exhausts its max-turns cap.
    MaxTurnsReached {
        max_turns: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseResult {
    pub exit_code: i32,
    pub output_text: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait PhaseRunner: Send + Sync {
    fn name(&self) -> &str;

    fn run<'a>(
        &'a self,
        req: PhaseRequest,
        events: mpsc::Sender<RunEvent>,
    ) -> BoxFuture<'a, Result<PhaseResult, FlowError>>;

    /// Clears any warm conversation thread retained across steps (ADR 024).
    /// Default is a no-op for stateless runners.
    fn reset_session(&self) {}
}
