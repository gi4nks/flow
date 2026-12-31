//! Declarative complexity-tier routing and Post-PLAN per-task thinking refinement (ADR 025).
//!
//! Keeps model/profile names strictly out of the Rust binary: users map abstract
//! tiers (`fast`, `balanced`, `deep`) to concrete profiles or workflows in
//! `~/.config/flow/config.toml` under `[routing]`, and repositories opt in via
//! `profile = "auto"` (optionally setting `min_tier` as a quality floor).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::engine::plan::PlanTask;
use crate::error::FlowError;

/// Abstract complexity tier mapped to concrete profiles/workflows via `[routing]`.
///
/// Ordered `Fast < Balanced < Deep` so `classified.max(min_tier)` enforces a
/// repository's minimum quality floor deterministically.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTier {
    Fast,
    #[default]
    Balanced,
    Deep,
}

impl RoutingTier {
    pub fn as_str(self) -> &'static str {
        match self {
            RoutingTier::Fast => "fast",
            RoutingTier::Balanced => "balanced",
            RoutingTier::Deep => "deep",
        }
    }
}

impl fmt::Display for RoutingTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RoutingTier {
    type Err = FlowError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fast" => Ok(RoutingTier::Fast),
            "balanced" => Ok(RoutingTier::Balanced),
            "deep" => Ok(RoutingTier::Deep),
            other => Err(FlowError::Usage(format!(
                "invalid --tier '{other}': expected 'fast', 'balanced', or 'deep'"
            ))),
        }
    }
}

/// Declarative tier -> profile/workflow mapping in `~/.config/flow/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct RoutingConfig {
    /// Target profile or workflow for localized micro-tasks (UI polish, tests, docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<String>,
    /// Target profile or workflow for standard feature/fix work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balanced: Option<String>,
    /// Target profile or workflow for high-risk refactors, security, and audits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep: Option<String>,
    /// Fallback tier used when no explicit goal signal is present.
    #[serde(default)]
    pub default: RoutingTier,
}

impl RoutingConfig {
    /// Returns `true` when at least one tier mapping is configured.
    pub fn is_configured(&self) -> bool {
        self.fast.is_some() || self.balanced.is_some() || self.deep.is_some()
    }

    /// Resolves the configured profile/workflow name for `tier`, falling back
    /// gracefully through `default` and `balanced` when a specific tier is unset.
    pub fn target_for_tier(&self, tier: RoutingTier) -> Option<&str> {
        let exact = match tier {
            RoutingTier::Fast => self.fast.as_deref(),
            RoutingTier::Balanced => self.balanced.as_deref(),
            RoutingTier::Deep => self.deep.as_deref(),
        };
        if let Some(t) = exact.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(t);
        }
        let fallback = match self.default {
            RoutingTier::Fast => self.fast.as_deref(),
            RoutingTier::Balanced => self.balanced.as_deref(),
            RoutingTier::Deep => self.deep.as_deref(),
        };
        fallback
            .or(self.balanced.as_deref())
            .or(self.fast.as_deref())
            .or(self.deep.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns every `(tier_label, target_name)` pair declared in `[routing]`
    /// so `flow doctor` can validate referential integrity.
    pub fn referenced_targets(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        for (label, target) in [
            ("fast", self.fast.as_deref()),
            ("balanced", self.balanced.as_deref()),
            ("deep", self.deep.as_deref()),
        ] {
            if let Some(name) = target.map(str::trim).filter(|s| !s.is_empty()) {
                out.push((label, name));
            }
        }
        out
    }
}

/// Transparent record of a Pre-PLAN routing decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutingDecision {
    pub tier: RoutingTier,
    pub target: String,
    pub reason: String,
}

const DEEP_KEYWORDS: &[&str] = &[
    "refactor",
    "rifattorizz",
    "architecture",
    "architettur",
    "security",
    "sicurezz",
    "hardening",
    "auth",
    "oauth",
    "jwt",
    "migration",
    "migrazion",
    "schema",
    "audit",
    "concurrency",
    "race",
    "redesign",
    "crypto",
    "permission",
    "rollback",
    "database",
    "sql",
    "prisma",
];

const FAST_KEYWORDS: &[&str] = &[
    "test", "vitest", "unit", "ui", "css", "a11y", "aria", "copy", "docs", "readme", "cleanup",
    "unused", "typo", "lint", "comment", "bump", "polish", "touch", "rename", "format", "badge",
    "button", "dialog", "modal",
];

const RISKY_TASK_TOKENS: &[&str] = &[
    "auth",
    "security",
    "db",
    "database",
    "schema",
    "migration",
    "engine",
    "policy",
    "store",
    "crypto",
    "permission",
    "session",
    "middleware",
    "deploy",
    "config/mod.rs",
    "route.ts",
];

fn contains_word_prefix(haystack_lower: &str, needle: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let nlen = needle.len();
    if nlen == 0 || bytes.len() < nlen {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(needle) {
        let abs = start + pos;
        let boundary_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        if boundary_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn count_explicit_tasks(goal: &str) -> usize {
    let mut count = 0usize;
    for line in goal.lines() {
        let t = line.trim_start_matches(['-', '*', ' ', '\t']);
        if (t.starts_with('T') && t.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
            || t.starts_with("Task ")
            || t.starts_with("task ")
        {
            count += 1;
        }
    }
    // Also count inline numbered markers like `(1)`, `(2)`, `(3)` when line markers are absent.
    if count == 0 {
        for n in 1..=9 {
            if goal.contains(&format!("({n})")) {
                count += 1;
            }
        }
    }
    count
}

fn count_explicit_files(goal: &str) -> usize {
    let mut seen = std::collections::HashSet::new();
    for raw in goal.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '`' | '\'' | '"')
    }) {
        let token = raw.trim_end_matches(['.', ':']);
        let looks_like_file = token.contains('/')
            && (token.ends_with(".rs")
                || token.ends_with(".ts")
                || token.ends_with(".tsx")
                || token.ends_with(".js")
                || token.ends_with(".mjs")
                || token.ends_with(".py")
                || token.ends_with(".md")
                || token.ends_with(".toml")
                || token.ends_with(".css")
                || token.ends_with(".json")
                || token.ends_with(".sh")
                || token.ends_with(".sql")
                || token.contains(".rs:")
                || token.contains(".ts:")
                || token.contains(".tsx:"));
        if looks_like_file {
            let base = token.split(':').next().unwrap_or(token);
            seen.insert(base.to_string());
        }
    }
    seen.len()
}

/// Deterministic, zero-LLM Pre-PLAN classifier for goal complexity.
///
/// Always fails safe toward `Balanced` (never silently downgrades ambiguous goals
/// to `Fast`) and clamps upward to `min_tier` when specified by the repository.
pub fn classify_goal_tier(goal: &str, min_tier: Option<RoutingTier>) -> (RoutingTier, String) {
    let lower = goal.to_ascii_lowercase();
    let task_count = count_explicit_tasks(goal);
    let file_count = count_explicit_files(goal);
    let deep_hit = DEEP_KEYWORDS
        .iter()
        .copied()
        .find(|kw| contains_word_prefix(&lower, kw));
    let fast_hit = FAST_KEYWORDS
        .iter()
        .copied()
        .find(|kw| contains_word_prefix(&lower, kw));

    let (classified, mut reason) = if let Some(kw) = deep_hit {
        (RoutingTier::Deep, format!("high-risk keyword '{kw}'"))
    } else if task_count >= 4 {
        (RoutingTier::Deep, format!("{task_count} explicit tasks"))
    } else if file_count >= 6 {
        (RoutingTier::Deep, format!("{file_count} explicit files"))
    } else if task_count <= 2 && file_count <= 3 {
        if let Some(kw) = fast_hit {
            (
                RoutingTier::Fast,
                format!("localized '{kw}' ({task_count} tasks, {file_count} files)"),
            )
        } else if goal.trim().len() <= 240 {
            (
                RoutingTier::Fast,
                format!("short goal ({} chars)", goal.trim().len()),
            )
        } else {
            (
                RoutingTier::Balanced,
                format!(
                    "standard scope ({task_count} tasks, {file_count} files, {} chars)",
                    goal.trim().len()
                ),
            )
        }
    } else {
        (
            RoutingTier::Balanced,
            format!("standard scope ({task_count} tasks, {file_count} files)"),
        )
    };

    if let Some(floor) = min_tier {
        if floor > classified {
            reason = format!("{reason}; clamped to min_tier '{floor}'");
            return (floor, reason);
        }
    }
    (classified, reason)
}

/// Post-PLAN per-task thinking refinement (ADR 025).
///
/// Uses the concrete parsed `PlanTask` (exact file list + title) to keep
/// localized tasks fast (`"off"`) and promote risky or wide tasks (`>= 4` files
/// or security/core paths) to `"low"`, without changing the active provider or
/// breaking Strata's KV prompt cache.
pub fn refine_step_thinking_for_task(
    base_step_thinking: &str,
    task: &PlanTask,
    min_tier: Option<RoutingTier>,
) -> String {
    let base = base_step_thinking.trim();
    if base.eq_ignore_ascii_case("high") || base.eq_ignore_ascii_case("medium") {
        return base.to_string();
    }
    let combined = format!("{} {}", task.title, task.files.join(" ")).to_ascii_lowercase();
    let touches_risky = RISKY_TASK_TOKENS.iter().any(|tok| combined.contains(tok));
    if min_tier == Some(RoutingTier::Deep) || touches_risky || task.files.len() >= 4 {
        return "low".to_string();
    }
    if task.files.len() <= 2 && !task.files.is_empty() {
        return "off".to_string();
    }
    if base.is_empty() {
        "off".to_string()
    } else {
        base.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_promotes_high_risk_and_large_goals_to_deep() {
        let (tier, reason) = classify_goal_tier("Refactor auth JWT revocation middleware", None);
        assert_eq!(tier, RoutingTier::Deep);
        assert!(reason.contains("refactor") || reason.contains("auth"));

        let (tier2, _) = classify_goal_tier("- T1: a\n- T2: b\n- T3: c\n- T4: d\n", None);
        assert_eq!(tier2, RoutingTier::Deep);
    }

    #[test]
    fn classify_routes_localized_ui_and_test_goals_to_fast_and_respects_min_tier() {
        let (tier, _) = classify_goal_tier(
            "Add focused unit test in tests/ui.test.tsx for button aria-label polish",
            None,
        );
        assert_eq!(tier, RoutingTier::Fast);

        let (clamped, reason) = classify_goal_tier(
            "Add focused unit test in tests/ui.test.tsx for button aria-label polish",
            Some(RoutingTier::Balanced),
        );
        assert_eq!(clamped, RoutingTier::Balanced);
        assert!(reason.contains("min_tier"));
    }

    #[test]
    fn classify_falls_safe_to_balanced_for_medium_scope() {
        let (tier, _) = classify_goal_tier(
            "Implement new export flow across src/a.rs, src/b.rs, src/c.rs, src/d.rs with CLI flag support",
            None,
        );
        assert_eq!(tier, RoutingTier::Balanced);
    }

    #[test]
    fn refine_step_thinking_promotes_wide_or_risky_tasks_and_keeps_small_tasks_off() {
        let small = PlanTask {
            done: false,
            id: Some("T1".into()),
            title: "Add button aria-label test".into(),
            files: vec!["tests/button.test.tsx".into()],
            verify: None,
            raw_line: String::new(),
        };
        assert_eq!(refine_step_thinking_for_task("low", &small, None), "off");

        let risky = PlanTask {
            done: false,
            id: Some("T2".into()),
            title: "Update session token verification".into(),
            files: vec!["src/lib/auth/session.ts".into()],
            verify: None,
            raw_line: String::new(),
        };
        assert_eq!(refine_step_thinking_for_task("off", &risky, None), "low");

        let wide = PlanTask {
            done: false,
            id: Some("T3".into()),
            title: "Update component styles".into(),
            files: vec![
                "src/a.tsx".into(),
                "src/b.tsx".into(),
                "src/c.tsx".into(),
                "src/d.tsx".into(),
            ],
            verify: None,
            raw_line: String::new(),
        };
        assert_eq!(refine_step_thinking_for_task("off", &wide, None), "low");
    }

    #[test]
    fn routing_config_target_resolution_falls_back_gracefully() {
        let cfg = RoutingConfig {
            fast: Some("turbo".into()),
            balanced: Some("std".into()),
            deep: None,
            default: RoutingTier::Balanced,
        };
        assert_eq!(cfg.target_for_tier(RoutingTier::Fast), Some("turbo"));
        assert_eq!(cfg.target_for_tier(RoutingTier::Balanced), Some("std"));
        assert_eq!(cfg.target_for_tier(RoutingTier::Deep), Some("std"));
    }
}
