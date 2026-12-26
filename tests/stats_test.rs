use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{Duration, Utc};
use flow::store::SCHEMA_VERSION;
use rusqlite::{params, Connection};
use serde_json::Value;
use tempfile::tempdir;

const COLUMN_WIDTHS: [usize; 9] = [9, 9, 9, 9, 9, 7, 8, 9, 9];

struct StatsEnv {
    _dir: tempfile::TempDir,
    home: PathBuf,
    xdg_state: PathBuf,
    xdg_config: PathBuf,
    db_path: PathBuf,
}

impl StatsEnv {
    fn new() -> Self {
        Self::from_seed(seed_v5_db)
    }

    fn with_over_cache() -> Self {
        Self::from_seed(seed_over_cache_db)
    }

    fn from_seed(seed: impl FnOnce(&Path)) -> Self {
        let dir = tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let xdg_state = home.join(".local").join("state");
        let xdg_config = home.join(".config");
        let db_dir = xdg_state.join("flow");
        fs::create_dir_all(&db_dir).expect("mkdir db dir");
        fs::create_dir_all(&xdg_config).expect("mkdir config dir");
        let db_path = db_dir.join("runs.db");
        seed(&db_path);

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

/// Creates a v5 store via direct rusqlite calls and seeds known runs/phases.
///
/// Recent phases:
///   P1 plan/parmenide  (1000, 200, 400, 100) ttft=100 total=1100 completed
///   P2 step/pi-dev     (2000, 500, 600,   0) ttft=200 total=1200 completed
///   E1 step/agy        (   0,   0,   0,   0) ttft=0   total=0    completed (zero usage)
///   P3 step/pi-dev     (1000, 100, 300, 100) ttft=300 total=1500 completed
///   P4 verify/parmenide( 500,   0, 200,   0) ttft=400 total=900  completed
///   E2 step/pi-dev     ( 100,  10, 900,  50) ttft=1000 total=100 running (non-terminal)
///   E3 verify/pi-dev   (  50,   5, 400,  20) ttft=100 total=500  failed (non-terminal)
/// Stale (60 days old):
///   S1 step/pi-dev     (9999, 999, 9999, 999) ttft=9999 total=9999 completed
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

    for (id, mode, created_at, goal, repo_path) in [
        (
            "recent_a",
            "plan_and_loop",
            recent.as_str(),
            "SECRET_GOAL_ALPHA",
            "/private/secret/alpha",
        ),
        (
            "recent_b",
            "loop",
            recent.as_str(),
            "SECRET_GOAL_BETA",
            "/private/secret/beta",
        ),
        (
            "stale_run",
            "stale_mode",
            stale.as_str(),
            "SECRET_GOAL_STALE",
            "/private/secret/stale",
        ),
    ] {
        conn.execute(
            "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
             VALUES (?1, 'proj', ?2, ?3, ?4, 'completed', ?5, ?5)",
            params![id, repo_path, goal, mode, created_at],
        )
        .expect("insert run");
    }

    // (run_id, name, runner, status, prompt, cached, completion, reasoning, ttft, total_ms)
    let phases = [
        (
            "recent_a",
            "plan",
            "parmenide",
            "completed",
            1000,
            200,
            400,
            100,
            100,
            1100,
        ),
        (
            "recent_a",
            "step",
            "pi-dev",
            "completed",
            2000,
            500,
            600,
            0,
            200,
            1200,
        ),
        ("recent_a", "step", "agy", "completed", 0, 0, 0, 0, 0, 0),
        (
            "recent_b",
            "step",
            "pi-dev",
            "completed",
            1000,
            100,
            300,
            100,
            300,
            1500,
        ),
        (
            "recent_b",
            "verify",
            "parmenide",
            "completed",
            500,
            0,
            200,
            0,
            400,
            900,
        ),
        (
            "recent_b", "step", "pi-dev", "running", 100, 10, 900, 50, 1000, 100,
        ),
        (
            "recent_b", "verify", "pi-dev", "failed", 50, 5, 400, 20, 100, 500,
        ),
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

/// Creates a v5 store with deterministic recent phases covering both cache-token
/// semantics:
///   Over-cache (Anthropic/Gemini-style, cached reported outside prompt):
///     step/pi-dev  (1000, 8928, 400, 100) ttft=100 total=1100 completed
///   Normal subset (OpenAI-style, cached is part of prompt):
///     plan/parmenide (2000, 500, 600, 0) ttft=200 total=1200 completed
fn seed_over_cache_db(db_path: &Path) {
    let conn = Connection::open(db_path).expect("open over-cache seed db");
    conn.execute_batch(include_str!("../src/store/schema.sql"))
        .expect("create v5 schema");
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)
        .expect("set user_version");

    let recent = (Utc::now() - Duration::hours(2))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    for (id, mode) in [
        ("over_cache_run", "mixed_provider"),
        ("subset_run", "openai_style"),
    ] {
        conn.execute(
            "INSERT INTO runs (id, project, repo_path, goal, mode, status, created_at, updated_at)
             VALUES (?1, 'proj', '/private/secret/over-cache', 'SECRET_GOAL_OVER_CACHE',
                     ?2, 'completed', ?3, ?3)",
            params![id, mode, recent],
        )
        .expect("insert run");
    }

    // (run_id, name, runner, status, prompt, cached, completion, reasoning, ttft, total_ms)
    for (run_id, name, runner, prompt, cached, completion, reasoning, ttft, total) in [
        (
            "over_cache_run",
            "step",
            "pi-dev",
            1000,
            8928,
            400,
            100,
            100,
            1100,
        ),
        (
            "subset_run",
            "plan",
            "parmenide",
            2000,
            500,
            600,
            0,
            200,
            1200,
        ),
    ] {
        conn.execute(
            "INSERT INTO phases (run_id, name, runner, status, started_at,
                                 prompt_tokens, cached_tokens, completion_tokens,
                                 reasoning_tokens, llm_ttft_ms, llm_total_ms)
             VALUES (?1, ?2, ?3, 'completed', '2026-01-01T00:00:00+00:00',
                     ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run_id,
                name,
                runner,
                prompt,
                cached,
                completion,
                reasoning,
                ttft,
                total
            ],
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

fn assert_metrics(m: &Value, expected: &ExpectedMetrics, label: &str) {
    assert_eq!(
        m["phase_count"], expected.phase_count,
        "{label} phase_count"
    );
    assert_eq!(
        m["phases_with_usage"], expected.phases_with_usage,
        "{label} phases_with_usage"
    );
    assert_eq!(
        m["total_tokens"], expected.total_tokens,
        "{label} total_tokens"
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
    assert_num(
        num(m, "avg_ttft_ms"),
        expected.avg_ttft_ms,
        &format!("{label} avg_ttft_ms"),
    );
    assert_num(
        num(m, "p50_ttft_ms"),
        expected.p50_ttft_ms,
        &format!("{label} p50_ttft_ms"),
    );
    assert_num(
        num(m, "p95_ttft_ms"),
        expected.p95_ttft_ms,
        &format!("{label} p95_ttft_ms"),
    );
    assert_num(
        num(m, "cached_ratio"),
        expected.cached_ratio,
        &format!("{label} cached_ratio"),
    );
    assert_num(
        num(m, "success_rate"),
        expected.success_rate,
        &format!("{label} success_rate"),
    );
    assert_num(
        num(m, "coverage"),
        expected.coverage,
        &format!("{label} coverage"),
    );
}

struct ExpectedMetrics {
    phase_count: u64,
    phases_with_usage: u64,
    total_tokens: u64,
    output_tps: Option<f64>,
    total_tps: Option<f64>,
    avg_ttft_ms: f64,
    p50_ttft_ms: f64,
    p95_ttft_ms: f64,
    cached_ratio: f64,
    success_rate: f64,
    coverage: f64,
}

fn expected_recent_total() -> ExpectedMetrics {
    ExpectedMetrics {
        phase_count: 7,
        phases_with_usage: 4,
        total_tokens: 7720,
        output_tps: Some(1_700_000.0 / 3_700.0),
        total_tps: Some(6_200_000.0 / 4_700.0),
        avg_ttft_ms: 250.0,
        p50_ttft_ms: 200.0,
        p95_ttft_ms: 400.0,
        cached_ratio: 815.0 / 4650.0,
        success_rate: 5.0 / 7.0,
        coverage: 4.0 / 7.0,
    }
}

fn expected_recent_rows() -> Vec<(&'static str, &'static str, ExpectedMetrics)> {
    vec![
        (
            "plan",
            "parmenide",
            ExpectedMetrics {
                phase_count: 1,
                phases_with_usage: 1,
                total_tokens: 1500,
                output_tps: Some(500.0),
                total_tps: Some(1_500_000.0 / 1100.0),
                avg_ttft_ms: 100.0,
                p50_ttft_ms: 100.0,
                p95_ttft_ms: 100.0,
                cached_ratio: 200.0 / 1000.0,
                success_rate: 1.0,
                coverage: 1.0,
            },
        ),
        (
            "step",
            "agy",
            ExpectedMetrics {
                phase_count: 1,
                phases_with_usage: 0,
                total_tokens: 0,
                output_tps: None,
                total_tps: None,
                avg_ttft_ms: 0.0,
                p50_ttft_ms: 0.0,
                p95_ttft_ms: 0.0,
                cached_ratio: 0.0,
                success_rate: 1.0,
                coverage: 0.0,
            },
        ),
        (
            "step",
            "pi-dev",
            ExpectedMetrics {
                phase_count: 3,
                phases_with_usage: 2,
                total_tokens: 5050,
                output_tps: Some(1_000_000.0 / 2200.0),
                total_tps: Some(4_000_000.0 / 2700.0),
                avg_ttft_ms: 250.0,
                p50_ttft_ms: 200.0,
                p95_ttft_ms: 300.0,
                cached_ratio: 610.0 / 3100.0,
                success_rate: 2.0 / 3.0,
                coverage: 2.0 / 3.0,
            },
        ),
        (
            "verify",
            "parmenide",
            ExpectedMetrics {
                phase_count: 1,
                phases_with_usage: 1,
                total_tokens: 700,
                output_tps: Some(400.0),
                total_tps: Some(700_000.0 / 900.0),
                avg_ttft_ms: 400.0,
                p50_ttft_ms: 400.0,
                p95_ttft_ms: 400.0,
                cached_ratio: 0.0,
                success_rate: 1.0,
                coverage: 1.0,
            },
        ),
        (
            "verify",
            "pi-dev",
            ExpectedMetrics {
                phase_count: 1,
                phases_with_usage: 0,
                total_tokens: 470,
                output_tps: None,
                total_tps: None,
                avg_ttft_ms: 0.0,
                p50_ttft_ms: 0.0,
                p95_ttft_ms: 0.0,
                cached_ratio: 5.0 / 50.0,
                success_rate: 0.0,
                coverage: 0.0,
            },
        ),
    ]
}

fn expected_recent_modes() -> Vec<(&'static str, ExpectedMetrics)> {
    vec![
        (
            "loop",
            ExpectedMetrics {
                phase_count: 4,
                phases_with_usage: 2,
                total_tokens: 3620,
                output_tps: Some(600_000.0 / 1700.0),
                total_tps: Some(875.0),
                avg_ttft_ms: 350.0,
                p50_ttft_ms: 300.0,
                p95_ttft_ms: 400.0,
                cached_ratio: 115.0 / 1650.0,
                success_rate: 0.5,
                coverage: 0.5,
            },
        ),
        (
            "plan_and_loop",
            ExpectedMetrics {
                phase_count: 3,
                phases_with_usage: 2,
                total_tokens: 4100,
                output_tps: Some(550.0),
                total_tps: Some(4_100_000.0 / 2300.0),
                avg_ttft_ms: 150.0,
                p50_ttft_ms: 100.0,
                p95_ttft_ms: 200.0,
                cached_ratio: 700.0 / 3000.0,
                success_rate: 1.0,
                coverage: 2.0 / 3.0,
            },
        ),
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

fn assert_recent_report(report: &Value, days: i64) {
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["days"], days);
    assert!(
        chrono::DateTime::parse_from_rfc3339(report["generated_at"].as_str().unwrap()).is_ok(),
        "generated_at must be RFC3339"
    );

    let stdout = report.to_string();
    for secret in [
        "SECRET_GOAL_ALPHA",
        "SECRET_GOAL_BETA",
        "SECRET_GOAL_STALE",
        "/private/secret",
        "goal",
    ] {
        assert!(!stdout.contains(secret), "JSON output leaked '{secret}'");
    }

    let rows = report["rows"].as_array().expect("rows array");
    let expected_rows = expected_recent_rows();
    assert_eq!(rows.len(), expected_rows.len());
    for (row, (name, runner, expected)) in rows.iter().zip(&expected_rows) {
        assert_eq!(row["name"], *name);
        assert_eq!(row["runner"], *runner);
        assert_metrics(row, expected, &format!("row {name}/{runner}"));
    }

    let modes = report["by_mode"].as_array().expect("by_mode array");
    let expected_modes = expected_recent_modes();
    assert_eq!(modes.len(), expected_modes.len());
    for (mode, (name, expected)) in modes.iter().zip(&expected_modes) {
        assert_eq!(mode["mode"], *name);
        assert_metrics(mode, expected, &format!("mode {name}"));
    }

    assert_metrics(&report["total"], &expected_recent_total(), "total");
}

/// Returns the right-edge column offsets of the 9 right-aligned numeric columns.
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
    let header_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("PHASE / RUNNER"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(header_indices.len(), 3, "expected 3 aligned tables");

    for &header_idx in &header_indices {
        assert!(lines[header_idx].contains("OUT TPS"));
        assert!(lines[header_idx].contains("COVERAGE"));
        let header_ends = numeric_column_ends(lines[header_idx]);
        assert_eq!(header_ends.len(), 9, "expected 9 numeric columns");

        let mut rows = 0;
        for line in &lines[header_idx + 1..] {
            if line.trim().is_empty() || line.contains("PHASE / RUNNER") {
                break;
            }
            assert_eq!(
                numeric_column_ends(line),
                header_ends,
                "row is not aligned with table header: {line}"
            );
            rows += 1;
        }
        assert!(rows > 0, "table has no data rows");
    }
}

#[test]
fn stats_json_reports_exact_metrics_and_is_read_only() {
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

    let ro = Connection::open_with_flags(&env.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("read-only open");
    let version: i32 = ro
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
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
    assert!(!narrow["by_mode"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["mode"] == "stale_mode"));

    let wide = parse_json(&env.flow(&["stats", "--days", "90", "--json"]));
    assert_eq!(wide["schema_version"], 1);
    assert_eq!(wide["days"], 90);
    assert_eq!(wide["total"]["phase_count"], 8);
    assert_eq!(wide["total"]["phases_with_usage"], 5);
    assert_eq!(wide["total"]["total_tokens"], 28717);
    assert_num(
        num(&wide["total"], "output_tps"),
        12_698_000.0 / 13_699.0,
        "wide output_tps",
    );
    assert_num(
        num(&wide["total"], "total_tps"),
        27_197_000.0 / 14_699.0,
        "wide total_tps",
    );
    assert_num(
        num(&wide["total"], "avg_ttft_ms"),
        10999.0 / 5.0,
        "wide avg_ttft_ms",
    );
    assert_num(
        num(&wide["total"], "p50_ttft_ms"),
        300.0,
        "wide p50_ttft_ms",
    );
    assert_num(
        num(&wide["total"], "p95_ttft_ms"),
        9999.0,
        "wide p95_ttft_ms",
    );
    assert_num(
        num(&wide["total"], "cached_ratio"),
        1814.0 / 14649.0,
        "wide cached_ratio",
    );
    assert_num(
        num(&wide["total"], "success_rate"),
        6.0 / 8.0,
        "wide success_rate",
    );
    assert_num(num(&wide["total"], "coverage"), 5.0 / 8.0, "wide coverage");

    let stale_mode = wide["by_mode"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == "stale_mode")
        .expect("stale_mode present in 90-day window");
    assert_metrics(
        stale_mode,
        &ExpectedMetrics {
            phase_count: 1,
            phases_with_usage: 1,
            total_tokens: 20997,
            output_tps: Some(10_998_000.0 / 9999.0),
            total_tps: Some(20_997_000.0 / 9999.0),
            avg_ttft_ms: 9999.0,
            p50_ttft_ms: 9999.0,
            p95_ttft_ms: 9999.0,
            cached_ratio: 999.0 / 9999.0,
            success_rate: 1.0,
            coverage: 1.0,
        },
        "mode stale_mode",
    );

    let step_pi_dev = wide["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "step" && r["runner"] == "pi-dev")
        .expect("step/pi-dev row");
    assert_metrics(
        step_pi_dev,
        &ExpectedMetrics {
            phase_count: 4,
            phases_with_usage: 3,
            total_tokens: 26047,
            output_tps: Some(11_998_000.0 / 12_199.0),
            total_tps: Some(24_997_000.0 / 12_699.0),
            avg_ttft_ms: 10499.0 / 3.0,
            p50_ttft_ms: 300.0,
            p95_ttft_ms: 9999.0,
            cached_ratio: 1609.0 / 13099.0,
            success_rate: 0.75,
            coverage: 0.75,
        },
        "wide step/pi-dev",
    );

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
            && plain_stderr.contains("schema_version 1")
            && plain_stderr.contains("last 30 days"),
        "missing schema_version banner on stderr: {plain_stderr}"
    );
    assert!(
        stderr.contains('\x1b'),
        "CLICOLOR_FORCE=1 should color the stderr banner"
    );

    let plain_stdout = strip_ansi(&stdout);
    for expected in [
        "By phase / runner",
        "By mode",
        "Total",
        "TOTAL",
        "plan / parmenide",
        "step / agy",
        "step / pi-dev",
        "verify / parmenide",
        "plan_and_loop",
        "loop",
        "550.0",
        " - ",
    ] {
        assert!(
            plain_stdout.contains(expected),
            "human output missing '{expected}':\n{plain_stdout}"
        );
    }
    for secret in ["SECRET_GOAL_ALPHA", "SECRET_GOAL_BETA", "/private/secret"] {
        assert!(
            !plain_stdout.contains(secret),
            "human output leaked '{secret}'"
        );
    }

    assert_aligned_table(&stdout);
    assert_eq!(db_hash(&env.db_path), before_hash, "runs.db hash changed");
}

/// Returns the CACHE column percentages from every data row of the human tables.
fn human_cache_values(stdout: &str) -> Vec<f64> {
    let plain = strip_ansi(stdout);
    let lines: Vec<&str> = plain.lines().collect();
    let header_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("PHASE / RUNNER"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(header_indices.len(), 3, "expected 3 aligned tables");

    let mut values = Vec::new();
    for header_idx in header_indices {
        let header_ends = numeric_column_ends(lines[header_idx]);
        for line in &lines[header_idx + 1..] {
            if line.trim().is_empty() || line.contains("PHASE / RUNNER") {
                break;
            }
            let ends = numeric_column_ends(line);
            assert_eq!(ends, header_ends, "row is not aligned with header: {line}");
            let cell = line[ends[5] - COLUMN_WIDTHS[5]..ends[5]].trim();
            let pct = cell
                .strip_suffix('%')
                .unwrap_or_else(|| panic!("missing % in CACHE cell '{cell}'"));
            values.push(
                pct.parse::<f64>()
                    .unwrap_or_else(|_| panic!("invalid CACHE cell '{cell}'")),
            );
        }
    }
    assert!(!values.is_empty(), "no CACHE cells found");
    values
}

#[test]
fn stats_cached_ratio_clamps_over_cache_phases_without_changing_other_metrics() {
    let env = StatsEnv::with_over_cache();
    let before_bytes = fs::read(&env.db_path).expect("db bytes before");
    let before_hash = db_hash(&env.db_path);

    let over_cache = ExpectedMetrics {
        phase_count: 1,
        phases_with_usage: 1,
        total_tokens: 1500,
        output_tps: Some(500.0),
        total_tps: Some(1_500_000.0 / 1100.0),
        avg_ttft_ms: 100.0,
        p50_ttft_ms: 100.0,
        p95_ttft_ms: 100.0,
        cached_ratio: 1.0,
        success_rate: 1.0,
        coverage: 1.0,
    };
    let subset = ExpectedMetrics {
        phase_count: 1,
        phases_with_usage: 1,
        total_tokens: 2600,
        output_tps: Some(600.0),
        total_tps: Some(2_600_000.0 / 1200.0),
        avg_ttft_ms: 200.0,
        p50_ttft_ms: 200.0,
        p95_ttft_ms: 200.0,
        cached_ratio: 500.0 / 2000.0,
        success_rate: 1.0,
        coverage: 1.0,
    };
    let total = ExpectedMetrics {
        phase_count: 2,
        phases_with_usage: 2,
        total_tokens: 4100,
        output_tps: Some(550.0),
        total_tps: Some(4_100_000.0 / 2300.0),
        avg_ttft_ms: 150.0,
        p50_ttft_ms: 100.0,
        p95_ttft_ms: 200.0,
        cached_ratio: 1.0,
        success_rate: 1.0,
        coverage: 1.0,
    };

    let report = parse_json(&env.flow(&["stats", "--json"]));
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["days"], 30);

    let json_stdout = report.to_string();
    for secret in ["SECRET_GOAL_OVER_CACHE", "/private/secret", "goal"] {
        assert!(!json_stdout.contains(secret), "JSON output leaked '{secret}'");
    }

    let rows = report["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "plan");
    assert_eq!(rows[0]["runner"], "parmenide");
    assert_metrics(&rows[0], &subset, "row plan/parmenide");
    assert_eq!(rows[1]["name"], "step");
    assert_eq!(rows[1]["runner"], "pi-dev");
    assert_metrics(&rows[1], &over_cache, "row step/pi-dev");

    let modes = report["by_mode"].as_array().expect("by_mode array");
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[0]["mode"], "mixed_provider");
    assert_metrics(&modes[0], &over_cache, "mode mixed_provider");
    assert_eq!(modes[1]["mode"], "openai_style");
    assert_metrics(&modes[1], &subset, "mode openai_style");

    assert_metrics(&report["total"], &total, "total");

    for (label, m) in std::iter::once(("total", &report["total"]))
        .chain(rows.iter().map(|r| ("row", r)))
        .chain(modes.iter().map(|m| ("mode", m)))
    {
        assert!(
            num(m, "cached_ratio") <= 1.0,
            "{label} cached_ratio exceeds 1.0: {}",
            m["cached_ratio"]
        );
    }
    assert_eq!(num(&rows[1], "cached_ratio"), 1.0, "over-cache row");
    assert_eq!(num(&modes[0], "cached_ratio"), 1.0, "over-cache mode");
    assert_eq!(num(&report["total"], "cached_ratio"), 1.0, "total");
    assert_num(
        num(&rows[0], "cached_ratio"),
        500.0 / 2000.0,
        "subset row cached_ratio",
    );
    assert_num(
        num(&modes[1], "cached_ratio"),
        500.0 / 2000.0,
        "subset mode cached_ratio",
    );

    let human = env.flow(&["stats"]);
    assert!(
        human.status.success(),
        "human stats failed: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    let plain_stdout = strip_ansi(&human_stdout);
    for expected in [
        "By phase / runner",
        "By mode",
        "Total",
        "step / pi-dev",
        "plan / parmenide",
        "mixed_provider",
        "openai_style",
    ] {
        assert!(
            plain_stdout.contains(expected),
            "human output missing '{expected}':\n{plain_stdout}"
        );
    }
    for secret in ["SECRET_GOAL_OVER_CACHE", "/private/secret"] {
        assert!(
            !plain_stdout.contains(secret),
            "human output leaked '{secret}'"
        );
    }
    assert_aligned_table(&human_stdout);
    let cache_values = human_cache_values(&human_stdout);
    assert_eq!(cache_values.len(), 5, "expected 2 rows + 2 modes + 1 total");
    assert!(
        cache_values.iter().all(|v| *v <= 100.0),
        "human CACHE exceeded 100.0%: {cache_values:?}"
    );
    assert_eq!(
        cache_values
            .iter()
            .filter(|&&v| (v - 100.0).abs() < 1e-9)
            .count(),
        3,
        "expected over-cache row, mode, and total at 100.0%: {cache_values:?}"
    );
    assert_eq!(
        cache_values
            .iter()
            .filter(|&&v| (v - 25.0).abs() < 1e-9)
            .count(),
        2,
        "expected subset row and mode at 25.0%: {cache_values:?}"
    );

    assert_eq!(
        fs::read(&env.db_path).expect("db bytes after"),
        before_bytes,
        "runs.db bytes must be unchanged"
    );
    assert_eq!(db_hash(&env.db_path), before_hash);
}
