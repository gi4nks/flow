use std::fs;

use clap::Parser;
use flow::cli::args::Cli;
use flow::cli::context_options_from;
use flow::config::{
    apply_profile_override, load_resolved_config, resolve_routing_for_run, RoutingTier,
};
use flow::doctor::collect_checks;
use tempfile::tempdir;

const GLOBAL_WITH_ROUTING: &str = r#"
[providers.local]
type = "openai-compat"
base_url = "http://127.0.0.1:8080/v1"
model = "test-model"
reasoning_effort = "low"

[profiles.turbo]
runner = "native:local"
plan_thinking = "off"
step_thinking = "off"

[profiles.local-fast]
runner = "native:local"
plan_thinking = "low"
step_thinking = "off"

[profiles.deep-work]
runner = "native:local"
plan_thinking = "low"
step_thinking = "low"

[routing]
fast = "turbo"
balanced = "local-fast"
deep = "deep-work"
default = "balanced"
"#;

#[test]
fn auto_profile_routes_by_goal_and_respects_min_tier_and_overrides() {
    let dir = tempdir().unwrap();
    let global_path = dir.path().join("config.toml");
    fs::write(&global_path, GLOBAL_WITH_ROUTING).unwrap();
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"demo\"\nprofile = \"auto\"\n",
    )
    .unwrap();

    // Localized test goal -> fast -> turbo (plan_thinking = "off")
    let mut r_fast = load_resolved_config(Some(&global_path), dir.path()).unwrap();
    let d_fast = resolve_routing_for_run(
        &mut r_fast,
        None,
        Some("Add unit test in tests/foo.test.ts for button polish"),
        None,
        None,
    )
    .unwrap()
    .expect("routing decision");
    assert_eq!(d_fast.tier, RoutingTier::Fast);
    assert_eq!(r_fast.active_profile_name, "turbo");
    let ctx_fast = context_options_from(&r_fast);
    assert_eq!(ctx_fast.plan_thinking.as_deref(), Some("off"));
    assert_eq!(ctx_fast.step_thinking, "off");
    assert!(ctx_fast.auto_step_refinement);

    // High-risk goal -> deep -> deep-work
    let mut r_deep = load_resolved_config(Some(&global_path), dir.path()).unwrap();
    let d_deep = resolve_routing_for_run(
        &mut r_deep,
        None,
        Some("Security audit and auth JWT revocation refactor"),
        None,
        None,
    )
    .unwrap()
    .expect("routing decision");
    assert_eq!(d_deep.tier, RoutingTier::Deep);
    assert_eq!(r_deep.active_profile_name, "deep-work");

    // Repository min_tier = "balanced" prevents dropping to fast
    fs::write(
        dir.path().join(".flow.toml"),
        "project = \"core\"\nprofile = \"auto\"\nmin_tier = \"balanced\"\n",
    )
    .unwrap();
    let mut r_clamped = load_resolved_config(Some(&global_path), dir.path()).unwrap();
    let d_clamped = resolve_routing_for_run(
        &mut r_clamped,
        None,
        Some("Fix typo in README.md"),
        None,
        None,
    )
    .unwrap()
    .expect("routing decision");
    assert_eq!(d_clamped.tier, RoutingTier::Balanced);
    assert_eq!(r_clamped.active_profile_name, "local-fast");

    // Explicit --tier fast overrides min_tier
    let mut r_tier = load_resolved_config(Some(&global_path), dir.path()).unwrap();
    let d_tier = resolve_routing_for_run(
        &mut r_tier,
        Some(RoutingTier::Fast),
        Some("Fix typo in README.md"),
        None,
        None,
    )
    .unwrap()
    .expect("routing decision");
    assert_eq!(d_tier.tier, RoutingTier::Fast);
    assert_eq!(r_tier.active_profile_name, "turbo");
    assert!(!context_options_from(&r_tier).auto_step_refinement);

    // Explicit concrete --profile overrides auto routing completely
    let mut r_explicit = load_resolved_config(Some(&global_path), dir.path()).unwrap();
    apply_profile_override(&mut r_explicit, Some("deep-work".into())).unwrap();
    let d_none = resolve_routing_for_run(
        &mut r_explicit,
        None,
        Some("Fix typo in README.md"),
        Some("deep-work"),
        None,
    )
    .unwrap();
    assert!(d_none.is_none());
    assert_eq!(r_explicit.active_profile_name, "deep-work");
}

#[tokio::test]
async fn doctor_validates_routing_targets_fail_closed() {
    let dir = tempdir().unwrap();
    let bad_global = dir.path().join("bad.toml");
    fs::write(&bad_global, format!("{GLOBAL_WITH_ROUTING}\n")).unwrap();
    let good_cfg = load_resolved_config(Some(&bad_global), dir.path()).unwrap();
    let good_checks = collect_checks(&good_cfg).await;
    let good_routing = good_checks
        .iter()
        .find(|c| c.name == "routing")
        .expect("routing check present");
    assert!(good_routing.ok);

    let broken = GLOBAL_WITH_ROUTING.replace("deep = \"deep-work\"", "deep = \"nonexistent\"");
    fs::write(&bad_global, broken).unwrap();
    let bad_cfg = load_resolved_config(Some(&bad_global), dir.path()).unwrap();
    let bad_checks = collect_checks(&bad_cfg).await;
    let bad_routing = bad_checks
        .iter()
        .find(|c| c.name == "routing")
        .expect("routing check present");
    assert!(!bad_routing.ok);
    assert!(bad_routing.detail.contains("nonexistent"));
}

#[test]
fn cli_parses_tier_flag() {
    let cli = Cli::parse_from(["flow", "--tier", "fast", "Fix button copy"]);
    assert_eq!(cli.tier.as_deref(), Some("fast"));
    assert_eq!(cli.args, vec!["Fix button copy"]);
}
