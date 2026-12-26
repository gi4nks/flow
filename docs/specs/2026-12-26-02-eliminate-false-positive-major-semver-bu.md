# Spec: Eliminate false-positive major SemVer bumps in `propose_bump_from_evidence` by recognizing only conventional breaking-footer lines and explicit `!:` subjects (in commits and goal hints), never prose mentions of the `BREAKING CHANGE` marker; add regression tests and sync the context layer.

- **Date**: 2026-12-26 03:49:51 +0000
- **Branch**: flow/fix-a-false-positive-major-semve-20261226
- **Status**: Completed (2/2 tasks)

## Goal

Eliminate false-positive major SemVer bumps in `propose_bump_from_evidence` by recognizing only conventional breaking-footer lines and explicit `!:` subjects (in commits and goal hints), never prose mentions of the `BREAKING CHANGE` marker; add regression tests and sync the context layer.

## Non-Negotiable Constraints

- Surgical `edit` changes only; do not rewrite files unnecessarily and do not modify application code or configuration while planning.
- Change only `src/integrations/version.rs` for the fix and its unit tests; keep all other major/minor/patch evidence rules (schema version, destructive migrations, removed CLI/API/config, diff-based classification) and all public function signatures unchanged.
- Do not touch `prompts/*` or `docs/specs/*`; keep documentation in English and `CONTEXT.md` under 100 lines / 2000 tokens.
- No temporary shims or `@deprecated`/`#[deprecated]` markers; whole-repo `make check`, `clippy --all-targets -- -D warnings`, `cargo fmt --check`, full test suite, and `make install` are left to `flow complete` (its verify gate is `make check`, deploy is `make install`).

## Tasks

- [x] **T1**: In `src/integrations/version.rs`, replace `raw.contains("BREAKING CHANGE")` with a strict footer-line helper that accepts only a line beginning (case-insensitive) with `breaking change:` or `breaking-change:` (no leading whitespace/quotes/bullets, so body prose documenting the marker cannot match), keep the existing `conventional_type` `!:` subject check, and apply the same helper to the goal first-line hint instead of `first.to_lowercase().contains("breaking change")` (goal major only via `!:` or an explicit footer line). Add unit tests in `src/integrations/version::tests` covering: commit body documenting the marker as prose -> NOT major; real footer line -> major; conventional `!:` subject -> major; goal prose mentioning the concept -> NOT major; goal explicit footer line / `!:` -> major. | Files: `src/integrations/version.rs` | Verify: `cargo test --lib integrations::version::tests`
- [x] **T2**: Context sync: in `CONTEXT.md`, update the ADR 015 domain invariant to record that breaking-change detection accepts only conventional footer lines (`breaking change:` / `breaking-change:` case-insensitive at line start) or explicit `!:` subjects, never prose mentions; in `docs/adr/015-automatic-version-bumping-and-semver-classifier.md`, replace the major-signal bullet wording that allowed arbitrary `"breaking change"` in goal first lines / substring matching with the strict footer-line + `!:` rule, without changing other ADR sections. | Files: `CONTEXT.md`, `docs/adr/015-automatic-version-bumping-and-semver-classifier.md` | Verify: `flow context check`

## Execution Log

# Progress Log

## Goal
Fix a false-positive major SemVer bump in pi-flow's evidence-based classifier (/srv/data/Projects/github/gi4nks/pi-flow). Observed: job #51 bumped v1.4.0 -> v2.0.0 with reason "breaking change detected in commits", even though it was a normal feature addition. Cause: `propose_bump_from_evidence` in `src/integrations/version.rs` checks `raw.contains("BREAKING CHANGE")` over the full commit string (`%s%n%b`), so a commit whose body merely documents the classifier (the legacy breaking-footer marker) triggers a major bump. The same over-broad prose check exists in the goal first-line handling. Surgical fix: 1. In `src/integrations/version.rs`, replace the substring check with a conventional **footer-line** check: split the commit message into lines and accept a breaking change only when a line starts with the conventional breaking-footer token (case-insensitive `breaking change:` or `breaking-change:`) in the footer portion, or an explicit `!:` in the conventional commit subject (`conventional_type`). Do not match prose mentions or documentation of the marker inside a body paragraph. Apply the same strictness to the goal hint (only `!:` or an explicit footer line, not arbitrary prose). 2. Keep all other major/minor/patch evidence rules (schema version, destructive migrations, removed CLI/API/config, diff-based classification) unchanged. 3. Add unit tests covering: commit body documenting the marker as prose -> NOT major; real footer line -> major; conventional `!:` subject -> major; goal prose mentioning the concept -> NOT major. 4. Verify with `make check`. `flow complete` will run `make install`. Do not touch `prompts/*` or `docs/specs/*`.

Next task: done

## T1 — In `src/integrations/version.rs`, replace `raw.contains("BREAKING CHANGE")` with a strict footer-line helper that accepts only a line beginning (case-insensitive) with `breaking change:` or `breaking-change:` (no leading whitespace/quotes/bullets, so body prose documenting the marker cannot match), keep the existing `conventional_type` `!:` subject check, and apply the same helper to the goal first-line hint instead of `first.to_lowercase().contains("breaking change")` (goal major only via `!:` or an explicit footer line). Add unit tests in `src/integrations/version::tests` covering: commit body documenting the marker as prose -> NOT major; real footer line -> major; conventional `!:` subject -> major; goal prose mentioning the concept -> NOT major; goal explicit footer line / `!:` -> major. [2026-12-26 03:49:18]
- **Verify**: `cargo test --lib integrations::version::tests` passed (auto-verified by `flow`).

## T2 — Context sync: in `CONTEXT.md`, update the ADR 015 domain invariant to record that breaking-change detection accepts only conventional footer lines (`breaking change:` / `breaking-change:` case-insensitive at line start) or explicit `!:` subjects, never prose mentions; in `docs/adr/015-automatic-version-bumping-and-semver-classifier.md`, replace the major-signal bullet wording that allowed arbitrary `"breaking change"` in goal first lines / substring matching with the strict footer-line + `!:` rule, without changing other ADR sections. [2026-12-26 03:49:31]
- **Verify**: `flow context check` passed (auto-verified by `flow`).
