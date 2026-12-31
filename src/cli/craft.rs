use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::config::{apply_profile_override, load_resolved_config, timeout_sec_for_phase};
use crate::context::layer::render_prompt_with_context;
use crate::engine::router::PhaseRouter;
use crate::engine::{WorkflowMode, WorkflowOptions};
use crate::error::FlowError;
use crate::prompts::load_prompt;
use crate::runners::PhaseKind;
use crate::ui::{color, format_duration, format_phase_banner, format_subphase_banner};

use super::{execute_workflow, run_readonly_prompt};

pub async fn run(
    global_path: Option<&Path>,
    cwd: PathBuf,
    idea: String,
    profile: Option<String>,
) -> Result<(), FlowError> {
    let mut resolved = load_resolved_config(global_path, &cwd)?;
    apply_profile_override(&mut resolved, profile)?;
    let router = PhaseRouter::from_config(&resolved)?;
    let timeout_sec = timeout_sec_for_phase(&resolved, PhaseKind::Plan);

    let q_started = std::time::Instant::now();
    println!(
        "{}",
        color::banner(&format_phase_banner(
            "CRAFT [1/2] Context & Questions",
            Some(&format!(
                "read-only | profile: {}",
                resolved.active_profile_name
            ))
        ))
    );
    let q_template = load_prompt("craft_questions")?;
    let ctx_cfg = resolved
        .project
        .context
        .with_profile_cap(resolved.active_profile.max_context_tokens);
    let q_prompt = render_prompt_with_context(&cwd, &ctx_cfg, &q_template, None, &idea).await;
    let questions = run_readonly_prompt(&router, &cwd, q_prompt, timeout_sec).await?;
    println!(
        "\n{}",
        color::dim(&format!(
            "✓ Questions ready in {}",
            format_duration(q_started.elapsed())
        ))
    );

    println!("{}", color::step(&format_subphase_banner("Your Answers")));
    print!("Answers (e.g. \"1A, 2B\" or Enter for recommended): ");
    io::stdout().flush().map_err(FlowError::Io)?;
    let mut answers = String::new();
    io::stdin().read_line(&mut answers).map_err(FlowError::Io)?;
    let answers = if answers.trim().is_empty() {
        "Accept all recommended options (A).".to_string()
    } else {
        answers.trim().to_string()
    };

    let s_started = std::time::Instant::now();
    println!(
        "{}",
        color::banner(&format_phase_banner("CRAFT [2/2] Goal Synthesis", None))
    );
    let s_prompt = load_prompt("craft_synthesize")?
        .replace("$IDEA", &idea)
        .replace("$QUESTIONS", questions.trim())
        .replace("$ANSWERS", &answers);
    let raw_goal = run_readonly_prompt(&router, &cwd, s_prompt, timeout_sec).await?;
    let goal = sanitize_crafted_goal(&raw_goal);
    if goal.is_empty() {
        return Err(FlowError::Usage(
            "craft did not produce a non-empty goal".into(),
        ));
    }
    println!(
        "\n{}",
        color::dim(&format!(
            "✓ Synthesized in {}",
            format_duration(s_started.elapsed())
        ))
    );

    println!("{}", color::step(&format_subphase_banner("Ready Goal")));
    println!("  flow \"{goal}\"\n");
    print!("Start this workflow now? [y/N]: ");
    io::stdout().flush().map_err(FlowError::Io)?;
    let mut confirm = String::new();
    io::stdin().read_line(&mut confirm).map_err(FlowError::Io)?;
    let c = confirm.trim().to_lowercase();
    if matches!(c.as_str(), "y" | "yes") {
        let opts = WorkflowOptions {
            mode: WorkflowMode::PlanAndLoop,
            goal: Some(goal),
            plan_only: false,
            yes: false,
            run_complete: false,
            max_steps: resolved.active_profile.max_steps,
            repo_dir: cwd,
            timeout_sec,
            time_budget_sec: None,
            token_budget: None,
        };
        execute_workflow(opts, &resolved).await?;
    }

    Ok(())
}

pub fn sanitize_crafted_goal(raw: &str) -> String {
    let collapsed = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut s = collapsed.trim().to_string();
    if let Some(rest) = s.strip_prefix("flow ") {
        s = rest.trim().to_string();
    }
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('`') && s.ends_with('`') && s.len() >= 2)
    {
        s = s[1..s.len() - 1].trim().to_string();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::sanitize_crafted_goal;

    #[test]
    fn sanitize_strips_flow_prefix_quotes_and_fences() {
        assert_eq!(
            sanitize_crafted_goal("```bash\nflow \"Add CSV export in RecipesClient\"\n```"),
            "Add CSV export in RecipesClient"
        );
        assert_eq!(
            sanitize_crafted_goal("Add unit tests\nin tests/recipes.test.ts"),
            "Add unit tests in tests/recipes.test.ts"
        );
    }

    #[test]
    fn sanitize_realistic_synthesized_goal() {
        let raw = "```\nflow \"Add CSV export in RecipesClient:\n  serialize filtered recipes via src/recipes/export.rs and src/ui/RecipesClient.tsx,\n  handle empty lists and quoted fields, verify with unit and UI tests.\"\n```";
        assert_eq!(
            sanitize_crafted_goal(raw),
            "Add CSV export in RecipesClient: serialize filtered recipes via src/recipes/export.rs and src/ui/RecipesClient.tsx, handle empty lists and quoted fields, verify with unit and UI tests."
        );
    }
}
