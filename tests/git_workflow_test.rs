use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use flow::integrations::deploy::{execute_complete_pipeline_with_cache, run_git_push_with_tags};
use flow::integrations::git::{
    commit_code_changes, commit_code_changes_opts, current_branch, ensure_workflow_branch,
    has_dirty_code_changes, head_sha, last_commit_subjects, merge_workflow_branch, status_snapshot,
};
use flow::integrations::version::BumpRequest;
use tempfile::tempdir;

fn init_git(dir: &Path) {
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-b", "main"])
        .status()
        .expect("git init")
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .expect("git email")
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name", "Test"])
        .status()
        .expect("git name")
        .success());
    fs::write(dir.join("README.md"), "init\n").expect("write");
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "README.md"])
        .status()
        .expect("add")
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["commit", "-m", "chore: initial"])
        .status()
        .expect("commit")
        .success());
}

#[test]
fn creates_workflow_branch_commits_excluding_plan_and_merges_no_ff_and_squash() {
    let dir = tempdir().expect("tempdir");
    init_git(dir.path());

    let branch = ensure_workflow_branch(dir.path(), "Add Custom Theme!", "main", "flow/")
        .expect("branch")
        .expect("created");
    assert!(branch.starts_with("flow/add-custom-theme-"));
    assert_eq!(
        current_branch(dir.path()).expect("cur").as_deref(),
        Some(branch.as_str())
    );
    // Idempotent when already on flow/* branch
    assert_eq!(
        ensure_workflow_branch(dir.path(), "Other", "main", "flow/")
            .expect("idempotent")
            .as_deref(),
        Some(branch.as_str())
    );

    // PLAN.md / PROGRESS.md alone do not count as dirty code changes
    fs::write(dir.path().join("PLAN.md"), "# Plan\n").expect("plan");
    fs::write(dir.path().join("PROGRESS.md"), "# Progress\n").expect("prog");
    assert!(!has_dirty_code_changes(dir.path()).expect("dirty check"));
    assert!(commit_code_changes(dir.path(), "noop")
        .expect("noop")
        .is_none());

    // Code file gets committed while PLAN.md/PROGRESS.md stay untracked
    fs::write(dir.path().join("app.rs"), "fn main() {}\n").expect("app");
    assert!(has_dirty_code_changes(dir.path()).expect("dirty"));
    let sha = commit_code_changes(dir.path(), "feat(flow): T1 — add app")
        .expect("commit")
        .expect("sha");
    assert!(!sha.is_empty());
    assert!(!has_dirty_code_changes(dir.path()).expect("clean code"));
    assert!(last_commit_subjects(dir.path(), 3)
        .iter()
        .any(|s| s == "feat(flow): T1 — add app"));

    // Merge --no-ff back to main and delete workflow branch
    let merged = merge_workflow_branch(dir.path(), "main", "flow/", "no-ff")
        .expect("merge")
        .expect("merged branch");
    assert_eq!(merged, branch);
    assert_eq!(
        current_branch(dir.path()).expect("main").as_deref(),
        Some("main")
    );
    assert!(dir.path().join("app.rs").is_file());

    // Now test squash strategy
    let branch2 = ensure_workflow_branch(dir.path(), "Squash Feature", "main", "flow/")
        .expect("branch2")
        .expect("created2");
    fs::write(dir.path().join("b.rs"), "pub fn b() {}\n").expect("b");
    commit_code_changes(dir.path(), "feat(flow): T1 — b").expect("commit b");
    let merged2 = merge_workflow_branch(dir.path(), "main", "flow/", "squash")
        .expect("squash")
        .expect("merged2");
    assert_eq!(merged2, branch2);
    assert_eq!(
        current_branch(dir.path()).expect("main2").as_deref(),
        Some("main")
    );
    assert!(dir.path().join("b.rs").is_file());

    // Regression: commit_code_changes succeeds when .gitignore ignores PLAN.md and PROGRESS.md
    fs::write(dir.path().join(".gitignore"), "PLAN.md\nPROGRESS.md\n").expect("gitignore");
    fs::write(dir.path().join("PLAN.md"), "# Plan\n").expect("plan");
    fs::write(dir.path().join("PROGRESS.md"), "# Progress\n").expect("prog");
    fs::write(dir.path().join("c.rs"), "pub fn c() {}\n").expect("c");
    let sha_c = commit_code_changes(dir.path(), "feat(flow): T2 — c")
        .expect("commit with gitignored plan")
        .expect("sha_c");
    assert!(!sha_c.is_empty());
}

#[test]
fn commit_code_changes_opts_respects_no_verify_on_pre_commit_hook() {
    let dir = tempdir().expect("tempdir");
    init_git(dir.path());
    let hook = dir.path().join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("write hook");
    let mut perms = fs::metadata(&hook).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hook, perms).expect("chmod");

    fs::write(dir.path().join("d.rs"), "pub fn d() {}\n").expect("d");
    assert!(commit_code_changes_opts(dir.path(), "feat: blocked", false).is_err());

    let sha = commit_code_changes_opts(dir.path(), "feat: checkpoint", true)
        .expect("no-verify commit")
        .expect("sha");
    assert!(!sha.is_empty());
}

#[test]
fn run_git_push_pushes_current_flow_branch_without_bash_interpolation() {
    let dir = tempdir().expect("tempdir");
    init_git(dir.path());
    let remote_dir = tempdir().expect("tempdir");
    assert!(Command::new("git")
        .arg("-C")
        .arg(remote_dir.path())
        .args(["init", "--bare", "-b", "main"])
        .status()
        .expect("bare init")
        .success());
    let branch = ensure_workflow_branch(dir.path(), "Push Test", "main", "flow/")
        .expect("branch")
        .expect("created");
    fs::write(dir.path().join("e.rs"), "pub fn e() {}\n").expect("e");
    commit_code_changes(dir.path(), "feat(flow): push me").expect("commit");
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args([
            "remote",
            "add",
            "origin",
            remote_dir.path().to_str().unwrap()
        ])
        .status()
        .expect("remote add")
        .success());

    let cur = current_branch(dir.path()).expect("cur").expect("branch");
    assert_eq!(cur, branch);
    run_git_push_with_tags(dir.path(), "origin", &cur, true).expect("push on flow branch");

    let out = Command::new("git")
        .arg("-C")
        .arg(remote_dir.path())
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .output()
        .expect("for-each-ref");
    let refs = String::from_utf8_lossy(&out.stdout);
    assert!(refs.contains(branch.as_str()));
}

#[tokio::test]
async fn complete_skips_verify_gate_on_clean_unchanged_head() {
    let dir = tempdir().expect("tempdir");
    init_git(dir.path());
    let sha = head_sha(dir.path()).expect("head sha");
    let snap = status_snapshot(dir.path(), true).expect("snapshot");
    assert!(!snap.has_code_changes);

    let marker = dir.path().join("gate_ran.flag");
    let gate_cmd = format!("touch {}", marker.display());
    let mut project = flow::config::ProjectConfig::default();
    project.verify.gate = Some(gate_cmd.clone());
    project.complete.steps = vec!["verify".to_string()];

    // Matching command + clean unchanged HEAD skips re-running the gate.
    execute_complete_pipeline_with_cache(
        dir.path(),
        &project,
        false,
        None,
        None,
        true,
        Some(gate_cmd.as_str()),
        Some(sha.as_str()),
    )
    .await
    .expect("skip verify");
    assert!(!marker.exists(), "verify gate should have been skipped");

    // Different HEAD forces the gate to run.
    execute_complete_pipeline_with_cache(
        dir.path(),
        &project,
        false,
        None,
        None,
        true,
        Some(gate_cmd.as_str()),
        Some("0000000000000000000000000000000000000000"),
    )
    .await
    .expect("run verify");
    assert!(
        marker.exists(),
        "verify gate should have run on different HEAD"
    );
}

#[tokio::test]
async fn complete_bumps_version_by_default_and_respects_bump_skip() {
    let dir = tempdir().expect("tempdir");
    init_git(dir.path());
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("write manifest");
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["add", "Cargo.toml"])
        .status()
        .expect("add manifest")
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["commit", "-m", "chore: add manifest"])
        .status()
        .expect("commit manifest")
        .success());

    let mut project = flow::config::ProjectConfig::default();
    project.complete.steps = vec!["version".to_string()];

    // bump_request = None inserts the version step with effective Auto.
    execute_complete_pipeline_with_cache(dir.path(), &project, false, None, None, true, None, None)
        .await
        .expect("default auto bump");
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read manifest");
    assert!(
        manifest.contains("version = \"0.1.1\""),
        "expected patch bump, got: {manifest}"
    );
    let tags = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["tag", "--list"])
        .output()
        .expect("tag list");
    assert_eq!(String::from_utf8_lossy(&tags.stdout).trim(), "v0.1.1");

    // BumpRequest::Skip leaves the version and tags untouched.
    execute_complete_pipeline_with_cache(
        dir.path(),
        &project,
        false,
        Some(BumpRequest::Skip),
        None,
        true,
        None,
        None,
    )
    .await
    .expect("skip bump");
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read manifest");
    assert!(manifest.contains("version = \"0.1.1\""));
    let tags = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["tag", "--list"])
        .output()
        .expect("tag list");
    assert_eq!(String::from_utf8_lossy(&tags.stdout).trim(), "v0.1.1");
}
