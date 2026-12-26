use std::path::Path;
use std::process::Command;

use flow::config::ContextConfig;
use flow::context::layer::render_prompt_with_context;
use flow::prompts::load_prompt_from;
use flow::runners::native::split_system_user_prompt;
use tempfile::TempDir;

const TEMPLATES: [(&str, &str); 3] = [
    ("plan", "Requirement:"),
    ("analyze", "User request:"),
    ("craft_questions", "User idea:"),
];

/// Builds an isolated git repo with CONTEXT.md, one ADR, and one tracked source file.
/// Never touches `~/.config/flow` or `~/.local/state/flow/runs.db`.
fn seeded_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::write(
        repo.join("CONTEXT.md"),
        "# Repository Context\nKeep it lean.",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("docs/adr")).unwrap();
    std::fs::write(
        repo.join("docs/adr/001-example.md"),
        "# ADR 001: Example\n\nAccepted.",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn go() {}\n").unwrap();
    init_and_stage(repo);
    dir
}

fn init_and_stage(repo: &Path) {
    assert!(Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
}

fn template(name: &str) -> String {
    load_prompt_from(name, None)
        .unwrap()
        .replace("{{MAX_FILES_PER_STEP}}", "3")
        .replace("{{PLAN_GRANULARITY}}", "groups cohesive tasks")
}

fn tail_start(prompt: &str, marker: &str) -> usize {
    prompt
        .rfind(&format!("\n\n{marker}\n"))
        .unwrap_or_else(|| panic!("missing dynamic tail marker {marker:?} in:\n{prompt}"))
        + 2
}

fn injected_block<'a>(prompt: &'a str, marker: &str) -> &'a str {
    let start = prompt
        .find("## Context Layer")
        .expect("missing ## Context Layer");
    &prompt[start..tail_start(prompt, marker)]
}

fn dynamic_value(name: &str) -> &'static str {
    match name {
        "plan" => "Ship feature X",
        "analyze" => "Audit module Y",
        _ => "Refine workflow Z",
    }
}

#[tokio::test]
async fn plan_analyze_and_craft_share_identical_context_before_dynamic_tail() {
    let dir = seeded_repo();
    let cfg = ContextConfig::default();
    let mut blocks = Vec::new();

    for (name, marker) in TEMPLATES {
        let tpl = template(name);
        assert_eq!(tpl.matches("$@").count(), 1, "{name}: $@ must be tail-only");
        assert!(
            tpl.trim_end().ends_with("$@"),
            "{name}: $@ must be the final placeholder"
        );

        let value = dynamic_value(name);
        let prompt = render_prompt_with_context(dir.path(), &cfg, &tpl, None, value).await;
        assert!(!prompt.contains("$@"), "{name}: unsubstituted $@");

        let pos_ctx = prompt.find("## Context Layer").unwrap();
        let pos_files = prompt.find("## Repository Files").unwrap();
        let pos_tail = tail_start(&prompt, marker);
        assert!(pos_ctx < pos_files, "{name}: context must precede files");
        assert!(pos_files < pos_tail, "{name}: files must precede tail");
        assert!(
            prompt[pos_ctx..pos_files].contains("Keep it lean."),
            "{name}: CONTEXT.md missing"
        );
        assert!(
            prompt[pos_ctx..pos_files].contains("001-example.md"),
            "{name}: ADR index missing"
        );
        assert!(
            prompt[pos_files..pos_tail].contains("src/lib.rs"),
            "{name}: tracked file map missing"
        );
        assert!(
            prompt[pos_tail..].starts_with(&format!("{marker}\n{value}")),
            "{name}: unexpected tail: {}",
            &prompt[pos_tail..]
        );
        assert_eq!(
            prompt.matches(value).count(),
            1,
            "{name}: dynamic value must appear only in the tail"
        );
        assert!(prompt.ends_with(&format!("{marker}\n{value}")));
        blocks.push(injected_block(&prompt, marker).to_string());
    }

    assert_eq!(
        blocks[0], blocks[1],
        "plan and analyze context blocks differ"
    );
    assert_eq!(
        blocks[1], blocks[2],
        "analyze and craft_questions context blocks differ"
    );
}

#[tokio::test]
async fn render_tail_only_placeholder_falls_back_to_requirement() {
    let dir = seeded_repo();
    let prompt = render_prompt_with_context(
        dir.path(),
        &ContextConfig::default(),
        "Static instructions.",
        None,
        "Fallback goal",
    )
    .await;

    let pos_ctx = prompt.find("## Context Layer").unwrap();
    let pos_files = prompt.find("## Repository Files").unwrap();
    let pos_tail = tail_start(&prompt, "Requirement:");
    assert!(pos_ctx < pos_files && pos_files < pos_tail);
    assert!(!prompt.contains("$@"));
    assert!(prompt.ends_with("Requirement:\nFallback goal"));
}

#[tokio::test]
async fn render_degrades_gracefully_without_context_md_or_git() {
    let cfg = ContextConfig::default();
    let tpl = template("analyze");
    let value = "Inspect the CLI";

    // Non-git directory with CONTEXT.md: context layer present, file map omitted.
    let no_git = TempDir::new().unwrap();
    std::fs::write(no_git.path().join("CONTEXT.md"), "# Context\nOnly prose.").unwrap();
    let prompt = render_prompt_with_context(no_git.path(), &cfg, &tpl, None, value).await;
    assert!(prompt.contains("## Context Layer\n"));
    assert!(prompt.contains("Only prose."));
    assert!(!prompt.contains("## Repository Files"));
    assert!(prompt.ends_with(&format!("User request:\n{value}")));

    // Git directory without CONTEXT.md/ADRs: file map present, context layer omitted.
    let no_context = TempDir::new().unwrap();
    std::fs::create_dir_all(no_context.path().join("src")).unwrap();
    std::fs::write(no_context.path().join("src/main.rs"), "fn main() {}").unwrap();
    init_and_stage(no_context.path());
    let prompt = render_prompt_with_context(no_context.path(), &cfg, &tpl, None, value).await;
    assert!(!prompt.contains("## Context Layer"));
    assert!(prompt.contains("## Repository Files\n"));
    assert!(prompt.contains("src/main.rs"));
    assert!(prompt.ends_with(&format!("User request:\n{value}")));

    // Bare non-git directory: no injected sections, static prefix + dynamic tail.
    let bare = TempDir::new().unwrap();
    let prompt = render_prompt_with_context(bare.path(), &cfg, &tpl, None, value).await;
    assert!(!prompt.contains("## Context Layer"));
    assert!(!prompt.contains("## Repository Files"));
    assert!(prompt.ends_with(&format!("User request:\n{value}")));
}

#[tokio::test]
async fn split_system_user_prompt_places_injected_sections_in_system_prefix() {
    let dir = seeded_repo();
    let cfg = ContextConfig::default();

    for (name, marker) in [
        ("plan", "Requirement:"),
        ("analyze", "User request:"),
        ("craft_questions", "User idea:"),
    ] {
        let value = dynamic_value(name);
        let prompt =
            render_prompt_with_context(dir.path(), &cfg, &template(name), None, value).await;
        let (sys, user) = split_system_user_prompt(&prompt);
        let sys = sys.unwrap_or_else(|| panic!("{name}: expected static system prefix"));

        assert!(
            sys.contains("## Context Layer"),
            "{name}: missing ctx in sys"
        );
        assert!(
            sys.contains("## Repository Files"),
            "{name}: missing file map in sys"
        );
        assert!(sys.contains("Keep it lean."), "{name}: missing CONTEXT.md");
        assert!(sys.contains("001-example.md"), "{name}: missing ADR title");
        assert!(sys.contains("src/lib.rs"), "{name}: missing tracked file");
        assert!(
            !sys.contains(&format!("{marker}\n{value}")),
            "{name}: dynamic tail leaked into sys"
        );
        assert_eq!(user, format!("{marker}\n{value}"));
    }
}

#[test]
fn craft_synthesize_rules_precede_dynamic_blocks_and_split_into_system_user() {
    let tpl = load_prompt_from("craft_synthesize", None).unwrap();

    let pos_rules = tpl.find("Strict output rules:").unwrap();
    let pos_idea = tpl.find("Original idea:").unwrap();
    let pos_questions = tpl.find("Context and questions:").unwrap();
    let pos_answers = tpl.find("User answers:").unwrap();
    assert!(
        pos_rules < pos_idea && pos_idea < pos_questions && pos_questions < pos_answers,
        "craft_synthesize: expected Strict output rules < Original idea < Context and questions < User answers"
    );

    let tool_rule =
        "Do NOT make tool calls unless a single targeted verification is strictly necessary";
    for rule in [
        "All context needed is already provided",
        tool_rule,
        "never re-read files already read in phase 1",
        "200–600 characters",
    ] {
        assert!(tpl.contains(rule), "craft_synthesize: missing {rule:?}");
    }
    assert!(tpl.find(tool_rule).unwrap() < pos_rules);

    let idea = "Add CSV export to RecipesClient";
    let questions = "Questions (3 to 5):\n1A) Export button in toolbar (recommended)";
    let answers = "1A, 2B";
    let prompt = tpl
        .replace("$IDEA", idea)
        .replace("$QUESTIONS", questions)
        .replace("$ANSWERS", answers);
    assert!(!prompt.contains('$'));

    let (sys, user) = split_system_user_prompt(&prompt);
    let sys = sys.expect("craft_synthesize: expected static system prefix");
    assert!(
        sys.contains("Strict output rules:"),
        "rules missing from sys"
    );
    assert!(sys.contains(tool_rule), "tool-waste rule missing from sys");
    assert!(
        sys.contains("200–600 characters"),
        "length target missing from sys"
    );
    for block in ["Original idea:", "Context and questions:", "User answers:"] {
        assert!(!sys.contains(block), "{block} leaked into sys");
    }
    assert!(!sys.contains(idea), "dynamic idea leaked into sys");
    assert!(user.starts_with("Original idea:\n"));
    assert_eq!(
        user,
        format!("Original idea:\n{idea}\n\nContext and questions:\n{questions}\n\nUser answers:\n{answers}\n")
    );
}

#[test]
fn prompt_contracts_enforce_chunking_context_first_and_output_formats() {
    let analyze = template("analyze");
    let craft = template("craft_questions");
    let plan = template("plan");

    for (name, text) in [("plan", &plan), ("analyze", &analyze), ("craft", &craft)] {
        assert!(
            text.contains("chunks of at least 400 lines"),
            "{name}: missing >=400-line chunk rule"
        );
    }

    // Analyze: context-first, native tool names, drift check, user-language rule.
    for rule in [
        "Use the provided Context Layer and Repository Files first",
        "no exploratory `ls`/`find`",
        "read_file",
        "list_files",
        "`CONTEXT.md` or `docs/adr/`",
        "check them for drift",
        "in the language of the user request",
        "keeping the `flow` commands in English",
    ] {
        assert!(analyze.contains(rule), "analyze: missing rule {rule:?}");
    }
    assert!(
        analyze.find("Use the provided Context Layer").unwrap()
            < analyze.find("read_file").unwrap(),
        "analyze: context-first rule must precede tool usage"
    );

    // Craft: 3-5 concrete questions + recommended option A format.
    for rule in [
        "Use the provided Context Layer and Repository Files first",
        "read_file",
        "list_files",
        "Questions (3 to 5):",
        "A) <recommended option> (recommended)",
        "| B) <alternative>",
        "Context found:",
    ] {
        assert!(
            craft.contains(rule),
            "craft_questions: missing rule {rule:?}"
        );
    }
}

#[test]
fn complete_prompt_contracts_stack_agnostic_gate_and_conditional_push() {
    let complete = load_prompt_from("complete", None).unwrap();

    assert!(
        !complete.contains("npm run"),
        "complete: verification gate must not hardcode npm run"
    );
    for gate in ["Makefile", "Cargo.toml", "package.json", "AGENTS.md"] {
        assert!(
            complete.contains(gate),
            "complete: missing verification discovery {gate:?}"
        );
    }
    assert!(
        !complete.contains("PROGRESS.md"),
        "complete: must not append to PROGRESS.md after commit"
    );
    assert!(
        complete.contains("git rev-parse --abbrev-ref --symbolic-full-name @{u}"),
        "complete: push must be conditional on an upstream"
    );
    assert!(
        complete.contains("never blindly push a temporary `flow/*` workflow branch"),
        "complete: missing flow/* branch protection"
    );
}

#[test]
fn repair_prompt_contracts_targeted_rerun_and_error_output_user_split() {
    let repair = load_prompt_from("repair", None).unwrap();

    for rule in [
        "Fix ONLY the root cause",
        "## Error Output",
        "re-run at least the targeted test/check that failed",
        "Do not end the repair attempt on an unverified fix",
    ] {
        assert!(repair.contains(rule), "repair: missing rule {rule:?}");
    }

    let diagnostic = "error: 1 test failed\nassertion `left == right` failed";
    let prompt = format!(
        "{}\n\n## Error Output\n```\n{diagnostic}\n```\n",
        repair.trim_end()
    );
    let (sys, user) = split_system_user_prompt(&prompt);
    let sys = sys.expect("repair: expected static system prefix");

    assert!(
        sys.contains("re-run at least the targeted test/check that failed"),
        "repair: targeted verification rule must be in system prefix"
    );
    assert!(sys.contains("Fix ONLY the root cause"));
    assert!(
        !sys.contains("\n## Error Output\n```"),
        "repair: error output section leaked into system prefix"
    );
    assert!(
        !sys.contains(diagnostic),
        "repair: diagnostic leaked into system"
    );
    assert!(user.starts_with("## Error Output\n```\n"));
    assert!(user.contains(diagnostic));
}
