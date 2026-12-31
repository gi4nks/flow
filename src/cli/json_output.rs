use std::collections::BTreeMap;

use serde::Serialize;

use crate::config::{ProfileConfig, ProviderConfig, ResolvedConfig, RoutingConfig, WorkflowConfig};
use crate::error::FlowError;
use crate::store::{PhaseRecord, PhaseTimings, QueueJob, RunRecord};

pub const JSON_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct QueueJobJson {
    pub id: i64,
    pub status: String,
    pub repo_path: String,
    pub args_json: String,
    pub log_path: Option<String>,
    pub run_id: Option<String>,
    pub retried_from_job_id: Option<i64>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub last_error: Option<String>,
    pub label: Option<String>,
    pub depends_on_json: Option<String>,
}

impl From<&QueueJob> for QueueJobJson {
    fn from(job: &QueueJob) -> Self {
        Self {
            id: job.id,
            status: job.status.clone(),
            repo_path: job.repo_path.clone(),
            args_json: job.args_json.clone(),
            log_path: job.log_path.clone(),
            run_id: job.run_id.clone(),
            retried_from_job_id: job.retried_from_job_id,
            created_at: job.created_at.clone(),
            started_at: job.started_at.clone(),
            finished_at: job.finished_at.clone(),
            last_error: job.last_error.clone(),
            label: job.label.clone(),
            depends_on_json: job.depends_on_json.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueJsonOutput {
    pub schema_version: u32,
    pub jobs: Vec<QueueJobJson>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct UsageJson {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunJson {
    pub id: String,
    pub project: String,
    pub status: String,
    pub mode: String,
    pub timings: PhaseTimings,
    pub usage: UsageJson,
}

impl RunJson {
    pub fn from_record(run: &RunRecord, phases: &[PhaseRecord]) -> Self {
        let mut timings = PhaseTimings::default();
        let mut usage = UsageJson::default();
        for phase in phases {
            timings.pack_ms = timings.pack_ms.saturating_add(phase.pack_ms.max(0) as u64);
            timings.llm_ttft_ms = timings
                .llm_ttft_ms
                .saturating_add(phase.llm_ttft_ms.max(0) as u64);
            timings.llm_total_ms = timings
                .llm_total_ms
                .saturating_add(phase.llm_total_ms.max(0) as u64);
            timings.tools_ms = timings
                .tools_ms
                .saturating_add(phase.tools_ms.max(0) as u64);
            timings.verify_ms = timings
                .verify_ms
                .saturating_add(phase.verify_ms.max(0) as u64);
            timings.git_ms = timings.git_ms.saturating_add(phase.git_ms.max(0) as u64);
            timings.human_wait_ms = timings
                .human_wait_ms
                .saturating_add(phase.human_wait_ms.max(0) as u64);
            usage.prompt_tokens = usage
                .prompt_tokens
                .saturating_add(phase.prompt_tokens.max(0) as u64);
            usage.cached_tokens = usage
                .cached_tokens
                .saturating_add(phase.cached_tokens.max(0) as u64);
            usage.completion_tokens = usage
                .completion_tokens
                .saturating_add(phase.completion_tokens.max(0) as u64);
            usage.reasoning_tokens = usage
                .reasoning_tokens
                .saturating_add(phase.reasoning_tokens.max(0) as u64);
        }
        Self {
            id: run.id.clone(),
            project: run.project.clone(),
            status: run.status.clone(),
            mode: run.mode.clone(),
            timings,
            usage,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryJsonOutput {
    pub schema_version: u32,
    pub runs: Vec<RunJson>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AvailableNamesJson {
    pub providers: Vec<String>,
    pub profiles: Vec<String>,
    pub workflows: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigJsonOutput {
    pub schema_version: u32,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub profiles: BTreeMap<String, ProfileConfig>,
    pub workflows: BTreeMap<String, WorkflowConfig>,
    pub routing: RoutingConfig,
    pub active_workflow_name: Option<String>,
    pub active_profile_name: String,
    pub project_name: String,
    pub available_names: AvailableNamesJson,
}

impl From<&ResolvedConfig> for ConfigJsonOutput {
    fn from(resolved: &ResolvedConfig) -> Self {
        let mut providers = BTreeMap::new();
        for (name, cfg) in &resolved.global.providers {
            providers.insert(name.clone(), cfg.clone());
        }
        let mut profiles = BTreeMap::new();
        for (name, cfg) in &resolved.global.profiles {
            profiles.insert(name.clone(), cfg.clone());
        }
        let mut workflows = BTreeMap::new();
        for (name, cfg) in &resolved.global.workflows {
            workflows.insert(name.clone(), cfg.clone());
        }
        Self {
            schema_version: JSON_SCHEMA_VERSION,
            available_names: AvailableNamesJson {
                providers: providers.keys().cloned().collect(),
                profiles: profiles.keys().cloned().collect(),
                workflows: workflows.keys().cloned().collect(),
            },
            providers,
            profiles,
            workflows,
            routing: resolved.global.routing.clone(),
            active_workflow_name: resolved.active_workflow_name.clone(),
            active_profile_name: resolved.active_profile_name.clone(),
            project_name: resolved.project_name.clone(),
        }
    }
}

/// Print a single pretty JSON document to stdout, tolerating a closed pipe.
pub fn print_json<T: Serialize>(value: &T) -> Result<(), FlowError> {
    let out = serde_json::to_string_pretty(value)
        .map_err(|e| FlowError::Config(format!("failed to serialize json: {e}")))?;
    super::write_stdout_line(&out)
}

#[cfg(test)]
mod tests {
    use crate::config::load_resolved_config;
    use crate::store::{QueueJob, RunRecord};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn config_json_sorts_available_names_and_uses_schema_version_1() {
        let dir = TempDir::new().unwrap();
        let resolved = load_resolved_config(None, dir.path()).unwrap();
        let out = ConfigJsonOutput::from(&resolved);
        assert_eq!(out.schema_version, 1);
        assert_eq!(out.available_names.providers, vec!["local"]);
        assert_eq!(
            out.available_names.profiles,
            vec!["agy", "local-fast", "local-native"]
        );
        assert_eq!(
            out.available_names.workflows,
            vec!["agy", "hybrid", "local"]
        );
        assert_eq!(out.profiles["local-fast"].max_turns_per_step, Some(40));
        assert_eq!(out.profiles["local-native"].max_turns_per_step, Some(40));
        assert_eq!(out.active_workflow_name.as_deref(), Some("local"));
        assert_eq!(out.active_profile_name, "local-fast");
    }

    #[test]
    fn run_json_aggregates_phases_and_queue_job_maps_stable_fields() {
        let run = RunRecord {
            id: "run-1".into(),
            project: "demo".into(),
            repo_path: "/tmp/demo".into(),
            goal: None,
            mode: "plan_and_loop".into(),
            status: "completed".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:01:00Z".into(),
        };
        let phases = vec![PhaseRecord {
            id: 1,
            run_id: "run-1".into(),
            name: "step".into(),
            runner: "native:local".into(),
            status: "completed".into(),
            started_at: String::new(),
            finished_at: None,
            exit_code: Some(0),
            prompt_tokens: 10,
            cached_tokens: 2,
            completion_tokens: 3,
            reasoning_tokens: 4,
            repair_iterations: 0,
            pack_ms: 5,
            llm_ttft_ms: 6,
            llm_total_ms: 7,
            tools_ms: 8,
            verify_ms: 9,
            git_ms: 10,
            human_wait_ms: 11,
        }];
        let json_run = RunJson::from_record(&run, &phases);
        assert_eq!(json_run.usage.prompt_tokens, 10);
        assert_eq!(json_run.timings.pack_ms, 5);
        assert_eq!(json_run.id, "run-1");

        let job = QueueJob {
            id: 7,
            repo_path: "/tmp/demo".into(),
            args_json: "[\"--resume\"]".into(),
            status: "done".into(),
            log_path: Some("/tmp/7.log".into()),
            run_id: Some("run-1".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            started_at: Some("2026-01-01T00:00:01Z".into()),
            finished_at: Some("2026-01-01T00:01:00Z".into()),
            last_error: None,
            retried_from_job_id: Some(3),
            label: Some("api".into()),
            depends_on_json: Some("[3]".into()),
        };
        let json_job = QueueJobJson::from(&job);
        assert_eq!(json_job.id, 7);
        assert_eq!(json_job.retried_from_job_id, Some(3));
        assert_eq!(json_job.args_json, "[\"--resume\"]");
        assert_eq!(json_job.label.as_deref(), Some("api"));
        assert_eq!(json_job.depends_on_json.as_deref(), Some("[3]"));
    }
}
