use std::collections::BTreeSet;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::config::{phase_runner_spec, ResolvedConfig};
use crate::error::FlowError;
use crate::runners::PhaseKind;
use crate::ui::color;

const ALL_PHASES: [PhaseKind; 5] = [
    PhaseKind::Plan,
    PhaseKind::Step,
    PhaseKind::Triage,
    PhaseKind::Handoff,
    PhaseKind::Complete,
];

fn runner_base(spec: &str) -> &str {
    spec.split('@').next().unwrap_or(spec)
}

fn runner_binary(spec: &str) -> Option<&'static str> {
    match runner_base(spec) {
        "pi-dev" | "pi" => Some("pi"),
        "codex" => Some("codex"),
        "opencode" => Some("opencode"),
        "agy" => Some("agy"),
        "lens" => Some("lens"),
        _ => None,
    }
}

fn native_provider_name(spec: &str) -> Option<&str> {
    runner_base(spec).strip_prefix("native:")
}

/// CLI binaries required by the active workflow/profile phases.
pub fn required_binaries(cfg: &ResolvedConfig) -> BTreeSet<&'static str> {
    ALL_PHASES
        .iter()
        .map(|phase| phase_runner_spec(cfg, *phase))
        .filter_map(|s| runner_binary(s))
        .collect()
}

/// `native:<name>` provider names referenced by the active workflow/profile phases.
pub fn required_native_providers(cfg: &ResolvedConfig) -> BTreeSet<String> {
    ALL_PHASES
        .iter()
        .map(|phase| phase_runner_spec(cfg, *phase))
        .filter_map(|s| native_provider_name(s).map(str::to_string))
        .collect()
}

/// Whether the active profile/workflow drives any phase with the `pi-dev`
/// runner, and therefore requires the `pi` binary to be installed.
pub fn pi_binary_required(cfg: &ResolvedConfig) -> bool {
    required_binaries(cfg).contains("pi")
}

#[derive(Debug, Clone)]
pub struct CheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<String>,
}

fn fix_hint_for_binary(bin: &str) -> String {
    match bin {
        "git" => "install git (e.g. `apt install git` or `brew install git`) and ensure it is on PATH".into(),
        "pi" => "install pi-dev so `pi --version` works on PATH, or switch the phase runner in `~/.config/flow/config.toml`".into(),
        "codex" => "install Codex CLI so `codex --version` works on PATH, or switch the phase runner in `~/.config/flow/config.toml`".into(),
        "opencode" => "install OpenCode CLI so `opencode --version` works on PATH, or switch the phase runner in `~/.config/flow/config.toml`".into(),
        "agy" => "install Antigravity CLI so `agy --version` works on PATH, or switch the phase runner in `~/.config/flow/config.toml`".into(),
        "lens" => "install Lens CLI so `lens --version` works on PATH, or switch the phase runner in `~/.config/flow/config.toml`".into(),
        other => format!("install `{other}` and ensure `{other} --version` succeeds on PATH"),
    }
}

const BINARY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

async fn check_binary(bin: &str) -> (bool, String) {
    let mut child = match tokio::process::Command::new(bin)
        .arg("--version")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (false, format!("not found ({e})")),
    };
    let stdout_fut = crate::runners::tools::drain_limited(child.stdout.take(), 4096);
    let wait_fut = child.wait();
    match tokio::time::timeout(BINARY_CHECK_TIMEOUT, async {
        (stdout_fut.await, wait_fut.await)
    })
    .await
    {
        Ok((stdout, Ok(status))) if status.success() => {
            let ver = String::from_utf8_lossy(&stdout)
                .lines()
                .next()
                .unwrap_or("ok")
                .trim()
                .to_string();
            (true, ver)
        }
        Ok((_, Ok(status))) => (false, format!("exit {}", status.code().unwrap_or(1))),
        Ok((_, Err(e))) => (false, format!("not found ({e})")),
        Err(_) => (
            false,
            format!("timed out after {}s", BINARY_CHECK_TIMEOUT.as_secs()),
        ),
    }
}

async fn check_http(client: &reqwest::Client, url: &str) -> (bool, String) {
    match client.get(url).send().await {
        Ok(res) => (
            res.status().is_success(),
            format!("HTTP {}", res.status().as_u16()),
        ),
        Err(e) => (false, format!("unreachable ({e})")),
    }
}

pub async fn collect_checks(cfg: &ResolvedConfig) -> Vec<CheckItem> {
    let mut items = vec![CheckItem {
        name: "config".into(),
        ok: true,
        detail: format!(
            "project={}, profile={}",
            cfg.project_name, cfg.active_profile_name
        ),
        fix: None,
    }];

    if cfg.global.routing.is_configured() {
        let missing: Vec<String> = cfg
            .global
            .routing
            .referenced_targets()
            .into_iter()
            .filter(|(_, target)| {
                !cfg.global.profiles.contains_key(*target)
                    && !cfg.global.workflows.contains_key(*target)
            })
            .map(|(tier, target)| format!("{tier}='{target}'"))
            .collect();
        if missing.is_empty() {
            let summary = cfg
                .global
                .routing
                .referenced_targets()
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            items.push(CheckItem {
                name: "routing".into(),
                ok: true,
                detail: format!("{summary} (default={})", cfg.global.routing.default),
                fix: None,
            });
        } else {
            items.push(CheckItem {
                name: "routing".into(),
                ok: false,
                detail: format!("unknown routing target(s): {}", missing.join(", ")),
                fix: Some("Fix [routing] entries in ~/.config/flow/config.toml to reference valid profiles or workflows".into()),
            });
        }
    }

    // Always verify git is installed and usable.
    let (git_ok, git_det) = check_binary("git").await;
    items.push(CheckItem {
        name: "git".into(),
        ok: git_ok,
        detail: git_det,
        fix: (!git_ok).then(|| fix_hint_for_binary("git")),
    });

    // Check only CLI binaries used by active workflow/profile phases,
    // running checks concurrently while preserving deterministic sorted order.
    let binaries: Vec<&'static str> = required_binaries(cfg).into_iter().collect();
    if !binaries.is_empty() {
        let mut results: Vec<Option<CheckItem>> = vec![None; binaries.len()];
        let mut join_set = JoinSet::new();

        for (idx, bin) in binaries.into_iter().enumerate() {
            join_set.spawn(async move {
                let (ok, det) = check_binary(bin).await;
                let item = CheckItem {
                    name: format!("bin:{bin}"),
                    ok,
                    detail: det,
                    fix: (!ok).then(|| fix_hint_for_binary(bin)),
                };
                (idx, item)
            });
        }

        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, item)) = joined {
                results[idx] = Some(item);
            }
        }
        items.extend(results.into_iter().flatten());
    }

    // Check only native:<name> providers used by active workflow/profile phases,
    // issuing HTTP checks concurrently while preserving deterministic sorted order.
    let providers: Vec<String> = required_native_providers(cfg).into_iter().collect();
    if !providers.is_empty() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .ok();
        let mut results: Vec<Option<CheckItem>> = vec![None; providers.len()];
        let mut join_set = JoinSet::new();

        for (idx, name) in providers.into_iter().enumerate() {
            match cfg.global.providers.get(&name) {
                Some(prov) => {
                    let url = format!("{}/models", prov.base_url.trim_end_matches('/'));
                    let client_opt = client.clone();
                    join_set.spawn(async move {
                        let (ok, det) = match client_opt {
                            Some(ref c) => check_http(c, &url).await,
                            None => (false, "client init failed".into()),
                        };
                        let item = CheckItem {
                            name: format!("native:{name}"),
                            ok,
                            detail: format!("{url} -> {det}"),
                            fix: (!ok).then(|| {
                                format!(
                                    "start the server for `[providers.{name}]`, verify `curl -fsS {url}`, or update `base_url` in `~/.config/flow/config.toml`"
                                )
                            }),
                        };
                        (idx, item)
                    });
                }
                None => {
                    results[idx] = Some(CheckItem {
                        name: format!("native:{name}"),
                        ok: false,
                        detail: format!("provider '{name}' is not configured"),
                        fix: Some(format!(
                            "add `[providers.{name}]` with `base_url` to `~/.config/flow/config.toml` (or run `flow setup`)"
                        )),
                    });
                }
            }
        }

        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, item)) = joined {
                results[idx] = Some(item);
            }
        }
        items.extend(results.into_iter().flatten());
    }

    items
}

pub async fn run_doctor(cfg: &ResolvedConfig) -> Result<(), FlowError> {
    let items = collect_checks(cfg).await;

    println!("{}", color::banner("flow doctor:"));
    let mut failures = Vec::new();
    for item in &items {
        let mark = if item.ok {
            color::ok("[OK  ]")
        } else {
            color::warn("[FAIL]")
        };
        println!("  {mark} {:<18} {}", item.name, item.detail);
        if !item.ok {
            let msg = match &item.fix {
                Some(fix) => {
                    println!("         fix: {fix}");
                    format!("{}: {} (fix: {fix})", item.name, item.detail)
                }
                None => format!("{}: {}", item.name, item.detail),
            };
            failures.push(msg);
        }
    }

    if !failures.is_empty() {
        return Err(FlowError::Runner(failures.join("; ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ProfileConfig, ProviderConfig, WorkflowConfig};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn resolved(profile: ProfileConfig) -> ResolvedConfig {
        ResolvedConfig {
            global: Config::default(),
            project: Default::default(),
            active_workflow_name: None,
            active_workflow: None,
            active_profile_name: "test".into(),
            active_profile: profile,
            project_name: "test".into(),
        }
    }

    fn spawn_ok_models_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        thread::spawn(move || {
            for mut stream in listener.incoming().take(2).flatten() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}";
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://127.0.0.1:{}/v1", addr.port())
    }

    fn unused_local_base_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        format!("http://127.0.0.1:{port}/v1")
    }

    #[test]
    fn default_profile_uses_native_local_not_pi_dev() {
        let cfg = resolved(ProfileConfig::default());
        assert!(!pi_binary_required(&cfg));
        assert!(required_binaries(&cfg).is_empty());
        let native = required_native_providers(&cfg);
        assert!(native.contains("local"));
        assert_eq!(native.len(), 1);
    }

    #[test]
    fn pi_required_with_inline_model_suffix() {
        let p = ProfileConfig {
            runner: Some("pi-dev@some-model".to_string()),
            ..Default::default()
        };
        let cfg = resolved(p);
        assert!(pi_binary_required(&cfg));
        assert_eq!(
            required_binaries(&cfg).into_iter().collect::<Vec<_>>(),
            vec!["pi"]
        );
    }

    #[test]
    fn cli_runners_strip_model_and_deduplicate() {
        let mut global = Config::default();
        global.profiles.insert(
            "p_codex".into(),
            ProfileConfig {
                runner: Some("codex@gpt-5".into()),
                ..Default::default()
            },
        );
        global.profiles.insert(
            "p_opencode".into(),
            ProfileConfig {
                runner: Some("opencode@model-a".into()),
                ..Default::default()
            },
        );
        global.profiles.insert(
            "p_agy".into(),
            ProfileConfig {
                runner: Some("agy@flash".into()),
                ..Default::default()
            },
        );
        global.profiles.insert(
            "p_lens".into(),
            ProfileConfig {
                runner: Some("lens@default".into()),
                ..Default::default()
            },
        );
        let cfg = ResolvedConfig {
            global,
            project: Default::default(),
            active_workflow_name: Some("multi".into()),
            active_workflow: Some(WorkflowConfig {
                plan: "p_codex".into(),
                step: "p_opencode".into(),
                triage: "p_agy".into(),
                handoff: "p_lens".into(),
                complete: "p_codex".into(),
            }),
            active_profile_name: "p_codex".into(),
            active_profile: ProfileConfig {
                runner: Some("codex@gpt-5".into()),
                ..Default::default()
            },
            project_name: "test".into(),
        };
        let bins: Vec<&str> = required_binaries(&cfg).into_iter().collect();
        assert_eq!(bins, vec!["agy", "codex", "lens", "opencode"]);
        assert!(required_native_providers(&cfg).is_empty());
        assert!(!pi_binary_required(&cfg));
    }

    #[tokio::test]
    async fn doctor_always_checks_git_and_reports_reachable_native_provider() {
        let active_url = spawn_ok_models_server();
        let inactive_url = unused_local_base_url();

        let mut global = Config::default();
        global.providers.insert(
            "active".into(),
            ProviderConfig {
                base_url: active_url,
                ..Default::default()
            },
        );
        global.providers.insert(
            "inactive".into(),
            ProviderConfig {
                base_url: inactive_url,
                ..Default::default()
            },
        );
        let cfg = ResolvedConfig {
            global,
            project: Default::default(),
            active_workflow_name: None,
            active_workflow: None,
            active_profile_name: "test".into(),
            active_profile: ProfileConfig {
                runner: Some("native:active@some-model".into()),
                ..Default::default()
            },
            project_name: "test".into(),
        };

        let items = collect_checks(&cfg).await;
        let git_item = items
            .iter()
            .find(|i| i.name == "git")
            .expect("git check present");
        assert!(
            git_item.ok,
            "expected git to be available: {}",
            git_item.detail
        );

        let active_item = items
            .iter()
            .find(|i| i.name == "native:active")
            .expect("active native provider checked");
        assert!(
            active_item.ok,
            "expected active provider reachable: {}",
            active_item.detail
        );

        assert!(
            items.iter().all(|i| !i.name.contains("inactive")),
            "inactive provider must be skipped: {items:?}"
        );
        assert!(run_doctor(&cfg).await.is_ok());
    }

    #[tokio::test]
    async fn doctor_fails_with_actionable_error_for_unreachable_native_provider() {
        let down_url = unused_local_base_url();
        let mut global = Config::default();
        global.providers.insert(
            "down".into(),
            ProviderConfig {
                base_url: down_url,
                ..Default::default()
            },
        );
        let cfg = ResolvedConfig {
            global,
            project: Default::default(),
            active_workflow_name: None,
            active_workflow: None,
            active_profile_name: "test".into(),
            active_profile: ProfileConfig {
                runner: Some("native:down".into()),
                ..Default::default()
            },
            project_name: "test".into(),
        };

        let err = run_doctor(&cfg)
            .await
            .expect_err("unreachable provider must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("native:down"),
            "error should mention provider: {msg}"
        );
        assert!(
            msg.contains("curl -fsS"),
            "error should include actionable fix command: {msg}"
        );
    }

    #[tokio::test]
    async fn doctor_fails_with_actionable_error_for_unconfigured_native_provider() {
        let cfg = resolved(ProfileConfig {
            runner: Some("native:missing".into()),
            ..Default::default()
        });

        let err = run_doctor(&cfg)
            .await
            .expect_err("unconfigured provider must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("native:missing"),
            "error should mention provider: {msg}"
        );
        assert!(
            msg.contains("[providers.missing]"),
            "error should include config hint: {msg}"
        );
    }
}
