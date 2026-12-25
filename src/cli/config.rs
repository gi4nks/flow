use std::path::Path;

use clap::Subcommand;

use crate::config::{
    apply_profile_override, apply_workflow_override, load_resolved_config, upgrade_global_config,
};
use crate::error::FlowError;

use super::json_output::{print_json, ConfigJsonOutput};

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print resolved configuration as TOML (or JSON with --json)
    Show {
        /// Preview resolved configuration for a specific workflow
        #[arg(short = 'w', long = "workflow", value_name = "NAME")]
        workflow: Option<String>,
        /// Preview resolved configuration for a specific profile
        #[arg(long)]
        profile: Option<String>,
        /// Print resolved configuration as JSON instead of TOML
        #[arg(long)]
        json: bool,
    },
    /// Upgrade global ~/.config/flow/config.toml in-place preserving custom settings
    Upgrade,
}

pub fn run(
    global_path: Option<&Path>,
    cwd: &Path,
    action: Option<ConfigAction>,
) -> Result<(), FlowError> {
    match action {
        Some(ConfigAction::Upgrade) => {
            let target = global_path.ok_or_else(|| {
                FlowError::Config("could not determine global config directory".into())
            })?;
            let (path, notes) = upgrade_global_config(target)?;
            println!("Upgraded global config: {}", path.display());
            for note in notes {
                println!("  - {note}");
            }
            Ok(())
        }
        Some(ConfigAction::Show {
            workflow,
            profile,
            json,
        }) => {
            let mut resolved = load_resolved_config(global_path, cwd)?;
            apply_workflow_override(&mut resolved, workflow)?;
            apply_profile_override(&mut resolved, profile)?;
            if json {
                return print_json(&ConfigJsonOutput::from(&resolved));
            }
            let out = toml::to_string_pretty(&resolved)
                .map_err(|e| FlowError::Config(format!("failed to serialize config: {e}")))?;
            println!("{out}");
            Ok(())
        }
        None => {
            let resolved = load_resolved_config(global_path, cwd)?;
            let out = toml::to_string_pretty(&resolved)
                .map_err(|e| FlowError::Config(format!("failed to serialize config: {e}")))?;
            println!("{out}");
            Ok(())
        }
    }
}
