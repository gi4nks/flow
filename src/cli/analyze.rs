use std::path::{Path, PathBuf};

use crate::config::{
    apply_profile_override, load_resolved_config, startup_details, timeout_sec_for_phase,
};
use crate::engine::router::PhaseRouter;
use crate::error::FlowError;
use crate::prompts::load_prompt;
use crate::runners::PhaseKind;
use crate::ui::{color, format_duration, format_phase_banner, format_startup_header_with_details};

use super::run_readonly_prompt;

pub async fn run(
    global_path: Option<&Path>,
    cwd: &Path,
    query: String,
    out: Option<PathBuf>,
    profile: Option<String>,
) -> Result<(), FlowError> {
    let mut resolved = load_resolved_config(global_path, cwd)?;
    apply_profile_override(&mut resolved, profile)?;
    let router = PhaseRouter::from_config(&resolved)?;
    let template = load_prompt("analyze")?;
    let prompt = template.replace("$@", &query);

    let started = std::time::Instant::now();
    println!(
        "{}",
        color::banner(&format_startup_header_with_details(
            &resolved.active_profile_name,
            &resolved.project_name,
            Some(&startup_details(&resolved, PhaseKind::Plan))
        ))
    );
    println!(
        "{}",
        color::banner(&format_phase_banner(
            "ANALYZE",
            Some(&format!(
                "read-only | profile: {}",
                resolved.active_profile_name
            ))
        ))
    );
    let output_text = run_readonly_prompt(
        &router,
        cwd,
        prompt,
        timeout_sec_for_phase(&resolved, PhaseKind::Plan),
    )
    .await?;

    println!(
        "\n{}",
        color::dim(&format!(
            "✓ ANALYZE finished in {}",
            format_duration(started.elapsed())
        ))
    );

    if let Some(path) = out {
        std::fs::write(&path, &output_text)?;
        println!(
            "{}",
            color::ok(&format!("✓ Saved analysis to {}", path.display()))
        );
    }

    Ok(())
}
