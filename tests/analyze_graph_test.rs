use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use flow::store::{parse_depends_on_ids, RunStore};
use serde_json::{json, Value};
use tempfile::TempDir;

struct TestEnv {
    _dir: TempDir,
    repo: PathBuf,
    lib: PathBuf,
    app: PathBuf,
    tools: PathBuf,
    db_path: PathBuf,
    config_path: PathBuf,
    home_dir: PathBuf,
    bin_dir: PathBuf,
    args_file: PathBuf,
    response_file: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let repo = root.join("repo");
        let lib = repo.join("lib");
        let app = repo.join("app");
        let tools = repo.join("tools");
        let state_dir = root.join("state");
        let config_dir = root.join("config");
        let home_dir = root.join("home");
        let bin_dir = root.join("mock-bin");
        let db_path = state_dir.join("runs.db");
        let config_path = config_dir.join("config.toml");
        let args_file = root.join("mock-pi-args.txt");
        let response_file = root.join("mock-pi-response.txt");

        for path in [
            &lib,
            &app,
            &tools,
            &state_dir,
            &config_dir,
            &home_dir,
            &bin_dir,
        ] {
            fs::create_dir_all(path).unwrap();
        }

        // Only pi-dev is used here; overriding local-fast keeps the mock `pi`
        // binary on the default PLAN profile without touching real config/state.
        let cfg = format!(
            "[state]\ndb_path = \"{}\"\n\n[profiles.local-fast]\nrunner = \"pi-dev\"\n",
            db_path.display().to_string().replace('\\', "\\\\")
        );
        fs::write(&config_path, cfg).unwrap();

        let pi_script = bin_dir.join("pi");
        fs::write(
            &pi_script,
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "$MOCK_PI_ARGS"
python3 -c '
import json, os
text = open(os.environ["MOCK_PI_RESPONSE"], "r").read()
print(json.dumps({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": text}}))
'
"#,
        )
        .unwrap();
        let mut perms = fs::metadata(&pi_script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&pi_script, perms).unwrap();

        Self {
            _dir: dir,
            repo,
            lib,
            app,
            tools,
            db_path,
            config_path,
            home_dir,
            bin_dir,
            args_file,
            response_file,
        }
    }

    fn flow(&self, args: &[&str], response: &str) -> Output {
        fs::write(&self.response_file, response).unwrap();
        let _ = fs::remove_file(&self.args_file);
        let orig_path = std::env::var("PATH").unwrap_or_default();
        let path = format!("{}:{orig_path}", self.bin_dir.display());
        Command::new(env!("CARGO_BIN_EXE_flow"))
            .current_dir(&self.repo)
            .env("PATH", path)
            .env("FLOW_CONFIG", &self.config_path)
            .env("HOME", &self.home_dir)
            .env("XDG_CONFIG_HOME", self.config_path.parent().unwrap())
            .env("XDG_STATE_HOME", self.home_dir.join(".local").join("state"))
            .env("MOCK_PI_ARGS", &self.args_file)
            .env("MOCK_PI_RESPONSE", &self.response_file)
            .env("CLICOLOR_FORCE", "1")
            .env_remove("NO_COLOR")
            .args(args)
            .output()
            .expect("failed to execute flow binary")
    }

    fn assert_readonly_flags(&self) {
        let raw = fs::read_to_string(&self.args_file).expect("mock pi was not invoked");
        let lines: Vec<&str> = raw.lines().collect();
        let flag_value = |flag: &str| -> Option<&str> {
            let pos = lines.iter().position(|&line| line == flag)?;
            lines.get(pos + 1).copied()
        };
        assert_eq!(lines.first().copied(), Some("-p"));
        assert_eq!(flag_value("--tools"), Some("read"));
        assert_eq!(lines.iter().filter(|&&l| l == "--tools").count(), 1);
        assert_eq!(flag_value("--mode"), Some("json"));
        assert_eq!(flag_value("--thinking"), Some("minimal"));
        for flag in ["--no-skills", "--no-extensions", "--no-mcp"] {
            assert!(lines.contains(&flag), "missing {flag} in {lines:?}");
        }
    }

    fn open_store(&self) -> RunStore {
        RunStore::open(&self.db_path).unwrap()
    }
}

fn fenced_plan(plan: &Value) -> String {
    format!(
        "Analysis of the repository:\n\n```json\n{}\n```\n\nGenerated deterministically.\n",
        serde_json::to_string_pretty(plan).unwrap()
    )
}

fn topological_order_line(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .find(|line| line.contains("Topological order:"))
}

#[test]
fn analyze_graph_valid_dag_emits_pure_json_and_feeds_queue_graph() {
    let env = TestEnv::new();
    let raw_plan = json!({
        "schema_version": 1,
        "nodes": [
            {
                "label": "app",
                "repo": env.app.display().to_string(),
                "args": ["--dry-run", "app"],
                "after": ["lib"]
            },
            {
                "label": "lib",
                "repo": env.lib.display().to_string(),
                "args": ["--dry-run", "lib"]
            },
            {
                "label": "tools",
                "repo": env.tools.display().to_string(),
                "args": ["--dry-run", "tools", "--bump", "patch"]
            }
        ]
    });
    let plan_file = env.repo.join("graph-plan.json");
    let plan_path = plan_file.display().to_string();

    let out = env.flow(
        &[
            "analyze",
            "split the workspace",
            "--graph",
            "--out",
            &plan_path,
        ],
        &fenced_plan(&raw_plan),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "analyze --graph failed: stdout={stdout} stderr={stderr}"
    );
    env.assert_readonly_flags();

    // stdout and --out carry identical pure pretty JSON, without banners or ANSI.
    assert!(
        stdout.starts_with('{') && stdout.trim_end().ends_with('}'),
        "stdout is not pure JSON: {stdout:?}"
    );
    assert!(
        !stdout.contains("flow v") && !stdout.contains('\x1b'),
        "banner/ANSI leaked into stdout: {stdout:?}"
    );
    let plan: Value = serde_json::from_str(&stdout).expect("stdout should be valid JSON");
    assert_eq!(plan["schema_version"], 1);
    let nodes = plan["nodes"].as_array().expect("nodes array");
    assert_eq!(
        nodes
            .iter()
            .map(|node| node["label"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["lib", "app", "tools"]
    );
    assert_eq!(
        nodes[0]["args"],
        json!(["--dry-run", "lib", "--bump", "auto"])
    );
    assert_eq!(
        nodes[1]["args"],
        json!(["--dry-run", "app", "--bump", "auto"])
    );
    assert_eq!(nodes[1]["after"], json!(["lib"]));
    assert_eq!(
        nodes[2]["args"],
        json!(["--dry-run", "tools", "--bump", "patch"])
    );
    assert_eq!(
        fs::read_to_string(&plan_file).unwrap().trim(),
        stdout.trim()
    );

    // Deterministic topological order summary belongs on stderr with the banner.
    assert_eq!(
        topological_order_line(&stderr),
        Some("Topological order: lib -> app -> tools"),
        "unexpected stderr: {stderr}"
    );
    assert!(
        stderr.contains("✓ ANALYZE GRAPH finished"),
        "stderr={stderr}"
    );
    assert!(
        stderr.contains(&format!("✓ Saved graph plan to {plan_path}")),
        "stderr={stderr}"
    );

    // Analysis never enqueues rows itself.
    assert!(env
        .open_store()
        .list_queue_jobs(usize::MAX)
        .unwrap()
        .is_empty());

    // The emitted plan is directly consumable by `flow queue graph`.
    let submit = env.flow(&["queue", "graph", &plan_path], "");
    let submit_stdout = String::from_utf8_lossy(&submit.stdout);
    let submit_stderr = String::from_utf8_lossy(&submit.stderr);
    assert!(
        submit.status.success(),
        "queue graph failed: stdout={submit_stdout} stderr={submit_stderr}"
    );
    assert!(
        submit_stdout.contains("lib -> 1")
            && submit_stdout.contains("app -> 2")
            && submit_stdout.contains("tools -> 3"),
        "unexpected mapping: {submit_stdout}"
    );
    let store = env.open_store();
    let jobs = store.list_queue_jobs(usize::MAX).unwrap();
    assert_eq!(jobs.len(), 3);
    let app_job = jobs
        .iter()
        .find(|job| job.label.as_deref() == Some("app"))
        .unwrap();
    assert_eq!(
        parse_depends_on_ids(app_job.depends_on_json.as_deref()).unwrap(),
        vec![1]
    );
}

#[test]
fn analyze_graph_is_deterministic_across_identical_runs() {
    let env = TestEnv::new();
    let raw_plan = json!({
        "schema_version": 1,
        "nodes": [
            {"label": "app", "repo": env.app.display().to_string(), "args": ["ship"], "after": ["lib"]},
            {"label": "lib", "repo": env.lib.display().to_string(), "args": ["ship"]},
            {"label": "tools", "repo": env.tools.display().to_string(), "args": ["ship"]}
        ]
    });
    let response = fenced_plan(&raw_plan);

    let first = env.flow(&["analyze", "deterministic order", "--graph"], &response);
    env.assert_readonly_flags();
    let second = env.flow(&["analyze", "deterministic order", "--graph"], &response);
    env.assert_readonly_flags();

    assert!(first.status.success() && second.status.success());
    assert_eq!(first.stdout, second.stdout, "stdout must be byte-identical");
    assert_eq!(
        topological_order_line(&String::from_utf8_lossy(&first.stderr)),
        topological_order_line(&String::from_utf8_lossy(&second.stderr)),
        "topological order summary must be deterministic"
    );
    let plan: Value = serde_json::from_str(&String::from_utf8_lossy(&first.stdout)).unwrap();
    assert_eq!(
        plan["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["label"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["lib", "app", "tools"]
    );
}

#[test]
fn analyze_graph_rejects_cycles_unknown_labels_and_invalid_nodes() {
    let env = TestEnv::new();
    let lib = env.lib.display().to_string();
    let app = env.app.display().to_string();

    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"schema_version": 1, "nodes": [
                {"label": "a", "repo": lib, "args": ["history"], "after": ["b"]},
                {"label": "b", "repo": app, "args": ["history"], "after": ["a"]}
            ]}),
            "dependency cycle detected",
        ),
        (
            json!({"schema_version": 1, "nodes": [
                {"label": "app", "repo": app, "args": ["history"], "after": ["ghost"]}
            ]}),
            "unknown dependency 'ghost'",
        ),
        (
            json!({"schema_version": 1, "nodes": [
                {"label": "bad", "repo": env.repo.join("does-not-exist").display().to_string(), "args": ["history"]}
            ]}),
            "invalid repo",
        ),
        (
            json!({"schema_version": 1, "nodes": [
                {"label": "bad", "repo": lib, "args": "--dry-run"}
            ]}),
            "args must be an array of strings",
        ),
        (
            json!({"schema_version": 1, "nodes": [
                {"label": "bad", "repo": lib, "args": ["--dry-run", 7]}
            ]}),
            "args must contain only strings",
        ),
    ];

    for (raw_plan, expected_error) in cases {
        let out = env.flow(
            &["analyze", "invalid graph", "--graph"],
            &fenced_plan(&raw_plan),
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "expected failure for {expected_error}: stdout={stdout}"
        );
        assert!(
            stdout.trim().is_empty(),
            "no JSON should be emitted: {stdout}"
        );
        assert!(
            stderr.contains(expected_error),
            "expected '{expected_error}' in stderr: {stderr}"
        );
        env.assert_readonly_flags();
    }

    assert!(env
        .open_store()
        .list_queue_jobs(usize::MAX)
        .unwrap()
        .is_empty());
}

#[test]
fn analyze_graph_missing_json_block_surfaces_raw_report_error_and_readonly_flags() {
    let env = TestEnv::new();
    let raw_report = "No JSON block here, only a prose report with {braces}.";
    let out = env.flow(&["analyze", "plan this", "--graph"], raw_report);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        !out.status.success(),
        "expected error on missing JSON block"
    );
    assert!(stdout.trim().is_empty(), "unexpected stdout: {stdout}");
    assert!(
        stderr.contains("no graph plan JSON block found") && stderr.contains(raw_report),
        "expected raw-report error in stderr: {stderr}"
    );
    env.assert_readonly_flags();
}
