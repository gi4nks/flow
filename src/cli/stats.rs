use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{expand_tilde, load_resolved_config, Config, ResolvedConfig};
use crate::error::FlowError;
use crate::store::{
    read_stats_snapshot_since, StatsPhaseRow, StatsPhaseUsageRow, StatsRunRow, StatsSnapshot,
};
use crate::ui::color;

use super::write_stdout_line;

pub const STATS_JSON_SCHEMA_VERSION: u32 = 1;

/// Deterministic throughput/usage metrics for a group of phases.
///
/// Throughput uses sum-of-numerators / sum-of-denominators (never mean of ratios).
/// Only `completed` phases with `completion_tokens > 0 && llm_total_ms > 0` are
/// eligible for throughput and TTFT aggregates; zero-usage / non-terminal phases
/// remain in `phase_count` and the `coverage` denominator.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsMetrics {
    pub output_tps: Option<f64>,
    pub total_tps: Option<f64>,
    pub avg_ttft_ms: f64,
    pub p50_ttft_ms: f64,
    pub p95_ttft_ms: f64,
    pub cached_ratio: f64,
    pub success_rate: f64,
    pub total_tokens: u64,
    pub phase_count: usize,
    pub phases_with_usage: usize,
    pub coverage: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsRow {
    pub name: String,
    pub runner: String,
    #[serde(flatten)]
    pub metrics: StatsMetrics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsModeRow {
    pub mode: String,
    #[serde(flatten)]
    pub metrics: StatsMetrics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsJsonOutput {
    pub schema_version: u32,
    pub days: i64,
    pub generated_at: String,
    pub rows: Vec<StatsRow>,
    pub by_mode: Vec<StatsModeRow>,
    pub total: StatsMetrics,
}

/// Nearest-rank percentile over sorted values (`percentile` in 1..=100).
fn nearest_rank(sorted: &[f64], percentile: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (percentile * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

pub fn compute_metrics(phases: &[StatsPhaseRow]) -> StatsMetrics {
    let phase_count = phases.len();
    if phase_count == 0 {
        return StatsMetrics::default();
    }

    let mut completed = 0usize;
    let mut prompt_sum = 0u64;
    let mut cached_sum = 0u64;
    let mut total_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut output_denominator_ms = 0u64;
    let mut total_tps_numerator = 0u64;
    let mut total_denominator_ms = 0u64;
    let mut ttfts = Vec::new();

    for p in phases {
        let prompt = p.prompt_tokens.max(0) as u64;
        let cached = p.cached_tokens.max(0) as u64;
        let completion = p.completion_tokens.max(0) as u64;
        let reasoning = p.reasoning_tokens.max(0) as u64;
        let ttft = p.llm_ttft_ms.max(0) as u64;
        let total_ms = p.llm_total_ms.max(0) as u64;

        prompt_sum += prompt;
        cached_sum += cached;
        total_tokens += prompt + completion + reasoning;

        if p.status == "completed" {
            completed += 1;
            if completion > 0 && total_ms > 0 {
                output_tokens += completion + reasoning;
                output_denominator_ms += if total_ms > ttft {
                    total_ms - ttft
                } else {
                    total_ms
                };
                total_tps_numerator += prompt + completion + reasoning;
                total_denominator_ms += total_ms;
                ttfts.push(ttft as f64);
            }
        }
    }

    let phases_with_usage = ttfts.len();
    let (output_tps, total_tps, avg_ttft_ms, p50_ttft_ms, p95_ttft_ms) = if phases_with_usage > 0 {
        ttfts.sort_by(|a, b| a.total_cmp(b));
        let avg = ttfts.iter().sum::<f64>() / phases_with_usage as f64;
        (
            (output_denominator_ms > 0)
                .then(|| output_tokens as f64 * 1000.0 / output_denominator_ms as f64),
            (total_denominator_ms > 0)
                .then(|| total_tps_numerator as f64 * 1000.0 / total_denominator_ms as f64),
            avg,
            nearest_rank(&ttfts, 50),
            nearest_rank(&ttfts, 95),
        )
    } else {
        (None, None, 0.0, 0.0, 0.0)
    };

    StatsMetrics {
        output_tps,
        total_tps,
        avg_ttft_ms,
        p50_ttft_ms,
        p95_ttft_ms,
        // Providers use mixed cache-token semantics: OpenAI-style
        // `prompt_tokens_details.cached_tokens` is a subset of `prompt_tokens`,
        // whereas Anthropic/Gemini-style `cache_read_input_tokens` /
        // `cached_content_token_count` are reported outside `input_tokens`.
        // Clamping to [0.0, 1.0] keeps CACHE comparable across providers.
        cached_ratio: (cached_sum.min(prompt_sum) as f64 / prompt_sum.max(1) as f64)
            .clamp(0.0, 1.0),
        success_rate: completed as f64 / phase_count as f64,
        total_tokens,
        phase_count,
        phases_with_usage,
        coverage: phases_with_usage as f64 / phase_count as f64,
    }
}

pub fn build_report(phases: &[StatsPhaseRow], days: i64, generated_at: String) -> StatsJsonOutput {
    let mut by_key: BTreeMap<(String, String), Vec<StatsPhaseRow>> = BTreeMap::new();
    let mut by_mode_key: BTreeMap<String, Vec<StatsPhaseRow>> = BTreeMap::new();
    for phase in phases {
        by_key
            .entry((phase.name.clone(), phase.runner.clone()))
            .or_default()
            .push(phase.clone());
        by_mode_key
            .entry(phase.mode.clone())
            .or_default()
            .push(phase.clone());
    }

    let rows = by_key
        .into_iter()
        .map(|((name, runner), group)| StatsRow {
            name,
            runner,
            metrics: compute_metrics(&group),
        })
        .collect();
    let by_mode = by_mode_key
        .into_iter()
        .map(|(mode, group)| StatsModeRow {
            mode,
            metrics: compute_metrics(&group),
        })
        .collect();

    StatsJsonOutput {
        schema_version: STATS_JSON_SCHEMA_VERSION,
        days,
        generated_at,
        rows,
        by_mode,
        total: compute_metrics(phases),
    }
}

pub fn render_json(report: &StatsJsonOutput) -> Result<String, FlowError> {
    serde_json::to_string_pretty(report)
        .map_err(|e| FlowError::Config(format!("failed to serialize json: {e}")))
}

fn fmt_tps(value: Option<f64>) -> String {
    value
        .map(|v| format!("{v:.1}"))
        .unwrap_or_else(|| "-".into())
}

fn fmt_ratio(value: f64) -> String {
    format!("{:.1}%", value * 100.0)
}

fn render_table(heading: &str, entries: &[(String, &StatsMetrics)]) -> String {
    let width = entries
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0)
        .max("PHASE / RUNNER".len());
    let header = format!(
        "{:<w$} {:>9} {:>9} {:>9} {:>9} {:>9} {:>7} {:>8} {:>9} {:>9}",
        "PHASE / RUNNER",
        "OUT TPS",
        "TOT TPS",
        "AVG TTFT",
        "P50 TTFT",
        "P95 TTFT",
        "CACHE",
        "SUCCESS",
        "TOKENS",
        "COVERAGE",
        w = width
    );
    let mut lines = vec![color::heading(heading), color::dim(&header)];
    for (label, m) in entries {
        lines.push(format!(
            "{:<w$} {:>9} {:>9} {:>9.1} {:>9.1} {:>9.1} {:>7} {:>8} {:>9} {:>9}",
            label,
            fmt_tps(m.output_tps),
            fmt_tps(m.total_tps),
            m.avg_ttft_ms,
            m.p50_ttft_ms,
            m.p95_ttft_ms,
            fmt_ratio(m.cached_ratio),
            fmt_ratio(m.success_rate),
            m.total_tokens,
            fmt_ratio(m.coverage),
            w = width
        ));
    }
    lines.join("\n")
}

pub fn render_human(report: &StatsJsonOutput) -> String {
    let mut sections = Vec::new();
    if !report.rows.is_empty() {
        let entries: Vec<(String, &StatsMetrics)> = report
            .rows
            .iter()
            .map(|r| (format!("{} / {}", r.name, r.runner), &r.metrics))
            .collect();
        sections.push(render_table("By phase / runner", &entries));
    }
    if !report.by_mode.is_empty() {
        let entries: Vec<(String, &StatsMetrics)> = report
            .by_mode
            .iter()
            .map(|m| (m.mode.clone(), &m.metrics))
            .collect();
        sections.push(render_table("By mode", &entries));
    }
    sections.push(render_table(
        "Total",
        &[("TOTAL".to_string(), &report.total)],
    ));
    sections.join("\n\n")
}

pub fn run(global_path: Option<&Path>, cwd: &Path, days: i64, json: bool) -> Result<(), FlowError> {
    let resolved = load_resolved_config(global_path, cwd)?;
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let snapshot = read_stats_snapshot_since(&db_path, days)?;
    let report = build_model_report(
        &snapshot,
        &resolved,
        &resolved.active_profile_name,
        days,
        Utc::now().to_rfc3339(),
    );
    if json {
        return write_stdout_line(&render_model_json(&report)?);
    }
    eprintln!(
        "{}",
        color::banner(&format!(
            "⚡ flow stats · schema_version {} · last {days} days",
            report.schema_version
        ))
    );
    for line in render_model_human(&report).lines() {
        write_stdout_line(line)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Model-centric stats report (schema v2)
// ---------------------------------------------------------------------------

pub const STATS_MODEL_JSON_SCHEMA_VERSION: u32 = 2;

/// Access to global profile/provider configuration for model attribution.
pub trait StatsConfig {
    fn stats_global(&self) -> &Config;
}

impl StatsConfig for Config {
    fn stats_global(&self) -> &Config {
        self
    }
}

impl StatsConfig for ResolvedConfig {
    fn stats_global(&self) -> &Config {
        &self.global
    }
}

/// Counts of runs grouped by the rule that resolved their profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsAttribution {
    pub by_phase: usize,
    pub by_queue: usize,
    pub by_default: usize,
}

impl StatsAttribution {
    fn increment(&mut self, source: &'static str) {
        match source {
            "by_phase" => self.by_phase += 1,
            "by_queue" => self.by_queue += 1,
            _ => self.by_default += 1,
        }
    }

    fn merge(&mut self, other: &StatsAttribution) {
        self.by_phase += other.by_phase;
        self.by_queue += other.by_queue;
        self.by_default += other.by_default;
    }

    pub fn total(&self) -> usize {
        self.by_phase + self.by_queue + self.by_default
    }
}

/// Usage-bearing phase coverage over all phases in the reporting window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsCoverage {
    pub phases_with_usage: usize,
    pub phase_count: usize,
    pub coverage: f64,
}

/// Token usage and weighted throughput/TTFT metrics shared by totals and model rows.
///
/// Throughput uses sum-of-numerators / sum-of-denominators over `completed`
/// phases with `completion_tokens > 0 && llm_total_ms > 0`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsUsageMetrics {
    pub output_tps: Option<f64>,
    pub total_tps: Option<f64>,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub uncached_prompt_tokens: u64,
    pub cache_hit_ratio: f64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub avg_ttft_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsTotal {
    pub jobs: usize,
    pub completed: usize,
    pub failed: usize,
    pub stalled: usize,
    pub cancelled: usize,
    pub running: usize,
    pub success_rate: f64,
    #[serde(flatten)]
    pub usage: StatsUsageMetrics,
    pub phases_with_usage: usize,
    pub phase_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsModelRow {
    pub model: String,
    pub jobs: usize,
    pub jobs_pct: f64,
    pub completed: usize,
    pub failed: usize,
    pub stalled: usize,
    pub cancelled: usize,
    pub running: usize,
    pub success_rate: f64,
    pub failure_rate: f64,
    #[serde(flatten)]
    pub usage: StatsUsageMetrics,
    pub attribution: StatsAttribution,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsModelReport {
    pub schema_version: u32,
    pub days: i64,
    pub generated_at: String,
    pub total: StatsTotal,
    pub models: Vec<StatsModelRow>,
    pub coverage: StatsCoverage,
    pub attribution: StatsAttribution,
}

/// Internal sum-of-numerators / sum-of-denominators accumulator.
#[derive(Debug, Default, Clone)]
struct UsageAccumulator {
    prompt_tokens: u64,
    cached_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
    output_tokens: u64,
    output_denominator_ms: u64,
    total_tps_numerator: u64,
    total_denominator_ms: u64,
    ttft_sum_ms: u64,
    phases_with_usage: usize,
    phase_count: usize,
}

impl UsageAccumulator {
    fn add_phase(&mut self, p: &StatsPhaseUsageRow) {
        let prompt = p.prompt_tokens.max(0) as u64;
        let cached = p.cached_tokens.max(0) as u64;
        let completion = p.completion_tokens.max(0) as u64;
        let reasoning = p.reasoning_tokens.max(0) as u64;
        let ttft = p.llm_ttft_ms.max(0) as u64;
        let total_ms = p.llm_total_ms.max(0) as u64;

        self.prompt_tokens += prompt;
        self.cached_tokens += cached;
        self.completion_tokens += completion;
        self.reasoning_tokens += reasoning;
        self.phase_count += 1;

        if p.status == "completed" && completion > 0 && total_ms > 0 {
            self.output_tokens += completion + reasoning;
            self.output_denominator_ms += if total_ms > ttft {
                total_ms - ttft
            } else {
                total_ms
            };
            self.total_tps_numerator += prompt + completion + reasoning;
            self.total_denominator_ms += total_ms;
            self.ttft_sum_ms += ttft;
            self.phases_with_usage += 1;
        }
    }

    fn merge(&mut self, other: &UsageAccumulator) {
        self.prompt_tokens += other.prompt_tokens;
        self.cached_tokens += other.cached_tokens;
        self.completion_tokens += other.completion_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.output_tokens += other.output_tokens;
        self.output_denominator_ms += other.output_denominator_ms;
        self.total_tps_numerator += other.total_tps_numerator;
        self.total_denominator_ms += other.total_denominator_ms;
        self.ttft_sum_ms += other.ttft_sum_ms;
        self.phases_with_usage += other.phases_with_usage;
        self.phase_count += other.phase_count;
    }

    fn into_metrics(self) -> (StatsUsageMetrics, usize, usize) {
        let output_tps = (self.output_denominator_ms > 0)
            .then(|| self.output_tokens as f64 * 1000.0 / self.output_denominator_ms as f64);
        let total_tps = (self.total_denominator_ms > 0)
            .then(|| self.total_tps_numerator as f64 * 1000.0 / self.total_denominator_ms as f64);
        let avg_ttft_ms = if self.phases_with_usage > 0 {
            self.ttft_sum_ms as f64 / self.phases_with_usage as f64
        } else {
            0.0
        };
        // Providers report cache tokens either inside or outside prompt_tokens;
        // clamping keeps CACHE% comparable across providers.
        let cache_hit_ratio = (self.cached_tokens.min(self.prompt_tokens) as f64
            / self.prompt_tokens.max(1) as f64)
            .clamp(0.0, 1.0);
        let metrics = StatsUsageMetrics {
            output_tps,
            total_tps,
            prompt_tokens: self.prompt_tokens,
            cached_tokens: self.cached_tokens,
            uncached_prompt_tokens: self.prompt_tokens.saturating_sub(self.cached_tokens),
            cache_hit_ratio,
            completion_tokens: self.completion_tokens,
            reasoning_tokens: self.reasoning_tokens,
            total_tokens: self.prompt_tokens + self.completion_tokens + self.reasoning_tokens,
            avg_ttft_ms,
        };
        (metrics, self.phases_with_usage, self.phase_count)
    }
}

fn classify_run_status(status: &str) -> &'static str {
    match status {
        "completed" => "completed",
        "failed" => "failed",
        "stalled" => "stalled",
        "cancelled" => "cancelled",
        _ => "running",
    }
}

fn profile_from_args(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--profile" {
            if let Some(value) = args
                .get(i + 1)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
            {
                return Some(value.to_string());
            }
        } else if let Some(value) = args[i]
            .strip_prefix("--profile=")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(value.to_string());
        }
        i += 1;
    }
    None
}

/// Deterministic per-run profile attribution:
/// `phases.runner` → `--profile` in linked `queue.args_json` → active profile.
///
/// Returns the profile name and the attribution bucket (`by_phase`, `by_queue`,
/// or `by_default`).
pub fn resolve_attribution(run: &StatsRunRow, active_profile_name: &str) -> (String, &'static str) {
    if let Some(profile) = run
        .phase_runner
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        return (profile.to_string(), "by_phase");
    }
    if let Some(raw) = run.queue_args_json.as_deref() {
        let from_queue = serde_json::from_str::<Vec<String>>(raw)
            .ok()
            .and_then(|args| profile_from_args(&args))
            .or_else(|| {
                serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|value| match value {
                        serde_json::Value::String(text) => {
                            let parts: Vec<String> =
                                text.split_whitespace().map(str::to_string).collect();
                            profile_from_args(&parts)
                        }
                        serde_json::Value::Object(map) => map
                            .get("profile")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|p| !p.is_empty())
                            .map(str::to_string),
                        _ => None,
                    })
            });
        if let Some(profile) = from_queue {
            return (profile, "by_queue");
        }
    }
    (active_profile_name.to_string(), "by_default")
}

/// Resolve an attributed profile name to a model label from configuration.
///
/// Uses `profiles[name].model`, then `providers[provider].model` when the
/// profile runner (or the profile name itself) is a `native:<provider>` spec.
/// Unresolved profiles are labelled `unknown (<profile/runner>)`.
pub fn profile_to_model<C: StatsConfig>(profile: &str, config: &C) -> String {
    let global = config.stats_global();
    let profile = profile.trim();
    let configured = global.profiles.get(profile);
    if let Some(model) = configured
        .and_then(|p| p.model.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return model.to_string();
    }
    let runner = configured
        .and_then(|p| p.runner.as_deref())
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or(if profile.is_empty() {
            "<none>"
        } else {
            profile
        });
    if let Some(provider) = runner.strip_prefix("native:") {
        if let Some(model) = global
            .providers
            .get(provider)
            .map(|p| p.model.trim())
            .filter(|m| !m.is_empty())
        {
            return model.to_string();
        }
    }
    format!("unknown ({runner})")
}

#[derive(Debug, Default)]
struct ModelAccumulator {
    jobs: usize,
    completed: usize,
    failed: usize,
    stalled: usize,
    cancelled: usize,
    running: usize,
    usage: UsageAccumulator,
    attribution: StatsAttribution,
}

pub fn build_model_report<C: StatsConfig>(
    snapshot: &StatsSnapshot,
    config: &C,
    active_profile_name: &str,
    days: i64,
    generated_at: String,
) -> StatsModelReport {
    let mut by_model: BTreeMap<String, ModelAccumulator> = BTreeMap::new();
    let mut run_models: HashMap<String, String> = HashMap::new();

    for run in &snapshot.runs {
        let (profile, source) = resolve_attribution(run, active_profile_name);
        let model = profile_to_model(&profile, config);
        run_models.insert(run.id.clone(), model.clone());
        let entry = by_model.entry(model).or_default();
        entry.jobs += 1;
        match classify_run_status(&run.status) {
            "completed" => entry.completed += 1,
            "failed" => entry.failed += 1,
            "stalled" => entry.stalled += 1,
            "cancelled" => entry.cancelled += 1,
            _ => entry.running += 1,
        }
        entry.attribution.increment(source);
    }

    for phase in &snapshot.phases {
        let model = run_models
            .get(&phase.run_id)
            .cloned()
            .unwrap_or_else(|| profile_to_model(active_profile_name, config));
        by_model.entry(model).or_default().usage.add_phase(phase);
    }

    let total_jobs = snapshot.runs.len();
    let mut total = StatsTotal {
        jobs: total_jobs,
        ..StatsTotal::default()
    };
    let mut total_usage = UsageAccumulator::default();
    let mut coverage = StatsCoverage::default();
    let mut attribution = StatsAttribution::default();

    let mut models: Vec<StatsModelRow> = by_model
        .into_iter()
        .map(|(model, entry)| {
            total.completed += entry.completed;
            total.failed += entry.failed;
            total.stalled += entry.stalled;
            total.cancelled += entry.cancelled;
            total.running += entry.running;
            total_usage.merge(&entry.usage);
            attribution.merge(&entry.attribution);

            let (usage, phases_with_usage, phase_count) = entry.usage.into_metrics();
            coverage.phases_with_usage += phases_with_usage;
            coverage.phase_count += phase_count;
            let jobs = entry.jobs;
            StatsModelRow {
                model,
                jobs,
                jobs_pct: if total_jobs > 0 {
                    jobs as f64 / total_jobs as f64
                } else {
                    0.0
                },
                completed: entry.completed,
                failed: entry.failed,
                stalled: entry.stalled,
                cancelled: entry.cancelled,
                running: entry.running,
                success_rate: if jobs > 0 {
                    entry.completed as f64 / jobs as f64
                } else {
                    0.0
                },
                failure_rate: if jobs > 0 {
                    (entry.failed + entry.stalled) as f64 / jobs as f64
                } else {
                    0.0
                },
                usage,
                attribution: entry.attribution,
            }
        })
        .collect();
    models.sort_by(|a, b| b.jobs.cmp(&a.jobs).then_with(|| a.model.cmp(&b.model)));

    let (usage, phases_with_usage, phase_count) = total_usage.into_metrics();
    total.success_rate = if total_jobs > 0 {
        total.completed as f64 / total_jobs as f64
    } else {
        0.0
    };
    total.usage = usage;
    total.phases_with_usage = phases_with_usage;
    total.phase_count = phase_count;
    coverage.coverage = if coverage.phase_count > 0 {
        coverage.phases_with_usage as f64 / coverage.phase_count as f64
    } else {
        0.0
    };

    StatsModelReport {
        schema_version: STATS_MODEL_JSON_SCHEMA_VERSION,
        days,
        generated_at,
        total,
        models,
        coverage,
        attribution,
    }
}

pub fn render_model_json(report: &StatsModelReport) -> Result<String, FlowError> {
    serde_json::to_string_pretty(report)
        .map_err(|e| FlowError::Config(format!("failed to serialize json: {e}")))
}

pub fn render_model_human(report: &StatsModelReport) -> String {
    let width = report
        .models
        .iter()
        .map(|m| m.model.chars().count())
        .max()
        .unwrap_or(0)
        .max("MODEL".len())
        .max("TOTAL".len());
    let header = format!(
        "{:<w$} {:>6} {:>7} {:>9} {:>7} {:>8} {:>8} {:>10} {:>10} {:>8} {:>9}",
        "MODEL",
        "JOBS",
        "%JOBS",
        "SUCCESS%",
        "FAIL%",
        "OUT TPS",
        "TOT TPS",
        "PROMPT",
        "CACHED",
        "CACHE%",
        "AVG TTFT",
        w = width
    );
    let mut lines = vec![color::heading("By model"), color::dim(&header)];
    for row in &report.models {
        lines.push(format!(
            "{:<w$} {:>6} {:>7} {:>9} {:>7} {:>8} {:>8} {:>10} {:>10} {:>8} {:>9.1}",
            row.model,
            row.jobs,
            fmt_ratio(row.jobs_pct),
            fmt_ratio(row.success_rate),
            fmt_ratio(row.failure_rate),
            fmt_tps(row.usage.output_tps),
            fmt_tps(row.usage.total_tps),
            row.usage.prompt_tokens,
            row.usage.cached_tokens,
            fmt_ratio(row.usage.cache_hit_ratio),
            row.usage.avg_ttft_ms,
            w = width
        ));
    }
    let total = &report.total;
    lines.push(format!(
        "{:<w$} {:>6} {:>7} {:>9} {:>7} {:>8} {:>8} {:>10} {:>10} {:>8} {:>9.1}",
        "TOTAL",
        total.jobs,
        "100.0%",
        fmt_ratio(total.success_rate),
        fmt_ratio(if total.jobs > 0 {
            (total.failed + total.stalled) as f64 / total.jobs as f64
        } else {
            0.0
        }),
        fmt_tps(total.usage.output_tps),
        fmt_tps(total.usage.total_tps),
        total.usage.prompt_tokens,
        total.usage.cached_tokens,
        fmt_ratio(total.usage.cache_hit_ratio),
        total.usage.avg_ttft_ms,
        w = width
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn phase(
        name: &str,
        runner: &str,
        status: &str,
        mode: &str,
        prompt: i64,
        cached: i64,
        completion: i64,
        reasoning: i64,
        ttft: i64,
        total_ms: i64,
    ) -> StatsPhaseRow {
        StatsPhaseRow {
            name: name.into(),
            runner: runner.into(),
            status: status.into(),
            mode: mode.into(),
            prompt_tokens: prompt,
            cached_tokens: cached,
            completion_tokens: completion,
            reasoning_tokens: reasoning,
            llm_ttft_ms: ttft,
            llm_total_ms: total_ms,
        }
    }

    fn approx(actual: Option<f64>, expected: f64) {
        assert!(
            (actual.expect("expected Some") - expected).abs() < 1e-9,
            "actual={actual:?}, expected={expected}"
        );
    }

    #[test]
    fn metrics_use_sum_of_numerators_and_sum_of_denominators() {
        let phases = vec![
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                100,
                20,
                200,
                50,
                100,
                1000,
            ),
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                300,
                60,
                600,
                0,
                200,
                2000,
            ),
        ];
        let m = compute_metrics(&phases);
        assert_eq!(m.phase_count, 2);
        assert_eq!(m.phases_with_usage, 2);
        assert_eq!(m.total_tokens, 100 + 200 + 50 + 300 + 600);
        assert!((m.cached_ratio - 80.0 / 400.0).abs() < 1e-9);
        assert!((m.success_rate - 1.0).abs() < 1e-9);
        assert!((m.coverage - 1.0).abs() < 1e-9);
        // output: (250 + 600) * 1000 / ((1000 - 100) + (2000 - 200)) = 850000 / 2700
        approx(m.output_tps, 850_000.0 / 2700.0);
        // total: (350 + 900) * 1000 / (1000 + 2000) = 1250 / 3
        approx(m.total_tps, 1250.0 / 3.0);
        assert!((m.avg_ttft_ms - 150.0).abs() < 1e-9);
        assert!((m.p50_ttft_ms - 100.0).abs() < 1e-9);
        assert!((m.p95_ttft_ms - 200.0).abs() < 1e-9);
    }

    #[test]
    fn cached_ratio_is_clamped_for_mixed_provider_cache_token_semantics() {
        // Anthropic/Gemini report cache reads outside input_tokens, so cached > prompt.
        let single = compute_metrics(&[phase(
            "step",
            "parmenide",
            "completed",
            "plan",
            100,
            892,
            200,
            0,
            50,
            1000,
        )]);
        assert_eq!(single.cached_ratio, 1.0);

        // OpenAI-style subset phase plus an outside-prompt cache-read phase.
        let mixed = vec![
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                100,
                20,
                200,
                0,
                50,
                1000,
            ),
            phase(
                "step",
                "parmenide",
                "completed",
                "plan_and_loop",
                100,
                1552,
                200,
                0,
                50,
                1000,
            ),
        ];
        let m = compute_metrics(&mixed);
        assert!(m.cached_ratio <= 1.0);
        assert_eq!(m.cached_ratio, 1.0);

        let report = build_report(&mixed, 30, "2026-12-26T00:00:00Z".into());
        assert!(report.rows.iter().all(|r| r.metrics.cached_ratio <= 1.0));
        assert!(report.by_mode.iter().all(|m| m.metrics.cached_ratio <= 1.0));
        assert!(report.total.cached_ratio <= 1.0);

        // A mixed group whose aggregate cached_sum stays below prompt_sum keeps cached/prompt.
        let mixed_below = vec![
            phase(
                "step",
                "parmenide",
                "completed",
                "loop",
                100,
                150,
                200,
                0,
                50,
                1000,
            ),
            phase("step", "agy", "completed", "loop", 100, 0, 200, 0, 50, 1000),
        ];
        assert_eq!(compute_metrics(&mixed_below).cached_ratio, 150.0 / 200.0);

        // Zero prompt tokens with cached tokens must not divide by zero or exceed 1.0.
        assert_eq!(
            compute_metrics(&[phase("step", "agy", "completed", "loop", 0, 50, 0, 0, 0, 0)])
                .cached_ratio,
            0.0
        );
    }

    #[test]
    fn zero_usage_and_non_terminal_phases_are_excluded_from_throughput_but_counted_in_coverage() {
        let phases = vec![
            phase(
                "step",
                "agy",
                "completed",
                "plan_and_loop",
                0,
                0,
                0,
                0,
                0,
                0,
            ),
            phase(
                "step",
                "pi-dev",
                "failed",
                "plan_and_loop",
                50,
                10,
                500,
                100,
                30,
                500,
            ),
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                0,
                0,
                0,
                0,
                0,
                500,
            ),
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                100,
                25,
                200,
                0,
                50,
                1000,
            ),
        ];
        let m = compute_metrics(&phases);
        assert_eq!(m.phase_count, 4);
        assert_eq!(m.phases_with_usage, 1);
        assert!((m.coverage - 0.25).abs() < 1e-9);
        assert!((m.success_rate - 0.75).abs() < 1e-9);
        approx(m.output_tps, 200_000.0 / 950.0);
        approx(m.total_tps, 300.0);
        assert!((m.avg_ttft_ms - 50.0).abs() < 1e-9);
        assert!((m.p50_ttft_ms - 50.0).abs() < 1e-9);
        assert!((m.p95_ttft_ms - 50.0).abs() < 1e-9);
        assert!((m.cached_ratio - 35.0 / 150.0).abs() < 1e-9);
        assert_eq!(m.total_tokens, 50 + 500 + 100 + 100 + 200);
    }

    #[test]
    fn throughput_is_none_when_no_phase_has_usage() {
        let m = compute_metrics(&[phase("step", "agy", "completed", "loop", 0, 0, 0, 0, 0, 0)]);
        assert_eq!(m.output_tps, None);
        assert_eq!(m.total_tps, None);
        assert_eq!(m.p50_ttft_ms, 0.0);
        assert_eq!(m.p95_ttft_ms, 0.0);
        assert_eq!(m.phase_count, 1);
        assert_eq!(m.phases_with_usage, 0);
        assert_eq!(m.coverage, 0.0);
        assert_eq!(m.success_rate, 1.0);
        assert_eq!(compute_metrics(&[]), StatsMetrics::default());
    }

    #[test]
    fn ttft_fallback_when_total_ms_le_ttft_ms() {
        let phases = vec![
            phase(
                "plan",
                "parmenide",
                "completed",
                "plan",
                100,
                0,
                200,
                0,
                600,
                500,
            ),
            phase(
                "plan",
                "parmenide",
                "completed",
                "plan",
                100,
                0,
                200,
                0,
                500,
                500,
            ),
        ];
        let m = compute_metrics(&phases);
        // Both denominators fall back to llm_total_ms: 400 * 1000 / 1000
        approx(m.output_tps, 400.0);
        approx(m.total_tps, 600.0);
        assert!((m.p50_ttft_ms - 500.0).abs() < 1e-9);
        assert!((m.p95_ttft_ms - 600.0).abs() < 1e-9);
    }

    #[test]
    fn nearest_rank_percentiles_for_one_two_and_twenty_phases() {
        let one = [10.0];
        assert_eq!(nearest_rank(&one, 50), 10.0);
        assert_eq!(nearest_rank(&one, 95), 10.0);

        let two = [10.0, 90.0];
        assert_eq!(nearest_rank(&two, 50), 10.0);
        assert_eq!(nearest_rank(&two, 95), 90.0);

        let twenty: Vec<f64> = (1..=20).map(|v| v as f64).collect();
        assert_eq!(nearest_rank(&twenty, 50), 10.0);
        assert_eq!(nearest_rank(&twenty, 95), 19.0);
        assert_eq!(nearest_rank(&[], 95), 0.0);
    }

    #[test]
    fn report_groups_sorted_by_name_runner_and_mode() {
        let phases = vec![
            phase(
                "step",
                "pi-dev",
                "completed",
                "plan_and_loop",
                100,
                0,
                200,
                0,
                20,
                200,
            ),
            phase(
                "plan",
                "parmenide",
                "completed",
                "plan",
                50,
                10,
                100,
                0,
                40,
                400,
            ),
            phase(
                "step",
                "agy",
                "completed",
                "plan_and_loop",
                0,
                0,
                0,
                0,
                0,
                0,
            ),
        ];
        let report = build_report(&phases, 30, "2026-12-26T00:00:00Z".into());
        assert_eq!(report.schema_version, 1);
        assert_eq!(report.days, 30);
        assert_eq!(
            report
                .rows
                .iter()
                .map(|r| (r.name.as_str(), r.runner.as_str()))
                .collect::<Vec<_>>(),
            vec![("plan", "parmenide"), ("step", "agy"), ("step", "pi-dev")]
        );
        assert_eq!(
            report
                .by_mode
                .iter()
                .map(|m| m.mode.as_str())
                .collect::<Vec<_>>(),
            vec!["plan", "plan_and_loop"]
        );
        assert_eq!(report.total.phase_count, 3);
        assert_eq!(report.total.phases_with_usage, 2);
        assert!((report.total.coverage - 2.0 / 3.0).abs() < 1e-9);

        let json = render_json(&report).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["days"], 30);
        assert_eq!(parsed["generated_at"], "2026-12-26T00:00:00Z");
        assert_eq!(parsed["total"]["phase_count"], 3);
        assert_eq!(parsed["rows"][1]["output_tps"], serde_json::Value::Null);
        assert!(!json.contains('\x1b'));
        assert!(!json.contains("/repo"));
        assert!(!json.contains("goal"));

        let human = render_human(&report);
        assert!(human.contains("By phase / runner"));
        assert!(human.contains("By mode"));
        assert!(human.contains("TOTAL"));
        assert!(human.contains(" - "));
    }

    #[test]
    fn json_render_is_ansi_free_with_clicolor_force() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .arg("--exact")
            .arg("cli::stats::tests::json_render_is_ansi_free_child")
            .env("CLICOLOR_FORCE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn json_render_is_ansi_free_child() {
        if std::env::var("CLICOLOR_FORCE").as_deref() != Ok("1") {
            return;
        }
        let report = build_report(
            &[phase(
                "step",
                "pi-dev",
                "completed",
                "loop",
                100,
                0,
                200,
                0,
                20,
                200,
            )],
            7,
            "2026-12-26T00:00:00Z".into(),
        );
        let json = render_json(&report).unwrap();
        assert!(!json.contains('\x1b'));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap()["schema_version"],
            1
        );
    }

    fn run_row(
        id: &str,
        status: &str,
        phase_runner: Option<&str>,
        args: Option<&str>,
    ) -> StatsRunRow {
        StatsRunRow {
            id: id.into(),
            status: status.into(),
            phase_runner: phase_runner.map(str::to_string),
            queue_args_json: args.map(str::to_string),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn usage_phase(
        run_id: &str,
        status: &str,
        prompt: i64,
        cached: i64,
        completion: i64,
        reasoning: i64,
        ttft: i64,
        total_ms: i64,
    ) -> StatsPhaseUsageRow {
        StatsPhaseUsageRow {
            run_id: run_id.into(),
            name: "step".into(),
            runner: "opencode".into(),
            status: status.into(),
            prompt_tokens: prompt,
            cached_tokens: cached,
            completion_tokens: completion,
            reasoning_tokens: reasoning,
            llm_ttft_ms: ttft,
            llm_total_ms: total_ms,
        }
    }

    fn model_test_config() -> Config {
        let mut config = Config::default();
        config.providers.insert(
            "parmenide".into(),
            crate::config::ProviderConfig {
                model: "qwen4".into(),
                ..crate::config::ProviderConfig::default_local()
            },
        );
        config.profiles.insert(
            "opencode".into(),
            crate::config::ProfileConfig {
                runner: Some("opencode".into()),
                model: Some("opencode-go/hy4-flash".into()),
                ..crate::config::ProfileConfig::default()
            },
        );
        config.profiles.insert(
            "local-native".into(),
            crate::config::ProfileConfig {
                runner: Some("native:parmenide".into()),
                ..crate::config::ProfileConfig::default()
            },
        );
        config
    }

    #[test]
    fn model_attribution_precedence_phase_queue_default() {
        let active = "local-fast";
        assert_eq!(
            resolve_attribution(
                &run_row(
                    "r1",
                    "completed",
                    Some("opencode"),
                    Some(r#"["--profile","agy"]"#)
                ),
                active
            ),
            ("opencode".to_string(), "by_phase")
        );
        assert_eq!(
            resolve_attribution(
                &run_row(
                    "r2",
                    "completed",
                    Some("  "),
                    Some(r#"["--dry-run","--profile=local-fast","goal"]"#)
                ),
                active
            ),
            ("local-fast".to_string(), "by_queue")
        );
        assert_eq!(
            resolve_attribution(
                &run_row(
                    "r3",
                    "completed",
                    None,
                    Some(r#"{"profile":"native:parmenide"}"#)
                ),
                active
            ),
            ("native:parmenide".to_string(), "by_queue")
        );
        assert_eq!(
            resolve_attribution(&run_row("r4", "completed", None, None), active),
            ("local-fast".to_string(), "by_default")
        );
        assert_eq!(
            resolve_attribution(
                &run_row("r5", "completed", None, Some(r#"["complete","--dry-run"]"#)),
                active
            ),
            ("local-fast".to_string(), "by_default")
        );
    }

    #[test]
    fn profile_to_model_resolves_profile_model_native_provider_and_unknown() {
        let config = model_test_config();
        assert_eq!(
            profile_to_model("opencode", &config),
            "opencode-go/hy4-flash"
        );
        assert_eq!(profile_to_model("local-native", &config), "qwen4");
        assert_eq!(profile_to_model("native:parmenide", &config), "qwen4");
        assert_eq!(profile_to_model("agy", &config), "unknown (agy)");
        assert_eq!(
            profile_to_model("native:missing", &config),
            "unknown (native:missing)"
        );

        let resolved = ResolvedConfig {
            global: config,
            project: Default::default(),
            active_workflow_name: None,
            active_workflow: None,
            active_profile_name: "local-native".into(),
            active_profile: Default::default(),
            project_name: "test".into(),
        };
        assert_eq!(profile_to_model("local-native", &resolved), "qwen4");
    }

    #[test]
    fn model_report_weighted_math_clamping_and_totals_parity() {
        let config = model_test_config();
        let snapshot = StatsSnapshot {
            runs: vec![
                run_row("r1", "completed", Some("opencode"), None),
                run_row("r2", "failed", None, Some(r#"["--profile","opencode"]"#)),
                run_row("r3", "stalled", Some("local-native"), None),
                run_row(
                    "r4",
                    "cancelled",
                    None,
                    Some(r#"{"profile":"native:parmenide"}"#),
                ),
                run_row("r5", "weird-status", None, None),
            ],
            phases: vec![
                usage_phase("r1", "completed", 100, 20, 200, 50, 100, 1000),
                usage_phase("r1", "completed", 100, 892, 0, 0, 0, 0),
                usage_phase("r2", "failed", 50, 10, 500, 100, 30, 500),
                usage_phase("r2", "completed", 100, 0, 200, 0, 600, 500),
                usage_phase("r3", "completed", 300, 300, 600, 0, 200, 2000),
                usage_phase("r5", "running", 1000, 0, 0, 0, 0, 0),
            ],
        };
        let report = build_model_report(
            &snapshot,
            &config,
            "local-native",
            30,
            "2026-12-26T00:00:00Z".into(),
        );
        assert_eq!(report.schema_version, 2);
        assert_eq!(report.days, 30);
        assert_eq!(report.generated_at, "2026-12-26T00:00:00Z");
        assert_eq!(
            report
                .models
                .iter()
                .map(|m| m.model.as_str())
                .collect::<Vec<_>>(),
            vec!["qwen4", "opencode-go/hy4-flash"]
        );
        assert_eq!(report.total.jobs, 5);
        assert_eq!(report.total.completed, 1);
        assert_eq!(report.total.failed, 1);
        assert_eq!(report.total.stalled, 1);
        assert_eq!(report.total.cancelled, 1);
        assert_eq!(report.total.running, 1);
        assert!((report.total.success_rate - 0.2).abs() < 1e-9);

        let qwen = &report.models[0];
        assert_eq!(qwen.jobs, 3);
        assert!((qwen.jobs_pct - 0.6).abs() < 1e-9);
        assert_eq!((qwen.stalled, qwen.cancelled, qwen.running), (1, 1, 1));
        assert!((qwen.success_rate - 0.0).abs() < 1e-9);
        assert!((qwen.failure_rate - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(qwen.attribution.by_phase, 1);
        assert_eq!(qwen.attribution.by_queue, 1);
        assert_eq!(qwen.attribution.by_default, 1);
        assert_eq!(qwen.usage.prompt_tokens, 1300);
        assert_eq!(qwen.usage.cached_tokens, 300);
        assert_eq!(qwen.usage.uncached_prompt_tokens, 1000);
        assert!((qwen.usage.cache_hit_ratio - 300.0 / 1300.0).abs() < 1e-9);
        assert_eq!(qwen.usage.completion_tokens, 600);
        assert_eq!(qwen.usage.reasoning_tokens, 0);
        assert_eq!(qwen.usage.total_tokens, 1900);
        approx(qwen.usage.output_tps, 600_000.0 / 1800.0);
        approx(qwen.usage.total_tps, 900_000.0 / 2000.0);
        assert!((qwen.usage.avg_ttft_ms - 200.0).abs() < 1e-9);

        let opencode = &report.models[1];
        assert_eq!(opencode.jobs, 2);
        assert!((opencode.jobs_pct - 0.4).abs() < 1e-9);
        assert_eq!((opencode.completed, opencode.failed), (1, 1));
        assert!((opencode.success_rate - 0.5).abs() < 1e-9);
        assert!((opencode.failure_rate - 0.5).abs() < 1e-9);
        assert_eq!(opencode.attribution.by_phase, 1);
        assert_eq!(opencode.attribution.by_queue, 1);
        assert_eq!(opencode.attribution.by_default, 0);
        assert_eq!(opencode.usage.prompt_tokens, 350);
        assert_eq!(opencode.usage.cached_tokens, 922);
        assert_eq!(opencode.usage.uncached_prompt_tokens, 0);
        assert_eq!(opencode.usage.cache_hit_ratio, 1.0);
        assert_eq!(opencode.usage.completion_tokens, 900);
        assert_eq!(opencode.usage.reasoning_tokens, 150);
        assert_eq!(opencode.usage.total_tokens, 1400);
        // weighted: (200+50 + 200) * 1000 / ((1000-100) + 500)
        approx(opencode.usage.output_tps, 450_000.0 / 1400.0);
        // weighted: (350 + 300) * 1000 / (1000 + 500)
        approx(opencode.usage.total_tps, 650_000.0 / 1500.0);
        assert!((opencode.usage.avg_ttft_ms - 350.0).abs() < 1e-9);

        // Aggregate weighted throughput, not mean of per-model ratios.
        approx(report.total.usage.output_tps, 1_050_000.0 / 3200.0);
        approx(report.total.usage.total_tps, 1_550_000.0 / 3500.0);
        assert!((report.total.usage.avg_ttft_ms - 300.0).abs() < 1e-9);
        assert_eq!(report.total.usage.prompt_tokens, 1650);
        assert_eq!(report.total.usage.cached_tokens, 1222);
        assert_eq!(report.total.usage.uncached_prompt_tokens, 428);
        assert!((report.total.usage.cache_hit_ratio - 1222.0 / 1650.0).abs() < 1e-9);
        assert_eq!(report.total.usage.total_tokens, 3300);
        assert_eq!(report.total.phases_with_usage, 3);
        assert_eq!(report.total.phase_count, 6);
        assert_eq!(report.coverage.phases_with_usage, 3);
        assert_eq!(report.coverage.phase_count, 6);
        assert!((report.coverage.coverage - 0.5).abs() < 1e-9);
        assert_eq!(
            (
                report.attribution.by_phase,
                report.attribution.by_queue,
                report.attribution.by_default
            ),
            (2, 2, 1)
        );
        assert_eq!(report.attribution.total(), report.total.jobs);

        // Totals parity with the sum of model rows.
        let summed = |f: fn(&StatsModelRow) -> u64| report.models.iter().map(f).sum::<u64>();
        assert_eq!(summed(|r| r.jobs as u64) as usize, report.total.jobs);
        assert_eq!(
            summed(|r| r.completed as u64) as usize,
            report.total.completed
        );
        assert_eq!(summed(|r| r.failed as u64) as usize, report.total.failed);
        assert_eq!(summed(|r| r.stalled as u64) as usize, report.total.stalled);
        assert_eq!(
            summed(|r| r.cancelled as u64) as usize,
            report.total.cancelled
        );
        assert_eq!(summed(|r| r.running as u64) as usize, report.total.running);
        assert_eq!(
            summed(|r| r.usage.prompt_tokens),
            report.total.usage.prompt_tokens
        );
        assert_eq!(
            summed(|r| r.usage.cached_tokens),
            report.total.usage.cached_tokens
        );
        assert!(report.models.iter().all(|r| {
            r.usage.uncached_prompt_tokens
                == r.usage.prompt_tokens.saturating_sub(r.usage.cached_tokens)
        }));
        assert_eq!(
            summed(|r| r.usage.completion_tokens),
            report.total.usage.completion_tokens
        );
        assert_eq!(
            summed(|r| r.usage.reasoning_tokens),
            report.total.usage.reasoning_tokens
        );
        assert_eq!(
            summed(|r| r.usage.total_tokens),
            report.total.usage.total_tokens
        );
        assert!((report.models.iter().map(|r| r.jobs_pct).sum::<f64>() - 1.0).abs() < 1e-9);
        assert!(report
            .models
            .iter()
            .all(|r| r.usage.cache_hit_ratio <= 1.0 && r.usage.cache_hit_ratio >= 0.0));

        let json = render_model_json(&report).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["schema_version"], 2);
        assert_eq!(parsed["days"], 30);
        assert_eq!(parsed["generated_at"], "2026-12-26T00:00:00Z");
        assert_eq!(parsed["total"]["jobs"], 5);
        assert_eq!(parsed["models"][0]["model"], "qwen4");
        assert_eq!(parsed["coverage"]["coverage"], 0.5);
        assert_eq!(parsed["attribution"]["by_default"], 1);
        assert!(!json.contains('\x1b'));
        assert!(!json.contains("goal"));

        let human = render_model_human(&report);
        for column in [
            "MODEL",
            "JOBS",
            "%JOBS",
            "SUCCESS%",
            "FAIL%",
            "OUT TPS",
            "TOT TPS",
            "PROMPT",
            "CACHED",
            "CACHE%",
            "AVG TTFT",
            "TOTAL",
            "qwen4",
            "opencode-go/hy4-flash",
        ] {
            assert!(human.contains(column), "missing column/label: {column}");
        }
    }

    #[test]
    fn model_report_without_usage_has_none_throughput() {
        let config = model_test_config();
        let snapshot = StatsSnapshot {
            runs: vec![run_row("r1", "completed", Some("agy"), None)],
            phases: vec![],
        };
        let report = build_model_report(
            &snapshot,
            &config,
            "local-native",
            7,
            "2026-12-26T00:00:00Z".into(),
        );
        assert_eq!(report.models.len(), 1);
        assert_eq!(report.models[0].model, "unknown (agy)");
        assert_eq!(report.total.usage.output_tps, None);
        assert_eq!(report.total.usage.total_tps, None);
        assert_eq!(report.total.usage.avg_ttft_ms, 0.0);
        assert_eq!(report.coverage.coverage, 0.0);
        assert!(render_model_human(&report).contains(" - "));
    }
}
