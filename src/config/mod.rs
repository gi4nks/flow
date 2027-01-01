use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub mod routing;

pub use routing::{
    classify_goal_tier, refine_step_thinking_for_task, RoutingConfig, RoutingDecision, RoutingTier,
};

use crate::error::FlowError;
use crate::runners::PhaseKind;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub state: StateConfig,
    pub providers: HashMap<String, ProviderConfig>,
    pub profiles: HashMap<String, ProfileConfig>,
    pub workflows: HashMap<String, WorkflowConfig>,
    pub hooks: HooksConfig,
    pub routing: RoutingConfig,
}

impl Default for Config {
    fn default() -> Self {
        let mut providers = HashMap::new();
        providers.insert("local".to_string(), ProviderConfig::default_local());

        let mut profiles = HashMap::new();
        profiles.insert(
            "local-fast".to_string(),
            ProfileConfig {
                runner: Some("native:local".to_string()),
                max_turns_per_step: Some(LOCAL_PROFILE_MAX_TURNS_PER_STEP),
                ..ProfileConfig::default()
            },
        );
        profiles.insert(
            "local-native".to_string(),
            ProfileConfig {
                runner: Some("native:local".to_string()),
                max_turns_per_step: Some(LOCAL_PROFILE_MAX_TURNS_PER_STEP),
                ..ProfileConfig::default()
            },
        );
        profiles.insert(
            "agy".to_string(),
            ProfileConfig {
                runner: Some("agy".to_string()),
                max_skills_per_step: 6,
                max_files_per_step: 10,
                max_prompt_tokens: Some(100_000),
                max_chars_per_file: Some(40_000),
                step_thinking: "minimal".to_string(),
                ..ProfileConfig::default()
            },
        );

        let mut workflows = HashMap::new();
        workflows.insert("local".to_string(), WorkflowConfig::default());
        workflows.insert(
            "hybrid".to_string(),
            WorkflowConfig {
                plan: "agy".to_string(),
                step: "local-fast".to_string(),
                triage: "local-fast".to_string(),
                handoff: "local-fast".to_string(),
                complete: "local-fast".to_string(),
            },
        );
        workflows.insert(
            "agy".to_string(),
            WorkflowConfig {
                plan: "agy".to_string(),
                step: "agy".to_string(),
                triage: "agy".to_string(),
                handoff: "agy".to_string(),
                complete: "local-fast".to_string(),
            },
        );

        Self {
            state: StateConfig::default(),
            providers,
            profiles,
            workflows,
            hooks: HooksConfig::default(),
            routing: RoutingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct StateConfig {
    pub db_path: String,
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            db_path: "~/.local/state/flow/runs.db".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub kind: String,
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub context_window: usize,
    pub max_prompt_tokens: usize,
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: usize,
    pub reasoning_effort: String,
    pub timeout_sec: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_prompt: Option<bool>,
    /// Optional concurrency cap for `flow queue run --slots N` (ADR 026).
    /// Jobs sharing the same normalized `base_url` endpoint share one bucket;
    /// set `1` on single-call local Metal servers (e.g. Strata) so cloud jobs
    /// can run in parallel without ever overlapping local inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_jobs: Option<usize>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self::default_local()
    }
}

impl ProviderConfig {
    pub fn default_local() -> Self {
        Self {
            kind: "openai-compat".to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            model: "local-model".to_string(),
            api_key_env: Some("OPENAI_API_KEY".to_string()),
            context_window: 131_072,
            max_prompt_tokens: 28_000,
            temperature: 0.6,
            top_p: 0.9,
            max_tokens: 8192,
            reasoning_effort: "low".to_string(),
            timeout_sec: 0,
            cache_prompt: None,
            max_concurrent_jobs: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowConfig {
    pub plan: String,
    pub step: String,
    pub triage: String,
    pub handoff: String,
    pub complete: String,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            plan: "local-fast".to_string(),
            step: "local-fast".to_string(),
            triage: "local-fast".to_string(),
            handoff: "local-fast".to_string(),
            complete: "local-fast".to_string(),
        }
    }
}

/// Minimum effective context window (in tokens) required for `StepSessionMode::Auto`
/// to enable warm KV-cached step sessions across consecutive tasks (ADR 024).
pub const WARM_SESSION_MIN_CONTEXT_WINDOW: usize = 131_072;

/// Controls whether consecutive `STEP` executions reuse a warm conversation
/// thread to preserve KV prefix cache hits on high-RAM / large-context hosts
/// (ADR 024).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepSessionMode {
    /// Automatically enable warm sessions when `context_window >= 131_072`
    /// and the provider has `cache_prompt = true`; otherwise start fresh.
    #[default]
    Auto,
    /// Always start a clean conversation per step (strict anti-context-rot).
    Fresh,
    /// Reuse the native runner's conversation thread across consecutive
    /// successful steps, resetting on token threshold or step failure/retry.
    Warm,
}

impl StepSessionMode {
    /// Resolves whether warm step sessions should be enabled for the given
    /// effective context window and provider `cache_prompt` capability.
    pub fn resolve_warm(self, effective_context_window: Option<usize>, cache_prompt: bool) -> bool {
        match self {
            StepSessionMode::Fresh => false,
            StepSessionMode::Warm => true,
            StepSessionMode::Auto => {
                cache_prompt
                    && effective_context_window.unwrap_or(0) >= WARM_SESSION_MIN_CONTEXT_WINDOW
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileConfig {
    pub runner: Option<String>,
    pub max_skills_per_step: usize,
    pub max_files_per_step: usize,
    pub max_steps: usize,
    pub max_prompt_tokens: Option<usize>,
    pub max_chars_per_file: Option<usize>,
    /// Model context window in tokens. When set, prompt tokens, files per step and
    /// characters per file are derived from it (see `context::budget`) unless
    /// explicitly configured.
    pub context_window: Option<usize>,
    pub model: Option<String>,
    /// Optional thinking/reasoning override for the `PLAN` phase (ADR 025).
    /// When unset, `PLAN` inherits the provider's `reasoning_effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_thinking: Option<String>,
    pub step_thinking: String,
    /// Step session continuity mode: `"auto"` (default), `"fresh"`, or `"warm"` (ADR 024).
    #[serde(default)]
    pub step_session: StepSessionMode,
    /// Opt-in permission bypass for CLI adapters that support it (e.g. agy
    /// passes `--dangerously-skip-permissions`). Defaults to `false`.
    #[serde(default)]
    pub allow_skip_permissions: bool,
    /// Optional per-step tool-turn cap for this profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns_per_step: Option<usize>,
    /// Optional per-profile cap (in tokens) overriding `[context].max_tokens`
    /// when injecting `CONTEXT.md` into phase prompts (e.g. wider on M1 Max,
    /// tighter on M4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<usize>,
}

/// Default `max_files_per_step`; a profile left at this value adopts the derived budget.
pub const DEFAULT_MAX_FILES_PER_STEP: usize = 3;

/// Default runner spec used when a profile does not set `runner`.
pub const DEFAULT_RUNNER: &str = "native:local";

/// Per-step tool-turn budget for the local profiles (`local-fast`,
/// `local-native`), aligned with the native runner cap.
pub const LOCAL_PROFILE_MAX_TURNS_PER_STEP: usize = 40;

impl ProfileConfig {
    /// Effective runner spec of the profile: the single `runner` field, or
    /// [`DEFAULT_RUNNER`] when unset.
    pub fn runner_spec(&self) -> &str {
        self.runner.as_deref().unwrap_or(DEFAULT_RUNNER)
    }
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            runner: None,
            max_skills_per_step: 3,
            max_files_per_step: DEFAULT_MAX_FILES_PER_STEP,
            max_steps: 10,
            max_prompt_tokens: None,
            max_chars_per_file: None,
            context_window: None,
            model: None,
            plan_thinking: None,
            step_thinking: "minimal".to_string(),
            step_session: StepSessionMode::Auto,
            allow_skip_permissions: false,
            max_turns_per_step: None,
            max_context_tokens: None,
        }
    }
}

/// Execution mode of a hook: `observe` logs only, `enforce` blocks on non-zero exit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HookMode {
    #[default]
    Observe,
    Enforce,
}

/// Configuration for a single declarative shell hook.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HookConfig {
    /// Shell command executed for the hook.
    pub command: String,
    /// Whether failures block (`enforce`) or only log (`observe`).
    pub mode: HookMode,
    /// Execution timeout in seconds (0 = no timeout).
    pub timeout_sec: u64,
    /// Maximum number of output bytes captured from the hook.
    pub max_output_bytes: usize,
    /// If true, hook failures do not block the workflow (fail-open).
    pub fail_open: bool,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            mode: HookMode::default(),
            timeout_sec: 30,
            max_output_bytes: 64 * 1024,
            fail_open: true,
        }
    }
}

impl HookConfig {
    /// A hook is considered configured when it declares a non-empty command.
    pub fn is_configured(&self) -> bool {
        !self.command.trim().is_empty()
    }
}

/// The four declarative hooks. Unconfigured hooks (empty command) stay silent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HooksConfig {
    pub pre_exec: HookConfig,
    pub post_plan: HookConfig,
    pub pre_complete: HookConfig,
    pub memory_cmd: HookConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub project: Option<String>,
    pub workflow: Option<String>,
    pub profile: Option<String>,
    /// Optional minimum complexity tier floor when `profile = "auto"` (ADR 025).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_tier: Option<RoutingTier>,
    pub pinned_skills: Vec<String>,
    /// Optional per-step turn cap (default: 25 when omitted).
    pub max_turns_per_step: Option<usize>,
    /// Plan Gate mode for decomposition warnings: "warn" (default) or "block".
    pub plan_gate_mode: Option<String>,
    pub verify: VerifyConfig,
    pub git: GitConfig,
    pub deploy: DeployConfig,
    pub complete: CompleteConfig,
    pub context: ContextConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ContextConfig {
    pub file: String,
    pub adr_dir: String,
    pub adr_template: Option<String>,
    pub max_lines: usize,
    pub max_tokens: usize,
    pub max_rule_tokens: usize,
    pub rules: BTreeMap<String, String>,
}

impl ContextConfig {
    /// Returns a copy with `max_tokens` overridden when the active profile
    /// specifies `max_context_tokens`.
    pub fn with_profile_cap(&self, max_context_tokens: Option<usize>) -> Self {
        let mut cfg = self.clone();
        if let Some(cap) = max_context_tokens {
            cfg.max_tokens = cap;
        }
        cfg
    }
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            file: "CONTEXT.md".to_string(),
            adr_dir: "docs/adr".to_string(),
            adr_template: None,
            max_lines: 150,
            max_tokens: 3500,
            max_rule_tokens: 600,
            rules: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct VerifyConfig {
    pub gate: Option<String>,
    /// Optional diagnostic extractor preset: "auto" (default), "generic", "cargo", "ts", "python", or "java".
    pub error_profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub auto_branch: bool,
    pub branch_prefix: String,
    pub auto_commit_step: bool,
    pub step_no_verify: bool,
    pub merge_strategy: String,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            remote: None,
            branch: None,
            auto_branch: true,
            branch_prefix: "flow/".to_string(),
            auto_commit_step: true,
            step_no_verify: true,
            merge_strategy: "no-ff".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CompleteConfig {
    pub steps: Vec<String>,
}

impl Default for CompleteConfig {
    fn default() -> Self {
        Self {
            steps: vec![
                "verify".to_string(),
                "archive".to_string(),
                "commit".to_string(),
                "merge".to_string(),
                "push".to_string(),
                "deploy".to_string(),
                "health".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DeployConfig {
    pub cmd: Option<String>,
    pub health_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedConfig {
    pub global: Config,
    pub project: ProjectConfig,
    pub active_workflow_name: Option<String>,
    pub active_workflow: Option<WorkflowConfig>,
    pub active_profile_name: String,
    pub active_profile: ProfileConfig,
    pub project_name: String,
}

pub fn expand_tilde(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}

pub fn global_config_root() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::home_dir().map(|h| h.join(".config"))
}

pub fn default_global_config_path() -> Option<PathBuf> {
    for var in ["FLOW_CONFIG", "PI_FLOW_CONFIG"] {
        if let Ok(p) = std::env::var(var) {
            if !p.trim().is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    global_config_root().map(|d| {
        let primary = d.join("flow").join("config.toml");
        if primary.is_file() {
            return primary;
        }
        let legacy = d.join("pi-flow").join("config.toml");
        if legacy.is_file() {
            legacy
        } else {
            primary
        }
    })
}

pub fn load_resolved_config(
    global_path: Option<&Path>,
    repo_dir: &Path,
) -> Result<ResolvedConfig, FlowError> {
    let global = match global_path {
        Some(p) if p.is_file() => {
            let raw = fs::read_to_string(p)?;
            toml::from_str::<Config>(&raw)
                .map_err(|e| FlowError::Config(format!("invalid {}: {e}", p.display())))?
        }
        _ => Config::default(),
    };

    let primary_proj = repo_dir.join(".flow.toml");
    let legacy_proj = repo_dir.join(".pi-flow.toml");
    let project_file = if primary_proj.is_file() {
        Some(primary_proj)
    } else if legacy_proj.is_file() {
        Some(legacy_proj)
    } else {
        None
    };

    let project = if let Some(pf) = project_file {
        let raw = fs::read_to_string(&pf)?;
        toml::from_str::<ProjectConfig>(&raw)
            .map_err(|e| FlowError::Config(format!("invalid {}: {e}", pf.display())))?
    } else {
        ProjectConfig::default()
    };

    let active_workflow_name = project.workflow.clone().or_else(|| {
        if project.profile.is_none() && global.workflows.contains_key("local") {
            Some("local".to_string())
        } else {
            None
        }
    });

    let active_workflow =
        match &active_workflow_name {
            Some(wf_name) => Some(global.workflows.get(wf_name).cloned().ok_or_else(|| {
                FlowError::Config(format!("unknown workflow '{wf_name}' in config"))
            })?),
            None => None,
        };

    let raw_profile = active_workflow
        .as_ref()
        .map(|wf| wf.step.clone())
        .or_else(|| project.profile.clone())
        .unwrap_or_else(|| "local-fast".to_string());

    let (active_workflow_name, active_workflow, active_profile_name) =
        if active_workflow.is_none() && raw_profile.eq_ignore_ascii_case("auto") {
            let initial_tier = project.min_tier.unwrap_or(global.routing.default);
            let target = global
                .routing
                .target_for_tier(initial_tier)
                .unwrap_or("local-fast")
                .to_string();
            if let Some(wf) = global.workflows.get(&target).cloned() {
                let step_name = wf.step.clone();
                (Some(target), Some(wf), step_name)
            } else {
                (None, None, target)
            }
        } else {
            (active_workflow_name, active_workflow, raw_profile)
        };

    let active_profile = global
        .profiles
        .get(&active_profile_name)
        .cloned()
        .ok_or_else(|| {
            FlowError::Config(format!("unknown profile '{active_profile_name}' in config"))
        })?;

    let project_name = project
        .project
        .clone()
        .or_else(|| {
            repo_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
        })
        .unwrap_or_else(|| "project".to_string());

    Ok(ResolvedConfig {
        global,
        project,
        active_workflow_name,
        active_workflow,
        active_profile_name,
        active_profile,
        project_name,
    })
}

/// Apply a CLI `--profile` override: the explicit profile wins over any workflow,
/// so the active workflow is cleared and `project.workflow`/`project.profile` are
/// updated to keep the engine banner consistent with the real resolved profile.
///
/// Passing `--profile auto` activates declarative `[routing]` resolution (ADR 025)
/// rather than looking up a literal `"auto"` profile.
pub fn apply_profile_override(
    resolved: &mut ResolvedConfig,
    profile: Option<String>,
) -> Result<(), FlowError> {
    if let Some(prof_name) = profile {
        if prof_name.eq_ignore_ascii_case("auto") {
            resolved.active_workflow_name = None;
            resolved.active_workflow = None;
            resolved.project.workflow = None;
            resolved.project.profile = Some("auto".to_string());
            let initial_tier = resolved
                .project
                .min_tier
                .unwrap_or(resolved.global.routing.default);
            let target = resolved
                .global
                .routing
                .target_for_tier(initial_tier)
                .unwrap_or("local-fast")
                .to_string();
            apply_routing_target(resolved, &target)?;
            return Ok(());
        }
        let prof = resolved
            .global
            .profiles
            .get(&prof_name)
            .cloned()
            .ok_or_else(|| FlowError::Config(format!("unknown profile '{prof_name}' in config")))?;
        resolved.active_workflow_name = None;
        resolved.active_workflow = None;
        resolved.active_profile_name = prof_name.clone();
        resolved.active_profile = prof;
        resolved.project.workflow = None;
        resolved.project.profile = Some(prof_name);
    }
    Ok(())
}

/// Applies a routing target name (either a profile or a workflow in `global`)
/// without erasing `project.profile = Some("auto")`.
fn apply_routing_target(resolved: &mut ResolvedConfig, target: &str) -> Result<(), FlowError> {
    if let Some(prof) = resolved.global.profiles.get(target).cloned() {
        resolved.active_workflow_name = None;
        resolved.active_workflow = None;
        resolved.active_profile_name = target.to_string();
        resolved.active_profile = prof;
        return Ok(());
    }
    if let Some(wf) = resolved.global.workflows.get(target).cloned() {
        let step_prof = resolved
            .global
            .profiles
            .get(&wf.step)
            .cloned()
            .ok_or_else(|| {
                FlowError::Config(format!(
                    "unknown step profile '{}' in workflow '{target}'",
                    wf.step
                ))
            })?;
        resolved.active_workflow_name = Some(target.to_string());
        resolved.active_workflow = Some(wf);
        resolved.active_profile_name = step_prof
            .runner
            .as_deref()
            .map(|_| resolved.active_workflow.as_ref().unwrap().step.clone())
            .unwrap_or_else(|| resolved.active_workflow.as_ref().unwrap().step.clone());
        resolved.active_profile = step_prof;
        return Ok(());
    }
    Err(FlowError::Config(format!(
        "routing target '{target}' is neither a known profile nor a known workflow"
    )))
}

/// Resolves declarative `[routing]` (ADR 025) for a run.
///
/// Precedence:
/// 1. Explicit `--workflow` or concrete `--profile <name>` (not `"auto"`) -> no auto routing.
/// 2. Explicit `--tier <fast|balanced|deep>` -> maps via `[routing]` directly.
/// 3. `--profile auto` or `.flow.toml` `profile = "auto"` -> classifies `goal`
///    deterministically (respecting `min_tier`) and maps via `[routing]`.
///
/// Returns `Some(RoutingDecision)` when routing selected a target.
pub fn resolve_routing_for_run(
    resolved: &mut ResolvedConfig,
    tier_override: Option<RoutingTier>,
    goal: Option<&str>,
    explicit_profile: Option<&str>,
    explicit_workflow: Option<&str>,
) -> Result<Option<RoutingDecision>, FlowError> {
    let explicit_concrete_profile =
        explicit_profile.is_some_and(|p| !p.eq_ignore_ascii_case("auto"));
    if explicit_workflow.is_some() || explicit_concrete_profile {
        return Ok(None);
    }

    let is_auto = explicit_profile.is_some_and(|p| p.eq_ignore_ascii_case("auto"))
        || resolved
            .project
            .profile
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("auto"));

    if tier_override.is_none() && !is_auto {
        return Ok(None);
    }

    let (tier, reason) = match tier_override {
        Some(t) => (t, "explicit --tier override".to_string()),
        None => match goal.map(str::trim).filter(|g| !g.is_empty()) {
            Some(g) => classify_goal_tier(g, resolved.project.min_tier),
            None => {
                let floor = resolved
                    .project
                    .min_tier
                    .unwrap_or(resolved.global.routing.default);
                (floor, "default tier (no goal text)".to_string())
            }
        },
    };

    let target = resolved
        .global
        .routing
        .target_for_tier(tier)
        .ok_or_else(|| {
            FlowError::Config(format!(
                "tier '{tier}' requested but [routing] has no configured profiles in config.toml"
            ))
        })?
        .to_string();

    apply_routing_target(resolved, &target)?;
    // An explicit `--tier` override fixes the tier for the whole run (do not let
    // Post-PLAN auto-refinement silently flip it back).
    if tier_override.is_some() {
        resolved.project.profile = Some(target.clone());
    }
    Ok(Some(RoutingDecision {
        tier,
        target,
        reason,
    }))
}

/// Apply a CLI `--workflow` override: the explicit workflow wins over the
/// config-file workflow (and the default `local` workflow), updating the
/// resolved profile and `project.workflow` to keep the banner consistent.
pub fn apply_workflow_override(
    resolved: &mut ResolvedConfig,
    workflow: Option<String>,
) -> Result<(), FlowError> {
    if let Some(wf_name) = workflow {
        let wf = resolved
            .global
            .workflows
            .get(&wf_name)
            .cloned()
            .ok_or_else(|| FlowError::Config(format!("unknown workflow '{wf_name}' in config")))?;
        let step_prof = resolved
            .global
            .profiles
            .get(&wf.step)
            .cloned()
            .ok_or_else(|| {
                FlowError::Config(format!(
                    "unknown step profile '{}' in workflow '{wf_name}'",
                    wf.step
                ))
            })?;
        resolved.active_profile_name = wf.step.clone();
        resolved.active_profile = step_prof;
        resolved.active_workflow_name = Some(wf_name.clone());
        resolved.active_workflow = Some(wf);
        resolved.project.workflow = Some(wf_name);
    }
    Ok(())
}

/// Build the runner spec for a profile override, honoring a profile-level
/// `model` only when the runner does not already carry an explicit model
/// (`runner@model`) and is not a `native:` spec.
pub fn runner_with_profile_model(runner: &str, model: Option<&str>) -> String {
    if runner.contains('@') || runner.starts_with("native:") {
        return runner.to_string();
    }
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{runner}@{m}"),
        None => runner.to_string(),
    }
}

/// Apply CLI `--plan-profile` / `--step-profile` overrides: they override the
/// per-phase profile routing of the active workflow. When no workflow is active,
/// an implicit workflow seeded with `active_profile_name` is materialized so
/// per-phase routing (`profile_for_phase`, `phase_runner_spec`,
/// `provider_for_phase`, `timeout_sec_for_phase`, `max_prompt_tokens_for_phase`)
/// stays isolated instead of overwriting `active_profile.runner` in place.
/// Unknown profile names are rejected.
pub fn apply_phase_profile_overrides(
    resolved: &mut ResolvedConfig,
    plan_profile: Option<String>,
    step_profile: Option<String>,
) -> Result<(), FlowError> {
    if let Some(plan_name) = plan_profile {
        if !resolved.global.profiles.contains_key(&plan_name) {
            return Err(FlowError::Config(format!(
                "unknown plan profile '{plan_name}' in config"
            )));
        }
        let wf = resolved.active_workflow.get_or_insert_with(|| {
            let base = resolved.active_profile_name.clone();
            WorkflowConfig {
                plan: base.clone(),
                step: base.clone(),
                triage: base.clone(),
                handoff: base.clone(),
                complete: base,
            }
        });
        wf.plan = plan_name;
    }
    if let Some(step_name) = step_profile {
        let prof = resolved
            .global
            .profiles
            .get(&step_name)
            .cloned()
            .ok_or_else(|| {
                FlowError::Config(format!("unknown step profile '{step_name}' in config"))
            })?;
        let wf = resolved.active_workflow.get_or_insert_with(|| {
            let base = resolved.active_profile_name.clone();
            WorkflowConfig {
                plan: base.clone(),
                step: base.clone(),
                triage: base.clone(),
                handoff: base.clone(),
                complete: base,
            }
        });
        wf.step = step_name;
        resolved.active_profile.max_files_per_step = prof.max_files_per_step;
        resolved.active_profile.max_skills_per_step = prof.max_skills_per_step;
        resolved.active_profile.max_steps = prof.max_steps;
        resolved.active_profile.max_prompt_tokens = prof.max_prompt_tokens;
        resolved.active_profile.max_chars_per_file = prof.max_chars_per_file;
        resolved.active_profile.context_window = prof.context_window;
        resolved.active_profile.step_thinking = prof.step_thinking;
    }
    Ok(())
}

/// Effective per-step turn cap, shared by the native runner (via
/// `NativeOpenAiRunner::with_max_turns`) and the engine end-of-step check,
/// so runner stop and handoff stop stay aligned. Clamped to the safety cap.
pub fn effective_max_turns_per_step(project: &ProjectConfig) -> usize {
    crate::runners::native::resolve_max_tool_turns(project.max_turns_per_step)
}

/// Effective per-step turn cap for a named profile. An explicit
/// `ProjectConfig::max_turns_per_step` override wins; otherwise the local
/// profiles get [`LOCAL_PROFILE_MAX_TURNS_PER_STEP`] and other profiles fall
/// back to [`effective_max_turns_per_step`]. Always clamped by the runner's
/// safety cap.
pub fn effective_max_turns_for_profile(profile: Option<&str>, project: &ProjectConfig) -> usize {
    let cap = crate::runners::native::MAX_TOOL_TURNS_SAFETY_CAP;
    if let Some(override_cap) = project.max_turns_per_step {
        return override_cap.min(cap);
    }
    match profile {
        Some("local-fast" | "local-native") => LOCAL_PROFILE_MAX_TURNS_PER_STEP.min(cap),
        _ => effective_max_turns_per_step(project),
    }
}

/// The profile that drives the given phase under the active workflow/profile:
/// the workflow's per-phase profile when a workflow is active, otherwise the
/// active profile itself.
pub fn profile_for_phase(resolved: &ResolvedConfig, phase: PhaseKind) -> &ProfileConfig {
    if let Some(wf) = &resolved.active_workflow {
        let name = match phase {
            PhaseKind::Plan => &wf.plan,
            PhaseKind::Step => &wf.step,
            PhaseKind::Triage => &wf.triage,
            PhaseKind::Handoff => &wf.handoff,
            PhaseKind::Complete => &wf.complete,
        };
        if let Some(p) = resolved.global.profiles.get(name) {
            return p;
        }
    }
    &resolved.active_profile
}

/// Runner spec of the profile driving the given phase under the active
/// workflow/profile (single-runner model: the profile's `runner` field).
pub fn phase_runner_spec(resolved: &ResolvedConfig, phase: PhaseKind) -> &str {
    profile_for_phase(resolved, phase).runner_spec()
}

/// The provider serving the given phase: the `native:<name>` provider of the
/// phase's runner spec, if any. Per-phase isolation: providers configured for
/// other phases are never considered.
pub fn provider_for_phase(resolved: &ResolvedConfig, phase: PhaseKind) -> Option<&ProviderConfig> {
    phase_runner_spec(resolved, phase)
        .strip_prefix("native:")
        .and_then(|name| resolved.global.providers.get(name))
}

/// Model serving `phase`, derived only from the phase's own runner, provider
/// and profile so a provider configured for another phase can never leak in.
fn phase_model(resolved: &ResolvedConfig, phase: PhaseKind) -> Option<&str> {
    let runner = phase_runner_spec(resolved, phase);
    if runner.starts_with("native:") {
        return provider_for_phase(resolved, phase)
            .map(|p| p.model.trim())
            .filter(|m| !m.is_empty());
    }
    let inline = match runner.split_once('@') {
        Some((_, m)) if !m.trim().is_empty() => Some(m.trim()),
        _ => None,
    };
    inline.or_else(|| {
        profile_for_phase(resolved, phase)
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    })
}

fn format_phase_routing(runner: &str, model: Option<&str>) -> String {
    match model {
        Some(model) => format!("{runner} · {model}"),
        None => runner.to_string(),
    }
}

/// Compact phase-scoped startup header detail line. Under an active workflow
/// (and called for `PhaseKind::Step`) it renders `step: <runner>[ · <model>]`
/// plus ` | plan: same` or ` | plan: <runner>[ · <model>]`; other phases render
/// `plan: ...` or their own phase label. With no active workflow (`--profile`
/// override or profile-only `.flow.toml`) it renders
/// `profile: <name> · <runner>[ · <model>]`, omitting `<runner> · ` when the
/// runner equals the profile name. An implicit workflow materialized by
/// `--plan-profile` / `--step-profile` counts as an active workflow.
pub fn startup_details(resolved: &ResolvedConfig, phase: PhaseKind) -> String {
    if resolved.active_workflow.is_none() {
        let profile = resolved.active_profile_name.as_str();
        let runner = phase_runner_spec(resolved, phase);
        let head = if runner == profile {
            format!("profile: {profile}")
        } else {
            format!("profile: {profile} · {runner}")
        };
        return match phase_model(resolved, phase) {
            Some(model) => format!("{head} · {model}"),
            None => head,
        };
    }

    let runner = phase_runner_spec(resolved, phase);
    let model = phase_model(resolved, phase);
    let label = match phase {
        PhaseKind::Plan => "plan",
        PhaseKind::Step => "step",
        PhaseKind::Triage => "triage",
        PhaseKind::Handoff => "handoff",
        PhaseKind::Complete => "complete",
    };
    let own = format!("{label}: {}", format_phase_routing(runner, model));
    if phase != PhaseKind::Step {
        return own;
    }
    let plan_runner = phase_runner_spec(resolved, PhaseKind::Plan);
    let plan_model = phase_model(resolved, PhaseKind::Plan);
    if plan_runner == runner && plan_model == model {
        format!("{own} | plan: same")
    } else {
        format!(
            "{own} | plan: {}",
            format_phase_routing(plan_runner, plan_model)
        )
    }
}

/// Timeout in seconds of the provider serving the given phase
/// (0 means "no timeout").
pub fn timeout_sec_for_phase(resolved: &ResolvedConfig, phase: PhaseKind) -> u64 {
    provider_for_phase(resolved, phase)
        .map(|p| p.timeout_sec)
        .unwrap_or(0)
}

/// `max_prompt_tokens` of the provider serving the given phase, with the
/// historical fallback when the phase has no native provider.
pub fn max_prompt_tokens_for_phase(resolved: &ResolvedConfig, phase: PhaseKind) -> usize {
    provider_for_phase(resolved, phase)
        .map(|p| p.max_prompt_tokens)
        .unwrap_or(28_000)
}

/// Insert `comment_block` immediately before the first `[table]` header in
/// `serialized`, with a blank line separating root keys from the tables.
/// `toml::to_string_pretty` emits root keys first and tables afterwards, so
/// appending root-key comments at the end binds them to the last table.
fn insert_root_comments(serialized: &str, comment_block: &str) -> String {
    let mut offset = 0;
    for line in serialized.lines() {
        if line.starts_with('[') {
            let (root, tables) = serialized.split_at(offset);
            return format!("{root}\n{comment_block}\n\n{tables}");
        }
        offset += line.len() + 1;
    }
    format!("{serialized}\n{comment_block}")
}

pub fn init_project_config(repo_dir: &Path, force: bool) -> Result<PathBuf, FlowError> {
    let path = repo_dir.join(".flow.toml");
    if path.exists() && !force {
        return Err(FlowError::Usage(format!(
            "{} already exists (pass --force to overwrite)",
            path.display()
        )));
    }

    let project_name = repo_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "project".to_string());

    let cfg = ProjectConfig {
        project: Some(project_name),
        workflow: Some("local".to_string()),
        profile: Some("local-fast".to_string()),
        min_tier: None,
        pinned_skills: Vec::new(),
        max_turns_per_step: None,
        plan_gate_mode: None,
        verify: VerifyConfig::default(),
        git: GitConfig {
            remote: Some("origin".to_string()),
            branch: Some("main".to_string()),
            ..GitConfig::default()
        },
        deploy: DeployConfig::default(),
        complete: CompleteConfig::default(),
        context: ContextConfig::default(),
    };

    let serialized = toml::to_string_pretty(&cfg)
        .map_err(|e| FlowError::Config(format!("failed to serialize .flow.toml: {e}")))?;
    let guardrail_comments = concat!(
        "# Optional execution & planning guardrails (uncomment to override defaults):\n",
        "# max_turns_per_step = 25          # Per-step turn cap (default: 25) to avoid runaway retry loops\n",
        "# plan_gate_mode = \"warn\"          # Plan Gate mode: \"warn\" (default) or \"block\" on risky combined refactors\n",
        "#\n",
        "# For the [verify] section below (uncomment inside [verify], not at root):\n",
        "# error_profile = \"auto\"           # Diagnostic extractor: \"auto\" | \"generic\" | \"cargo\" | \"ts\" | \"python\" | \"java\"",
    );
    let with_comments = insert_root_comments(&serialized, guardrail_comments);
    fs::write(&path, with_comments)?;
    Ok(path)
}

pub fn setup_global_config(config_path: &Path, force: bool) -> Result<PathBuf, FlowError> {
    if config_path.exists() && !force {
        return Err(FlowError::Usage(format!(
            "{} already exists (pass --force to overwrite)",
            config_path.display()
        )));
    }
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
        fs::create_dir_all(parent.join("prompts"))?;
    }
    let cfg = Config::default();
    let state_dir = expand_tilde(&cfg.state.db_path);
    if let Some(state_parent) = state_dir.parent() {
        fs::create_dir_all(state_parent)?;
    }
    let serialized = toml::to_string_pretty(&cfg)
        .map_err(|e| FlowError::Config(format!("failed to serialize config.toml: {e}")))?;
    let with_comments = format!(
        "{serialized}\n\
         # Ready-to-use provider & profile examples (uncomment and adjust as needed):\n\
         #\n\
         # --- Ollama (local OpenAI-compatible endpoint) ---\n\
         # [providers.ollama]\n\
         # type = \"openai-compat\"\n\
         # base_url = \"http://127.0.0.1:11434/v1\"\n\
         # model = \"qwen3:8b\"\n\
         # context_window = 32768\n\
         # max_prompt_tokens = 24000\n\
         #\n\
         # [profiles.ollama-fast]\n\
         # runner = \"native:ollama\"\n\
         #\n\
         # --- Generic OpenAI-compatible endpoint (LM Studio, vLLM, llama.cpp, OpenRouter, etc.) ---\n\
         # [providers.openai-custom]\n\
         # type = \"openai-compat\"\n\
         # base_url = \"http://127.0.0.1:8000/v1\"\n\
         # model = \"your-model-name\"\n\
         # api_key_env = \"OPENAI_API_KEY\"\n\
         # context_window = 131072\n\
         # max_prompt_tokens = 28000\n\
         #\n\
         # [profiles.openai-custom]\n\
         # runner = \"native:openai-custom\"\n\
         #\n\
         # --- Codex CLI ---\n\
         # [profiles.codex]\n\
         # runner = \"codex\"\n\
         # max_files_per_step = 6\n\
         #\n\
         # --- OpenCode CLI ---\n\
         # [profiles.opencode]\n\
         # runner = \"opencode\"\n\
         # max_files_per_step = 6\n\
         #\n\
         # --- pi-dev CLI ---\n\
         # [profiles.pi-dev]\n\
         # runner = \"pi-dev\"\n\
         # max_files_per_step = 3\n"
    );
    fs::write(config_path, with_comments)?;
    Ok(config_path.to_path_buf())
}

pub fn upgrade_global_config(config_path: &Path) -> Result<(PathBuf, Vec<String>), FlowError> {
    if !config_path.exists() {
        let created = setup_global_config(config_path, false)?;
        return Ok((created, vec!["created new global config.toml".to_string()]));
    }
    let raw = fs::read_to_string(config_path)?;
    // Legacy shim sections ([harriet], [integrations.*]) were removed in favor of
    // the declarative [hooks] section: fail with a clear, actionable error before
    // touching the file, so no user settings are lost.
    if let Ok(value) = toml::from_str::<toml::Value>(&raw) {
        for legacy in ["harriet", "integrations"] {
            if value.get(legacy).is_some() {
                return Err(FlowError::Config(format!(
                    "{} contains the legacy [{}] section, which is no longer supported. \
                     Remove it and migrate to the [hooks] section (declarative shell hooks: \
                     pre_exec, post_plan, pre_complete, memory_cmd). \
                     Your other settings are preserved.",
                    config_path.display(),
                    legacy
                )));
            }
        }
    }
    let (raw, mut notes) = migrate_legacy_phase_runner_keys(&raw, config_path)?;
    let mut cfg: Config = toml::from_str(&raw).map_err(|e| {
        FlowError::Config(format!("failed to parse {}: {e}", config_path.display()))
    })?;
    let defaults = Config::default();

    for (name, def_prof) in &defaults.profiles {
        if !cfg.profiles.contains_key(name) {
            cfg.profiles.insert(name.clone(), def_prof.clone());
            notes.push(format!("added missing profile '{name}'"));
        }
    }

    for (name, def_wf) in &defaults.workflows {
        if !cfg.workflows.contains_key(name) {
            cfg.workflows.insert(name.clone(), def_wf.clone());
            notes.push(format!("added missing workflow '{name}'"));
        }
    }

    if let Some(agy) = cfg.profiles.get_mut("agy") {
        if agy.max_prompt_tokens.is_none()
            && agy.max_chars_per_file.is_none()
            && agy.max_files_per_step == 3
        {
            agy.max_files_per_step = 10;
            agy.max_skills_per_step = 6;
            agy.max_prompt_tokens = Some(100_000);
            agy.max_chars_per_file = Some(40_000);
            notes.push(
                "upgraded 'agy' profile defaults (max_files_per_step=10, max_prompt_tokens=100000)"
                    .to_string(),
            );
        }
    }

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
        fs::create_dir_all(parent.join("prompts"))?;
    }
    let serialized = toml::to_string_pretty(&cfg)
        .map_err(|e| FlowError::Config(format!("failed to serialize config.toml: {e}")))?;
    fs::write(config_path, serialized)?;
    if notes.is_empty() {
        notes.push("schema refreshed (existing settings preserved)".to_string());
    }
    Ok((config_path.to_path_buf(), notes))
}

/// Legacy per-phase runner keys (removed from `ProfileConfig`) mapped to the
/// workflow phase field they used to configure.
const LEGACY_PHASE_RUNNER_KEYS: [(&str, &str); 5] = [
    ("plan_runner", "plan"),
    ("step_runner", "step"),
    ("triage_runner", "triage"),
    ("handoff_runner", "handoff"),
    ("complete_runner", "complete"),
];

/// Maps a legacy per-phase runner spec onto a profile name for workflow
/// assignment. Returns `None` when the spec cannot be migrated automatically.
fn map_legacy_runner_spec_to_profile(
    spec: &str,
    profiles: &toml::map::Map<String, toml::Value>,
) -> Option<String> {
    if profiles.contains_key(spec) {
        return Some(spec.to_string());
    }
    for (name, prof) in profiles {
        if prof.get("runner").and_then(toml::Value::as_str) == Some(spec) {
            return Some(name.clone());
        }
    }
    // The historical default runner spec matches the default local profile.
    if spec == DEFAULT_RUNNER && profiles.contains_key("local-fast") {
        return Some("local-fast".to_string());
    }
    None
}

/// Best-effort migration of legacy `*_runner` keys from `[profiles.*]` into a
/// per-phase `[workflows.<profile>]` assignment. Returns the (possibly
/// rewritten) raw TOML plus notes, or a clear actionable error when a spec
/// cannot be mapped automatically.
fn migrate_legacy_phase_runner_keys(
    raw: &str,
    config_path: &Path,
) -> Result<(String, Vec<String>), FlowError> {
    let Ok(value) = toml::from_str::<toml::Value>(raw) else {
        return Ok((raw.to_string(), Vec::new()));
    };
    let Some(profiles) = value.get("profiles").and_then(toml::Value::as_table) else {
        return Ok((raw.to_string(), Vec::new()));
    };
    let snapshot: toml::map::Map<String, toml::Value> = profiles.clone();

    // Pass 1: plan the migration for each legacy profile (read-only borrow).
    let mut planned: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (name, prof) in &snapshot {
        let mut phase_targets: Vec<(String, String)> = Vec::new();
        for (legacy_key, phase) in LEGACY_PHASE_RUNNER_KEYS {
            let Some(spec) = prof
                .get(legacy_key)
                .and_then(toml::Value::as_str)
                .map(String::from)
            else {
                continue;
            };
            let Some(target) = map_legacy_runner_spec_to_profile(&spec, &snapshot) else {
                return Err(FlowError::Config(format!(
                    "{} contains the legacy per-phase key '{legacy_key}' = '{spec}' in \
                     profile '{name}', which cannot be migrated automatically. Remove the \
                     '*_runner' keys manually and declare per-phase assignments instead: add a \
                     '[workflows.{name}]' section mapping plan/step/triage/handoff/complete to \
                     profile names, and set 'runner' on the profile if needed.",
                    config_path.display()
                )));
            };
            phase_targets.push((phase.to_string(), target));
        }
        if !phase_targets.is_empty() {
            planned.push((name.clone(), phase_targets));
        }
    }
    if planned.is_empty() {
        return Ok((raw.to_string(), Vec::new()));
    }

    // Pass 2: apply mutations (legacy keys removed, workflows created).
    let mut value = value;
    let mut notes = Vec::new();
    if let Some(profiles) = value
        .get_mut("profiles")
        .and_then(toml::Value::as_table_mut)
    {
        for (name, _) in &planned {
            if let Some(prof) = profiles.get_mut(name).and_then(toml::Value::as_table_mut) {
                for (legacy_key, _) in LEGACY_PHASE_RUNNER_KEYS {
                    prof.remove(legacy_key);
                }
            }
        }
    }
    for (name, phase_targets) in &planned {
        let already_exists = value
            .get("workflows")
            .and_then(toml::Value::as_table)
            .is_some_and(|w| w.contains_key(name.as_str()));
        if already_exists {
            notes.push(format!(
                "removed legacy '*_runner' keys from profile '{name}'; \
                 [workflows.{name}] already exists — review its per-phase assignments"
            ));
            continue;
        }
        let mut table = toml::map::Map::new();
        for (phase, target) in phase_targets {
            table.insert(phase.clone(), toml::Value::String(target.clone()));
        }
        // Phases without a legacy override keep the profile itself.
        for (_, phase) in LEGACY_PHASE_RUNNER_KEYS {
            table
                .entry(phase.to_string())
                .or_insert_with(|| toml::Value::String(name.clone()));
        }
        if let Some(workflows) = value
            .as_table_mut()
            .expect("parsed TOML document is a table")
            .entry("workflows")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
        {
            workflows.insert(name.clone(), toml::Value::Table(table));
        }
        notes.push(format!(
            "migrated legacy '*_runner' keys of profile '{name}' into [workflows.{name}]; \
             set workflow = '{name}' in .flow.toml to keep using the old per-phase assignment"
        ));
    }
    let rewritten = toml::to_string(&value)
        .map_err(|e| FlowError::Config(format!("failed to rewrite migrated config: {e}")))?;
    Ok((rewritten, notes))
}

#[cfg(test)]
mod context_budget_tests {
    use super::*;

    #[test]
    fn context_config_defaults_are_raised() {
        let cfg = ContextConfig::default();
        assert_eq!(cfg.max_lines, 150);
        assert_eq!(cfg.max_tokens, 3500);
        assert_eq!(cfg.max_rule_tokens, 600);
    }

    #[test]
    fn profile_max_context_tokens_deserializes_optionally() {
        let without: ProfileConfig = toml::from_str("step_thinking = \"low\"\n").unwrap();
        assert_eq!(without.max_context_tokens, None);

        let with: ProfileConfig =
            toml::from_str("step_thinking = \"low\"\nmax_context_tokens = 4000\n").unwrap();
        assert_eq!(with.max_context_tokens, Some(4000));
    }
}
