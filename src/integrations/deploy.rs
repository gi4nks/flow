use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::cli::queue::FLOW_QUEUE_JOB_ID_ENV;
use crate::config::{
    default_global_config_path, expand_tilde, load_resolved_config, CompleteConfig, ProjectConfig,
};
use crate::engine::plan::archive_plan_to_spec;
use crate::error::FlowError;
use crate::integrations::git::{
    commit_code_changes, current_branch_async, has_dirty_code_changes_async, head_sha_async,
    is_git_repo_async, merge_workflow_branch, run_git_async,
};
use crate::integrations::version::{
    apply_version_bump, collect_change_evidence, detect_current_version,
    propose_bump_from_evidence, resolve_bump_level_interactively, BumpRequest,
};
use crate::runners::tools::{run_cmd_bounded_raw, run_cmd_bounded_raw_with_timeout};
use crate::store::RunStore;
use crate::ui::color;

fn resolve_spec_run_id(store: &RunStore, repo_dir: &Path) -> Result<Option<String>, FlowError> {
    if let Ok(raw) = std::env::var(FLOW_QUEUE_JOB_ID_ENV) {
        if let Ok(job_id) = raw.trim().parse::<i64>() {
            if let Some(job) = store.get_queue_job(job_id)? {
                if let Some(run_id) = job.run_id {
                    if store.get_run(&run_id)?.is_some() {
                        return Ok(Some(run_id));
                    }
                }
            }
        }
    }

    let repo = repo_dir.display().to_string();
    if let Some(run) = store.latest_run_for_repo(&repo)? {
        return Ok(Some(run.id));
    }
    if let Ok(canon) = repo_dir.canonicalize() {
        let canon_str = canon.display().to_string();
        if canon_str != repo {
            if let Some(run) = store.latest_run_for_repo(&canon_str)? {
                return Ok(Some(run.id));
            }
        }
    }
    Ok(None)
}

pub fn record_spec_artifact(
    store: &RunStore,
    repo_dir: &Path,
    spec_path: &Path,
) -> Result<(), FlowError> {
    let Some(run_id) = resolve_spec_run_id(store, repo_dir)? else {
        return Ok(());
    };
    let rel = spec_path
        .strip_prefix(repo_dir)
        .unwrap_or(spec_path)
        .to_string_lossy()
        .replace('\\', "/");
    let already_recorded = store
        .list_artifacts(&run_id)?
        .iter()
        .any(|a| a.kind == "spec" && a.url_or_path == rel);
    if already_recorded {
        return Ok(());
    }
    store.add_artifact(&run_id, "spec", &rel, None)
}

fn record_archived_spec_artifact(repo_dir: &Path, spec_path: &Path) -> Result<(), FlowError> {
    let global_path = default_global_config_path();
    let resolved = load_resolved_config(global_path.as_deref(), repo_dir)?;
    let db_path = expand_tilde(&resolved.global.state.db_path);
    let store = RunStore::open(&db_path)?;
    record_spec_artifact(&store, repo_dir, spec_path)
}

pub async fn run_verify_gate(repo_dir: &Path, gate_cmd: &str) -> Result<(), FlowError> {
    let (status, stdout, stderr) =
        run_cmd_bounded_raw_with_timeout(repo_dir, gate_cmd, std::time::Duration::from_secs(600))
            .await?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let stdout = String::from_utf8_lossy(&stdout);
        return Err(FlowError::Integration(
            "verify",
            format!(
                "gate '{gate_cmd}' failed (exit {}): {}{}",
                status.code().unwrap_or(1),
                stdout.trim(),
                stderr.trim()
            ),
        ));
    }
    Ok(())
}

pub fn run_git_push(repo_dir: &Path, remote: &str, branch: &str) -> Result<(), FlowError> {
    run_git_push_with_tags(repo_dir, remote, branch, false)
}

pub fn run_git_push_with_tags(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
    follow_tags: bool,
) -> Result<(), FlowError> {
    let mut args: Vec<&str> = vec!["push", remote, branch];
    if follow_tags {
        args.push("--follow-tags");
    }
    let out = Command::new("git")
        .args(&args)
        .current_dir(repo_dir)
        .output()?;
    if !out.status.success() {
        return Err(FlowError::Integration(
            "git",
            format!(
                "push failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(())
}

pub async fn run_git_push_with_tags_async(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
    follow_tags: bool,
) -> Result<(), FlowError> {
    let mut args: Vec<&str> = vec!["push", remote, branch];
    if follow_tags {
        args.push("--follow-tags");
    }
    let (ok, _stdout, stderr) = run_git_async(repo_dir, &args).await?;
    if !ok {
        return Err(FlowError::Integration(
            "git",
            format!("push failed: {stderr}"),
        ));
    }
    Ok(())
}

pub async fn run_deploy_cmd(repo_dir: &Path, deploy_cmd: &str) -> Result<(), FlowError> {
    let (status, _stdout, stderr) = run_cmd_bounded_raw(repo_dir, deploy_cmd).await?;
    if !status.success() {
        return Err(FlowError::Integration(
            "deploy",
            format!(
                "deploy failed (exit {}): {}",
                status.code().unwrap_or(1),
                String::from_utf8_lossy(&stderr).trim()
            ),
        ));
    }
    Ok(())
}

pub async fn poll_health_url(
    health_url: &str,
    retries: usize,
    delay_ms: u64,
) -> Result<(), FlowError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| FlowError::Integration("health", format!("client init: {e}")))?;

    let mut last_err = String::new();
    for attempt in 0..=retries {
        match client.get(health_url).send().await {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => {
                last_err = format!("HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
        if attempt < retries {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    Err(FlowError::Integration(
        "health",
        format!("health check failed for {health_url}: {last_err}"),
    ))
}

pub async fn execute_complete_pipeline(
    repo_dir: &Path,
    project: &ProjectConfig,
    push_enabled: bool,
) -> Result<(), FlowError> {
    execute_complete_pipeline_with_bump(repo_dir, project, push_enabled, None, None, true).await
}

pub async fn execute_complete_pipeline_with_bump(
    repo_dir: &Path,
    project: &ProjectConfig,
    push_enabled: bool,
    bump_request: Option<BumpRequest>,
    goal_hint: Option<&str>,
    yes: bool,
) -> Result<(), FlowError> {
    execute_complete_pipeline_with_cache(
        repo_dir,
        project,
        push_enabled,
        bump_request,
        goal_hint,
        yes,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_complete_pipeline_with_cache(
    repo_dir: &Path,
    project: &ProjectConfig,
    push_enabled: bool,
    bump_request: Option<BumpRequest>,
    goal_hint: Option<&str>,
    yes: bool,
    last_verified_cmd: Option<&str>,
    last_verified_head: Option<&str>,
) -> Result<(), FlowError> {
    let mut steps = if project.complete.steps.is_empty() {
        CompleteConfig::default().steps
    } else {
        project.complete.steps.clone()
    };

    if !matches!(bump_request, Some(BumpRequest::Skip)) && !steps.iter().any(|s| s == "version") {
        if let Some(push_pos) = steps.iter().position(|s| s == "push") {
            steps.insert(push_pos, "version".to_string());
        } else {
            steps.push("version".to_string());
        }
    }

    let mut follow_tags = false;

    for step in &steps {
        match step.as_str() {
            "verify" => {
                if let Some(gate) = &project.verify.gate {
                    let skip = if let (Some(prev_cmd), Some(prev_head)) =
                        (last_verified_cmd, last_verified_head)
                    {
                        prev_cmd.trim() == gate.trim()
                            && is_git_repo_async(repo_dir).await
                            && head_sha_async(repo_dir).await.as_deref() == Some(prev_head)
                            && !has_dirty_code_changes_async(repo_dir).await.unwrap_or(true)
                    } else {
                        false
                    };
                    if skip {
                        println!(
                            "{}",
                            color::dim(
                                "✓ verify gate skipped (unchanged clean HEAD already verified)"
                            )
                        );
                    } else {
                        println!("{}", color::tool(&format!("> [verify] {gate}")));
                        run_verify_gate(repo_dir, gate).await?;
                        println!("{}", color::ok("✓ verify gate OK"));
                    }
                }
            }
            "archive" => {
                println!(
                    "{}",
                    color::tool("> [archive] archiving spec to docs/specs/")
                );
                let repo = repo_dir.to_path_buf();
                let archived = tokio::task::spawn_blocking(move || {
                    let archived = archive_plan_to_spec(&repo, false);
                    if let Ok(Some(ref spec_path)) = archived {
                        if let Err(err) = record_archived_spec_artifact(&repo, spec_path) {
                            eprintln!(
                                "{}",
                                color::dim(&format!(
                                    "warning: could not record spec artifact: {err}"
                                ))
                            );
                        }
                    }
                    archived
                })
                .await
                .map_err(|e| FlowError::Runner(format!("archive task join error: {e}")))??;
                if let Some(spec_path) = archived {
                    let rel = spec_path
                        .strip_prefix(repo_dir)
                        .unwrap_or(&spec_path)
                        .display();
                    println!("{}", color::ok(&format!("✓ archived spec -> {rel}")));
                } else {
                    println!("{}", color::dim("✓ archive skipped (no PLAN.md)"));
                }
            }
            "commit" => {
                if is_git_repo_async(repo_dir).await {
                    println!("{}", color::tool("> [commit] staging remaining changes"));
                    let repo = repo_dir.to_path_buf();
                    let committed = tokio::task::spawn_blocking(move || {
                        commit_code_changes(&repo, "chore(flow): complete remaining changes")
                    })
                    .await
                    .map_err(|e| FlowError::Runner(format!("commit task join error: {e}")))??;
                    if let Some(sha) = committed {
                        println!("{}", color::ok(&format!("✓ commit OK ({sha})")));
                    } else {
                        println!("{}", color::dim("✓ commit skipped (clean working tree)"));
                    }
                }
            }
            "merge" => {
                if is_git_repo_async(repo_dir).await {
                    let base_branch = project.git.branch.as_deref().unwrap_or("main").to_string();
                    let strategy = project.git.merge_strategy.clone();
                    let prefix = project.git.branch_prefix.clone();
                    println!(
                        "{}",
                        color::tool(&format!("> [merge] into {base_branch} ({strategy})"))
                    );
                    let repo = repo_dir.to_path_buf();
                    let base_clone = base_branch.clone();
                    let strat_clone = strategy.clone();
                    let merged = tokio::task::spawn_blocking(move || {
                        merge_workflow_branch(&repo, &base_clone, &prefix, &strat_clone)
                    })
                    .await
                    .map_err(|e| FlowError::Runner(format!("merge task join error: {e}")))??;
                    if let Some(merged) = merged {
                        println!(
                            "{}",
                            color::ok(&format!("✓ merged {merged} -> {base_branch} ({strategy})"))
                        );
                    } else {
                        println!(
                            "{}",
                            color::dim("✓ merge skipped (not on a workflow branch)")
                        );
                    }
                }
            }
            "version" => {
                let effective_req = bump_request.clone().unwrap_or(BumpRequest::Auto);
                match effective_req {
                    BumpRequest::Skip => {
                        println!("{}", color::dim("✓ version skipped (--bump skip)"));
                    }
                    BumpRequest::Explicit(level) => {
                        println!(
                            "{}",
                            color::tool(&format!("> [version] bumping {}", level.as_str()))
                        );
                        let repo = repo_dir.to_path_buf();
                        let bumped =
                            tokio::task::spawn_blocking(move || apply_version_bump(&repo, level))
                                .await
                                .map_err(|e| {
                                    FlowError::Runner(format!("version bump task join error: {e}"))
                                })??;
                        if let Some(res) = bumped {
                            follow_tags = true;
                            println!(
                                "{}",
                                color::ok(&format!(
                                    "✓ version bumped {} -> {} (tag {})",
                                    res.from, res.to, res.tag
                                ))
                            );
                        } else {
                            println!(
                                "{}",
                                color::dim("✓ version skipped (no Cargo.toml or package.json)")
                            );
                        }
                    }
                    BumpRequest::Auto => {
                        let repo = repo_dir.to_path_buf();
                        let goal_owned = goal_hint.map(str::to_string);
                        let outcome = tokio::task::spawn_blocking(move || {
                            let Some(cur) = detect_current_version(&repo) else {
                                return Ok::<_, FlowError>(None);
                            };
                            let mut evidence = collect_change_evidence(&repo);
                            evidence.goal = goal_owned.clone();
                            let proposal = propose_bump_from_evidence(&evidence);
                            let Some(level) =
                                resolve_bump_level_interactively(&cur, &proposal, yes)?
                            else {
                                return Ok(Some((None, proposal.reason)));
                            };
                            let res = apply_version_bump(&repo, level)?;
                            Ok(Some((res.map(|r| (level, r)), proposal.reason)))
                        })
                        .await
                        .map_err(|e| {
                            FlowError::Runner(format!("version auto task join error: {e}"))
                        })??;
                        match outcome {
                            None => {
                                println!(
                                    "{}",
                                    color::dim("✓ version skipped (no Cargo.toml or package.json)")
                                );
                            }
                            Some((None, _)) => {
                                println!("{}", color::dim("✓ version skipped by user"));
                            }
                            Some((Some((level, res)), reason)) => {
                                follow_tags = true;
                                println!(
                                    "{}",
                                    color::tool(&format!(
                                        "> [version] {} ({reason})",
                                        level.as_str()
                                    ))
                                );
                                println!(
                                    "{}",
                                    color::ok(&format!(
                                        "✓ version bumped {} -> {} (tag {})",
                                        res.from, res.to, res.tag
                                    ))
                                );
                            }
                        }
                    }
                }
            }
            "push" => {
                if push_enabled && is_git_repo_async(repo_dir).await {
                    let remote = project.git.remote.as_deref().unwrap_or("origin");
                    let configured = project
                        .git
                        .branch
                        .clone()
                        .unwrap_or_else(|| "main".to_string());
                    let merge_configured = steps.iter().any(|s| s == "merge");
                    let branch = if merge_configured {
                        configured
                    } else {
                        let cur = current_branch_async(repo_dir).await?;
                        match cur {
                            Some(c) if c.starts_with(&project.git.branch_prefix) => c,
                            _ => configured,
                        }
                    };
                    let tag_note = if follow_tags { " --follow-tags" } else { "" };
                    println!(
                        "{}",
                        color::tool(&format!("> [git push] {remote} {branch}{tag_note}"))
                    );
                    run_git_push_with_tags_async(repo_dir, remote, &branch, follow_tags).await?;
                    println!("{}", color::ok("✓ git push OK"));
                }
            }
            "deploy" => {
                if let Some(cmd) = &project.deploy.cmd {
                    println!("{}", color::tool(&format!("> [deploy] {cmd}")));
                    run_deploy_cmd(repo_dir, cmd).await?;
                    println!("{}", color::ok("✓ deploy OK"));
                }
            }
            "health" => {
                if let Some(url) = &project.deploy.health_url {
                    println!("{}", color::tool(&format!("> [health] {url}")));
                    poll_health_url(url, 3, 200).await?;
                    println!("{}", color::ok("✓ health OK"));
                }
            }
            other => {
                return Err(FlowError::Config(format!(
                    "unknown complete step '{other}'"
                )));
            }
        }
    }

    Ok(())
}
