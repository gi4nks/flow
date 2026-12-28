# Spec: Release `flow` (`/srv/data/Projects/github/gi4nks/pi-flow`) with automatic SemVer bumping (`--bump auto`) via `flow complete` now that G1–G5, P1a/P1b, and the post-PLAN re-split gate are complete, push the resulting release tag and `main` to both `origin` and `github`, verify installed binary, CI, and `flowstate` health, and freeze further development on this repository.

- **Date**: 2026-12-28 07:49:59 +0000
- **Branch**: flow/release-flow-srv-data-projects-g-20261228
- **Status**: Completed (3/3 tasks)

## Goal

Release `flow` (`/srv/data/Projects/github/gi4nks/pi-flow`) with automatic SemVer bumping (`--bump auto`) via `flow complete` now that G1–G5, P1a/P1b, and the post-PLAN re-split gate are complete, push the resulting release tag and `main` to both `origin` and `github`, verify installed binary, CI, and `flowstate` health, and freeze further development on this repository.

## Non-Negotiable Constraints

- No application code or configuration changes in this job; prefer no edits at all (surgical `edit` only if strictly required for `PLAN.md` / release checklist notes).
- Do NOT pass `--bump skip` and do NOT manually edit `Cargo.toml`, `Cargo.lock`, or `CHANGELOG.md` versions: let `flow complete` classify the evidence and bump automatically (`--bump auto`).
- Do NOT run whole-repo strict lints (`cargo clippy --all-targets -- -D warnings`, `make check`) in per-task `Verify:` commands; leave full `make check` (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`) to `flow complete`.
- Do NOT start any further implementation work on `pi-flow`: this release is the freeze point.
- Both remotes must end up with the release tag and `main`: `origin` (`http://platone:3000/gianluca/pi-flow.git`) and `github` (`https://github.com/gi4nks/flow.git`). Because `flow complete` uses `git push --follow-tags`, lightweight tags must be pushed explicitly (`git push origin refs/tags/<tag>` and `git push github refs/tags/<tag>`).

## Tasks

- [x] **T1**: Record the pre-release baseline (`flow --version` = `flow 2.3.11`, last tag = `v2.3.11`, active branch and commit log since `v2.3.11`) and confirm `flow context check` passes without modifying any repository files. | Files: `Cargo.toml`, `CHANGELOG.md` | Verify: `flow context check && test "$(flow --version)" = "flow 2.3.11"`
- [x] **T2**: Run the read-only release bump preview (`make release-dry-run`) to confirm the Conventional Commit evidence classification since `v2.3.11` without touching `Cargo.toml`, `Cargo.lock`, or `CHANGELOG.md`, leaving the actual bump, spec archive, commit, `--no-ff` merge to `main`, push to `origin`, and `make install` to `flow complete -y` (`--bump auto`). | Files: `Makefile`, `scripts/bump-version.py` | Verify: `make release-dry-run && git diff --quiet Cargo.toml Cargo.lock CHANGELOG.md`
- [x] **T3**: After confirming both `origin` and `github` remotes and release configuration in `.flow.toml`, verify post-release sync readiness (commands to push the newly created lightweight tag `refs/tags/<tag>` to both `origin` and `github`, push `main` to `github`, confirm `flow --version` equals `<tag>`, verify clean `git status --short`, check GitHub CI status for the release commit, and check `flowstate` `/api/health`). Execute any remote tag/branch sync and health verification that applies after `flow complete` creates the new tag. | Files: `.flow.toml`, `Makefile` | Verify: `git remote get-url origin && git remote get-url github && test -n "$(git tag --sort=-v:refname | head -n 1)"`

## Execution Log

# Progress Log

## Goal
Release `flow` (/srv/data/Projects/github/gi4nks/pi-flow) now that G1–G5, P1a/P1b and the post-PLAN re-split gate are complete, then freeze development on this repo. Use `-w hybrid-native` with **automatic SemVer bump** (`--bump auto` — do NOT pass `--bump skip`, do NOT manually edit `Cargo.toml`/`Cargo.lock` version: let `flow complete` classify the evidence and bump). No application code changes in this job. 1. Verify the tree is clean on `main`, `make check` (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`) passes and `flow context check` passes. Record current `flow --version` and the last tag. 2. Run `flow complete -y` (with auto bump) so the release version is computed from evidence, spec archived, commit created, merged into `main` no-ff, pushed to `origin`, and `make install` executed. Report the exact old → new version and tag chosen. 3. Push lightweight tags explicitly to BOTH remotes (`git push origin refs/tags/<tag>` and `git push github refs/tags/<tag>`), since `flow complete` uses `git push --follow-tags` which does not push lightweight tags. Also sync `main` to `github` (`git push github main`). 4. Confirm `flow --version` equals the new tag, `git status --short` is clean, GitHub CI for the release commit is green, and `flowstate` `/api/health` remains healthy. Do NOT start any further implementation work on `pi-flow`: this release is the freeze point.

Next task: done

## T1 — Record the pre-release baseline (`flow --version` = `flow 2.3.11`, last tag = `v2.3.11`, active branch and commit log since `v2.3.11`) and confirm `flow context check` passes without modifying any repository files. [2026-12-28 07:48:40]
- **Verify**: `flow context check && test "$(flow --version)" = "flow 2.3.11"` passed (auto-verified by `flow`).

## T2 — Run the read-only release bump preview (`make release-dry-run`) to confirm the Conventional Commit evidence classification since `v2.3.11` without touching `Cargo.toml`, `Cargo.lock`, or `CHANGELOG.md`, leaving the actual bump, spec archive, commit, `--no-ff` merge to `main`, push to `origin`, and `make install` to `flow complete -y` (`--bump auto`). [2026-12-28 07:49:12]
- **Verify**: `make release-dry-run && git diff --quiet Cargo.toml Cargo.lock CHANGELOG.md` passed (auto-verified by `flow`).

## T3 — After confirming both `origin` and `github` remotes and release configuration in `.flow.toml`, verify post-release sync readiness (commands to push the newly created lightweight tag `refs/tags/<tag>` to both `origin` and `github`, push `main` to `github`, confirm `flow --version` equals `<tag>`, verify clean `git status --short`, check GitHub CI status for the release commit, and check `flowstate` `/api/health`). Execute any remote tag/branch sync and health verification that applies after `flow complete` creates the new tag. [2026-12-28 07:49:40]
- **Verify**: `git remote get-url origin && git remote get-url github && test -n "$(git tag --sort=-v:refname | head -n 1)"` passed (auto-verified by `flow`).
