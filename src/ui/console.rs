use std::borrow::Cow;
use std::io::{self, Write};
use std::time::Instant;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::runners::RunEvent;
use crate::ui::{color, format_turn_banner};

fn is_internal_info_line(line: &str) -> bool {
    line.starts_with("llm_ttft_ms=")
}

pub fn bash_matches_verify(bash_cmd: &str, verify_cmd: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let b = norm(bash_cmd);
    let v = norm(verify_cmd);
    if b.is_empty() || v.is_empty() {
        return false;
    }
    b == v || b.strip_suffix(" 2>&1").is_some_and(|prefix| prefix == v)
}

const RESPONSE_RULE: &str =
    "────────────────────────────────────────────────────────────────────────";

/// Formats a ToolEnd error line, appending the short error message when present.
pub fn format_tool_error_line(tool: &str, message: Option<&str>) -> String {
    let base = format!("  ! [{tool}] error");
    match message.map(str::trim).filter(|m| !m.is_empty()) {
        Some(msg) => format!("{base}: {}", truncate_display_hint(msg, 160)),
        None => base,
    }
}

fn format_inline_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("**") {
        out.push_str(&highlight_markers(&rest[..start]));
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("**") {
            out.push_str(&color::bold(&after_start[..end]));
            rest = &after_start[end + 2..];
        } else {
            out.push_str("**");
            rest = after_start;
        }
    }
    out.push_str(&highlight_markers(rest));
    out
}

pub fn truncate_display_hint(hint: &str, max_chars: usize) -> Cow<'_, str> {
    if hint.chars().count() <= max_chars {
        return Cow::Borrowed(hint);
    }
    let keep = max_chars.saturating_sub(3);
    let end = hint
        .char_indices()
        .nth(keep)
        .map(|(idx, _)| idx)
        .unwrap_or(hint.len());
    Cow::Owned(format!("{}...", &hint[..end]))
}

fn highlight_markers(text: &str) -> Cow<'_, str> {
    let mut s: Cow<'_, str> = if text.contains("(recommended)") {
        Cow::Owned(text.replace("(recommended)", &color::ok("(recommended)")))
    } else {
        Cow::Borrowed(text)
    };
    if s.contains(" | ") {
        s = Cow::Owned(s.replace(" | ", &color::dim(" | ")));
    }
    for opt in [" A) ", " B) ", " C) ", " D) "] {
        if s.contains(opt) {
            let trimmed = opt.trim();
            s = Cow::Owned(s.replace(opt, &format!(" {} ", color::tool(trimmed))));
        }
    }
    s
}

pub fn format_inline_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        out.push_str(&format_inline_segment(&rest[..start]));
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('`') {
            let snippet = &after_start[..end];
            out.push_str(&color::code(&format!("`{snippet}`")));
            rest = &after_start[end + 1..];
        } else {
            out.push('`');
            rest = after_start;
        }
    }
    out.push_str(&format_inline_segment(rest));
    out
}

fn parse_numbered_prefix(line: &str) -> Option<(&str, &str)> {
    let dot = line.find(". ")?;
    let num = &line[..dot];
    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        Some((num, &line[dot + 2..]))
    } else {
        None
    }
}

pub fn format_task_line(raw: &str) -> String {
    let trimmed = raw.trim();
    let (badge, rest) = if let Some(r) = trimmed.strip_prefix("- [x] ") {
        (color::ok("[x]"), r)
    } else if let Some(r) = trimmed.strip_prefix("- [X] ") {
        (color::ok("[x]"), r)
    } else if let Some(r) = trimmed.strip_prefix("- [ ] ") {
        (color::warn("[ ]"), r)
    } else {
        return format_inline_md(trimmed);
    };

    let mut formatted = format_inline_md(rest);
    formatted = formatted.replace("Files:", &color::tool("Files:"));
    formatted = formatted.replace("Verify:", &color::tool("Verify:"));
    format!("  {badge} {formatted}")
}

pub fn format_markdown_line(line: &str, in_code_block: &mut bool) -> String {
    let clean = line.trim_end_matches('\r');
    let trimmed = clean.trim();

    if trimmed.starts_with("```") {
        *in_code_block = !*in_code_block;
        return color::dim(clean);
    }

    if *in_code_block {
        return color::code(clean);
    }

    if trimmed.is_empty() {
        return String::new();
    }

    if trimmed == "---" || trimmed == "***" {
        return color::dim(RESPONSE_RULE);
    }

    if trimmed.starts_with("# ")
        || trimmed.starts_with("## ")
        || trimmed.starts_with("### ")
        || trimmed.starts_with("#### ")
    {
        return color::heading(trimmed);
    }

    if !clean.starts_with(' ') && trimmed.ends_with(':') && trimmed.len() <= 48 {
        return color::heading(trimmed);
    }

    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        let indent = clean.len() - clean.trim_start().len();
        let pad = " ".repeat(indent);
        return format!("{pad}{} {}", color::accent("•"), format_inline_md(rest));
    }

    if let Some((num, rest)) = parse_numbered_prefix(trimmed) {
        return format!(
            "{} {}",
            color::accent(&format!("{num}.")),
            format_inline_md(rest)
        );
    }

    format_inline_md(clean)
}

pub fn spawn_console_renderer(mut rx: mpsc::Receiver<RunEvent>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut in_thinking = false;
        let mut think_count: usize = 0;
        let mut in_text = false;
        let mut saw_activity = false;
        let mut in_code_block = false;
        let mut line_buf = String::new();
        let mut last_turn_at: Option<Instant> = None;

        let end_thinking = |in_thinking: &mut bool, think_count: &mut usize| {
            if *in_thinking {
                println!();
                let _ = io::stdout().flush();
                *in_thinking = false;
                *think_count = 0;
            }
        };

        let flush_text = |in_text: &mut bool, line_buf: &mut String, in_code_block: &mut bool| {
            if !line_buf.is_empty() {
                println!("{}", format_markdown_line(line_buf, in_code_block));
                line_buf.clear();
            } else if *in_text {
                println!();
            }
            let _ = io::stdout().flush();
            *in_text = false;
            *in_code_block = false;
        };

        while let Some(ev) = rx.recv().await {
            match ev {
                RunEvent::TurnStart => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    if in_text {
                        flush_text(&mut in_text, &mut line_buf, &mut in_code_block);
                    }
                    let now = Instant::now();
                    let prev = last_turn_at.map(|t| now.saturating_duration_since(t));
                    last_turn_at = Some(now);
                    println!("{}", color::dim(&format_turn_banner(prev)));
                }
                RunEvent::Thinking => {
                    saw_activity = true;
                    if !in_thinking {
                        if in_text {
                            flush_text(&mut in_text, &mut line_buf, &mut in_code_block);
                        }
                        print!("{}", color::dim("[thinking"));
                        let _ = io::stdout().flush();
                        in_thinking = true;
                        think_count = 0;
                    }
                    think_count += 1;
                    if think_count.is_multiple_of(25) {
                        print!("{}", color::dim("."));
                        let _ = io::stdout().flush();
                    }
                }
                RunEvent::TextDelta(delta) => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    if !in_text {
                        if saw_activity {
                            println!("{}", color::dim(RESPONSE_RULE));
                        }
                        in_text = true;
                    }
                    line_buf.push_str(&delta);
                    let mut flushed_line = false;
                    let mut start = 0;
                    while let Some(nl) = line_buf[start..].find('\n') {
                        let nl = start + nl;
                        println!(
                            "{}",
                            format_markdown_line(&line_buf[start..nl], &mut in_code_block)
                        );
                        flushed_line = true;
                        start = nl + 1;
                    }
                    if start > 0 {
                        line_buf.drain(..start);
                    }
                    if flushed_line {
                        let _ = io::stdout().flush();
                    }
                }
                RunEvent::ToolStart { tool, hint } => {
                    saw_activity = true;
                    end_thinking(&mut in_thinking, &mut think_count);
                    if in_text {
                        flush_text(&mut in_text, &mut line_buf, &mut in_code_block);
                    }
                    match hint {
                        Some(h) => {
                            let shown = truncate_display_hint(&h, 120);
                            println!("{}", color::tool(&format!("> [{tool}] ({shown})")));
                        }
                        None => println!("{}", color::tool(&format!("> [{tool}]"))),
                    }
                    let _ = io::stdout().flush();
                }
                RunEvent::ToolEnd {
                    tool,
                    is_error,
                    message,
                } => {
                    if is_error {
                        end_thinking(&mut in_thinking, &mut think_count);
                        eprintln!(
                            "{}",
                            color::err(&format_tool_error_line(&tool, message.as_deref()))
                        );
                    }
                }
                RunEvent::Error(msg) => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    eprintln!("\n{}", color::err(&format!("[error] {msg}")));
                }
                RunEvent::Info(line) => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    if !is_internal_info_line(&line) {
                        println!("{line}");
                    }
                }
                RunEvent::MaxTurnsReached { max_turns } => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    println!(
                        "{}",
                        color::dim(&format!(
                            "[runner reached max turns ({max_turns}); verify may still run]"
                        ))
                    );
                }
                RunEvent::Usage {
                    prompt_tokens,
                    cached_tokens,
                    completion_tokens,
                    reasoning_tokens,
                } => {
                    end_thinking(&mut in_thinking, &mut think_count);
                    println!(
                        "{}",
                        color::dim(&crate::ui::format_usage_line(
                            prompt_tokens,
                            cached_tokens,
                            completion_tokens,
                            reasoning_tokens
                        ))
                    );
                }
            }
        }

        end_thinking(&mut in_thinking, &mut think_count);
        if in_text || !line_buf.is_empty() {
            flush_text(&mut in_text, &mut line_buf, &mut in_code_block);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_markdown_lines_and_code_blocks() {
        let mut in_code = false;
        assert!(format_markdown_line("Context found:", &mut in_code).contains("Context found:"));
        let bullet = format_markdown_line("- `src/lib.rs`: helper", &mut in_code);
        assert!(bullet.contains("•"));
        assert!(bullet.contains("`src/lib.rs`"));
        assert!(bullet.contains(": helper"));
        assert!(
            format_markdown_line("1. Pick A) Yes (recommended) | B) No", &mut in_code)
                .contains("1.")
        );

        assert!(format_markdown_line("```rust", &mut in_code).contains("```rust"));
        assert!(in_code);
        assert!(format_markdown_line("let x = 1;", &mut in_code).contains("let x = 1;"));
        assert!(format_markdown_line("```", &mut in_code).contains("```"));
        assert!(!in_code);

        let task = format_task_line(
            "- [ ] **T1**: Add feature | Files: `src/a.rs` | Verify: `cargo test`",
        );
        assert!(task.contains("[ ]"));
        assert!(task.contains("T1"));
        assert!(task.contains("Files:"));
        assert!(task.contains("`src/a.rs`"));

        assert!(bash_matches_verify("cargo test", "cargo test"));
        assert!(bash_matches_verify("cargo test  2>&1", "cargo  test"));
        assert!(!bash_matches_verify("cargo test | tail -5", "cargo test"));

        let short = "cargo test";
        assert!(matches!(
            truncate_display_hint(short, 120),
            Cow::Borrowed("cargo test")
        ));
        let long_cmd = "cargo test --workspace --all-targets -- --nocapture --test-threads=1 && cargo clippy --all-targets -- -D warnings && echo done";
        assert!(long_cmd.len() > 120);
        let truncated = truncate_display_hint(long_cmd, 120);
        assert_eq!(truncated.chars().count(), 120);
        assert!(truncated.ends_with("..."));
        assert!(bash_matches_verify(long_cmd, long_cmd));
    }

    #[test]
    fn internal_info_lines_are_filtered() {
        assert!(is_internal_info_line("llm_ttft_ms=123"));
        assert!(is_internal_info_line("llm_ttft_ms=456 extra"));
        assert!(!is_internal_info_line("tool started"));
        assert!(!is_internal_info_line("x llm_ttft_ms=1"));
    }

    #[test]
    fn formats_tool_error_line_with_message_absence_and_truncation() {
        assert_eq!(
            format_tool_error_line("write_file", None),
            "  ! [write_file] error"
        );
        assert_eq!(
            format_tool_error_line("write_file", Some("   ")),
            "  ! [write_file] error"
        );
        assert_eq!(
            format_tool_error_line(
                "write_file",
                Some("invalid JSON arguments for tool 'write_file': trailing characters")
            ),
            "  ! [write_file] error: invalid JSON arguments for tool 'write_file': trailing characters"
        );
        let long_msg = "x".repeat(300);
        let line = format_tool_error_line("run_cmd", Some(&long_msg));
        assert!(line.starts_with("  ! [run_cmd] error: "));
        assert!(line.ends_with("..."));
        assert_eq!(line.chars().count(), "  ! [run_cmd] error: ".len() + 160);
    }
}
