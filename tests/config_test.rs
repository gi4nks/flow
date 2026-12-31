use std::fs;

use flow::cli::context_options_from;
use flow::config::{
    apply_phase_profile_overrides, apply_profile_override, apply_workflow_override,
    effective_max_turns_for_profile, effective_max_turns_per_step, init_project_config,
    load_resolved_config, max_prompt_tokens_for_phase, provider_for_phase, setup_global_config,
    startup_details, timeout_sec_for_phase, upgrade_global_config, Config, ContextConfig, HookMode,
    ProjectConfig, LOCAL_PROFILE_MAX_TURNS_PER_STEP,
};
use flow::runners::native::MAX_TOOL_TURNS_SAFETY_CAP;
use flow::runners::PhaseKind;
use flow::ui::format_startup_header_with_details;

#[test]
fn hooks_config_defaults_parsing_and_unknown_field_rejection() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write global");

    // (a) When [hooks] is omitted, all hooks default to unconfigured (silent).
    fs::write(dir.path().join(".flow.toml"), "project = \"hooks\"\n").expect("write project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("should load");
    assert_eq!(resolved.global.hooks, Default::default());
    for hook in [
        &resolved.global.hooks.pre_exec,
        &resolved.global.hooks.post_plan,
        &resolved.global.hooks.pre_complete,
        &resolved.global.hooks.memory_cmd,
    ] {
        assert!(!hook.is_configured(), "unconfigured hook must stay silent");
    }

    // (b) A configured [hooks] section is parsed with per-hook settings.
    fs::write(
        &global_path,
        r#"
[hooks.pre_exec]
command = "flow-policy check"
mode = "enforce"
timeout_sec = 5
max_output_bytes = 4096
fail_open = false

[hooks.post_plan]
command = "notify plan"
mode = "observe"

[hooks.pre_complete]
command = "echo done"

[hooks.memory_cmd]
command = "flow memory"
mode = "observe"
"#,
    )
    .expect("write global hooks");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("should load hooks");
    assert!(resolved.global.hooks.pre_exec.is_configured());
    assert_eq!(resolved.global.hooks.pre_exec.timeout_sec, 5);
    assert_eq!(resolved.global.hooks.pre_exec.max_output_bytes, 4096);
    assert!(!resolved.global.hooks.pre_exec.fail_open);
    assert_eq!(resolved.global.hooks.post_plan.mode, HookMode::Observe);
    assert_eq!(resolved.global.hooks.pre_exec.mode, HookMode::Enforce);

    // (c) Unknown fields inside [hooks.*] must fail with an actionable error.
    fs::write(
        &global_path,
        "[hooks.pre_exec]\ncommand = \"x\"\nbogus_field = true\n",
    )
    .expect("write bad hooks");
    let err = load_resolved_config(Some(&global_path), dir.path()).expect_err("must reject");
    assert!(matches!(err, FlowError::Config(_)));
    assert!(err.to_string().contains("bogus_field"), "got: {err}");
}

use flow::error::FlowError;
use tempfile::tempdir;

#[test]
fn rejects_unknown_fields_in_global_and_project_toml() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "unknown_key = 123\n").expect("write global");

    let err = load_resolved_config(Some(&global_path), dir.path()).expect_err("should fail");
    assert!(matches!(err, FlowError::Config(_)));
    assert!(err.to_string().contains("unknown_key"));

    let valid_global = dir.path().join("valid.toml");
    fs::write(&valid_global, "").expect("write valid");
    fs::write(dir.path().join(".flow.toml"), "bogus = true\n").expect("write project");

    let err2 = load_resolved_config(Some(&valid_global), dir.path()).expect_err("should fail");
    assert!(matches!(err2, FlowError::Config(_)));
    assert!(err2.to_string().contains("bogus"));
}

#[test]
fn project_config_overrides_global_profile_and_settings() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[profiles.custom]
runner = "pi-dev"
max_skills_per_step = 2
max_files_per_step = 2
max_steps = 5
"#,
    )
    .expect("write global");

    fs::write(
        dir.path().join(".flow.toml"),
        r#"
project = "my-app"
profile = "custom"
pinned_skills = ["app-blueprint"]

[verify]
gate = "npm test"
"#,
    )
    .expect("write project");

    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("should load");
    assert_eq!(resolved.project_name, "my-app");
    assert_eq!(resolved.active_profile_name, "custom");
    assert_eq!(resolved.active_profile.max_steps, 5);
    assert_eq!(resolved.project.pinned_skills, vec!["app-blueprint"]);
    assert_eq!(resolved.project.verify.gate.as_deref(), Some("npm test"));
}

#[test]
fn context_config_rejects_unknown_fields_and_defaults_when_omitted() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write global");

    // (a) Unknown field inside [context] must fail with FlowError::Config mentioning the key.
    fs::write(
        dir.path().join(".flow.toml"),
        "[context]\nsome_unknown_field = true\n",
    )
    .expect("write project");

    let err = load_resolved_config(Some(&global_path), dir.path()).expect_err("should fail");
    assert!(matches!(err, FlowError::Config(_)));
    assert!(err.to_string().contains("some_unknown_field"));

    // (b) When [context] is omitted, defaults are used.
    fs::write(dir.path().join(".flow.toml"), "project = \"defaults\"\n").expect("rewrite");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("should load");
    let defaults = ContextConfig::default();
    assert_eq!(resolved.project.context, defaults);
    assert_eq!(resolved.project.context.file, "CONTEXT.md");
    assert_eq!(resolved.project.context.adr_dir, "docs/adr");
    assert_eq!(resolved.project.context.max_lines, 150);
    assert_eq!(resolved.project.context.max_tokens, 3500);
    assert_eq!(resolved.project.context.max_rule_tokens, 600);
    assert!(resolved.project.context.rules.is_empty());
    assert_eq!(resolved.project.context.adr_template, None);
}

#[test]
fn init_project_config_is_idempotent_unless_forced() {
    let dir = tempdir().expect("tempdir");
    let path = init_project_config(dir.path(), false).expect("first init");
    assert!(path.is_file());
    assert!(path.ends_with(".flow.toml"));

    let err = init_project_config(dir.path(), false).expect_err("second init without force");
    assert!(matches!(err, FlowError::Usage(_)));

    let path2 = init_project_config(dir.path(), true).expect("forced init");
    assert_eq!(path, path2);
}

#[test]
fn setup_global_config_creates_valid_default_and_respects_force() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");

    let created = setup_global_config(&cfg_path, false).expect("first setup");
    assert!(created.is_file());
    assert!(dir.path().join("flow").join("prompts").is_dir());

    let err = setup_global_config(&cfg_path, false).expect_err("second setup without force");
    assert!(matches!(err, FlowError::Usage(_)));

    let created2 = setup_global_config(&cfg_path, true).expect("forced setup");
    assert_eq!(created, created2);

    let resolved = load_resolved_config(Some(&cfg_path), dir.path()).expect("should parse");
    assert_eq!(resolved.active_profile_name, "local-fast");
    assert_eq!(
        resolved.active_profile.runner.as_deref(),
        Some("native:local")
    );
    assert_eq!(
        resolved.global.providers["local"].base_url,
        "http://127.0.0.1:11434/v1"
    );
    assert_eq!(resolved.active_profile.step_thinking, "minimal");
    assert!(resolved.global.profiles.contains_key("agy"));
    assert_eq!(resolved.project.git.merge_strategy, "no-ff");
    assert_eq!(
        resolved.project.complete.steps,
        vec!["verify", "archive", "commit", "merge", "push", "deploy", "health"]
    );
}

#[test]
fn setup_global_config_works_without_pi_dev_or_agy() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");

    setup_global_config(&cfg_path, false).expect("setup");
    let raw = fs::read_to_string(&cfg_path).expect("read config");
    for expected in [
        "Ollama",
        "OpenAI-compatible",
        "[profiles.codex]",
        "[profiles.opencode]",
        "[profiles.pi-dev]",
    ] {
        assert!(
            raw.contains(expected),
            "expected commented block containing '{expected}'"
        );
    }

    let resolved = load_resolved_config(Some(&cfg_path), dir.path()).expect("load");
    assert_eq!(resolved.active_workflow_name.as_deref(), Some("local"));
    assert_eq!(
        resolved.global.profiles["local-fast"].runner.as_deref(),
        Some("native:local")
    );
    assert_eq!(
        resolved.global.providers["local"].base_url,
        "http://127.0.0.1:11434/v1"
    );

    let router = flow::engine::router::PhaseRouter::from_config(&resolved)
        .expect("router must build without pi-dev or agy");
    for phase in [
        PhaseKind::Plan,
        PhaseKind::Step,
        PhaseKind::Triage,
        PhaseKind::Handoff,
        PhaseKind::Complete,
    ] {
        let name = router.for_phase(phase).name();
        assert_eq!(name, "native:local", "{phase:?}");
        assert_ne!(name, "pi-dev");
        assert_ne!(name, "agy");
    }
}

#[test]
fn upgrade_global_config_preserves_custom_providers_and_profiles() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).expect("mkdir");
    fs::write(
        &cfg_path,
        r#"
[providers.custom]
type = "openai-compat"
base_url = "http://127.0.0.1:8002/v1"
model = "local-model"
context_window = 131072
max_prompt_tokens = 28000

[profiles.local-fast]
runner = "pi-dev"
max_files_per_step = 3
"#,
    )
    .expect("write legacy config");

    let (_path, notes) = upgrade_global_config(&cfg_path).expect("upgrade");
    assert!(notes.iter().any(|n| n.contains("agy")));

    let resolved = load_resolved_config(Some(&cfg_path), dir.path()).expect("reload");
    assert!(resolved.global.providers.contains_key("custom"));
    assert_eq!(
        resolved.global.providers["custom"].base_url,
        "http://127.0.0.1:8002/v1"
    );
    assert!(resolved.global.profiles.contains_key("agy"));
    assert!(resolved.global.workflows.contains_key("local"));
    assert!(resolved.global.workflows.contains_key("hybrid"));
    assert!(resolved.global.workflows.contains_key("agy"));
    assert_eq!(resolved.active_profile_name, "local-fast");
}

#[test]
fn upgrade_global_config_rejects_legacy_sections_with_actionable_error() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).expect("mkdir");

    for legacy in [
        "[harriet]\nenabled = true\n",
        "[integrations.picot]\nurl = \"http://x\"\n",
    ] {
        fs::write(&cfg_path, legacy).expect("write legacy config");
        let err = upgrade_global_config(&cfg_path).expect_err("legacy section must fail");
        let msg = err.to_string();
        assert!(matches!(err, FlowError::Config(_)));
        assert!(
            msg.contains("[hooks]"),
            "error should point to [hooks]: {msg}"
        );
        // File must be left untouched so no user settings are lost.
        assert_eq!(fs::read_to_string(&cfg_path).expect("read"), legacy);
    }
}

#[test]
fn complete_only_provider_does_not_override_plan_and_step_limits() {
    // Regression guard for the `used_provider` semantics: a provider configured
    // only for the `complete` phase (here `slow`) must never override the
    // timeout/prompt-token limits of phases served by other profiles.
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.slow]
base_url = "http://slow:8000/v1"
model = "slow-model"
timeout_sec = 999
max_prompt_tokens = 99_999

[providers.fast]
base_url = "http://fast:8000/v1"
model = "fast-model"
timeout_sec = 42
max_prompt_tokens = 3_000

[profiles.plan-fast]
runner = "native:fast"

[profiles.step-fast]
runner = "native:fast"

[profiles.complete-slow]
runner = "native:slow"

[workflows.split]
plan = "plan-fast"
step = "step-fast"
triage = "step-fast"
handoff = "step-fast"
complete = "complete-slow"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"split\"\nworkflow = \"split\"\n",
    )
    .expect("write project");

    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert!(resolved.active_workflow.is_some());

    // plan/step (and triage/handoff) resolve to the `fast` provider only.
    for phase in [
        PhaseKind::Plan,
        PhaseKind::Step,
        PhaseKind::Triage,
        PhaseKind::Handoff,
    ] {
        let provider = provider_for_phase(&resolved, phase).expect("phase provider");
        assert_eq!(
            provider.model, "fast-model",
            "phase {phase:?} must use fast"
        );
        assert_eq!(timeout_sec_for_phase(&resolved, phase), 42);
        assert_eq!(max_prompt_tokens_for_phase(&resolved, phase), 3_000);
    }

    // The `complete` phase keeps its own provider; it stays isolated.
    assert_eq!(
        provider_for_phase(&resolved, PhaseKind::Complete)
            .expect("complete provider")
            .model,
        "slow-model"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Complete), 999);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Complete),
        99_999
    );
}

#[test]
fn profile_override_under_workflow_clears_workflow_and_scopes_provider_limits() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.slow]
base_url = "http://slow:8000/v1"
model = "slow-model"
timeout_sec = 600
max_prompt_tokens = 16000

[providers.fast]
base_url = "http://fast:8000/v1"
model = "fast-model"
timeout_sec = 60
max_prompt_tokens = 4000

[profiles.pi-plan]
runner = "native:slow"

[profiles.pi-step]
runner = "native:fast"

[workflows.hybrid]
plan = "pi-plan"
step = "pi-step"
triage = "pi-step"
handoff = "pi-step"
complete = "pi-step"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"t\"\nworkflow = \"hybrid\"\n",
    )
    .expect("write project");

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert!(resolved.active_workflow.is_some());

    // Workflow active: the plan phase is served by `native:slow` (pi-plan
    // profile), even though `fast` exists in the same config.
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Plan), 600);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Plan),
        16_000
    );

    // CLI profile override under an active workflow clears the workflow and
    // updates project fields so the banner reflects the real profile.
    apply_profile_override(&mut resolved, Some("pi-step".into())).expect("override");
    assert!(resolved.active_workflow.is_none());
    assert!(resolved.active_workflow_name.is_none());
    assert_eq!(resolved.active_profile_name, "pi-step");
    assert_eq!(resolved.project.workflow, None);
    assert_eq!(resolved.project.profile.as_deref(), Some("pi-step"));

    // Provider limits now come only from the single runner of the new profile.
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Step), 60);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Step),
        4_000
    );

    // Unknown profile still fails.
    let err =
        apply_profile_override(&mut resolved, Some("nope".into())).expect_err("unknown profile");
    assert!(err.to_string().contains("nope"));
}

#[test]
fn effective_max_turns_per_step_resolves_overrides_below_and_above_default() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write global");

    // Below the default 25: the project override wins.
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"turns\"\nmax_turns_per_step = 2\n",
    )
    .expect("write project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load low cap");
    assert_eq!(resolved.project.max_turns_per_step, Some(2));
    assert_eq!(effective_max_turns_per_step(&resolved.project), 2);

    // Above the default 25: still honored (clamped only by the safety cap).
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"turns\"\nmax_turns_per_step = 30\n",
    )
    .expect("rewrite project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load high cap");
    assert_eq!(resolved.project.max_turns_per_step, Some(30));
    assert_eq!(effective_max_turns_per_step(&resolved.project), 30);

    // Omitted: falls back to the default 25.
    fs::write(dir.path().join(".flow.toml"), "project = \"turns\"\n").expect("rewrite project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load default");
    assert_eq!(resolved.project.max_turns_per_step, None);
    assert_eq!(effective_max_turns_per_step(&resolved.project), 25);
}

#[test]
fn precedence_cli_over_project_toml_over_global_defaults() {
    // Precedence under test: CLI flags > `.flow.toml` > global defaults.
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[profiles.local-fast]
runner = "pi-dev"

[profiles.custom]
runner = "pi-dev"
max_steps = 9

[profiles.cli-win]
runner = "pi-dev"

[workflows.alt]
plan = "custom"
step = "custom"
triage = "custom"
handoff = "custom"
complete = "custom"

[workflows.alt2]
plan = "cli-win"
step = "cli-win"
triage = "cli-win"
handoff = "cli-win"
complete = "cli-win"
"#,
    )
    .expect("write global");

    // (a) Global-only: falls back to the built-in default profile.
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load global");
    assert_eq!(resolved.active_profile_name, "local-fast");
    assert!(resolved.active_workflow.is_none());

    // (b) `.flow.toml` profile beats the global default profile.
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"prec\"\nprofile = \"custom\"\n",
    )
    .expect("write project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load proj");
    assert_eq!(resolved.active_profile_name, "custom");
    assert_eq!(resolved.active_profile.max_steps, 9);

    // (c) `.flow.toml` workflow beats `.flow.toml` profile.
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"prec\"\nprofile = \"custom\"\nworkflow = \"alt\"\n",
    )
    .expect("rewrite project");
    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load wf");
    assert_eq!(resolved.active_workflow_name.as_deref(), Some("alt"));
    assert_eq!(resolved.active_profile_name, "custom");

    // (d) CLI `--workflow` beats `.flow.toml` workflow.
    apply_workflow_override(&mut resolved, Some("alt2".into())).expect("cli workflow");
    assert_eq!(resolved.active_workflow_name.as_deref(), Some("alt2"));
    assert_eq!(resolved.active_profile_name, "cli-win");
    assert_eq!(resolved.project.workflow.as_deref(), Some("alt2"));

    // (e) CLI `--profile` beats the workflow (from config or CLI), clearing it.
    apply_profile_override(&mut resolved, Some("cli-win".into())).expect("cli profile");
    assert!(resolved.active_workflow.is_none());
    assert!(resolved.active_workflow_name.is_none());
    assert_eq!(resolved.active_profile_name, "cli-win");
    assert_eq!(resolved.project.workflow, None);

    // (f) Unknown names on every CLI override surface a clear error.
    let err = apply_workflow_override(&mut resolved, Some("nope".into())).expect_err("wf");
    assert!(err.to_string().contains("nope"));
    let err = apply_profile_override(&mut resolved, Some("nope".into())).expect_err("prof");
    assert!(err.to_string().contains("nope"));
    let err =
        apply_phase_profile_overrides(&mut resolved, Some("nope".into()), None).expect_err("plan");
    assert!(err.to_string().contains("nope"));
    let err =
        apply_phase_profile_overrides(&mut resolved, None, Some("nope".into())).expect_err("step");
    assert!(err.to_string().contains("nope"));
}

#[test]
fn cli_phase_profile_overrides_rewire_workflow_with_isolated_limits() {
    // `--plan-profile` / `--step-profile` rewire individual workflow phases and
    // bring their own per-phase provider limits, without leaking into other phases.
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.a]
base_url = "http://a:8000/v1"
model = "a-model"
timeout_sec = 111
max_prompt_tokens = 1_111

[providers.b]
base_url = "http://b:8000/v1"
model = "b-model"
timeout_sec = 222
max_prompt_tokens = 2_222

[providers.c]
base_url = "http://c:8000/v1"
model = "c-model"
timeout_sec = 333
max_prompt_tokens = 3_333

[profiles.plan-a]
runner = "native:a"

[profiles.step-b]
runner = "native:b"

[profiles.step-c]
runner = "native:c"

[workflows.mixed]
plan = "step-b"
step = "step-b"
triage = "step-b"
handoff = "step-b"
complete = "step-b"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"mix\"\nworkflow = \"mixed\"\n",
    )
    .expect("write project");

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    // Baseline: every phase on provider `b`.
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Plan), 222);

    // CLI `--plan-profile plan-a` rewires only the plan phase.
    apply_phase_profile_overrides(&mut resolved, Some("plan-a".into()), None).expect("plan");
    assert_eq!(
        resolved.active_workflow.as_ref().expect("wf").plan,
        "plan-a"
    );
    assert_eq!(
        provider_for_phase(&resolved, PhaseKind::Plan)
            .expect("plan provider")
            .model,
        "a-model"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Plan), 111);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Plan),
        1_111
    );

    // Step and complete phases keep provider `b` limits (isolation).
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Step), 222);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Complete),
        2_222
    );

    // CLI `--step-profile step-c` rewires the step phase independently.
    apply_phase_profile_overrides(&mut resolved, None, Some("step-c".into())).expect("step");
    assert_eq!(
        resolved.active_workflow.as_ref().expect("wf").step,
        "step-c"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Step), 333);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Step),
        3_333
    );
    // Plan stays on provider `a`; complete untouched.
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Plan), 111);
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Complete), 222);
}

#[test]
fn upgrade_global_config_migrates_legacy_phase_runner_keys_into_workflow() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).expect("mkdir");
    fs::write(
        &cfg_path,
        r#"
[providers.plan-llm]
base_url = "http://plan:8000/v1"
model = "plan-model"

[providers.step-llm]
base_url = "http://step:8000/v1"
model = "step-model"

[profiles.planner]
runner = "native:plan-llm"

[profiles.stepper]
runner = "native:step-llm"

[profiles.custom]
runner = "native:step-llm"
plan_runner = "native:plan-llm"
step_runner = "stepper"
triage_runner = "native:step-llm"
handoff_runner = "stepper"
complete_runner = "native:plan-llm"
"#,
    )
    .expect("write legacy config");

    let (_path, notes) = upgrade_global_config(&cfg_path).expect("upgrade");
    assert!(
        notes
            .iter()
            .any(|n| n.contains("[workflows.custom]") && n.contains("migrated")),
        "expected migration note, got: {notes:?}"
    );

    let upgraded_raw = fs::read_to_string(&cfg_path).expect("read upgraded");
    assert!(
        !upgraded_raw.contains("plan_runner")
            && !upgraded_raw.contains("step_runner")
            && !upgraded_raw.contains("triage_runner")
            && !upgraded_raw.contains("handoff_runner")
            && !upgraded_raw.contains("complete_runner"),
        "legacy *_runner keys must be removed:\n{upgraded_raw}"
    );

    let resolved = load_resolved_config(Some(&cfg_path), dir.path()).expect("reload");
    let wf = resolved
        .global
        .workflows
        .get("custom")
        .expect("migrated [workflows.custom]");
    assert_eq!(wf.plan, "planner");
    assert_eq!(wf.step, "stepper");
    assert_eq!(wf.handoff, "stepper");
    assert_eq!(wf.complete, "planner");
}

#[test]
fn upgrade_global_config_rejects_unmappable_legacy_runner_key_without_modifying_file() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).expect("mkdir");
    let legacy = r#"
[profiles.custom]
runner = "pi-dev"
plan_runner = "native:does-not-exist"
"#;
    fs::write(&cfg_path, legacy).expect("write legacy config");

    let err = upgrade_global_config(&cfg_path).expect_err("unmappable *_runner must fail");
    let msg = err.to_string();
    assert!(matches!(err, FlowError::Config(_)));
    assert!(msg.contains("plan_runner"), "missing key in error: {msg}");
    assert!(
        msg.contains("native:does-not-exist"),
        "missing spec in error: {msg}"
    );
    assert!(
        msg.contains("[workflows.custom]"),
        "missing workflow guidance in error: {msg}"
    );
    // File must remain untouched when migration fails.
    assert_eq!(fs::read_to_string(&cfg_path).expect("read"), legacy);
}

#[test]
fn cli_phase_profile_overrides_without_workflow_isolate_plan_and_step_limits() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.base]
base_url = "http://base:8000/v1"
model = "base-model"
timeout_sec = 50
max_prompt_tokens = 5_000

[providers.planner]
base_url = "http://planner:8000/v1"
model = "plan-model"
timeout_sec = 180
max_prompt_tokens = 12_000

[providers.stepper]
base_url = "http://stepper:8000/v1"
model = "step-model"
timeout_sec = 90
max_prompt_tokens = 6_000

[profiles.base]
runner = "native:base"

[profiles.plan-prof]
runner = "native:planner"

[profiles.step-prof]
runner = "native:stepper"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"no-wf\"\nprofile = \"base\"\n",
    )
    .expect("write project");

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert!(resolved.active_workflow.is_none());

    // Apply both --plan-profile and --step-profile with no active workflow.
    apply_phase_profile_overrides(
        &mut resolved,
        Some("plan-prof".into()),
        Some("step-prof".into()),
    )
    .expect("apply phase overrides");

    let wf = resolved
        .active_workflow
        .as_ref()
        .expect("implicit workflow materialized");
    assert_eq!(wf.plan, "plan-prof");
    assert_eq!(wf.step, "step-prof");
    assert_eq!(wf.complete, "base");

    // Plan phase uses planner provider limits.
    assert_eq!(
        provider_for_phase(&resolved, PhaseKind::Plan)
            .expect("plan provider")
            .model,
        "plan-model"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Plan), 180);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Plan),
        12_000
    );

    // Step phase uses stepper provider limits.
    assert_eq!(
        provider_for_phase(&resolved, PhaseKind::Step)
            .expect("step provider")
            .model,
        "step-model"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Step), 90);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Step),
        6_000
    );

    // Unoverridden phases stay seeded with the base profile limits.
    assert_eq!(
        provider_for_phase(&resolved, PhaseKind::Complete)
            .expect("complete provider")
            .model,
        "base-model"
    );
    assert_eq!(timeout_sec_for_phase(&resolved, PhaseKind::Complete), 50);
    assert_eq!(
        max_prompt_tokens_for_phase(&resolved, PhaseKind::Complete),
        5_000
    );
}

#[test]
fn provider_config_defaults_max_tokens_and_cache_prompt_serialization() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write global");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    let local = resolved.global.providers.get("local").expect("local");
    assert_eq!(local.max_tokens, 8192);
    assert_eq!(local.cache_prompt, None);

    // Omitted from JSON when None.
    let json_none = serde_json::to_value(local).expect("serialize none");
    assert!(json_none.get("cache_prompt").is_none());

    // Parsed and serialized when set to Some(true).
    fs::write(
        &global_path,
        r#"
[providers.cached]
base_url = "http://127.0.0.1:8000/v1"
model = "m"
cache_prompt = true
"#,
    )
    .expect("write cached");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load cached");
    let cached = resolved.global.providers.get("cached").expect("cached");
    assert_eq!(cached.cache_prompt, Some(true));
    let json_some = serde_json::to_value(cached).expect("serialize some");
    assert_eq!(
        json_some.get("cache_prompt"),
        Some(&serde_json::Value::Bool(true))
    );
}

#[test]
fn init_project_config_guardrails_parse_at_root_before_any_table() {
    let dir = tempdir().expect("tempdir");
    let path = init_project_config(dir.path(), false).expect("init");
    let raw = fs::read_to_string(&path).expect("read .flow.toml");

    let first_table = raw
        .lines()
        .position(|line| line.starts_with('['))
        .expect("generated config must have a table header");
    let (root, _) = raw.split_at(
        raw.lines()
            .take(first_table)
            .map(|line| line.len() + 1)
            .sum::<usize>(),
    );
    assert!(
        root.contains("# max_turns_per_step = 25"),
        "root guardrail comment must precede every [table]:\n{raw}"
    );
    assert!(
        root.contains("# plan_gate_mode = \"warn\""),
        "root guardrail comment must precede every [table]:\n{raw}"
    );
    assert!(
        root.contains("[verify]") && root.contains("uncomment inside [verify], not at root"),
        "the [verify] note must be marked as belonging to [verify]:\n{raw}"
    );

    // Simulate a user uncommenting the two emitted root keys with custom values.
    let rewritten = raw
        .lines()
        .map(|line| {
            if line.starts_with("# max_turns_per_step =") {
                "max_turns_per_step = 60".to_string()
            } else if line.starts_with("# plan_gate_mode =") {
                "plan_gate_mode = \"block\"".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rewritten.contains("[context.rules]"),
        "generated config must keep its [context.rules] table:\n{rewritten}"
    );
    let rewritten = rewritten.replacen(
        "[context.rules]",
        "[context.rules]\n\"src/**\" = \"Keep code minimal.\"",
        1,
    );
    fs::write(&path, rewritten).expect("write uncommented config");

    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write empty global");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert_eq!(resolved.project.max_turns_per_step, Some(60));
    assert_eq!(resolved.project.plan_gate_mode, Some("block".into()));
    assert_eq!(
        resolved
            .project
            .context
            .rules
            .get("src/**")
            .map(String::as_str),
        Some("Keep code minimal.")
    );
}

#[test]
fn setup_global_config_has_no_misleading_project_level_guardrails() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    setup_global_config(&cfg_path, false).expect("setup");
    let raw = fs::read_to_string(&cfg_path).expect("read config");

    let root_section = raw.split('[').next().unwrap_or("");
    assert!(
        !root_section.contains("max_turns_per_step") && !root_section.contains("plan_gate_mode"),
        "global config must not carry project-level root guardrails:\n{raw}"
    );
    load_resolved_config(Some(&cfg_path), dir.path()).expect("should parse");
}

#[test]
fn startup_details_renders_local_native_and_opencode_models() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.local]
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"

[profiles.local-fast]
runner = "native:local"

[profiles.opencode]
runner = "opencode"
model = "opencode/hy4-flash-free"

[profiles.oc-inline]
runner = "opencode@ollama/qwen3:32b"
model = "unused-profile-model"

[profiles.oc-profile]
runner = "opencode"
model = "qwen3:32b"

[profiles.oc-nomodel]
runner = "opencode"

[profiles.broken-native]
runner = "native:ghost"
model = "ignored-profile-model"
"#,
    )
    .expect("write global");
    fs::write(dir.path().join(".flow.toml"), "profile = \"local-fast\"\n").expect("write project");

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    let expected_local =
        "profile: local-fast · native:local · unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M";
    assert_eq!(startup_details(&resolved, PhaseKind::Step), expected_local);
    assert_eq!(startup_details(&resolved, PhaseKind::Plan), expected_local);

    // CLI --profile opencode: runner equals profile name, so only the model follows.
    apply_profile_override(&mut resolved, Some("opencode".into())).expect("opencode override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: opencode · opencode/hy4-flash-free"
    );

    apply_profile_override(&mut resolved, Some("oc-inline".into())).expect("inline override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: oc-inline · opencode@ollama/qwen3:32b · ollama/qwen3:32b"
    );

    apply_profile_override(&mut resolved, Some("oc-profile".into())).expect("profile override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: oc-profile · opencode · qwen3:32b"
    );

    apply_profile_override(&mut resolved, Some("oc-nomodel".into())).expect("nomodel override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: oc-nomodel · opencode"
    );

    // A native runner with an unknown provider must not fall back to profile.model.
    apply_profile_override(&mut resolved, Some("broken-native".into())).expect("native override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: broken-native · native:ghost"
    );
}

#[test]
fn startup_details_isolates_hybrid_phase_providers_and_honors_profile_override() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[providers.parmenide]
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"

[providers.plan-prov]
model = "plan-only-model"

[providers.step-prov]
model = "step-only-model"

[providers.other-prov]
model = "other-only-model"

[profiles.local-native]
runner = "native:parmenide"

[profiles.plan-p]
runner = "native:plan-prov"

[profiles.step-p]
runner = "native:step-prov"

[profiles.other-p]
runner = "native:other-prov"

[workflows.local-native]
plan = "local-native"
step = "local-native"
triage = "local-native"
handoff = "local-native"
complete = "local-native"

[workflows.hybrid]
plan = "plan-p"
step = "step-p"
triage = "step-p"
handoff = "step-p"
complete = "step-p"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "workflow = \"local-native\"\n",
    )
    .expect("write project");

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    let step = startup_details(&resolved, PhaseKind::Step);
    let plan = startup_details(&resolved, PhaseKind::Plan);
    assert_eq!(
        step,
        "step: native:parmenide · unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M | plan: same"
    );
    // `flow analyze` renders the PLAN-phase detail line.
    assert_eq!(
        plan,
        "plan: native:parmenide · unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"
    );
    for line in [&step, &plan] {
        assert!(
            !line.contains("workflow=") && !line.contains("profile="),
            "{line}"
        );
    }

    apply_workflow_override(&mut resolved, Some("hybrid".into())).expect("--workflow hybrid");
    let plan = startup_details(&resolved, PhaseKind::Plan);
    let step = startup_details(&resolved, PhaseKind::Step);
    assert_eq!(plan, "plan: native:plan-prov · plan-only-model");
    assert_eq!(
        step,
        "step: native:step-prov · step-only-model | plan: native:plan-prov · plan-only-model"
    );
    assert!(!plan.contains("step-only-model") && !plan.contains("other-only-model"));
    assert!(!step.contains("other-only-model"));

    apply_profile_override(&mut resolved, Some("other-p".into())).expect("--profile override");
    assert_eq!(
        startup_details(&resolved, PhaseKind::Step),
        "profile: other-p · native:other-prov · other-only-model"
    );
}

#[test]
fn plan_header_startup_details_follow_cli_routing_over_project_profile() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[profiles.local-fast]
runner = "pi-dev"

[profiles.opencode]
runner = "opencode"
model = "opencode/hy4-flash-free"

[workflows.opencode]
plan = "opencode"
step = "opencode"
triage = "opencode"
handoff = "opencode"
complete = "opencode"
"#,
    )
    .expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"sunflower\"\nprofile = \"local-fast\"\n",
    )
    .expect("write project");

    // CLI --workflow opencode in main.rs override order: the carried startup
    // details must reflect the real opencode routing, not project.profile.
    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    apply_workflow_override(&mut resolved, Some("opencode".into())).expect("--workflow");
    apply_profile_override(&mut resolved, None).expect("--profile");
    apply_phase_profile_overrides(&mut resolved, None, None).expect("phase profiles");
    let opts = context_options_from(&resolved);
    let header = format_startup_header_with_details(
        "opencode",
        &opts.project_name,
        opts.startup_details.as_deref(),
    );
    assert_eq!(header.lines().count(), 2, "{header}");
    assert!(header.contains("opencode"), "{header}");
    assert!(header.contains("opencode/hy4-flash-free"), "{header}");
    assert!(!header.contains("pi-dev"), "{header}");
    assert!(!header.contains("profile:"), "{header}");
    assert_eq!(
        opts.startup_details.as_deref(),
        Some("step: opencode · opencode/hy4-flash-free | plan: same")
    );
    // `flow analyze` renders the PLAN-phase detail line.
    assert_eq!(
        startup_details(&resolved, PhaseKind::Plan),
        "plan: opencode · opencode/hy4-flash-free"
    );

    // CLI --profile local-fast keeps the profile-only detail line.
    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("reload");
    apply_workflow_override(&mut resolved, None).expect("--workflow");
    apply_profile_override(&mut resolved, Some("local-fast".into())).expect("--profile");
    apply_phase_profile_overrides(&mut resolved, None, None).expect("phase profiles");
    let opts = context_options_from(&resolved);
    assert_eq!(
        opts.startup_details.as_deref(),
        Some("profile: local-fast · pi-dev")
    );

    // Implicit workflow from --plan-profile / --step-profile must be reflected
    // in both the carried detail line and the `flow analyze` PLAN line.
    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("reload");
    apply_workflow_override(&mut resolved, None).expect("--workflow");
    apply_profile_override(&mut resolved, None).expect("--profile");
    apply_phase_profile_overrides(&mut resolved, Some("opencode".into()), None)
        .expect("--plan-profile");
    let opts = context_options_from(&resolved);
    assert_eq!(
        opts.startup_details.as_deref(),
        Some("step: pi-dev | plan: opencode · opencode/hy4-flash-free")
    );
    assert_eq!(
        startup_details(&resolved, PhaseKind::Plan),
        "plan: opencode · opencode/hy4-flash-free"
    );

    let mut resolved = load_resolved_config(Some(&global_path), dir.path()).expect("reload");
    apply_workflow_override(&mut resolved, None).expect("--workflow");
    apply_profile_override(&mut resolved, None).expect("--profile");
    apply_phase_profile_overrides(&mut resolved, None, Some("opencode".into()))
        .expect("--step-profile");
    let opts = context_options_from(&resolved);
    assert_eq!(
        opts.startup_details.as_deref(),
        Some("step: opencode · opencode/hy4-flash-free | plan: pi-dev")
    );
}

#[test]
fn local_profile_turn_budget_defaults() {
    assert_eq!(LOCAL_PROFILE_MAX_TURNS_PER_STEP, 40);
    let defaults = Config::default();
    for name in ["local-fast", "local-native"] {
        let profile = defaults.profiles.get(name).expect("default profile");
        assert_eq!(profile.runner.as_deref(), Some("native:local"));
        assert_eq!(profile.max_turns_per_step, Some(40));
    }
    assert_eq!(defaults.profiles["agy"].max_turns_per_step, None);

    let project = ProjectConfig::default();
    assert_eq!(
        effective_max_turns_for_profile(Some("local-fast"), &project),
        40
    );
    assert_eq!(
        effective_max_turns_for_profile(Some("local-native"), &project),
        40
    );
    assert_eq!(effective_max_turns_for_profile(Some("agy"), &project), 25);
    assert_eq!(effective_max_turns_for_profile(None, &project), 25);

    // Serialized default config must round-trip the new field.
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("flow").join("config.toml");
    setup_global_config(&cfg_path, false).expect("setup global");
    let resolved = load_resolved_config(Some(&cfg_path), dir.path()).expect("load");
    assert_eq!(
        resolved.global.profiles["local-fast"].max_turns_per_step,
        Some(40)
    );
    assert_eq!(
        resolved.global.profiles["local-native"].max_turns_per_step,
        Some(40)
    );

    // JSON config contract must expose the new profile and its default turn budget.
    let json = serde_json::to_value(flow::cli::json_output::ConfigJsonOutput::from(&resolved))
        .expect("serialize config json");
    assert_eq!(
        json["available_names"]["profiles"],
        serde_json::json!(["agy", "local-fast", "local-native"])
    );
    assert_eq!(json["profiles"]["local-fast"]["max_turns_per_step"], 40);
    assert_eq!(json["profiles"]["local-native"]["max_turns_per_step"], 40);
}

#[test]
fn local_profile_turn_budget_override_precedence() {
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(
        &global_path,
        r#"
[profiles.custom]
runner = "pi-dev"
max_turns_per_step = 7

[workflows.custom]
plan = "custom"
step = "custom"
triage = "custom"
handoff = "custom"
complete = "custom"
"#,
    )
    .expect("write global");

    // No project override: local profiles get 40, other profiles fall back to 25.
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"turns\"\nworkflow = \"custom\"\n",
    )
    .expect("write project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert_eq!(
        resolved.global.profiles["custom"].max_turns_per_step,
        Some(7)
    );
    assert_eq!(
        effective_max_turns_for_profile(Some("local-fast"), &resolved.project),
        40
    );
    assert_eq!(
        effective_max_turns_for_profile(Some("custom"), &resolved.project),
        25
    );

    // Explicit project override wins over every profile budget.
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"turns\"\nworkflow = \"custom\"\nmax_turns_per_step = 12\n",
    )
    .expect("rewrite project");
    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load override");
    for profile in [
        Some("local-fast"),
        Some("local-native"),
        Some("custom"),
        None,
    ] {
        assert_eq!(
            effective_max_turns_for_profile(profile, &resolved.project),
            12,
            "profile {profile:?}"
        );
    }
}

#[test]
fn local_profile_turn_budget_safety_clamp() {
    const { assert!(LOCAL_PROFILE_MAX_TURNS_PER_STEP <= MAX_TOOL_TURNS_SAFETY_CAP) };
    let dir = tempdir().expect("tempdir");
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, "").expect("write global");
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"turns\"\nmax_turns_per_step = 500\n",
    )
    .expect("write project");

    let resolved = load_resolved_config(Some(&global_path), dir.path()).expect("load");
    assert_eq!(
        effective_max_turns_for_profile(Some("local-fast"), &resolved.project),
        MAX_TOOL_TURNS_SAFETY_CAP
    );
    assert_eq!(
        effective_max_turns_for_profile(Some("local-native"), &resolved.project),
        MAX_TOOL_TURNS_SAFETY_CAP
    );
}
