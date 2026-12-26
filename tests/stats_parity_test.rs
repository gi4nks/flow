//! Canonical `flow stats` parity fixture for `flowstate /api/stats`.
//!
//! Every number asserted below is the shared contract between `flow stats --json`
//! (`schema_version: 2`) and the flowstate endpoint. Seed data is fixed and
//! isolated in a `TempDir`; no user config or state DB is touched.
//!
//! Config:
//!   providers.parmenide.model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"
//!   profiles.local-fast.runner    = "pi-dev"             (→ parmenide model)
//!   profiles.local-native.runner  = "native:parmenide"   (→ parmenide model)
//!   profiles.opencode.model       = "opencode-go/hy4-flash"
//!   profiles.agy.model            = "gemini-helium-medium"
//!   active profile                = "local-fast"
//!
//! Runs (all 2h old, 6 jobs):
//!   p_qwen_phase     completed  phase_runner="local-fast"; queue --profile local-native → by_phase
//!   p_qwen_queue     failed     phase_runner="";            queue --profile local-native → by_queue
//!   p_qwen_default   stalled    no phases, no queue                                    → by_default
//!   p_oc_done        completed  phase_runner="opencode"                                → by_phase
//!   p_oc_cancel      cancelled  queue string "complete --profile opencode"             → by_queue
//!   p_agy            running    phase_runner="agy"                                     → by_phase
//!
//! Phases (7 total, 3 eligible: status=completed && completion_tokens>0 && llm_total_ms>0):
//!   p_qwen_phase/step   eligible: p=1000 c=1500 o=400 r=100 ttft=200 total=1200 → denom=1000
//!   p_qwen_queue/verify excluded (failed)
//!   p_oc_done/plan      eligible: p=800  c=200  o=500 r=0   ttft=100 total=600  → denom=500
//!   p_oc_done/step      eligible: p=200  c=50   o=300 r=100 ttft=100 total=100  → denom=0
//!   p_oc_done/verify    excluded (completed, completion_tokens=0, llm_total_ms=0)
//!   p_oc_cancel/step    excluded (running)
//!   p_agy/step          excluded (failed)
//!
//! Shared numeric expectations (exact / rational):
//!   coverage: phases_with_usage=3, phase_count=7, coverage=3/7
//!   attribution: by_phase=3, by_queue=2, by_default=1  (sums to total.jobs=6)
//!   total: jobs=6, completed=2, failed=1, stalled=1, cancelled=1, running=1,
//!          success_rate=2/6, failure_rate=2/6,
//!          prompt_tokens=2000, cached_tokens=1750, uncached_prompt_tokens=250,
//!          cache_hit_ratio=1750/2000, completion_tokens=1200, reasoning_tokens=200,
//!          total_tokens=3400, output_tps=1400000/1500, total_tps=3400000/1900,
//!          avg_ttft_ms=400/3
//!   models[0] "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M":
//!          jobs=3, jobs_pct=3/6, completed=1, failed=1, stalled=1,
//!          success_rate=1/3, failure_rate=2/3, attribution=(1,1,1),
//!          prompt_tokens=1000, cached_tokens=1500, uncached_prompt_tokens=0,
//!          cache_hit_ratio=1.0, completion_tokens=400, reasoning_tokens=100,
//!          total_tokens=1500, output_tps=500.0, total_tps=1250.0, avg_ttft_ms=200.0
//!   models[1] "opencode-go/hy4-flash":
//!          jobs=2, jobs_pct=2/6, completed=1, cancelled=1,
//!          success_rate=1/2, failure_rate=0.0, attribution=(1,1,0),
//!          prompt_tokens=1000, cached_tokens=250, uncached_prompt_tokens=750,
//!          cache_hit_ratio=0.25, completion_tokens=800, reasoning_tokens=100,
//!          total_tokens=1900, output_tps=1800.0, total_tps=1900000/700,
//!          avg_ttft_ms=100.0
//!   models[2] "gemini-helium-medium":
//!          jobs=1, jobs_pct=1/6, running=1, success_rate=0.0, failure_rate=0.0,
//!          attribution=(1,0,0), all usage metrics 0 / null tps, avg_ttft_ms=0.0

use std::fs;
use std::process::Command;

use chrono::{Duration, Utc};
use flow::store::SCHEMA_VERSION;
use rusqlite::{params, Connection};
use serde_json::Value;
use tempfile::tempdir;

const PARITY_CONFIG: &str = r#"
[providers.parmenide]
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"

[profiles.local-fast]
runner = "pi-dev"

[profiles.local-native]
runner = "native:parmenide"

[profiles.opencode]
runner = "opencode"
model = "opencode-go/hy4-flash"

[profiles.agy]
runner = "agy"
model = "gemini-helium-medium"
"#;

const PARMENIDE_MODEL: &str = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M";

type PhaseRow<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
);

fn num(value: &Value, key: &str) -> f64 {
    value[key]
        .as_f64()
        .unwrap_or_else(|| panic!("missing f64 {key} in {value}"))
}

fn assert_num(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "{label}: actual={actual}, expected={expected}"
    );
}

fn assert_exact_keys(value: &Value, expected: &[&str], label: &str) {
    let obj = value
        .as_object()
        .unwrap_or_else(|| panic!("{label} must be an object"));
    let mut actual: Vec<&str> = obj.keys().map(String::as_str).collect();
    actual.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(actual, expected, "{label} exact key set");
}

/// Canonical `flow stats --json` v2 / contract `1.0.0` shape shared with
/// flowstate `GET /api/stats`.
fn assert_canonical_shape(report: &Value) {
    assert_exact_keys(
        report,
        &[
            "schema_version",
            "contract_version",
            "days",
            "generated_at",
            "coverage",
            "attribution",
            "total",
            "models",
        ],
        "top level",
    );
    assert_eq!(report["contract_version"], "1.0.0");
    assert!(
        report["coverage"].is_f64(),
        "coverage must be a scalar number: {}",
        report["coverage"]
    );
    let attribution_keys = &["by_phase", "by_queue", "by_default"];
    assert_exact_keys(&report["attribution"], attribution_keys, "attribution");

    let total = &report["total"];
    assert_exact_keys(
        total,
        &[
            "jobs",
            "jobs_pct",
            "completed",
            "failed",
            "stalled",
            "cancelled",
            "running",
            "success_rate",
            "failure_rate",
            "output_tps",
            "total_tps",
            "prompt_tokens",
            "cached_tokens",
            "uncached_prompt_tokens",
            "cache_hit_ratio",
            "completion_tokens",
            "reasoning_tokens",
            "total_tokens",
            "avg_ttft_ms",
            "phases_with_usage",
            "phase_count",
            "attribution",
        ],
        "total",
    );
    assert_num(num(total, "jobs_pct"), 1.0, "total jobs_pct");
    assert_exact_keys(&total["attribution"], attribution_keys, "total.attribution");
    assert_eq!(
        total["attribution"], report["attribution"],
        "total.attribution must equal top-level attribution"
    );
    let total_coverage = total["phases_with_usage"].as_u64().unwrap() as f64
        / total["phase_count"].as_u64().unwrap() as f64;
    assert_num(num(report, "coverage"), total_coverage, "scalar coverage");

    let models = report["models"].as_array().expect("models array");
    for (i, model) in models.iter().enumerate() {
        let label = format!("models[{i}]");
        assert_exact_keys(
            model,
            &[
                "model",
                "jobs",
                "jobs_pct",
                "completed",
                "failed",
                "stalled",
                "cancelled",
                "running",
                "success_rate",
                "failure_rate",
                "output_tps",
                "total_tps",
                "prompt_tokens",
                "cached_tokens",
                "uncached_prompt_tokens",
                "cache_hit_ratio",
                "completion_tokens",
                "reasoning_tokens",
                "total_tokens",
                "avg_ttft_ms",
                "attribution",
                "phases_with_usage",
                "phase_count",
            ],
            &label,
        );
        assert_exact_keys(
            &model["attribution"],
            attribution_keys,
            &format!("{label}.attribution"),
        );
    }
}

struct ExpectedUsage {
    prompt: u64,
    cached: u64,
    uncached: u64,
    cache_hit_ratio: f64,
    completion: u64,
    reasoning: u64,
    total_tokens: u64,
    output_tps: Option<f64>,
    total_tps: Option<f64>,
    avg_ttft_ms: f64,
}

fn assert_usage(row: &Value, e: &ExpectedUsage, label: &str) {
    assert_eq!(row["prompt_tokens"], e.prompt, "{label} prompt_tokens");
    assert_eq!(row["cached_tokens"], e.cached, "{label} cached_tokens");
    assert_eq!(
        row["uncached_prompt_tokens"], e.uncached,
        "{label} uncached_prompt_tokens"
    );
    assert_eq!(
        row["completion_tokens"], e.completion,
        "{label} completion_tokens"
    );
    assert_eq!(
        row["reasoning_tokens"], e.reasoning,
        "{label} reasoning_tokens"
    );
    assert_eq!(row["total_tokens"], e.total_tokens, "{label} total_tokens");
    assert_num(
        num(row, "cache_hit_ratio"),
        e.cache_hit_ratio,
        &format!("{label} cache_hit_ratio"),
    );
    assert_num(
        num(row, "avg_ttft_ms"),
        e.avg_ttft_ms,
        &format!("{label} avg_ttft_ms"),
    );
    match e.output_tps {
        Some(v) => assert_num(num(row, "output_tps"), v, &format!("{label} output_tps")),
        None => assert!(
            row["output_tps"].is_null(),
            "{label} output_tps should be null"
        ),
    }
    match e.total_tps {
        Some(v) => assert_num(num(row, "total_tps"), v, &format!("{label} total_tps")),
        None => assert!(
            row["total_tps"].is_null(),
            "{label} total_tps should be null"
        ),
    }
}

#[test]
fn stats_parity_fixture_matches_canonical_shared_expectations() {
    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let xdg_state = home.join(".local").join("state");
    let xdg_config = home.join(".config");
    let db_dir = xdg_state.join("flow");
    let config_dir = xdg_config.join("flow");
    fs::create_dir_all(&db_dir).expect("mkdir db dir");
    fs::create_dir_all(&config_dir).expect("mkdir config dir");
    fs::write(config_dir.join("config.toml"), PARITY_CONFIG).expect("write config.toml");
    let db_path = db_dir.join("runs.db");

    let conn = Connection::open(&db_path).expect("open parity db");
    conn.execute_batch(include_str!("../src/store/schema.sql"))
        .expect("create v5 schema");
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)
        .expect("set user_version");
    let recent = (Utc::now() - Duration::hours(2))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    for (id, status) in [
        ("p_qwen_phase", "completed"),
        ("p_qwen_queue", "failed"),
        ("p_qwen_default", "stalled"),
        ("p_oc_done", "completed"),
        ("p_oc_cancel", "cancelled"),
        ("p_agy", "running"),
    ] {
        conn.execute(
            "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
             VALUES (?1, 'parity', '/tmp/parity', 'SECRET_PARITY_GOAL', 'plan_and_loop', ?2, ?3, ?3)",
            params![id, status, recent],
        )
        .expect("insert run");
    }
    for (run_id, args_json) in [
        ("p_qwen_phase", r#"["--profile","local-native"]"#),
        ("p_qwen_queue", r#"["--profile","local-native"]"#),
        ("p_oc_cancel", r#""complete --profile opencode""#),
    ] {
        conn.execute(
            "INSERT INTO queue (repo_path, args_json, status, created_at, run_id)
             VALUES ('/tmp/parity', ?1, 'done', ?2, ?3)",
            params![args_json, recent, run_id],
        )
        .expect("insert queue");
    }
    let phases: [PhaseRow<'_>; 7] = [
        (
            "p_qwen_phase",
            "step",
            "local-fast",
            "completed",
            1000,
            1500,
            400,
            100,
            200,
            1200,
        ),
        (
            "p_qwen_queue",
            "verify",
            "",
            "failed",
            500,
            100,
            900,
            50,
            100,
            1000,
        ),
        (
            "p_oc_done",
            "plan",
            "opencode",
            "completed",
            800,
            200,
            500,
            0,
            100,
            600,
        ),
        (
            "p_oc_done",
            "step",
            "opencode",
            "completed",
            200,
            50,
            300,
            100,
            100,
            100,
        ),
        (
            "p_oc_done",
            "verify",
            "opencode",
            "completed",
            100,
            10,
            0,
            0,
            0,
            0,
        ),
        (
            "p_oc_cancel",
            "step",
            "",
            "running",
            700,
            0,
            800,
            0,
            50,
            300,
        ),
        ("p_agy", "step", "agy", "failed", 0, 0, 0, 0, 0, 0),
    ];
    for (run_id, name, runner, status, p, c, o, r, ttft, total_ms) in phases {
        conn.execute(
            "INSERT INTO phases (run_id, name, runner, status, started_at,
                                 prompt_tokens, cached_tokens, completion_tokens,
                                 reasoning_tokens, llm_ttft_ms, llm_total_ms)
             VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00+00:00', ?5, ?6, ?7, ?8, ?9, ?10)",
            params![run_id, name, runner, status, p, c, o, r, ttft, total_ms],
        )
        .expect("insert phase");
    }
    drop(conn);

    let output = Command::new(env!("CARGO_BIN_EXE_flow"))
        .args(["stats", "--json"])
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env_remove("FLOW_CONFIG")
        .env_remove("PI_FLOW_CONFIG")
        .output()
        .expect("run flow stats --json");
    assert!(
        output.status.success(),
        "flow stats failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains('\x1b'), "JSON stdout must be ANSI-free");
    assert!(!stdout.contains("SECRET_PARITY_GOAL"), "JSON leaked goal");
    let report: Value = serde_json::from_str(&stdout).expect("valid JSON stdout");

    assert_canonical_shape(&report);
    assert_eq!(report["schema_version"], 2);
    assert_eq!(report["days"], 30);
    assert_num(num(&report, "coverage"), 3.0 / 7.0, "scalar coverage");
    assert_eq!(report["attribution"]["by_phase"], 3);
    assert_eq!(report["attribution"]["by_queue"], 2);
    assert_eq!(report["attribution"]["by_default"], 1);

    let total = &report["total"];
    assert_eq!(total["jobs"], 6);
    assert_eq!(total["completed"], 2);
    assert_eq!(total["failed"], 1);
    assert_eq!(total["stalled"], 1);
    assert_eq!(total["cancelled"], 1);
    assert_eq!(total["running"], 1);
    assert_num(num(total, "success_rate"), 2.0 / 6.0, "total success_rate");
    assert_num(num(total, "failure_rate"), 2.0 / 6.0, "total failure_rate");
    assert_eq!(total["phases_with_usage"], 3);
    assert_eq!(total["phase_count"], 7);
    assert_num(
        total["phases_with_usage"].as_u64().unwrap() as f64
            / total["phase_count"].as_u64().unwrap() as f64,
        3.0 / 7.0,
        "total coverage",
    );
    assert_usage(
        total,
        &ExpectedUsage {
            prompt: 2000,
            cached: 1750,
            uncached: 250,
            cache_hit_ratio: 1750.0 / 2000.0,
            completion: 1200,
            reasoning: 200,
            total_tokens: 3400,
            output_tps: Some(1_400_000.0 / 1500.0),
            total_tps: Some(3_400_000.0 / 1900.0),
            avg_ttft_ms: 400.0 / 3.0,
        },
        "total",
    );

    let models = report["models"].as_array().expect("models array");
    assert_eq!(models.len(), 3);
    assert_eq!(models[0]["model"], PARMENIDE_MODEL);
    assert_eq!(models[0]["jobs"], 3);
    assert_num(num(&models[0], "jobs_pct"), 3.0 / 6.0, "parmenide jobs_pct");
    assert_eq!(
        (
            models[0]["completed"].as_u64(),
            models[0]["failed"].as_u64(),
            models[0]["stalled"].as_u64()
        ),
        (Some(1), Some(1), Some(1))
    );
    assert_num(
        num(&models[0], "success_rate"),
        1.0 / 3.0,
        "parmenide success_rate",
    );
    assert_num(
        num(&models[0], "failure_rate"),
        2.0 / 3.0,
        "parmenide failure_rate",
    );
    assert_eq!(
        (
            models[0]["attribution"]["by_phase"].as_u64(),
            models[0]["attribution"]["by_queue"].as_u64(),
            models[0]["attribution"]["by_default"].as_u64()
        ),
        (Some(1), Some(1), Some(1))
    );
    assert_usage(
        &models[0],
        &ExpectedUsage {
            prompt: 1000,
            cached: 1500,
            uncached: 0,
            cache_hit_ratio: 1.0,
            completion: 400,
            reasoning: 100,
            total_tokens: 1500,
            output_tps: Some(500.0),
            total_tps: Some(1250.0),
            avg_ttft_ms: 200.0,
        },
        "parmenide",
    );

    assert_eq!(models[1]["model"], "opencode-go/hy4-flash");
    assert_eq!(models[1]["jobs"], 2);
    assert_num(num(&models[1], "jobs_pct"), 2.0 / 6.0, "opencode jobs_pct");
    assert_eq!(
        (
            models[1]["completed"].as_u64(),
            models[1]["cancelled"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_num(
        num(&models[1], "success_rate"),
        0.5,
        "opencode success_rate",
    );
    assert_num(
        num(&models[1], "failure_rate"),
        0.0,
        "opencode failure_rate",
    );
    assert_eq!(
        (
            models[1]["attribution"]["by_phase"].as_u64(),
            models[1]["attribution"]["by_queue"].as_u64(),
            models[1]["attribution"]["by_default"].as_u64()
        ),
        (Some(1), Some(1), Some(0))
    );
    assert_usage(
        &models[1],
        &ExpectedUsage {
            prompt: 1000,
            cached: 250,
            uncached: 750,
            cache_hit_ratio: 0.25,
            completion: 800,
            reasoning: 100,
            total_tokens: 1900,
            output_tps: Some(1800.0),
            total_tps: Some(1_900_000.0 / 700.0),
            avg_ttft_ms: 100.0,
        },
        "opencode",
    );

    assert_eq!(models[2]["model"], "gemini-helium-medium");
    assert_eq!(models[2]["jobs"], 1);
    assert_num(num(&models[2], "jobs_pct"), 1.0 / 6.0, "agy jobs_pct");
    assert_eq!(models[2]["running"], 1);
    assert_num(num(&models[2], "success_rate"), 0.0, "agy success_rate");
    assert_num(num(&models[2], "failure_rate"), 0.0, "agy failure_rate");
    assert_eq!(
        (
            models[2]["attribution"]["by_phase"].as_u64(),
            models[2]["attribution"]["by_queue"].as_u64(),
            models[2]["attribution"]["by_default"].as_u64()
        ),
        (Some(1), Some(0), Some(0))
    );
    assert_usage(
        &models[2],
        &ExpectedUsage {
            prompt: 0,
            cached: 0,
            uncached: 0,
            cache_hit_ratio: 0.0,
            completion: 0,
            reasoning: 0,
            total_tokens: 0,
            output_tps: None,
            total_tps: None,
            avg_ttft_ms: 0.0,
        },
        "agy",
    );

    let phase_coverage = |row: &Value| {
        row["phases_with_usage"].as_u64().unwrap() as f64
            / row["phase_count"].as_u64().unwrap() as f64
    };
    assert_eq!(
        (
            models[0]["phases_with_usage"].as_u64(),
            models[0]["phase_count"].as_u64()
        ),
        (Some(1), Some(2)),
        "parmenide phase counts"
    );
    assert_num(phase_coverage(&models[0]), 1.0 / 2.0, "parmenide coverage");
    assert_eq!(
        (
            models[1]["phases_with_usage"].as_u64(),
            models[1]["phase_count"].as_u64()
        ),
        (Some(2), Some(4)),
        "opencode phase counts"
    );
    assert_num(phase_coverage(&models[1]), 2.0 / 4.0, "opencode coverage");
    assert_eq!(
        (
            models[2]["phases_with_usage"].as_u64(),
            models[2]["phase_count"].as_u64()
        ),
        (Some(0), Some(1)),
        "agy phase counts"
    );
    assert_num(phase_coverage(&models[2]), 0.0 / 1.0, "agy coverage");
}
