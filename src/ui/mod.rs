pub mod color;
pub mod console;

use std::time::Duration;

use chrono::Local;

pub fn now_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = d.as_secs();
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        let rem_secs = total % 60;
        if hours > 0 {
            format!("{hours}h {mins:02}m {rem_secs:02}s")
        } else {
            format!("{mins}m {rem_secs:02}s")
        }
    }
}

pub fn now_time() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

pub fn format_turn_banner(prev_elapsed: Option<Duration>) -> String {
    let ts = now_time();
    match prev_elapsed {
        Some(d) => format!("• turn [{ts}] (prev: {})", format_duration(d)),
        None => format!("• turn [{ts}]"),
    }
}

const BANNER_RULE: &str = "────────────────────────────────────────";

/// Compact human count: `842`, `1.2k`, `23.5k`.
pub fn compact_count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        format!("{:.1}k", n as f64 / 1000.0)
    }
}

/// One short line of token usage, e.g. `  ↳ in 23.5k (cache 512, new 23.0k) · out 1.2k (think 857)`.
pub fn format_usage_line(prompt: u64, cached: u64, completion: u64, reasoning: u64) -> String {
    let cache = if cached > 0 {
        let uncached = prompt.saturating_sub(cached);
        format!(
            " (cache {}, new {})",
            compact_count(cached),
            compact_count(uncached)
        )
    } else {
        String::new()
    };
    let think = if reasoning > 0 {
        format!(" (think {})", compact_count(reasoning))
    } else {
        String::new()
    };
    format!(
        "  ↳ in {}{cache} · out {}{think}",
        compact_count(prompt),
        compact_count(completion)
    )
}

pub fn format_startup_header_with_details(
    mode: &str,
    project: &str,
    details: Option<&str>,
) -> String {
    let header = format!(
        "⚡ flow v{} · {mode} · {project}",
        env!("CARGO_PKG_VERSION")
    );
    match details.filter(|d| !d.is_empty()) {
        Some(details) => format!("{header}\n  {}", color::dim(details)),
        None => header,
    }
}

pub fn format_startup_header(mode: &str, project: &str) -> String {
    format_startup_header_with_details(mode, project, None)
}

pub fn format_phase_banner(title: &str, detail: Option<&str>) -> String {
    let ts = now_timestamp();
    let suffix = detail.map(|d| format!(" | {d}")).unwrap_or_default();
    format!("\n{BANNER_RULE}\n▶ {title} [{ts}]{suffix}\n{BANNER_RULE}")
}

pub fn format_subphase_banner(title: &str) -> String {
    format!("\n── ▶ {title} ──")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn formats_durations_and_turn_banners() {
        assert_eq!(format_duration(Duration::from_millis(1250)), "1.2s");
        assert_eq!(format_duration(Duration::from_secs(95)), "1m 35s");
        assert_eq!(format_duration(Duration::from_secs(3665)), "1h 01m 05s");

        let first = format_turn_banner(None);
        assert!(first.starts_with("• turn ["));
        assert!(!first.contains("prev:"));

        let next = format_turn_banner(Some(Duration::from_secs(12)));
        assert!(next.contains("(prev: 12.0s)"));

        let phase = format_phase_banner("[1/3] PLAN", Some("prev: 10.0s"));
        assert!(phase.contains("▶ [1/3] PLAN ["));
        assert!(phase.contains("| prev: 10.0s"));
        assert!(phase.contains("────"));

        assert_eq!(compact_count(842), "842");
        assert_eq!(compact_count(23_474), "23.5k");
        assert_eq!(
            format_usage_line(23_474, 512, 1_203, 857),
            "  ↳ in 23.5k (cache 512, new 23.0k) · out 1.2k (think 857)"
        );
        assert_eq!(format_usage_line(900, 0, 40, 0), "  ↳ in 900 · out 40");
    }

    #[test]
    fn formats_startup_header_with_and_without_details() {
        let base = format!("⚡ flow v{} · step · demo", env!("CARGO_PKG_VERSION"));
        assert_eq!(format_startup_header("step", "demo"), base);
        assert_eq!(
            format_startup_header_with_details("step", "demo", None),
            base
        );
        assert_eq!(
            format_startup_header_with_details("step", "demo", Some("")),
            base
        );

        let details = "workflow=hybrid profile=local-fast";
        assert_eq!(
            format_startup_header_with_details("step", "demo", Some(details)),
            format!("{base}\n  {}", color::dim(details))
        );
    }

    #[test]
    fn startup_header_details_dim_respects_color_env() {
        const CHILD_FLAG: &str = "FLOW_HEADER_DIM_TEST_CHILD";
        const TEST_NAME: &str = "ui::tests::startup_header_details_dim_respects_color_env";
        let details = "workflow=hybrid";

        if std::env::var_os(CHILD_FLAG).is_some() {
            let base = format!("⚡ flow v{} · step · demo", env!("CARGO_PKG_VERSION"));
            let rendered = format_startup_header_with_details("step", "demo", Some(details));
            if std::env::var_os("NO_COLOR").is_some() {
                assert_eq!(rendered, format!("{base}\n  {details}"));
                assert_eq!(color::dim(details), details);
            } else {
                assert_eq!(rendered, format!("{base}\n  \x1b[2m{details}\x1b[0m"));
                assert_eq!(color::dim(details), format!("\x1b[2m{details}\x1b[0m"));
            }
            return;
        }

        let exe = std::env::current_exe().expect("test binary path");
        for (no_color, clicolor_force) in [(true, false), (false, true), (true, true)] {
            let mut cmd = Command::new(&exe);
            cmd.arg("--exact")
                .arg(TEST_NAME)
                .env(CHILD_FLAG, "1")
                .env_remove("NO_COLOR")
                .env_remove("CLICOLOR_FORCE")
                .env_remove("FORCE_COLOR");
            if no_color {
                cmd.env("NO_COLOR", "1");
            }
            if clicolor_force {
                cmd.env("CLICOLOR_FORCE", "1");
            }
            let output = cmd.output().expect("spawn test child");
            assert!(
                output.status.success(),
                "child failed (NO_COLOR={no_color}, CLICOLOR_FORCE={clicolor_force}): {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
