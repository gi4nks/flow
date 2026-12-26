use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{Duration, Utc};
use flow::store::SCHEMA_VERSION;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use tempfile::tempdir;

/// Right-edge widths of the 10 right-aligned numeric columns in the human table.
const COLUMN_WIDTHS: [usize; 10] = [6, 7, 9, 7, 8, 8, 10, 10, 8, 9];

const GLOBAL_CONFIG: &str = r#"
[providers.parmenide]
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"

[profiles.local-fast]
runner = "pi-dev"

[profiles.local-native]
runner = "native:parmenide"

[profiles.pi-dev]
runner = "pi-dev"

[profiles.opencode]
runner = "opencode"
model = "opencode-go/hy4-flash"

[profiles.agy]
runner = "agy"
model = "gemini-helium-medium"
"#;

struct StatsEnv {
    _dir: tempfile::TempDir,
    home: PathBuf,
    xdg_state: PathBuf,
    xdg_config: PathBuf,
    db_path: PathBuf,
}

impl StatsEnv {
    fn new() -> Self {
        let dir = tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let xdg_state = home.join(".local").join("state");
        let xdg_config = home.join(".config");
        let db_dir = xdg_state.join("flow");
        fs::create_dir_all(&db_dir).expect("mkdir db dir");
        let config_dir = xdg_config.join("flow");
        fs::create_dir_all(&config_dir).expect("mkdir config dir");
        fs::write(config_dir.join("config.toml"), GLOBAL_CONFIG).expect("write config.toml");
        let db_path = db_dir.join("runs.db");
        seed_v5_db(&db_path);

        Self {
            _dir: dir,
            home,
            xdg_state,
            xdg_config,
            db_path,
        }
    }

    fn flow(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_flow"))
            .args(args)
            .current_dir(self._dir.path())
            .env("HOME", &self.home)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("CLICOLOR_FORCE", "1")
            .env_remove("NO_COLOR")
            .env_remove("FORCE_COLOR")
            .env_remove("FLOW_CONFIG")
            .env_remove("PI_FLOW_CONFIG")
            .output()
            .expect("run flow stats")
    }
}

/// Creates a v5 store via direct rusqlite calls with deterministic runs, queue
/// entries and phase usage. Active profile is `local-fast` (runner `pi-dev`) →
/// `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M`, shared with `local-native`.
///
/// Recent runs (2h old):
///   r_phase_oc     completed  phases.runner=opencode; queue --profile local-native (phase wins)
///   r_queue_qwen   completed  empty phase runner; queue ["--profile","local-native"]
///   r_default_fail failed     no phases, no queue (by_default → parmenide model)
///   r_stalled      stalled    phases.runner=agy → gemini-helium-medium
///   r_cancelled    cancelled  queue string "complete --profile opencode"
///   r_running      running    no phases, no queue (by_default → parmenide model)
/// Stale run (60 days old):
///   stale_run      completed  phases.runner=pi-dev → parmenide model
fn seed_v5_db(db_path: &Path) {
    let conn = Connection::open(db_path).expect("open seed db");
    conn.execute_batch(include_str!("../src/store/schema.sql"))
        .expect("create v5 schema");
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)
        .expect("set user_version");

    let now = Utc::now();
    let recent = (now - Duration::hours(2))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let stale = (now - Duration::days(60))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    // (id, status, created_at, goal, repo_path)
    for (id, status, created_at, goal, repo_path) in [
        (
            "r_phase_oc",
            "completed",
            recent.as_str(),
            "SECRET_GOAL_ALPHA",
            "/private/secret/alpha",
        ),
        (
            "r_queue_qwen",
            "completed",
            recent.as_str(),
            "SECRET_GOAL_BETA",
            "/private/secret/beta",
        ),
        (
            "r_default_fail",
            "failed",
            recent.as_str(),
            "SECRET_GOAL_GAMMA",
            "/private/secret/gamma",
        ),
        (
            "r_stalled",
            "stalled",
            recent.as_str(),
            "SECRET_GOAL_DELTA",
            "/private/secret/delta",
        ),
        (
            "r_cancelled",
            "cancelled",
            recent.as_str(),
            "SECRET_GOAL_EPSILON",
            "/private/secret/epsilon",
        ),
        (
            "r_running",
            "running",
            recent.as_str(),
            "SECRET_GOAL_ZETA",
            "/private/secret/zeta",
        ),
        (
            "stale_run",
            "completed",
            stale.as_str(),
            "SECRET_GOAL_STALE",
            "/private/secret/stale",
        ),
    ] {
        conn.execute(
            "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
             VALUES (?1, 'proj', ?2, ?3, 'plan_and_loop', ?4, ?5, ?5)",
            params![id, repo_path, goal, status, created_at],
        )
        .expect("insert run");
    }

    // (run_id, args_json)
    for (run_id, args_json) in [
        ("r_phase_oc", r#"["--profile","local-native"]"#),
        ("r_queue_qwen", r#"["--profile","local-native"]"#),
        ("r_cancelled", r#""complete --profile opencode""#),
        ("stale_run", r#"["--profile","local-native"]"#),
    ] {
        conn.execute(
            "INSERT INTO queue (repo_path, args_json, status, created_at, run_id)
             VALUES ('/private/secret/queue', ?1, 'done', ?2, ?3)",
            params![args_json, recent, run_id],
        )
        .expect("insert queue");
    }

    // (run_id, name, runner, status, prompt, cached, completion, reasoning, ttft, total_ms)
    let phases = [
        // opencode model, eligible
        (
            "r_phase_oc",
            "plan",
            "opencode",
            "completed",
            1000,
            200,
            400,
            100,
            100,
            1100,
        ),
        (
            "r_phase_oc",
            "step",
            "opencode",
            "completed",
            2000,
            500,
            600,
            0,
            200,
            1200,
        ),
        (
            "r_phase_oc",
            "verify",
            "opencode",
            "completed",
            0,
            0,
            0,
            0,
            0,
            0,
        ),
        // qwen model: empty runner ignored by attribution; over-cache + failed phase
        (
            "r_queue_qwen",
            "step",
            "",
            "completed",
            1000,
            8928,
            300,
            100,
            300,
            1500,
        ),
        (
            "r_queue_qwen",
            "verify",
            "",
            "failed",
            50,
            105,
            400,
            20,
            100,
            500,
        ),
        // unknown model, zero usage
        ("r_stalled", "step", "agy", "failed", 0, 0, 0, 0, 0, 0),
        // opencode model: non-terminal phase excluded from throughput
        (
            "r_cancelled",
            "step",
            "",
            "running",
            100,
            10,
            900,
            50,
            1000,
            100,
        ),
        // stale run with its own model
        (
            "stale_run",
            "step",
            "pi-dev",
            "completed",
            9999,
            999,
            9999,
            999,
            9999,
            9999,
        ),
    ];
    for (run_id, name, runner, status, p, c, o, r, ttft, total) in phases {
        conn.execute(
            "INSERT INTO phases (run_id, name, runner, status, started_at,
                                 prompt_tokens, cached_tokens, completion_tokens,
                                 reasoning_tokens, llm_ttft_ms, llm_total_ms)
             VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00+00:00', ?5, ?6, ?7, ?8, ?9, ?10)",
            params![run_id, name, runner, status, p, c, o, r, ttft, total],
        )
        .expect("insert phase");
    }
}

fn db_hash(path: &Path) -> u64 {
    let bytes = fs::read(path).expect("read db bytes");
    let mut hasher = DefaultHasher::new();
    hasher.write(&bytes);
    hasher.finish()
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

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

fn assert_usage(m: &Value, expected: &ExpectedUsage, label: &str) {
    assert_eq!(
        m["prompt_tokens"], expected.prompt_tokens,
        "{label} prompt_tokens"
    );
    assert_eq!(
        m["cached_tokens"], expected.cached_tokens,
        "{label} cached_tokens"
    );
    assert_eq!(
        m["uncached_prompt_tokens"], expected.uncached_prompt_tokens,
        "{label} uncached_prompt_tokens"
    );
    assert_eq!(
        m["completion_tokens"], expected.completion_tokens,
        "{label} completion_tokens"
    );
    assert_eq!(
        m["reasoning_tokens"], expected.reasoning_tokens,
        "{label} reasoning_tokens"
    );
    assert_eq!(
        m["total_tokens"], expected.total_tokens,
        "{label} total_tokens"
    );
    assert_num(
        num(m, "cache_hit_ratio"),
        expected.cache_hit_ratio,
        &format!("{label} cache_hit_ratio"),
    );
    assert!(
        num(m, "cache_hit_ratio") <= 1.0,
        "{label} cache_hit_ratio > 1"
    );
    assert_num(
        num(m, "avg_ttft_ms"),
        expected.avg_ttft_ms,
        &format!("{label} avg_ttft_ms"),
    );
    match expected.output_tps {
        Some(v) => assert_num(num(m, "output_tps"), v, &format!("{label} output_tps")),
        None => assert!(
            m["output_tps"].is_null(),
            "{label} output_tps should be null"
        ),
    }
    match expected.total_tps {
        Some(v) => assert_num(num(m, "total_tps"), v, &format!("{label} total_tps")),
        None => assert!(m["total_tps"].is_null(), "{label} total_tps should be null"),
    }
}

struct ExpectedUsage {
    prompt_tokens: u64,
    cached_tokens: u64,
    uncached_prompt_tokens: u64,
    cache_hit_ratio: f64,
    completion_tokens: u64,
    reasoning_tokens: u64,
    total_tokens: u64,
    output_tps: Option<f64>,
    total_tps: Option<f64>,
    avg_ttft_ms: f64,
}

struct ExpectedModel {
    model: &'static str,
    jobs: u64,
    completed: u64,
    failed: u64,
    stalled: u64,
    cancelled: u64,
    running: u64,
    success_rate: f64,
    failure_rate: f64,
    attribution: (u64, u64, u64),
    phases_with_usage: u64,
    phase_count: u64,
    usage: ExpectedUsage,
}

fn expected_recent_models() -> Vec<ExpectedModel> {
    vec![
        ExpectedModel {
            model: "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M",
            jobs: 3,
            completed: 1,
            failed: 1,
            stalled: 0,
            cancelled: 0,
            running: 1,
            success_rate: 1.0 / 3.0,
            failure_rate: 1.0 / 3.0,
            attribution: (0, 1, 2),
            phases_with_usage: 1,
            phase_count: 2,
            usage: ExpectedUsage {
                prompt_tokens: 1000,
                cached_tokens: 8928,
                uncached_prompt_tokens: 0,
                cache_hit_ratio: 1.0,
                completion_tokens: 300,
                reasoning_tokens: 100,
                total_tokens: 1400,
                output_tps: Some(400_000.0 / 1200.0),
                total_tps: Some(1_400_000.0 / 1500.0),
                avg_ttft_ms: 300.0,
            },
        },
        ExpectedModel {
            model: "opencode-go/hy4-flash",
            jobs: 2,
            completed: 1,
            failed: 0,
            stalled: 0,
            cancelled: 1,
            running: 0,
            success_rate: 0.5,
            failure_rate: 0.0,
            attribution: (1, 1, 0),
            phases_with_usage: 2,
            phase_count: 4,
            usage: ExpectedUsage {
                prompt_tokens: 3000,
                cached_tokens: 700,
                uncached_prompt_tokens: 2300,
                cache_hit_ratio: 700.0 / 3000.0,
                completion_tokens: 1000,
                reasoning_tokens: 100,
                total_tokens: 4100,
                output_tps: Some(550.0),
                total_tps: Some(4_100_000.0 / 2300.0),
                avg_ttft_ms: 150.0,
            },
        },
        ExpectedModel {
            model: "gemini-helium-medium",
            jobs: 1,
            completed: 0,
            failed: 0,
            stalled: 1,
            cancelled: 0,
            running: 0,
            success_rate: 0.0,
            failure_rate: 1.0,
            attribution: (1, 0, 0),
            phases_with_usage: 0,
            phase_count: 1,
            usage: ExpectedUsage {
                prompt_tokens: 0,
                cached_tokens: 0,
                uncached_prompt_tokens: 0,
                cache_hit_ratio: 0.0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                total_tokens: 0,
                output_tps: None,
                total_tps: None,
                avg_ttft_ms: 0.0,
            },
        },
    ]
}

fn parse_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "flow stats failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains('\x1b'), "JSON stdout must be ANSI-free");
    serde_json::from_str(&stdout).expect("valid JSON stdout")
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

fn assert_recent_report(report: &Value, days: i64) {
    assert_canonical_shape(report);
    assert_eq!(report["schema_version"], 2);
    assert_eq!(report["days"], days);
    assert!(
        chrono::DateTime::parse_from_rfc3339(report["generated_at"].as_str().unwrap()).is_ok(),
        "generated_at must be RFC3339"
    );
    assert!(report["rows"].is_null() && report["by_mode"].is_null());

    let stdout = report.to_string();
    for secret in [
        "SECRET_GOAL_ALPHA",
        "SECRET_GOAL_BETA",
        "SECRET_GOAL_GAMMA",
        "SECRET_GOAL_DELTA",
        "SECRET_GOAL_EPSILON",
        "SECRET_GOAL_ZETA",
        "SECRET_GOAL_STALE",
        "/private/secret",
        "goal",
    ] {
        assert!(!stdout.contains(secret), "JSON output leaked '{secret}'");
    }

    let models = report["models"].as_array().expect("models array");
    let expected = expected_recent_models();
    assert_eq!(models.len(), expected.len());
    for (row, e) in models.iter().zip(&expected) {
        let label = format!("model {}", e.model);
        assert_eq!(row["model"], e.model);
        assert_eq!(row["jobs"], e.jobs, "{label} jobs");
        assert_num(
            num(row, "jobs_pct"),
            e.jobs as f64 / 6.0,
            &format!("{label} jobs_pct"),
        );
        assert_eq!(row["completed"], e.completed, "{label} completed");
        assert_eq!(row["failed"], e.failed, "{label} failed");
        assert_eq!(row["stalled"], e.stalled, "{label} stalled");
        assert_eq!(row["cancelled"], e.cancelled, "{label} cancelled");
        assert_eq!(row["running"], e.running, "{label} running");
        assert_num(
            num(row, "success_rate"),
            e.success_rate,
            &format!("{label} success_rate"),
        );
        assert_num(
            num(row, "failure_rate"),
            e.failure_rate,
            &format!("{label} failure_rate"),
        );
        assert_eq!(
            row["attribution"]["by_phase"], e.attribution.0,
            "{label} by_phase"
        );
        assert_eq!(
            row["attribution"]["by_queue"], e.attribution.1,
            "{label} by_queue"
        );
        assert_eq!(
            row["attribution"]["by_default"], e.attribution.2,
            "{label} by_default"
        );
        assert_eq!(
            row["phases_with_usage"], e.phases_with_usage,
            "{label} phases_with_usage"
        );
        assert_eq!(row["phase_count"], e.phase_count, "{label} phase_count");
        assert_usage(row, &e.usage, &label);
    }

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
    assert_usage(
        total,
        &ExpectedUsage {
            prompt_tokens: 4000,
            cached_tokens: 9628,
            uncached_prompt_tokens: 0,
            cache_hit_ratio: 1.0,
            completion_tokens: 1300,
            reasoning_tokens: 200,
            total_tokens: 5500,
            output_tps: Some(1_500_000.0 / 3200.0),
            total_tps: Some(5_500_000.0 / 3800.0),
            avg_ttft_ms: 200.0,
        },
        "total",
    );
    assert_num(num(report, "coverage"), 3.0 / 7.0, "scalar coverage");
    assert_num(
        total["phases_with_usage"].as_u64().unwrap() as f64
            / total["phase_count"].as_u64().unwrap() as f64,
        3.0 / 7.0,
        "total coverage",
    );
    assert_eq!(report["attribution"]["by_phase"], 2);
    assert_eq!(report["attribution"]["by_queue"], 2);
    assert_eq!(report["attribution"]["by_default"], 2);
    assert_eq!(
        report["attribution"]["by_phase"].as_u64().unwrap()
            + report["attribution"]["by_queue"].as_u64().unwrap()
            + report["attribution"]["by_default"].as_u64().unwrap(),
        6
    );

    // Totals parity with the sum of model rows.
    let sum = |field: &str| {
        models
            .iter()
            .map(|m| m[field].as_u64().unwrap())
            .sum::<u64>()
    };
    for field in [
        "jobs",
        "completed",
        "failed",
        "stalled",
        "cancelled",
        "running",
    ] {
        assert_eq!(
            sum(field),
            total[field].as_u64().unwrap(),
            "parity: {field}"
        );
    }
    for field in [
        "prompt_tokens",
        "cached_tokens",
        "completion_tokens",
        "reasoning_tokens",
        "total_tokens",
    ] {
        assert_eq!(
            sum(field),
            total[field].as_u64().unwrap(),
            "parity: {field}"
        );
    }
    assert_eq!(
        total["uncached_prompt_tokens"].as_u64().unwrap(),
        total["prompt_tokens"]
            .as_u64()
            .unwrap()
            .saturating_sub(total["cached_tokens"].as_u64().unwrap()),
        "total uncached_prompt_tokens formula"
    );
    for row in models {
        assert_eq!(
            row["uncached_prompt_tokens"].as_u64().unwrap(),
            row["prompt_tokens"]
                .as_u64()
                .unwrap()
                .saturating_sub(row["cached_tokens"].as_u64().unwrap()),
            "row uncached_prompt_tokens formula"
        );
    }
    assert_num(
        models.iter().map(|m| num(m, "jobs_pct")).sum::<f64>(),
        1.0,
        "parity: jobs_pct",
    );
}

/// Returns the right-edge column offsets of the 10 right-aligned numeric columns.
fn numeric_column_ends(line: &str) -> Vec<usize> {
    let block_width: usize = COLUMN_WIDTHS.iter().sum::<usize>() + COLUMN_WIDTHS.len();
    assert!(line.len() >= block_width, "line too short: {line}");
    let mut offset = line.len() - block_width;
    let mut ends = Vec::new();
    for width in COLUMN_WIDTHS {
        offset += 1 + width; // separator + right-aligned field
        assert!(
            !line[offset - width..offset].trim().is_empty(),
            "empty numeric cell in {line}"
        );
        ends.push(offset);
    }
    ends
}

fn assert_aligned_table(stdout: &str) {
    let plain = strip_ansi(stdout);
    let lines: Vec<&str> = plain.lines().collect();
    assert_eq!(
        lines.iter().filter(|l| l.contains("MODEL")).count(),
        1,
        "expected exactly one aligned model table"
    );
    let header_idx = lines
        .iter()
        .position(|l| l.contains("MODEL"))
        .expect("header");
    let header = lines[header_idx];
    for column in [
        "MODEL", "JOBS", "%JOBS", "SUCCESS%", "FAIL%", "OUT TPS", "TOT TPS", "PROMPT", "CACHED",
        "CACHE%", "AVG TTFT",
    ] {
        assert!(header.contains(column), "missing header column '{column}'");
    }
    let header_ends = numeric_column_ends(header);
    assert_eq!(header_ends.len(), 10, "expected 10 numeric columns");

    // 3 model rows + TOTAL row.
    let data_lines = &lines[header_idx + 1..];
    assert_eq!(data_lines.len(), 4, "expected 3 models + TOTAL row");
    for line in data_lines {
        assert_eq!(
            numeric_column_ends(line),
            header_ends,
            "row is not aligned with table header: {line}"
        );
    }
    assert!(data_lines.last().unwrap().trim_start().starts_with("TOTAL"));

    // CACHE% (index 8) must stay <= 100.0% for mixed provider cache semantics.
    for line in data_lines {
        let ends = numeric_column_ends(line);
        let cell = line[ends[8] - COLUMN_WIDTHS[8]..ends[8]].trim();
        let pct = cell
            .strip_suffix('%')
            .unwrap_or_else(|| panic!("missing % in CACHE cell '{cell}'"));
        let value = pct
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("invalid CACHE cell '{cell}'"));
        assert!(value <= 100.0, "CACHE exceeded 100.0%: {cell}");
    }
}

#[test]
fn stats_json_reports_exact_model_metrics_and_is_read_only() {
    let env = StatsEnv::new();
    let before_bytes = fs::read(&env.db_path).expect("db bytes before");
    let before_hash = db_hash(&env.db_path);

    let default_json = parse_json(&env.flow(&["stats", "--json"]));
    assert_recent_report(&default_json, 30);

    let seven_days = parse_json(&env.flow(&["stats", "--days", "7", "--json"]));
    assert_recent_report(&seven_days, 7);

    assert_eq!(
        fs::read(&env.db_path).expect("db bytes after"),
        before_bytes,
        "runs.db bytes must be unchanged"
    );
    assert_eq!(db_hash(&env.db_path), before_hash);

    let ro = Connection::open_with_flags(&env.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("read-only open");
    let version: i32 = ro
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(version, 6);
    let side_effects: Vec<String> = fs::read_dir(env.db_path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("-wal") || name.contains("-shm") || name.contains("-journal"))
        .collect();
    assert!(
        side_effects.is_empty(),
        "read-only stats must not create journal files: {side_effects:?}"
    );
}

#[test]
fn stats_days_filter_includes_stale_runs_only_in_wider_window() {
    let env = StatsEnv::new();
    let before_hash = db_hash(&env.db_path);

    let narrow = parse_json(&env.flow(&["stats", "--days", "30", "--json"]));
    assert_recent_report(&narrow, 30);
    assert_eq!(narrow["models"][0]["jobs"], 3);

    let wide = parse_json(&env.flow(&["stats", "--days", "90", "--json"]));
    assert_canonical_shape(&wide);
    assert_eq!(wide["schema_version"], 2);
    assert_eq!(wide["days"], 90);
    assert_eq!(wide["total"]["jobs"], 7);
    assert_eq!(wide["total"]["completed"], 3);
    assert_num(
        num(&wide["total"], "success_rate"),
        3.0 / 7.0,
        "wide success_rate",
    );
    assert_num(
        num(&wide["total"], "failure_rate"),
        2.0 / 7.0,
        "wide failure_rate",
    );
    assert_eq!(wide["total"]["phase_count"], 8);
    assert_eq!(wide["total"]["phases_with_usage"], 4);
    assert_eq!(wide["total"]["total_tokens"], 26497);
    assert_usage(
        &wide["total"],
        &ExpectedUsage {
            prompt_tokens: 13999,
            cached_tokens: 10627,
            uncached_prompt_tokens: 3372,
            cache_hit_ratio: 10627.0 / 13999.0,
            completion_tokens: 11299,
            reasoning_tokens: 1199,
            total_tokens: 26497,
            // stale_run has max(9999-9999, 0) == 0 output denominator;
            // aggregate sum(denom) stays 3200, so no fallback at total level.
            output_tps: Some(12_498_000.0 / 3200.0),
            total_tps: Some(26_497_000.0 / 13799.0),
            avg_ttft_ms: 10599.0 / 4.0,
        },
        "wide total",
    );
    assert_num(num(&wide, "coverage"), 0.5, "wide scalar coverage");
    assert_num(
        wide["total"]["phases_with_usage"].as_u64().unwrap() as f64
            / wide["total"]["phase_count"].as_u64().unwrap() as f64,
        4.0 / 8.0,
        "wide total coverage",
    );
    assert_eq!(wide["attribution"]["by_phase"], 3);
    let wide_models = wide["models"].as_array().expect("wide models array");
    for (model, phases_with_usage, phase_count) in [
        ("unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M", 2, 3),
        ("opencode-go/hy4-flash", 2, 4),
        ("gemini-helium-medium", 0, 1),
    ] {
        let row = wide_models
            .iter()
            .find(|m| m["model"] == model)
            .unwrap_or_else(|| panic!("missing wide model {model}"));
        assert_eq!(
            row["phases_with_usage"], phases_with_usage,
            "wide {model} phases_with_usage"
        );
        assert_eq!(row["phase_count"], phase_count, "wide {model} phase_count");
    }
    assert_eq!(
        wide_models
            .iter()
            .map(|m| m["phase_count"].as_u64().unwrap())
            .sum::<u64>(),
        8,
        "wide model phase_count parity"
    );
    assert_eq!(wide["attribution"]["by_queue"], 2);
    assert_eq!(wide["attribution"]["by_default"], 2);

    // The stale `pi-dev` run and `local-fast`/`local-native` runs all resolve to
    // the same parmenide provider model, so their jobs aggregate in 90 days.
    let stale = wide["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model"] == "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M")
        .expect("parmenide model present in 90-day window");
    assert_eq!(stale["jobs"], 4);
    assert_num(num(stale, "jobs_pct"), 4.0 / 7.0, "wide parmenide jobs_pct");
    assert_eq!(stale["completed"], 2);
    assert_eq!(stale["failed"], 1);
    assert_eq!(stale["stalled"], 0);
    assert_eq!(stale["running"], 1);
    assert_num(
        num(stale, "success_rate"),
        0.5,
        "wide parmenide success_rate",
    );
    assert_num(
        num(stale, "failure_rate"),
        0.25,
        "wide parmenide failure_rate",
    );
    assert_eq!(stale["attribution"]["by_phase"], 1);
    assert_eq!(stale["attribution"]["by_queue"], 1);
    assert_eq!(stale["attribution"]["by_default"], 2);
    assert_usage(
        stale,
        &ExpectedUsage {
            prompt_tokens: 10999,
            cached_tokens: 9927,
            uncached_prompt_tokens: 1072,
            cache_hit_ratio: 9927.0 / 10999.0,
            completion_tokens: 10299,
            reasoning_tokens: 1099,
            total_tokens: 22397,
            output_tps: Some(11_398_000.0 / 1200.0),
            total_tps: Some(22_397_000.0 / 11499.0),
            avg_ttft_ms: 10299.0 / 2.0,
        },
        "wide parmenide model",
    );
    assert!(!wide.to_string().contains("SECRET_GOAL_STALE"));

    assert_eq!(db_hash(&env.db_path), before_hash);
}

#[test]
fn stats_human_table_is_aligned_and_prints_schema_banner_on_stderr() {
    let env = StatsEnv::new();
    let before_hash = db_hash(&env.db_path);

    let json_out = env.flow(&["stats", "--json"]);
    assert!(
        json_out.status.success(),
        "json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&json_out.stderr).contains("schema_version"),
        "JSON mode must not print the human banner"
    );

    let human = env.flow(&["stats"]);
    assert!(
        human.status.success(),
        "human failed: {}",
        String::from_utf8_lossy(&human.stderr)
    );

    let stdout = String::from_utf8_lossy(&human.stdout);
    let stderr = String::from_utf8_lossy(&human.stderr);
    let plain_stderr = strip_ansi(&stderr);
    assert!(
        plain_stderr.contains("flow stats")
            && plain_stderr.contains("schema_version 2")
            && plain_stderr.contains("last 30 days"),
        "missing schema_version banner on stderr: {plain_stderr}"
    );
    assert!(
        stderr.contains('\x1b'),
        "CLICOLOR_FORCE=1 should color the stderr banner"
    );

    let plain_stdout = strip_ansi(&stdout);
    for expected in [
        "By model",
        "MODEL",
        "TOTAL",
        "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M",
        "opencode-go/hy4-flash",
        "gemini-helium-medium",
        "550.0",
        "23.3%",
        "33.3%",
        " - ",
    ] {
        assert!(
            plain_stdout.contains(expected),
            "human output missing '{expected}':\n{plain_stdout}"
        );
    }
    for line in plain_stdout.lines() {
        assert!(
            !matches!(line.trim(), "By phase / runner" | "By mode"),
            "human output still contains legacy table heading: {line}"
        );
    }
    for obsolete in ["plan / parmenide", "step / pi-dev"] {
        assert!(
            !plain_stdout.contains(obsolete),
            "human output still contains legacy grouping '{obsolete}':\n{plain_stdout}"
        );
    }
    for secret in [
        "SECRET_GOAL_ALPHA",
        "SECRET_GOAL_BETA",
        "SECRET_GOAL_GAMMA",
        "SECRET_GOAL_DELTA",
        "SECRET_GOAL_EPSILON",
        "SECRET_GOAL_ZETA",
        "/private/secret",
    ] {
        assert!(
            !plain_stdout.contains(secret),
            "human output leaked '{secret}'"
        );
    }

    assert_aligned_table(&stdout);
    assert_eq!(db_hash(&env.db_path), before_hash, "runs.db hash changed");
}

#[test]
fn stats_json_is_ansi_free_and_clamps_over_cache_ratio() {
    let env = StatsEnv::new();
    let output = env.flow(&["stats", "--days", "30", "--json"]);
    assert!(
        output.status.success(),
        "json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains('\x1b'),
        "JSON stdout must be ANSI-free under CLICOLOR_FORCE=1"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("schema_version"));

    let report: Value = serde_json::from_str(&stdout).expect("valid JSON stdout");
    assert_eq!(report["schema_version"], 2);
    // The parmenide model has cached (8928) > prompt (1000) from
    // Anthropic-style cache tokens on its only eligible phase.
    let qwen = report["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model"] == "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M")
        .expect("parmenide model row");
    assert_eq!(qwen["cached_tokens"], 8928);
    assert_eq!(qwen["prompt_tokens"], 1000);
    assert_eq!(qwen["uncached_prompt_tokens"], 0);
    assert_eq!(num(qwen, "cache_hit_ratio"), 1.0);
    assert!(report["models"]
        .as_array()
        .unwrap()
        .iter()
        .chain(std::iter::once(&report["total"]))
        .all(|m| num(m, "cache_hit_ratio") <= 1.0));
}
