<p align="center">
  <img src="docs/assets/flow-logo.webp" alt="flow logo" width="160" />
</p>

# flow [![CI](https://github.com/gi4nks/flow/actions/workflows/ci.yml/badge.svg)](https://github.com/gi4nks/flow/actions/workflows/ci.yml) [![Release](https://github.com/gi4nks/flow/actions/workflows/release.yml/badge.svg)](https://github.com/gi4nks/flow/actions/workflows/release.yml) [![Latest release](https://img.shields.io/github/v/release/gi4nks/flow)](https://github.com/gi4nks/flow/releases/latest) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Deterministic Rust orchestrator (`CLI`) for asynchronous AI coding workflows (`PLAN -> STEP LOOP -> COMPLETE`).

`flow` wraps local OpenAI-compatible models (Ollama, llama.cpp, vLLM, LM Studio, OpenRouter, etc.) and external coding agent CLIs (`codex`, `opencode`, `pi-dev`, `agy`) behind a single git-backed, test-gated execution loop.

## How It Works: `PLAN -> STEP LOOP -> COMPLETE`

1. **PLAN** — `flow "<goal>"` creates an isolated branch (`flow/<slug>-<date>` by default) and generates a structured `PLAN.md` containing small, ordered tasks with explicit `Files:` and `Verify:` commands.
2. **STEP LOOP** — `flow` executes one pending task (`- [ ]`) at a time with a bounded context budget, runs that task's `Verify:` command automatically, records progress in `PROGRESS.md`, and creates an atomic Git commit per verified step (excluding ephemeral `PLAN.md` and `PROGRESS.md`). Interrupted runs resume cleanly with `flow loop`.
3. **COMPLETE** — `flow complete` runs the configurable `[complete].steps` pipeline (`verify -> archive -> commit -> merge -> push -> deploy -> health`). If verification fails, completion aborts before merging (fail-closed). Completed plans are archived into `docs/specs/YYYY-MM-DD-<slug>.md` and recorded in SQLite (`~/.local/state/flow/runs.db`).

### Why Use `flow` Instead of Invoking Codex or OpenCode Directly?

- **Isolated, verifiable commits**: Every task runs on a feature branch and is only committed after its `Verify:` command succeeds.
- **Deterministic guardrails**: Configurable `max_turns_per_step`, `plan_gate_mode` (`warn` / `block`), and fail-closed `complete` checks prevent runaway retries and broken merges.
- **Crash-safe recovery**: `flow loop` resumes from the last verified task in `PLAN.md` and reconciles interrupted state.
- **Durable audit trail**: Specs are archived to `docs/specs/` and run metadata is persisted in SQLite (`flow history`).
- **Runner & provider decoupling**: Swap between native OpenAI-compatible HTTP providers (`native:<name>`) and CLI runners (`codex`, `opencode`, `pi-dev`, `agy`) per phase without changing your workflow.

### Benefits on Local, Small-Context, and Hybrid Setups

- **Built for small context windows**: Profiles bound `max_files_per_step`, `max_skills_per_step`, `max_prompt_tokens`, `max_chars_per_file`, and `context_window` so 32K–128K local models stay focused on one atomic change instead of degrading over long chat sessions.
- **Hybrid workflows**: Route phases independently via `[workflows.<name>]` — for example, use a stronger model or CLI for `plan` and a fast, zero-cost local OpenAI-compatible endpoint for `step`, `triage`, `handoff`, and `complete`.

## Install

### Precompiled Binaries (GitHub Releases)

GitHub Releases (`.github/workflows/release.yml`) publish `.tar.gz` archives and `.sha256` checksums for:

- Linux (x86_64): `x86_64-unknown-linux-gnu`
- macOS (Apple Silicon): `aarch64-apple-darwin`
- macOS (Intel): `x86_64-apple-darwin`

Asset names follow `flow-<tag>-<target>.tar.gz` and `flow-<tag>-<target>.tar.gz.sha256`:

```bash
VERSION="<latest-tag>" # replace with the latest release tag from GitHub Releases
TARGET="x86_64-unknown-linux-gnu" # or aarch64-apple-darwin / x86_64-apple-darwin
BASE="https://github.com/gi4nks/flow/releases/download/${VERSION}"

curl -fsSLO "${BASE}/flow-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "${BASE}/flow-${VERSION}-${TARGET}.tar.gz.sha256"

# Verify checksum (macOS: shasum -a 256 -c)
sha256sum -c "flow-${VERSION}-${TARGET}.tar.gz.sha256"

# Extract onto your PATH
tar -xzf "flow-${VERSION}-${TARGET}.tar.gz"
install -m 0755 flow ~/.local/bin/flow
flow --version
```

### Build from Source

Requires Rust (`cargo`) and `git`:

```bash
git clone https://github.com/gi4nks/flow.git
cd flow
make check && make install
flow --version
```

At runtime, `flow` requires `git` plus whichever runner your active workflow or profile uses: an OpenAI-compatible HTTP endpoint (default `native:local` at `http://127.0.0.1:11434/v1`) or an external CLI binary (`codex`, `opencode`, `pi`, or `agy`).

## Quick Start (OpenAI-Compatible / Ollama)

```bash
# 1. Create the global config at ~/.config/flow/config.toml
flow setup

# 2. Initialize .flow.toml in your repository
flow init

# 3. Scaffold project context files (CONTEXT.md / docs/adr/)
flow context init

# 4. Verify git and the active runner/provider
flow doctor

# 5. Run your first goal (creates branch, plans, executes & verifies each step)
flow "Add input validation to the signup handler"
```

### Example Provider & Profile (`~/.config/flow/config.toml`)

The default config generated by `flow setup` already points `providers.local` at `http://127.0.0.1:11434/v1`. To define a dedicated Ollama or OpenAI-compatible provider:

```toml
[providers.ollama]
type = "openai-compat"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen3:8b"
context_window = 32768
max_prompt_tokens = 24000

[profiles.ollama-fast]
runner = "native:ollama"
```

Select it for a run with `--profile ollama-fast`, or set `profile = "ollama-fast"` in `.flow.toml`.

### Common Commands

```bash
flow config show                    # Inspect resolved global + project config
flow doctor                         # Check git, active CLI binaries, and native providers
flow craft "Export recipes"         # Read-only Q&A to refine a rough idea into a goal
flow "<goal>" --workflow hybrid     # Run with per-phase workflow routing
flow "<goal>" --profile ollama-fast # Run with a specific profile
flow loop                           # Resume an existing PLAN.md
flow complete                       # Run [complete].steps pipeline
flow archive                        # Archive PLAN.md + PROGRESS.md into docs/specs/
flow analyze "Review auth"          # Read-only repository analysis (--out <file.md>)
flow history                        # Show recent runs recorded in SQLite
```

## Example `PLAN.md` and Real Archived Spec Excerpt

Each task in `PLAN.md` declares explicit `Files:` and a shell `Verify:` command that `flow` runs automatically after the step:

```markdown
## Tasks

- [ ] **T1**: Add a test verifying `ContextConfig` rejects unknown fields under `[context]` and preserves defaults when omitted. | Files: `tests/config_test.rs` | Verify: `cargo test --test config_test`
```

Real excerpt from [`docs/specs/2026-12-20-04-add-a-unit-test-in-tests-config-test-rs.md`](docs/specs/2026-12-20-04-add-a-unit-test-in-tests-config-test-rs.md):

```markdown
- **Date**: 2026-12-20 11:26:37 +0000
- **Branch**: flow/add-a-unit-test-in-tests-config-20261220
- **Status**: Completed (1/1 tasks)

## Tasks

- [x] **T1**: Add a test in `tests/config_test.rs` that (a) fails with `FlowError::Config` mentioning the unknown key when `.flow.toml` contains `[context]` with an unrecognized field, and (b) succeeds with `ContextConfig::default()` values (`file == "CONTEXT.md"`, `adr_dir == "docs/adr"`, `max_lines == 100`, `max_tokens == 2000`, `max_rule_tokens == 400`, `rules` empty, `adr_template` `None`) when `[context]` is omitted. | Files: `tests/config_test.rs` | Verify: `cargo test --test config_test`

## T1 — Add a test in `tests/config_test.rs` ... [2026-12-20 11:26:28]
- **Verify**: `cargo test --test config_test` passed (auto-verified by `flow`).
```

## Troubleshooting First-Run Errors

- **`git` check fails in `flow doctor`**: Install `git` (e.g. `apt install git` or `brew install git`) and ensure it is on `PATH`.
- **`native:<name>` unreachable in `flow doctor`**: `flow doctor` checks `GET <base_url>/models` with a 2-second timeout. Start the model server, confirm `curl -fsS <base_url>/models` returns HTTP 200, or update `base_url` under `[providers.<name>]` in `~/.config/flow/config.toml`.
- **`provider '<name>' is not configured`**: Add `[providers.<name>]` with `base_url` to `~/.config/flow/config.toml` (or run `flow setup`).
- **`bin:<runner>` not found (`pi`, `codex`, `opencode`, `agy`)**: Install the CLI so `<runner> --version` succeeds on `PATH`, or switch that phase's runner in `~/.config/flow/config.toml`. `flow doctor` only checks binaries referenced by the active workflow or profile.
- **`config.toml` or `.flow.toml` already exists**: `flow setup` and `flow init` refuse to overwrite existing files by default; pass `--force` only if you want to regenerate them.
- **Invalid TOML / unknown field / unknown profile or workflow**: Config structs use `deny_unknown_fields`, so typos fail immediately with the file path and key name. Run `flow config show` to inspect resolved `providers`, `profiles`, and `workflows`, and ensure `.flow.toml` or `--profile` / `--workflow` / `--plan-profile` / `--step-profile` reference defined names.
- **Legacy `*_runner` keys or removed config sections**: Remove legacy sections and migrate to declarative `[hooks]` (`pre_exec`, `post_plan`, `pre_complete`, `memory_cmd`) and per-phase `[workflows.<name>]` assignments.

## Documentation & Release

- [docs/manual.md](docs/manual.md) — full user manual and configuration reference.
- [docs/hardware-and-configuration.md](docs/hardware-and-configuration.md) — hardware-adaptive execution, M1 Max vs Mac mini M4 sizing presets, and troubleshooting.
- [CHANGELOG.md](CHANGELOG.md) — release history (`make version`, `make release-dry-run`, `make release-patch|minor|major|auto`, `make package`).
- Licensed under [MIT](LICENSE).
