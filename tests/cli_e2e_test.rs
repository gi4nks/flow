use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use tempfile::tempdir;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_flow")
}

fn setup_mock_pi(dir: &std::path::Path) -> String {
    let bin_dir = dir.join("mock-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    let pi_script = bin_dir.join("pi");
    fs::write(
        &pi_script,
        r###"#!/usr/bin/env bash
set -euo pipefail
PROMPT="${2:-}"
if [ ! -f PLAN.md ]; then
  printf "## Goal\nE2E test\n\n- [ ] **T1**: First task\n- [ ] **T2**: Second task\n" > PLAN.md
  printf "# PROGRESS\nNext task: T1\n" > PROGRESS.md
elif [[ "$PROMPT" == *"micro-task"* ]] || [[ "$PROMPT" == *"PLAN.md"* ]]; then
  if grep -q -- '- \[ \]' PLAN.md; then
    python3 -c '
p = open("PLAN.md").read().replace("- [ ] ", "- [x] ", 1)
open("PLAN.md", "w").write(p)
'
  fi
fi
echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"done"}}'
"###,
    )
    .expect("write mock pi");
    let mut perms = fs::metadata(&pi_script).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&pi_script, perms).expect("chmod");
    let orig_path = std::env::var("PATH").unwrap_or_default();
    format!("{}:{orig_path}", bin_dir.display())
}

/// Returns a `Command` for the flow binary with `HOME`, `XDG_STATE_HOME`, and
/// `XDG_CONFIG_HOME` pointed at a per-test temp dir, so no test ever touches
/// the real `~/.local/state/flow/runs.db` or `~/.config/flow`.
fn isolated_cmd(dir: &std::path::Path) -> Command {
    let home = dir.join("home");
    fs::create_dir_all(home.join(".local").join("state")).expect("mkdir home");
    fs::create_dir_all(home.join(".config")).expect("mkdir config");
    let mut cmd = Command::new(bin_path());
    cmd.env("HOME", &home)
        .env("XDG_STATE_HOME", home.join(".local").join("state"))
        .env("XDG_CONFIG_HOME", home.join(".config"));
    cmd
}

#[test]
fn cli_e2e_v1_parity() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");
    let global_cfg = dir.path().join("config.toml");
    fs::write(
        &global_cfg,
        r#"
[profiles.local-fast]
runner = "pi-dev"
max_skills_per_step = 3
max_files_per_step = 3
max_steps = 10
"#,
    )
    .expect("write global cfg");
    let path_env = setup_mock_pi(dir.path());

    // 1. --help
    let help = isolated_cmd(dir.path())
        .arg("--help")
        .output()
        .expect("help");
    assert!(help.status.success());

    // 2. init + config
    let init = isolated_cmd(dir.path())
        .arg("init")
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success(), "init failed: {:?}", init);
    assert!(repo.join(".flow.toml").is_file());

    let cfg = isolated_cmd(dir.path())
        .args(["config", "show"])
        .current_dir(&repo)
        .output()
        .expect("config");
    assert!(cfg.status.success());

    // 3. plan-only
    let plan = isolated_cmd(dir.path())
        .args(["Build X", "--plan-only"])
        .env("PATH", &path_env)
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("plan");
    assert!(
        plan.status.success(),
        "plan stderr: {}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(repo.join("PLAN.md").is_file());

    // 4. dry-run (`loop --dry-run`)
    let dry = isolated_cmd(dir.path())
        .args(["loop", "--dry-run"])
        .env("PATH", &path_env)
        .current_dir(&repo)
        .output()
        .expect("dry-run");
    assert!(
        dry.status.success(),
        "dry-run stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(stdout.contains("2 unchecked task(s)"));

    // 5. loop to completion
    let loop_out = isolated_cmd(dir.path())
        .args(["loop"])
        .env("PATH", &path_env)
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("loop");
    assert!(
        loop_out.status.success(),
        "loop stderr: {}",
        String::from_utf8_lossy(&loop_out.stderr)
    );
    let plan_after = fs::read_to_string(repo.join("PLAN.md")).expect("read");
    assert!(!plan_after.contains("- [ ] "));

    // 6. complete
    let comp = isolated_cmd(dir.path())
        .args(["complete"])
        .env("PATH", &path_env)
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("complete");
    assert!(
        comp.status.success(),
        "complete stderr: {}",
        String::from_utf8_lossy(&comp.stderr)
    );

    // 7. history
    let history = isolated_cmd(dir.path())
        .args(["history"])
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("history");
    assert!(
        history.status.success(),
        "history stderr: {}",
        String::from_utf8_lossy(&history.stderr)
    );

    // 8. context check
    let ctx_check = isolated_cmd(dir.path())
        .args(["context", "check"])
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("context check");
    assert!(
        ctx_check.status.success(),
        "context check stderr: {}",
        String::from_utf8_lossy(&ctx_check.stderr)
    );

    // 9. benchmark schema
    let bench_schema = isolated_cmd(dir.path())
        .args(["benchmark", "schema"])
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("benchmark schema");
    assert!(
        bench_schema.status.success(),
        "benchmark schema stderr: {}",
        String::from_utf8_lossy(&bench_schema.stderr)
    );
}

fn json_from_command(cmd: &mut Command) -> serde_json::Value {
    let out = cmd.output().expect("command output");
    assert!(
        out.status.success(),
        "command failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("flow v") && !stdout.contains('\u{1b}'),
        "ANSI banner leaked into json stdout: {stdout:?}"
    );
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid json output: {e}; stdout={stdout:?}"))
}

#[test]
fn cli_e2e_retry_and_json_read_commands() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");
    let global_cfg = dir.path().join("config.toml");
    fs::write(
        &global_cfg,
        r#"
[profiles.local-fast]
runner = "pi-dev"
max_skills_per_step = 3
max_files_per_step = 3
max_steps = 10
"#,
    )
    .expect("write global cfg");
    let path_env = setup_mock_pi(dir.path());
    let db_path = dir.path().join("home/.local/state/flow/runs.db");

    let init = isolated_cmd(dir.path())
        .arg("init")
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success());

    let raw_args = vec![
        "--dry-run".to_string(),
        "ship $(touch e2e-retry-pwned) && echo 'ok' | cat".to_string(),
    ];
    let enqueue_out = isolated_cmd(dir.path())
        .args(["enqueue", "--"])
        .args(&raw_args)
        .current_dir(&repo)
        .output()
        .expect("enqueue");
    assert!(
        enqueue_out.status.success(),
        "enqueue stderr: {}",
        String::from_utf8_lossy(&enqueue_out.stderr)
    );
    let first_id = String::from_utf8_lossy(&enqueue_out.stdout)
        .trim()
        .parse::<i64>()
        .expect("bare numeric job id");
    assert!(
        String::from_utf8_lossy(&enqueue_out.stderr).contains("flow v"),
        "enqueue banner missing from stderr"
    );
    assert!(!repo.join("e2e-retry-pwned").exists());

    let pending_retry = isolated_cmd(dir.path())
        .args(["queue", "retry", &first_id.to_string()])
        .current_dir(&repo)
        .output()
        .expect("pending retry");
    assert!(!pending_retry.status.success(), "pending job was retried");

    let queue_run = isolated_cmd(dir.path())
        .args(["queue", "run", "--quiet"])
        .env("PATH", &path_env)
        .env("PI_FLOW_CONFIG", &global_cfg)
        .current_dir(&repo)
        .output()
        .expect("queue run");
    assert!(
        queue_run.status.success(),
        "queue run stderr: {}",
        String::from_utf8_lossy(&queue_run.stderr)
    );

    let store = flow::store::RunStore::open(&db_path).expect("open isolated store");
    let original = store
        .get_queue_job(first_id)
        .unwrap()
        .expect("original job");
    assert_eq!(original.status, "done");
    let log_path = original.log_path.clone().expect("original log path");
    let log = fs::read_to_string(&log_path).expect("read job log");
    assert!(
        log.contains("Would run /plan for: ship $(touch e2e-retry-pwned) && echo 'ok' | cat"),
        "log was: {log}"
    );
    assert!(!repo.join("e2e-retry-pwned").exists());
    assert!(!store.list_runs_with_summaries(20).unwrap().is_empty());

    // Retry requires a terminal failed/interrupted/cancelled job; done is refused.
    let done_retry = isolated_cmd(dir.path())
        .args(["queue", "retry", &first_id.to_string()])
        .current_dir(&repo)
        .output()
        .expect("done retry");
    assert!(!done_retry.status.success(), "done job was retried");

    let fail_enqueue = isolated_cmd(dir.path())
        .args(["enqueue", "--", "history"])
        .current_dir(&repo)
        .output()
        .expect("enqueue failing job");
    assert!(fail_enqueue.status.success());
    let failed_id = String::from_utf8_lossy(&fail_enqueue.stdout)
        .trim()
        .parse::<i64>()
        .expect("bare numeric failed job id");
    let failed_log = dir.path().join(format!("{failed_id}.log"));
    fs::write(&failed_log, "simulated failure log\n").expect("write failed log");
    store
        .mark_queue_job_running(failed_id, &failed_log.display().to_string())
        .expect("mark failing job running");
    store
        .finish_queue_job(failed_id, "failed", Some("simulated failure"))
        .expect("finish failing job");

    let retry_out = isolated_cmd(dir.path())
        .args(["queue", "retry", &failed_id.to_string()])
        .current_dir(&repo)
        .output()
        .expect("retry");
    assert!(
        retry_out.status.success(),
        "retry stderr: {}",
        String::from_utf8_lossy(&retry_out.stderr)
    );
    let retry_stdout = String::from_utf8_lossy(&retry_out.stdout);
    let retry_id = retry_stdout
        .trim()
        .parse::<i64>()
        .expect("bare numeric retry id");
    assert!(retry_id > first_id);
    assert!(!retry_stdout.contains("flow v"));

    let retried = store.get_queue_job(retry_id).unwrap().expect("retry job");
    let failed_original = store
        .get_queue_job(failed_id)
        .unwrap()
        .expect("failed original job");
    assert_eq!(retried.status, "pending");
    assert_eq!(retried.retried_from_job_id, Some(failed_id));
    assert_eq!(retried.repo_path, failed_original.repo_path);
    assert_eq!(retried.args_json, failed_original.args_json);
    assert_eq!(failed_original.status, "failed");
    assert_eq!(
        failed_original.log_path,
        Some(failed_log.display().to_string())
    );
    let unchanged = store.get_queue_job(first_id).unwrap().unwrap();
    assert_eq!(unchanged.status, "done");
    assert_eq!(unchanged.log_path, Some(log_path));
    assert_eq!(unchanged.retried_from_job_id, None);

    let queue_json = json_from_command(
        isolated_cmd(dir.path())
            .args(["queue", "--json"])
            .env("CLICOLOR_FORCE", "1")
            .current_dir(&repo),
    );
    assert_eq!(queue_json["schema_version"], 1);
    let jobs = queue_json["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3);
    let retried_json = jobs.iter().find(|j| j["id"] == retry_id).unwrap();
    assert_eq!(retried_json["retried_from_job_id"], failed_id);
    assert_eq!(retried_json["status"], "pending");
    for key in [
        "id",
        "status",
        "repo_path",
        "args_json",
        "log_path",
        "run_id",
        "retried_from_job_id",
        "created_at",
        "started_at",
        "finished_at",
        "last_error",
    ] {
        assert!(retried_json.get(key).is_some(), "missing field {key}");
    }

    let list_json = json_from_command(
        isolated_cmd(dir.path())
            .args(["queue", "list", "--json", "--status", "pending"])
            .env("CLICOLOR_FORCE", "1")
            .current_dir(&repo),
    );
    assert_eq!(list_json["schema_version"], 1);
    let pending_jobs = list_json["jobs"].as_array().unwrap();
    assert_eq!(pending_jobs.len(), 1);
    assert_eq!(pending_jobs[0]["id"], retry_id);

    let history_json = json_from_command(
        isolated_cmd(dir.path())
            .args(["history", "--json"])
            .env("CLICOLOR_FORCE", "1")
            .current_dir(&repo),
    );
    assert_eq!(history_json["schema_version"], 1);
    let runs = history_json["runs"].as_array().unwrap();
    assert!(!runs.is_empty());
    for key in ["id", "project", "status", "mode", "timings", "usage"] {
        assert!(runs[0].get(key).is_some(), "missing history field {key}");
    }
    for key in [
        "pack_ms",
        "llm_ttft_ms",
        "llm_total_ms",
        "tools_ms",
        "verify_ms",
        "git_ms",
        "human_wait_ms",
    ] {
        assert!(
            runs[0]["timings"].get(key).is_some(),
            "missing timings.{key}"
        );
    }
    for key in [
        "prompt_tokens",
        "cached_tokens",
        "completion_tokens",
        "reasoning_tokens",
    ] {
        assert!(runs[0]["usage"].get(key).is_some(), "missing usage.{key}");
    }

    let config_json = json_from_command(
        isolated_cmd(dir.path())
            .args(["config", "show", "--json"])
            .env("CLICOLOR_FORCE", "1")
            .current_dir(&repo),
    );
    assert_eq!(config_json["schema_version"], 1);
    for key in [
        "providers",
        "profiles",
        "workflows",
        "active_workflow_name",
        "active_profile_name",
        "project_name",
        "available_names",
    ] {
        assert!(config_json.get(key).is_some(), "missing config field {key}");
    }
    assert_eq!(config_json["active_profile_name"], "local-fast");
    assert_eq!(
        config_json["profiles"]["local-fast"]["max_turns_per_step"],
        40
    );
    assert_eq!(
        config_json["profiles"]["local-native"]["max_turns_per_step"],
        40
    );
    let names = &config_json["available_names"];
    assert_eq!(
        names["profiles"],
        serde_json::json!(["agy", "local-fast", "local-native"])
    );
    assert_eq!(
        names["workflows"],
        serde_json::json!(["agy", "hybrid", "local"])
    );
}
