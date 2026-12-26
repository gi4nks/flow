use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{expand_tilde, load_resolved_config};
use crate::error::FlowError;
use crate::store::{read_stats_phases_since, StatsPhaseRow};
use crate::ui::color;

use super::json_output::print_json;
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
    let phases = read_stats_phases_since(&db_path, days)?;
    let report = build_report(&phases, days, Utc::now().to_rfc3339());
    if json {
        return print_json(&report);
    }
    eprintln!(
        "{}",
        color::banner(&format!(
            "⚡ flow stats · schema_version {} · last {days} days",
            report.schema_version
        ))
    );
    for line in render_human(&report).lines() {
        write_stdout_line(line)?;
    }
    Ok(())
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
}
