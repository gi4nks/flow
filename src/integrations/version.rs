use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use chrono::Local;

use crate::error::FlowError;
use crate::integrations::git::is_git_repo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemverLevel {
    Major,
    Minor,
    Patch,
}

impl SemverLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            SemverLevel::Major => "major",
            SemverLevel::Minor => "minor",
            SemverLevel::Patch => "patch",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BumpRequest {
    Auto,
    Explicit(SemverLevel),
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BumpProposal {
    pub level: SemverLevel,
    pub reason: String,
    pub ambiguous: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionBumpResult {
    pub from: String,
    pub to: String,
    pub level: SemverLevel,
    pub tag: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeEvidence {
    pub commits: Vec<String>,
    pub changed_files: Vec<String>,
    pub file_statuses: Vec<(String, String)>,
    pub diff_lines: Vec<String>,
    pub goal: Option<String>,
}

pub fn parse_bump_request(raw: &str) -> Result<BumpRequest, FlowError> {
    match raw.trim().to_lowercase().as_str() {
        "auto" => Ok(BumpRequest::Auto),
        "major" => Ok(BumpRequest::Explicit(SemverLevel::Major)),
        "minor" => Ok(BumpRequest::Explicit(SemverLevel::Minor)),
        "patch" => Ok(BumpRequest::Explicit(SemverLevel::Patch)),
        "skip" | "none" => Ok(BumpRequest::Skip),
        other => Err(FlowError::Usage(format!(
            "invalid bump level '{other}' (expected: auto, patch, minor, major, skip)"
        ))),
    }
}

pub fn bump_semver(current: &str, level: SemverLevel) -> Result<String, FlowError> {
    let base = current.trim().split('-').next().unwrap_or(current).trim();
    let mut parts = base.split('.');
    let major: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FlowError::Config(format!("invalid semver '{current}'")))?;
    let minor: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FlowError::Config(format!("invalid semver '{current}'")))?;
    let patch: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FlowError::Config(format!("invalid semver '{current}'")))?;

    let (maj, min, pat) = match level {
        SemverLevel::Major => (major + 1, 0, 0),
        SemverLevel::Minor => (major, minor + 1, 0),
        SemverLevel::Patch => (major, minor, patch + 1),
    };
    Ok(format!("{maj}.{min}.{pat}"))
}

pub fn propose_bump_from_commits(commits: &[String], goal: Option<&str>) -> BumpProposal {
    propose_bump_from_commits_with_files(commits, &[], goal)
}

pub fn propose_bump_from_commits_with_files(
    commits: &[String],
    changed_files: &[String],
    goal: Option<&str>,
) -> BumpProposal {
    propose_bump_from_evidence(&ChangeEvidence {
        commits: commits.to_vec(),
        changed_files: changed_files.to_vec(),
        file_statuses: Vec::new(),
        diff_lines: Vec::new(),
        goal: goal.map(str::to_string),
    })
}

pub fn propose_bump_from_evidence(evidence: &ChangeEvidence) -> BumpProposal {
    let mut major_commit = false;
    let mut minor_commit = false;
    let mut patch_commit = false;
    let mut flow_commits = false;

    for raw in &evidence.commits {
        let lower = raw.to_lowercase();
        if is_ignored_commit(&lower) {
            continue;
        }
        if has_breaking_footer(raw) {
            major_commit = true;
            continue;
        }
        if let Some((ty, scope, bang)) = conventional_type(raw) {
            if bang {
                major_commit = true;
                continue;
            }
            if ty == "feat" && scope == "flow" {
                // Flow task descriptions are prose; their changed files decide the level.
                flow_commits = true;
                continue;
            }
            if ty == "feat" {
                if DOC_OR_MAINTENANCE_SCOPES.contains(&scope.as_str()) {
                    patch_commit = true;
                } else {
                    minor_commit = true;
                }
                continue;
            }
            if PATCH_TYPES.contains(&ty.as_str()) {
                patch_commit = true;
                continue;
            }
        }
        if lower.starts_with("revert ") {
            patch_commit = true;
        }
    }

    if let Some(g) = evidence.goal.as_deref() {
        let first = g.lines().next().unwrap_or("");
        if has_breaking_footer(first) {
            major_commit = true;
        }
        if let Some((ty, scope, bang)) = conventional_type(first) {
            if bang {
                major_commit = true;
            } else if ty == "feat"
                && scope != "flow"
                && !DOC_OR_MAINTENANCE_SCOPES.contains(&scope.as_str())
            {
                minor_commit = true;
            } else if PATCH_TYPES.contains(&ty.as_str()) {
                patch_commit = true;
            }
        }
    }

    if major_commit {
        return BumpProposal {
            level: SemverLevel::Major,
            reason: "breaking change detected in commits".to_string(),
            ambiguous: false,
        };
    }

    let diff = parse_diff_lines(&evidence.diff_lines);
    if let Some(reason) = major_diff_reason(&diff) {
        return BumpProposal {
            level: SemverLevel::Major,
            reason,
            ambiguous: false,
        };
    }
    if minor_commit {
        return BumpProposal {
            level: SemverLevel::Minor,
            reason: "feat commit(s) detected".to_string(),
            ambiguous: false,
        };
    }
    if let Some(reason) = minor_diff_reason(&diff, &evidence.changed_files, &evidence.file_statuses)
    {
        return BumpProposal {
            level: SemverLevel::Minor,
            reason,
            ambiguous: false,
        };
    }
    if patch_commit {
        return BumpProposal {
            level: SemverLevel::Patch,
            reason: "fix/refactor/maintenance changes only".to_string(),
            ambiguous: false,
        };
    }
    if let Some(reason) = patch_only_reason(&evidence.changed_files) {
        return BumpProposal {
            level: SemverLevel::Patch,
            reason: reason.to_string(),
            ambiguous: false,
        };
    }
    BumpProposal {
        level: SemverLevel::Patch,
        reason: if flow_commits {
            "flow task changes with unclear surface".to_string()
        } else {
            "mixed or unclear change signals".to_string()
        },
        ambiguous: true,
    }
}

const PATCH_TYPES: &[&str] = &[
    "fix", "docs", "doc", "test", "tests", "chore", "style", "perf", "refactor", "build", "ci",
    "revert",
];

const DOC_OR_MAINTENANCE_SCOPES: &[&str] = &[
    "docs", "doc", "test", "tests", "chore", "ci", "build", "style", "refactor",
];

fn has_breaking_footer(message: &str) -> bool {
    message.lines().any(|line| {
        let lower = line.to_lowercase();
        lower.starts_with("breaking change:") || lower.starts_with("breaking-change:")
    })
}

fn is_ignored_commit(lower: &str) -> bool {
    lower.starts_with("merge branch ")
        || lower.starts_with("chore(release):")
        || lower.starts_with("chore(flow): complete remaining")
}

fn conventional_type(subject: &str) -> Option<(String, String, bool)> {
    let s = subject.trim();
    let colon = s.find(':')?;
    let head = &s[..colon];
    let (ty, scope, bang) = if let Some(open) = head.find('(') {
        let close = head[open..].find(')')? + open;
        (
            head[..open].trim(),
            head[open + 1..close].trim(),
            head[close + 1..].trim() == "!",
        )
    } else {
        let trimmed = head.trim_end();
        (
            trimmed.trim_end_matches('!').trim(),
            "",
            trimmed.ends_with('!'),
        )
    };
    let ty = ty.to_lowercase();
    if ty.is_empty() || !ty.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some((ty, scope.to_lowercase(), bang))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffLineKind {
    Add,
    Remove,
}

#[derive(Debug, Clone)]
struct DiffLine {
    file: String,
    kind: DiffLineKind,
    text: String,
}

fn parse_diff_lines(raw: &[String]) -> Vec<DiffLine> {
    let mut current = String::new();
    let mut out = Vec::new();
    for line in raw {
        if line.starts_with("diff --git ") {
            current.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- a/") {
            current = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current = rest.trim().to_string();
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("@@ ") {
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            out.push(DiffLine {
                file: current.clone(),
                kind: DiffLineKind::Add,
                text: text.to_string(),
            });
        } else if let Some(text) = line.strip_prefix('-') {
            out.push(DiffLine {
                file: current.clone(),
                kind: DiffLineKind::Remove,
                text: text.to_string(),
            });
        }
    }
    out
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension(path: &str) -> &str {
    file_name(path)
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or("")
}

fn is_docs_path(lower: &str) -> bool {
    matches!(extension(lower), "md" | "mdx" | "txt" | "rst" | "adoc")
        || lower.starts_with("docs/")
        || lower.starts_with("prompts/")
}

fn is_test_path(lower: &str) -> bool {
    let name = file_name(lower);
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/test/")
        || lower.contains("__tests__")
        || lower.contains("/fixtures/")
        || name.starts_with("test_")
        || name.ends_with("_test.rs")
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn is_ui_only_path(lower: &str) -> bool {
    matches!(
        extension(lower),
        "css"
            | "scss"
            | "sass"
            | "less"
            | "styl"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "ico"
            | "webp"
            | "woff"
            | "woff2"
            | "ttf"
    ) || lower.starts_with("public/")
        || lower.starts_with("assets/")
        || lower.starts_with("styles/")
}

fn is_maintenance_path(lower: &str) -> bool {
    let name = file_name(lower);
    matches!(
        name,
        "cargo.lock"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "poetry.lock"
            | ".gitignore"
            | ".dockerignore"
            | ".editorconfig"
            | "rustfmt.toml"
            | "clippy.toml"
            | "makefile"
    ) || name.starts_with("license")
        || name.starts_with("dockerfile")
        || lower.starts_with(".github/")
}

fn is_application_source(path: &str) -> bool {
    let lower = path.to_lowercase();
    if is_docs_path(&lower) || is_test_path(&lower) || is_ui_only_path(&lower) {
        return false;
    }
    matches!(
        extension(&lower),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "rb"
            | "php"
            | "cs"
    )
}

fn is_cli_path(lower: &str) -> bool {
    let name = file_name(lower);
    lower.contains("/cli/")
        || lower.starts_with("cli/")
        || matches!(name, "main.rs" | "cli.rs" | "cli.py" | "cli.ts" | "cli.js")
}

fn is_migration_path(lower: &str) -> bool {
    lower.contains("migration") || extension(lower) == "sql"
}

fn is_documented_config_path(lower: &str) -> bool {
    if is_test_path(lower)
        || is_maintenance_path(lower)
        || matches!(
            file_name(lower),
            "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "requirements.txt"
        )
    {
        return false;
    }
    matches!(
        extension(lower),
        "md" | "toml" | "yaml" | "yml" | "json" | "env"
    ) || file_name(lower).starts_with(".env")
}

fn is_manifest_path(lower: &str) -> bool {
    matches!(
        file_name(lower),
        "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "requirements.txt"
    )
}

fn config_key(line: &str) -> Option<String> {
    let t = line.trim();
    if t.starts_with("//") {
        return None;
    }
    let t = t.trim_start_matches('#').trim();
    let t = t.trim_start_matches(['-', '*']).trim();
    let candidate = if let Some(cell) = t.strip_prefix('|') {
        cell.split('|').next()?.trim().trim_matches('`').to_string()
    } else {
        let (key_part, _) = t.split_once('=').or_else(|| t.split_once(':'))?;
        key_part
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim_matches('`')
            .trim()
            .to_string()
    };
    if candidate.is_empty() || candidate.len() > 64 {
        return None;
    }
    let mut chars = candidate.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !candidate
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@'))
    {
        return None;
    }
    Some(candidate)
}

fn documented_config_key(dl: &DiffLine) -> Option<String> {
    if !is_documented_config_path(&dl.file.to_lowercase()) {
        return None;
    }
    let key = config_key(&dl.text)?;
    if matches!(
        key.as_str(),
        "name"
            | "version"
            | "edition"
            | "description"
            | "license"
            | "repository"
            | "type"
            | "main"
            | "private"
            | "author"
            | "homepage"
    ) {
        return None;
    }
    Some(key)
}

fn dependency_key(dl: &DiffLine) -> Option<String> {
    let lower = dl.file.to_lowercase();
    if !is_manifest_path(&lower) || is_test_path(&lower) {
        return None;
    }
    let name = file_name(&lower);
    let key = config_key(&dl.text)?;
    if matches!(
        key.as_str(),
        "name"
            | "version"
            | "edition"
            | "rust-version"
            | "license"
            | "description"
            | "repository"
            | "homepage"
            | "documentation"
            | "authors"
            | "readme"
            | "keywords"
            | "categories"
            | "publish"
            | "default-run"
            | "autobins"
            | "autoexamples"
            | "autotests"
            | "autobenches"
            | "workspace"
            | "resolver"
            | "members"
            | "exclude"
            | "type"
            | "main"
            | "private"
            | "author"
            | "scripts"
            | "dependencies"
            | "devDependencies"
    ) {
        return None;
    }
    let rhs = if name == "package.json" {
        dl.text.split_once(':').map(|(_, r)| r).unwrap_or("")
    } else {
        dl.text.split_once('=').map(|(_, r)| r).unwrap_or("")
    };
    if rhs.contains('"') || rhs.contains('\'') || rhs.contains("version") {
        Some(key)
    } else {
        None
    }
}

fn schema_version_value(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with("--")
    {
        return None;
    }
    let (lhs, rhs) = trimmed.split_once('=')?;
    let lhs = lhs.trim().to_uppercase();
    let (ident, start) = if let Some(pos) = lhs.find("SCHEMA_VERSION") {
        ("SCHEMA_VERSION", pos)
    } else {
        let pos = lhs.find("USER_VERSION")?;
        ("USER_VERSION", pos)
    };
    let before = lhs[..start].trim();
    let after = lhs[start + ident.len()..].trim();
    if !before.split_whitespace().all(|word| {
        matches!(
            word,
            "PRAGMA"
                | "PUB"
                | "CONST"
                | "STATIC"
                | "LET"
                | "EXPORT"
                | "FINAL"
                | "VAL"
                | "VAR"
                | "SET"
        )
    }) {
        return None;
    }
    if let Some(ty) = after.strip_prefix(':') {
        let ty = ty.trim();
        if ty.is_empty() || !ty.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
    } else if !after.is_empty() {
        return None;
    }
    let val = rhs
        .split("//")
        .next()?
        .split("/*")
        .next()?
        .split("--")
        .next()?
        .trim()
        .trim_end_matches(';')
        .trim();
    if val.is_empty() || !val.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(val.to_string())
}

fn destructive_migration_signal(dl: &DiffLine) -> bool {
    let lower = dl.file.to_lowercase();
    if !is_migration_path(&lower) && !is_application_source(&dl.file) {
        return false;
    }
    let upper = dl.text.to_uppercase();
    upper.contains("DROP TABLE")
        || upper.contains("DROP COLUMN")
        || upper.contains("RENAME COLUMN")
        || (upper.contains("ALTER TABLE") && upper.contains("RENAME TO"))
}

fn db_schema_signal(dl: &DiffLine) -> bool {
    let lower = dl.file.to_lowercase();
    if !is_migration_path(&lower) && !is_application_source(&dl.file) {
        return false;
    }
    let upper = dl.text.to_uppercase();
    upper.contains("CREATE TABLE")
        || upper.contains("CREATE INDEX")
        || upper.contains("CREATE VIEW")
        || (upper.contains("ALTER TABLE") && upper.contains("ADD COLUMN"))
}

fn is_clap_command_variant(t: &str) -> bool {
    let t = t.trim().trim_end_matches(',').trim();
    let Some((name, rest)) = t.split_once('(') else {
        return false;
    };
    let inner = rest.trim_end_matches(')');
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && inner.ends_with("Args")
        && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn cli_surface_signal(dl: &DiffLine) -> bool {
    let t = dl.text.trim();
    if t.contains(".subcommand(") || t.contains("Command::new(") {
        return true;
    }
    if !is_cli_path(&dl.file.to_lowercase()) {
        return false;
    }
    t.starts_with("#[command(")
        || t.starts_with("#[arg(")
        || t.contains(".arg(")
        || t.contains(".long(")
        || is_clap_command_variant(t)
        || (t.contains("\"--") && (t.contains('(') || t.contains('=')))
}

fn api_route_signal(dl: &DiffLine) -> bool {
    if !is_application_source(&dl.file) {
        return false;
    }
    let t = dl.text.trim();
    [
        "#[get(",
        "#[post(",
        "#[put(",
        "#[delete(",
        "#[patch(",
        "#[route(",
        ".route(",
        "@app.get(",
        "@app.post(",
        "@router.get(",
        "@router.post(",
        "router.get(",
        "router.post(",
        "app.get(",
        "app.post(",
        "\"/api/",
        "\"/v1/",
    ]
    .iter()
    .any(|p| t.contains(p))
}

fn public_api_signal(dl: &DiffLine) -> bool {
    if !is_application_source(&dl.file) {
        return false;
    }
    let t = dl.text.trim();
    [
        "pub fn ",
        "pub async fn ",
        "pub unsafe fn ",
        "pub const fn ",
        "pub struct ",
        "pub enum ",
        "pub trait ",
        "pub const ",
        "pub static ",
        "pub type ",
        "pub use ",
        "pub mod ",
        "export function ",
        "export async function ",
        "export const ",
        "export class ",
        "export interface ",
        "export type ",
        "export default ",
    ]
    .iter()
    .any(|p| t.contains(p))
}

fn major_diff_reason(diff: &[DiffLine]) -> Option<String> {
    let mut old_schema: Vec<String> = Vec::new();
    let mut new_schema: Vec<String> = Vec::new();
    for dl in diff {
        if !(is_migration_path(&dl.file.to_lowercase()) || is_application_source(&dl.file)) {
            continue;
        }
        if let Some(val) = schema_version_value(&dl.text) {
            match dl.kind {
                DiffLineKind::Remove => old_schema.push(val),
                DiffLineKind::Add => new_schema.push(val),
            }
        }
    }
    if !old_schema.is_empty() && old_schema != new_schema {
        return Some("SCHEMA_VERSION / PRAGMA user_version bump detected in diff".to_string());
    }
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Add && destructive_migration_signal(dl))
    {
        return Some("destructive migration detected in diff".to_string());
    }
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Remove && cli_surface_signal(dl))
    {
        return Some("removed public CLI subcommand/flag detected in diff".to_string());
    }
    let removed_keys: Vec<(String, String)> = diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Remove)
        .filter_map(|dl| documented_config_key(dl).map(|k| (dl.file.clone(), k)))
        .collect();
    let added_keys: Vec<(String, String)> = diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Add)
        .filter_map(|dl| documented_config_key(dl).map(|k| (dl.file.clone(), k)))
        .collect();
    if removed_keys.iter().any(|k| !added_keys.contains(k)) {
        return Some("removed or renamed documented config key detected in diff".to_string());
    }
    None
}

fn minor_diff_reason(
    diff: &[DiffLine],
    changed_files: &[String],
    file_statuses: &[(String, String)],
) -> Option<String> {
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Add && cli_surface_signal(dl))
    {
        return Some("new public CLI subcommand/flag detected in diff".to_string());
    }
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Add && api_route_signal(dl))
    {
        return Some("new API route detected in diff".to_string());
    }
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Add && db_schema_signal(dl))
        || changed_files
            .iter()
            .any(|f| is_migration_path(&f.to_lowercase()))
    {
        return Some("new database table/column/migration detected in diff".to_string());
    }
    let removed_keys: Vec<(String, String)> = diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Remove)
        .filter_map(|dl| documented_config_key(dl).map(|k| (dl.file.clone(), k)))
        .collect();
    if diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Add)
        .filter_map(|dl| documented_config_key(dl).map(|k| (dl.file.clone(), k)))
        .any(|k| !removed_keys.contains(&k))
    {
        return Some("new public config key detected in diff".to_string());
    }
    let removed_deps: Vec<(String, String)> = diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Remove)
        .filter_map(|dl| dependency_key(dl).map(|k| (dl.file.clone(), k)))
        .collect();
    if diff
        .iter()
        .filter(|dl| dl.kind == DiffLineKind::Add)
        .filter_map(|dl| dependency_key(dl).map(|k| (dl.file.clone(), k)))
        .any(|k| !removed_deps.contains(&k))
    {
        return Some("new dependency detected in diff".to_string());
    }
    if diff
        .iter()
        .any(|dl| dl.kind == DiffLineKind::Add && public_api_signal(dl))
    {
        return Some("new public API in application source detected in diff".to_string());
    }
    if file_statuses
        .iter()
        .any(|(status, path)| status.starts_with('A') && is_application_source(path))
    {
        return Some("new application source file detected".to_string());
    }
    None
}

fn patch_only_reason(changed_files: &[String]) -> Option<&'static str> {
    if changed_files.is_empty() {
        return None;
    }
    let mut saw_docs = false;
    let mut saw_tests = false;
    let mut saw_ui = false;
    let mut saw_maint = false;
    for path in changed_files {
        let lower = path.to_lowercase();
        if is_docs_path(&lower) {
            saw_docs = true;
        } else if is_test_path(&lower) {
            saw_tests = true;
        } else if is_ui_only_path(&lower) {
            saw_ui = true;
        } else if is_maintenance_path(&lower) {
            saw_maint = true;
        } else {
            return None;
        }
    }
    Some(match (saw_docs, saw_tests, saw_ui, saw_maint) {
        (true, false, false, false) => "docs-only changes",
        (false, true, false, false) => "tests-only changes",
        (false, false, true, false) => "UI/CSS-only changes",
        (false, false, false, true) => "maintenance-only changes",
        _ => "docs/tests/UI/maintenance changes only",
    })
}

fn last_tag_range(repo_dir: &Path) -> Option<String> {
    Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["describe", "--tags", "--abbrev=0", "--match", "v*"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|tag| format!("{tag}..HEAD"))
}

fn git_lines(repo_dir: &Path, args: &[&str]) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn log_lines_for_range(repo_dir: &Path, range: Option<&str>) -> Vec<String> {
    git_lines(
        repo_dir,
        &["log", "--format=%s%n%b", range.unwrap_or("-n15")],
    )
}

pub fn recent_commits_since_last_tag(repo_dir: &Path) -> Vec<String> {
    if !is_git_repo(repo_dir) {
        return Vec::new();
    }
    log_lines_for_range(repo_dir, last_tag_range(repo_dir).as_deref())
}

pub fn collect_change_evidence(repo_dir: &Path) -> ChangeEvidence {
    let mut evidence = ChangeEvidence::default();
    if !is_git_repo(repo_dir) {
        return evidence;
    }
    let range = last_tag_range(repo_dir);
    let diff_range = range.clone().unwrap_or_else(|| "HEAD~15..HEAD".to_string());
    evidence.commits = log_lines_for_range(repo_dir, range.as_deref());
    evidence.changed_files = git_lines(repo_dir, &["diff", "--name-only", &diff_range]);
    evidence.file_statuses = git_lines(repo_dir, &["diff", "--name-status", &diff_range])
        .iter()
        .filter_map(|line| {
            let (status, rest) = line.split_once('\t')?;
            let path = if status.starts_with('R') || status.starts_with('C') {
                rest.split_once('\t').map(|(_, new)| new).unwrap_or(rest)
            } else {
                rest
            };
            Some((status.to_string(), path.to_string()))
        })
        .collect();
    evidence.diff_lines = git_lines(repo_dir, &["diff", "--unified=0", &diff_range]);
    evidence
}

pub fn detect_current_version(repo_dir: &Path) -> Option<String> {
    let cargo = repo_dir.join("Cargo.toml");
    if cargo.is_file() {
        if let Ok(raw) = fs::read_to_string(&cargo) {
            if let Some(ver) = extract_cargo_version(&raw) {
                return Some(ver);
            }
        }
    }
    let pkg = repo_dir.join("package.json");
    if pkg.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(ver) = val.get("version").and_then(|v| v.as_str()) {
                    return Some(ver.to_string());
                }
            }
        }
    }
    None
}

pub fn resolve_bump_level_interactively(
    current_version: &str,
    proposal: &BumpProposal,
    yes: bool,
) -> Result<Option<SemverLevel>, FlowError> {
    if !proposal.ambiguous || yes {
        return Ok(Some(proposal.level));
    }
    let next = bump_semver(current_version, proposal.level)?;
    print!(
        "Version bump unclear ({}). Proposed {} ({} -> {}). Choose [p]atch / [m]inor / [M]ajor / [s]kip (default: {}): ",
        proposal.reason,
        proposal.level.as_str(),
        current_version,
        next,
        proposal.level.as_str()
    );
    let _ = io::stdout().flush();
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    match input.trim() {
        "" => Ok(Some(proposal.level)),
        "p" | "P" | "patch" => Ok(Some(SemverLevel::Patch)),
        "m" | "minor" => Ok(Some(SemverLevel::Minor)),
        "M" | "major" => Ok(Some(SemverLevel::Major)),
        "s" | "S" | "skip" => Ok(None),
        other => Err(FlowError::Usage(format!(
            "invalid bump selection '{other}'"
        ))),
    }
}

pub fn apply_version_bump(
    repo_dir: &Path,
    level: SemverLevel,
) -> Result<Option<VersionBumpResult>, FlowError> {
    let mut touched_files: Vec<&'static str> = Vec::new();
    let (from, to) = if repo_dir.join("Cargo.toml").is_file() {
        let cargo_path = repo_dir.join("Cargo.toml");
        let raw = fs::read_to_string(&cargo_path)?;
        let Some(old_ver) = extract_cargo_version(&raw) else {
            return Ok(None);
        };
        let new_ver = bump_semver(&old_ver, level)?;
        let updated = replace_cargo_version(&raw, &old_ver, &new_ver)?;
        fs::write(&cargo_path, updated)?;
        touched_files.push("Cargo.toml");

        let lock_path = repo_dir.join("Cargo.lock");
        if lock_path.is_file() {
            if let Some(pkg_name) = extract_cargo_name(&raw) {
                let lock_raw = fs::read_to_string(&lock_path)?;
                if let Some(lock_updated) =
                    replace_cargo_lock_version(&lock_raw, &pkg_name, &old_ver, &new_ver)
                {
                    fs::write(&lock_path, lock_updated)?;
                    touched_files.push("Cargo.lock");
                }
            }
        }
        (old_ver, new_ver)
    } else if repo_dir.join("package.json").is_file() {
        let pkg_path = repo_dir.join("package.json");
        let raw = fs::read_to_string(&pkg_path)?;
        let mut val: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| FlowError::Config(format!("invalid package.json: {e}")))?;
        let Some(old_ver) = val
            .get("version")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        else {
            return Ok(None);
        };
        let new_ver = bump_semver(&old_ver, level)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "version".to_string(),
                serde_json::Value::String(new_ver.clone()),
            );
        }
        let formatted = serde_json::to_string_pretty(&val)
            .map_err(|e| FlowError::Config(format!("serialize package.json: {e}")))?;
        fs::write(&pkg_path, format!("{formatted}\n"))?;
        touched_files.push("package.json");
        (old_ver, new_ver)
    } else {
        return Ok(None);
    };

    let changelog_path = repo_dir.join("CHANGELOG.md");
    if changelog_path.is_file() {
        let existing = fs::read_to_string(&changelog_path)?;
        let updated = prepend_changelog_entry(&existing, &to);
        fs::write(&changelog_path, updated)?;
        touched_files.push("CHANGELOG.md");
    }

    let tag = format!("v{to}");
    if is_git_repo(repo_dir) {
        let mut add_args = vec!["add", "--"];
        add_args.extend(touched_files.iter().copied());
        let add_out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(&add_args)
            .output()?;
        if !add_out.status.success() {
            return Err(FlowError::Integration(
                "version",
                format!(
                    "git add failed: {}",
                    String::from_utf8_lossy(&add_out.stderr).trim()
                ),
            ));
        }
        let msg = format!("chore(release): {tag}");
        let commit_out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["commit", "-m", &msg])
            .output()?;
        if !commit_out.status.success() {
            return Err(FlowError::Integration(
                "version",
                format!(
                    "git commit failed: {}",
                    String::from_utf8_lossy(&commit_out.stderr).trim()
                ),
            ));
        }
        let tag_out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["tag", &tag])
            .output()?;
        if !tag_out.status.success() {
            return Err(FlowError::Integration(
                "version",
                format!(
                    "git tag failed: {}",
                    String::from_utf8_lossy(&tag_out.stderr).trim()
                ),
            ));
        }
    }

    Ok(Some(VersionBumpResult {
        from,
        to,
        level,
        tag,
    }))
}

fn extract_cargo_name(raw: &str) -> Option<String> {
    extract_package_field(raw, "name")
}

fn extract_cargo_version(raw: &str) -> Option<String> {
    extract_package_field(raw, "version")
}

fn extract_package_field(raw: &str, key: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_pkg = trimmed == "[package]";
            continue;
        }
        if in_pkg {
            if let Some(rest) = trimmed.strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(after_eq) = rest.strip_prefix('=') {
                    let val = after_eq.trim().trim_matches('"').trim_matches('\'');
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

fn replace_cargo_version(raw: &str, old_ver: &str, new_ver: &str) -> Result<String, FlowError> {
    let mut in_pkg = false;
    let mut replaced = false;
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_pkg = trimmed == "[package]";
            out.push(line.to_string());
            continue;
        }
        if in_pkg && !replaced && trimmed.starts_with("version") && trimmed.contains(old_ver) {
            out.push(line.replacen(old_ver, new_ver, 1));
            replaced = true;
        } else {
            out.push(line.to_string());
        }
    }
    if !replaced {
        return Err(FlowError::Config(
            "could not update [package] version in Cargo.toml".into(),
        ));
    }
    let mut joined = out.join("\n");
    if raw.ends_with('\n') {
        joined.push('\n');
    }
    Ok(joined)
}

fn replace_cargo_lock_version(
    lock_raw: &str,
    pkg_name: &str,
    old_ver: &str,
    new_ver: &str,
) -> Option<String> {
    let needle_name = format!("name = \"{pkg_name}\"");
    let needle_ver = format!("version = \"{old_ver}\"");
    let mut lines: Vec<String> = lock_raw.lines().map(|l| l.to_string()).collect();
    let mut found_pkg = false;
    let mut changed = false;
    for line in &mut lines {
        let t = line.trim();
        if t == "[[package]]" {
            found_pkg = false;
        } else if t == needle_name {
            found_pkg = true;
        } else if found_pkg && t == needle_ver {
            *line = line.replacen(old_ver, new_ver, 1);
            changed = true;
            break;
        }
    }
    if !changed {
        return None;
    }
    let mut out = lines.join("\n");
    if lock_raw.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

fn prepend_changelog_entry(existing: &str, new_ver: &str) -> String {
    let date = Local::now().format("%Y-%m-%d").to_string();
    let entry = format!("## [{new_ver}] - {date}\n\n- Release v{new_ver}\n\n");
    if let Some(pos) = existing.find("## [") {
        let mut out = String::with_capacity(existing.len() + entry.len());
        out.push_str(&existing[..pos]);
        out.push_str(&entry);
        out.push_str(&existing[pos..]);
        out
    } else if existing.trim().is_empty() {
        format!("# Changelog\n\n{entry}")
    } else {
        format!("{}\n\n{entry}", existing.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn bumps_semver_levels_correctly() {
        assert_eq!(bump_semver("0.9.3", SemverLevel::Patch).unwrap(), "0.9.4");
        assert_eq!(bump_semver("0.9.3", SemverLevel::Minor).unwrap(), "0.10.0");
        assert_eq!(bump_semver("0.9.3", SemverLevel::Major).unwrap(), "1.0.0");
    }

    fn diff_hunk(file: &str, lines: &[&str]) -> Vec<String> {
        let mut out = vec![
            format!("diff --git a/{file} b/{file}"),
            format!("--- a/{file}"),
            format!("+++ b/{file}"),
        ];
        out.extend(lines.iter().map(|l| l.to_string()));
        out
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn classifies_major_commit_signals() {
        let p = propose_bump_from_commits(&["feat!: drop legacy api".into()], None);
        assert_eq!(p.level, SemverLevel::Major);
        assert!(!p.ambiguous);

        let p = propose_bump_from_commits(
            &[
                "fix: tighten validation".to_string(),
                "BREAKING CHANGE: remove --old flag".to_string(),
            ],
            None,
        );
        assert_eq!(p.level, SemverLevel::Major);

        let p = propose_bump_from_commits(&[], Some("BREAKING CHANGE: CLI rewrite"));
        assert_eq!(p.level, SemverLevel::Major);
    }

    #[test]
    fn requires_strict_breaking_footer_or_bang_subject() {
        // Body prose documenting the legacy marker (including bullets and quotes) is not a footer.
        let prose = concat!(
            "feat(flow): complete remaining tasks\n\n",
            "The classifier used to match BREAKING CHANGE: anywhere in %s%n%b.\n",
            "- BREAKING CHANGE: documented as prose in the body\n",
            "  'breaking-change: quoted example'\n",
        );
        let p = propose_bump_from_commits(&[prose.to_string()], None);
        assert_ne!(p.level, SemverLevel::Major);
        assert!(p.ambiguous);

        let footer = concat!(
            "feat: tidy commit parser\n\n",
            "BREAKING CHANGE: drop legacy commit format\n"
        );
        let p = propose_bump_from_commits(&[footer.to_string()], None);
        assert_eq!(p.level, SemverLevel::Major);

        let hyphen_footer = "fix: tidy\n\nbreaking-change: remove --old flag";
        let p = propose_bump_from_commits(&[hyphen_footer.to_string()], None);
        assert_eq!(p.level, SemverLevel::Major);

        let bang = "feat(api)!: remove deprecated endpoint";
        let p = propose_bump_from_commits(&[bang.to_string()], None);
        assert_eq!(p.level, SemverLevel::Major);

        let goal_prose = "Fix BREAKING CHANGE: detection in the classifier";
        let p = propose_bump_from_commits(&[], Some(goal_prose));
        assert_ne!(p.level, SemverLevel::Major);

        let p = propose_bump_from_commits(&[], Some("BREAKING CHANGE: CLI rewrite"));
        assert_eq!(p.level, SemverLevel::Major);
        let p = propose_bump_from_commits(&[], Some("breaking-change: CLI rewrite"));
        assert_eq!(p.level, SemverLevel::Major);
        let p = propose_bump_from_commits(&[], Some("feat!: drop legacy api"));
        assert_eq!(p.level, SemverLevel::Major);
    }

    #[test]
    fn classifies_major_diff_signals() {
        let cases: Vec<(&str, &str, Vec<String>)> = vec![
            (
                "src/db.rs",
                "SCHEMA_VERSION",
                diff_hunk(
                    "src/db.rs",
                    &[
                        "-pub const SCHEMA_VERSION: i64 = 3;",
                        "+pub const SCHEMA_VERSION: i64 = 4;",
                    ],
                ),
            ),
            (
                "migrations/001.sql",
                "PRAGMA user_version",
                diff_hunk(
                    "migrations/001.sql",
                    &["-PRAGMA user_version = 2;", "+PRAGMA user_version = 3;"],
                ),
            ),
            (
                "migrations/002.sql",
                "destructive migration",
                diff_hunk("migrations/002.sql", &["+DROP TABLE legacy_jobs;"]),
            ),
            (
                "migrations/003.sql",
                "destructive migration",
                diff_hunk(
                    "migrations/003.sql",
                    &["+ALTER TABLE jobs DROP COLUMN note;"],
                ),
            ),
            (
                "migrations/004.sql",
                "destructive migration",
                diff_hunk(
                    "migrations/004.sql",
                    &["+ALTER TABLE jobs RENAME COLUMN a TO b;"],
                ),
            ),
            (
                "src/main.rs",
                "removed public CLI",
                diff_hunk("src/main.rs", &["-    Doctor(DoctorArgs),"]),
            ),
            (
                "src/cli/doctor.rs",
                "removed public CLI",
                diff_hunk("src/cli/doctor.rs", &["-#[arg(long)]", "-    json: bool,"]),
            ),
            (
                "CONTEXT.md",
                "removed or renamed documented config key",
                diff_hunk("CONTEXT.md", &["-timeout_secs = 30"]),
            ),
            (
                "flow.toml",
                "removed or renamed documented config key",
                diff_hunk("flow.toml", &["-old_key = 1", "+new_key = 1"]),
            ),
        ];
        for (file, reason, diff_lines) in cases {
            let p = propose_bump_from_evidence(&ChangeEvidence {
                changed_files: vec![file.to_string()],
                diff_lines,
                ..Default::default()
            });
            assert_eq!(p.level, SemverLevel::Major, "{file}");
            assert!(!p.ambiguous, "{file}");
            assert!(p.reason.contains(reason), "{file}: {}", p.reason);
        }
    }

    #[test]
    fn schema_version_prose_in_docs_does_not_trigger_major() {
        let cases: Vec<(&str, Vec<&str>)> = vec![
            (
                "CONTRACTS.md",
                vec![
                    "-The current `SCHEMA_VERSION = 5` is documented here.",
                    "+The current `SCHEMA_VERSION = 5` is documented here for clarity.",
                ],
            ),
            (
                "docs/specs/storage.md",
                vec![
                    "-When SCHEMA_VERSION = 5, legacy readers stay compatible.",
                    "+When SCHEMA_VERSION = 5, legacy readers stay compatible (unchanged).",
                ],
            ),
            (
                "docs/adr/0001-storage.md",
                vec![
                    "-Example: SCHEMA_VERSION = 5 in the archived spec.",
                    "+Example: SCHEMA_VERSION = 5 in the archived spec (historical).",
                ],
            ),
        ];
        for (file, lines) in cases {
            let p = propose_bump_from_evidence(&ChangeEvidence {
                changed_files: vec![file.to_string()],
                diff_lines: diff_hunk(file, &lines),
                ..Default::default()
            });
            assert_ne!(p.level, SemverLevel::Major, "{file}: {}", p.reason);
            assert!(!p.reason.contains("SCHEMA_VERSION"), "{file}: {}", p.reason);
        }
    }

    #[test]
    fn schema_version_bump_in_code_or_sql_triggers_major() {
        let cases: Vec<(&str, Vec<&str>)> = vec![
            (
                "src/db.rs",
                vec![
                    "-pub const SCHEMA_VERSION: i64 = 5;",
                    "+pub const SCHEMA_VERSION: i64 = 6;",
                ],
            ),
            (
                "schema.sql",
                vec!["-PRAGMA user_version = 5;", "+PRAGMA user_version = 6;"],
            ),
        ];
        for (file, lines) in cases {
            let p = propose_bump_from_evidence(&ChangeEvidence {
                changed_files: vec![file.to_string()],
                diff_lines: diff_hunk(file, &lines),
                ..Default::default()
            });
            assert_eq!(p.level, SemverLevel::Major, "{file}");
            assert!(!p.ambiguous, "{file}");
            assert!(p.reason.contains("SCHEMA_VERSION"), "{file}: {}", p.reason);
        }
    }

    #[test]
    fn schema_version_unchanged_or_non_numeric_does_not_trigger_major() {
        let cases: Vec<(&str, Vec<&str>)> = vec![
            (
                "src/db.rs",
                vec![
                    "-pub const SCHEMA_VERSION: i64 = 5;",
                    "+pub const SCHEMA_VERSION: i64 = 5; // still current",
                ],
            ),
            (
                "migrations/001.sql",
                vec!["-PRAGMA user_version = 5;", "+PRAGMA user_version = 5;"],
            ),
            (
                "src/db.rs",
                vec![
                    "-pub const SCHEMA_VERSION: i64 = FIVE;",
                    "+pub const SCHEMA_VERSION: i64 = LATEST;",
                ],
            ),
            (
                "src/db.rs",
                vec!["-// SCHEMA_VERSION = 5", "+// SCHEMA_VERSION = 6"],
            ),
            (
                "schema.sql",
                vec![
                    "-PRAGMA user_version = current_version;",
                    "+PRAGMA user_version = next_version;",
                ],
            ),
        ];
        for (file, lines) in cases {
            let p = propose_bump_from_evidence(&ChangeEvidence {
                changed_files: vec![file.to_string()],
                diff_lines: diff_hunk(file, &lines),
                ..Default::default()
            });
            assert_ne!(p.level, SemverLevel::Major, "{file}: {}", p.reason);
            assert!(!p.reason.contains("SCHEMA_VERSION"), "{file}: {}", p.reason);
        }
        assert_eq!(
            schema_version_value("pub const SCHEMA_VERSION: i64 = 5;"),
            Some("5".to_string())
        );
        assert_eq!(
            schema_version_value("PRAGMA user_version = 5;"),
            Some("5".to_string())
        );
        assert_eq!(
            schema_version_value("SCHEMA_VERSION = current version"),
            None
        );
        assert_eq!(schema_version_value("// SCHEMA_VERSION = 5"), None);
    }

    #[test]
    fn classifies_minor_commit_and_diff_signals() {
        let p = propose_bump_from_commits(&["feat(rassegna): add calendar selector".into()], None);
        assert_eq!(p.level, SemverLevel::Minor);
        assert!(!p.ambiguous);

        let p = propose_bump_from_commits(&[], Some("feat: add json output"));
        assert_eq!(p.level, SemverLevel::Minor);

        for scope in ["docs", "test", "chore"] {
            let p = propose_bump_from_commits(&[format!("feat({scope}): add notes")], None);
            assert_eq!(p.level, SemverLevel::Patch, "scope {scope}");
            assert!(!p.ambiguous, "scope {scope}");
        }

        let cases: Vec<(&str, &str, Vec<String>)> = vec![
            (
                "src/cli/doctor.rs",
                "new public CLI",
                diff_hunk(
                    "src/cli/doctor.rs",
                    &["+    #[arg(long)]", "+    json: bool,"],
                ),
            ),
            (
                "src/main.rs",
                "new public CLI",
                diff_hunk("src/main.rs", &["+    Inspect(InspectArgs),"]),
            ),
            (
                "src/api/routes.rs",
                "new API route",
                diff_hunk(
                    "src/api/routes.rs",
                    &["+    .route(\"/api/health\", get(health));"],
                ),
            ),
            (
                "migrations/003_init.sql",
                "new database",
                diff_hunk(
                    "migrations/003_init.sql",
                    &["+CREATE TABLE jobs (id INTEGER);"],
                ),
            ),
            (
                "migrations/004_col.sql",
                "new database",
                diff_hunk(
                    "migrations/004_col.sql",
                    &["+ALTER TABLE jobs ADD COLUMN priority INTEGER;"],
                ),
            ),
            (
                "flow.toml",
                "new public config key",
                diff_hunk("flow.toml", &["+max_retries = 5"]),
            ),
            (
                "Cargo.toml",
                "new dependency",
                diff_hunk("Cargo.toml", &["+serde_yaml = \"0.9\""]),
            ),
            (
                "src/lib.rs",
                "new public API",
                diff_hunk(
                    "src/lib.rs",
                    &["+pub fn compute_score(input: &str) -> u64 {"],
                ),
            ),
        ];
        for (file, reason, diff_lines) in cases {
            let p = propose_bump_from_evidence(&ChangeEvidence {
                changed_files: vec![file.to_string()],
                diff_lines,
                ..Default::default()
            });
            assert_eq!(p.level, SemverLevel::Minor, "{file}");
            assert!(!p.ambiguous, "{file}");
            assert!(p.reason.contains(reason), "{file}: {}", p.reason);
        }

        let p = propose_bump_from_evidence(&ChangeEvidence {
            changed_files: vec!["src/new_feature.rs".to_string()],
            file_statuses: vec![("A".to_string(), "src/new_feature.rs".to_string())],
            ..Default::default()
        });
        assert_eq!(p.level, SemverLevel::Minor);
        assert!(p.reason.contains("new application source file"));
    }

    #[test]
    fn classifies_patch_commits_and_patch_only_files() {
        let commits: Vec<String> = [
            "fix(rassegna): resolve today dateKey",
            "docs: update README",
            "test: add coverage",
            "chore: tidy",
            "style: fmt",
            "perf: cache result",
            "refactor: simplify",
            "build: update lock",
            "ci: add job",
            "revert: undo bad change",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let p = propose_bump_from_commits(&commits, None);
        assert_eq!(p.level, SemverLevel::Patch);
        assert!(!p.ambiguous);

        let cases: Vec<(&str, &[&str], &str)> = vec![
            ("docs", &["README.md", "docs/specs/T1.md"], "docs-only"),
            ("tests", &["tests/queue_cli_test.rs"], "tests-only"),
            ("ui", &["styles/app.css", "public/logo.svg"], "UI/CSS-only"),
            ("maint", &["Cargo.lock", ".gitignore"], "maintenance-only"),
        ];
        for (label, files, reason) in cases {
            let p = propose_bump_from_commits_with_files(
                &[],
                &files.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                None,
            );
            assert_eq!(p.level, SemverLevel::Patch, "{label}");
            assert!(!p.ambiguous, "{label}");
            assert!(p.reason.contains(reason), "{label}: {}", p.reason);
        }
    }

    #[test]
    fn flow_task_commits_use_changed_files_not_description_keywords() {
        let docs_only = ChangeEvidence {
            commits: vec!["feat(flow): T4 — Add new feature docs in AGENTS.md".into()],
            changed_files: vec!["AGENTS.md".into()],
            diff_lines: diff_hunk("AGENTS.md", &["+Document the new feature"]),
            ..Default::default()
        };
        let p = propose_bump_from_evidence(&docs_only);
        assert_eq!(p.level, SemverLevel::Patch);
        assert!(!p.ambiguous);

        let new_flag = ChangeEvidence {
            commits: vec!["feat(flow): T1 — Fix bug in doctor".into()],
            changed_files: vec!["src/cli/doctor.rs".into()],
            diff_lines: diff_hunk(
                "src/cli/doctor.rs",
                &["+    #[arg(long)]", "+    json: bool,"],
            ),
            ..Default::default()
        };
        let p = propose_bump_from_evidence(&new_flag);
        assert_eq!(p.level, SemverLevel::Minor);
        assert!(!p.ambiguous);

        let breaking = ChangeEvidence {
            commits: vec!["feat(flow): T7 — Add new feature".into()],
            changed_files: vec!["migrations/002.sql".into()],
            diff_lines: diff_hunk("migrations/002.sql", &["+DROP TABLE old_things;"]),
            ..Default::default()
        };
        let p = propose_bump_from_evidence(&breaking);
        assert_eq!(p.level, SemverLevel::Major);
        assert!(!p.ambiguous);

        let no_evidence = ChangeEvidence {
            commits: vec!["feat(flow): T1 — Add amazing new feature".into()],
            ..Default::default()
        };
        let p = propose_bump_from_evidence(&no_evidence);
        assert_eq!(p.level, SemverLevel::Patch);
        assert!(p.ambiguous);
    }

    #[test]
    fn ambiguous_signals_default_to_patch() {
        let unclear = vec!["wip: miscellaneous update".to_string()];
        let p = propose_bump_from_commits(&unclear, None);
        assert_eq!(p.level, SemverLevel::Patch);
        assert!(p.ambiguous);

        let p = propose_bump_from_commits_with_files(
            &unclear,
            &["src/integrations/version.rs".to_string()],
            None,
        );
        assert_eq!(p.level, SemverLevel::Patch);
        assert!(p.ambiguous);
    }

    #[test]
    fn collects_change_evidence_from_last_tag_range() {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.name", "test"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/lib.rs"), "pub fn old() {}\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "chore: init"]);
        git(dir.path(), &["tag", "v0.1.0"]);

        fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn old() {}\npub fn added_feature() {}\n",
        )
        .unwrap();
        git(dir.path(), &["add", "."]);
        git(
            dir.path(),
            &["commit", "-m", "feat(flow): T1 — Add new feature"],
        );

        let evidence = collect_change_evidence(dir.path());
        assert!(evidence.commits.iter().any(|c| c.contains("T1")));
        assert!(!evidence.commits.iter().any(|c| c.contains("chore: init")));
        assert!(evidence.changed_files.contains(&"src/lib.rs".to_string()));
        assert!(evidence
            .file_statuses
            .contains(&("M".to_string(), "src/lib.rs".to_string())));
        assert!(evidence
            .diff_lines
            .iter()
            .any(|l| l.contains("+pub fn added_feature")));
        let p = propose_bump_from_evidence(&evidence);
        assert_eq!(p.level, SemverLevel::Minor);
        assert!(!p.ambiguous);
    }

    #[test]
    fn applies_version_bump_to_package_json_and_cargo_toml() {
        let dir_js = tempdir().unwrap();
        fs::write(
            dir_js.path().join("package.json"),
            "{\n  \"name\": \"app\",\n  \"version\": \"1.2.3\"\n}\n",
        )
        .unwrap();
        let res = apply_version_bump(dir_js.path(), SemverLevel::Minor)
            .unwrap()
            .unwrap();
        assert_eq!(res.from, "1.2.3");
        assert_eq!(res.to, "1.3.0");
        let updated_js = fs::read_to_string(dir_js.path().join("package.json")).unwrap();
        assert!(updated_js.contains("\"1.3.0\""));

        let dir_rs = tempdir().unwrap();
        fs::write(
            dir_rs.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.4.1\"\n",
        )
        .unwrap();
        let res_rs = apply_version_bump(dir_rs.path(), SemverLevel::Patch)
            .unwrap()
            .unwrap();
        assert_eq!(res_rs.to, "0.4.2");
        let updated_rs = fs::read_to_string(dir_rs.path().join("Cargo.toml")).unwrap();
        assert!(updated_rs.contains("version = \"0.4.2\""));
    }
}
