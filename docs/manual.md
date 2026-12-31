# `flow` User Manual

`flow` is a **single-binary Rust orchestrator (`CLI`)** built from the `flow` crate. It runs local or remote OpenAI-compatible LLMs (`native:<provider>`) or optional external coding CLIs (`codex`, `opencode`, and others) asynchronously on isolated Git branches, with deterministic verification and completion pipelines.

---

## 1. Prerequisites & Installation

### Requirements
- **Git** (repository with at least one commit)
- At least one configured model backend:
  - **OpenAI-compatible HTTP endpoint** (e.g. Ollama, LM Studio, vLLM, llama.cpp, OpenRouter) via `native:<provider>` — works out of the box with no extra CLI required
  - Or an optional external coding CLI installed on your `PATH` (e.g. `codex`, `opencode`)
- **Rust toolchain (`cargo`)** only if building from source

### Install from precompiled releases or source
Download the matching archive (`x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, or `x86_64-apple-darwin`) from GitHub Releases, or build from source:

```bash
git clone https://github.com/gi4nks/flow.git
cd flow
make check && make install
flow --version
```

`make install` installs the release binary to `~/.local/bin/flow`.

See the [README](../README.md) for a quickstart guide with Ollama and common first-run troubleshooting.

---

## 2. Global Configuration (`~/.config/flow/config.toml`)

`flow` separates **global configuration** (providers, profiles, workflows, hooks, state DB) from **project configuration** (`.flow.toml` in each repository).

See the [Hardware-Adaptive Execution & Configuration Guide](hardware-and-configuration.md) for hardware-tuned presets (M1 Max 64 GB vs Mac mini M4 16 GB), adaptive context budgets, and operational troubleshooting.

### Config file precedence
`flow` resolves the global configuration file in this order:
1. `FLOW_CONFIG` environment variable (if set and non-empty; legacy `PI_FLOW_CONFIG` is checked next as a fallback)
2. `$XDG_CONFIG_HOME/flow/config.toml` (if `XDG_CONFIG_HOME` is set and non-empty)
3. `~/.config/flow/config.toml` (falling back to legacy `pi-flow/config.toml` if the primary file does not exist)

For project configuration, `flow` loads `.flow.toml` in the repository root (falling back to legacy `.pi-flow.toml` if `.flow.toml` is absent).

### Creating and upgrading global config
- **`flow setup`** creates `~/.config/flow/config.toml` (pass `--force` to overwrite).
- **`flow setup --upgrade`** or **`flow config upgrade`** updates an existing `config.toml` in place:
  - Adds missing default profiles and workflows without overwriting custom entries.
  - Migrates legacy per-phase runner fields inside `[profiles.*]` into `[workflows.<profile>]` automatically whenever each referenced runner spec can be mapped to a profile; otherwise it stops with an actionable error showing which `[workflows.*]` entry to declare manually.
  - Rejects removed legacy top-level integration/policy sections with an actionable error asking you to migrate to `[hooks]`, without modifying or deleting your other settings.

### State
```toml
[state]
db_path = "~/.local/state/flow/runs.db"
```

### Providers
Define OpenAI-compatible LLM endpoints under `[providers.<name>]`:

```toml
[providers.local]
type = "openai-compat"
base_url = "http://127.0.0.1:11434/v1"
model = "local-model"
api_key_env = "OPENAI_API_KEY"
context_window = 131072
max_prompt_tokens = 28000
temperature = 0.6
top_p = 0.9
max_tokens = 2048
reasoning_effort = "low"
timeout_sec = 0
```

| Field | Default | Description |
|---|---|---|
| `type` | `"openai-compat"` | Provider protocol type |
| `base_url` | `"http://127.0.0.1:11434/v1"` | OpenAI-compatible base URL |
| `model` | `"local-model"` | Model identifier sent to the endpoint |
| `api_key_env` | `"OPENAI_API_KEY"` | Optional environment variable holding the bearer token |
| `context_window` | `131072` | Total context window size in tokens |
| `max_prompt_tokens` | `28000` | Prompt token budget for requests to this provider |
| `temperature` | `0.6` | Sampling temperature |
| `top_p` | `0.9` | Nucleus sampling parameter |
| `max_tokens` | `2048` | Max completion tokens |
| `reasoning_effort` | `"low"` | Optional reasoning effort hint |
| `timeout_sec` | `0` | Per-request timeout in seconds (`0` = no timeout) |

### Profiles (Single-Runner Model)
Each profile under `[profiles.<name>]` binds to a **single** `runner` plus context/step sizing limits. If `runner` is omitted, it defaults to `"native:local"`.

```toml
[profiles.local-fast]
runner = "native:local"
max_skills_per_step = 3
max_files_per_step = 3
max_steps = 10
step_thinking = "minimal"
allow_skip_permissions = false

[profiles.planner]
runner = "codex"
model = "your-reasoning-model"
max_skills_per_step = 6
max_files_per_step = 10
max_steps = 10
max_prompt_tokens = 100000
max_chars_per_file = 40000
step_thinking = "minimal"
allow_skip_permissions = false
```

| Field | Default | Description |
|---|---|---|
| `runner` | `"native:local"` | Single runner spec (`native:<provider>`, or an external CLI adapter name) |
| `model` | unset | Optional model override passed to external CLI runners when `runner` does not already use `runner@model` |
| `max_skills_per_step` | `3` | Maximum skills injected into a single step prompt |
| `max_files_per_step` | `3` | Maximum files included in step context |
| `max_steps` | `10` | Default maximum micro-tasks per run |
| `max_prompt_tokens` | unset | Optional explicit prompt token cap |
| `max_chars_per_file` | unset | Optional per-file character cap |
| `context_window` | unset | Optional profile-level context window used to derive `max_prompt_tokens`, `max_files_per_step`, and `max_chars_per_file` when unset |
| `step_thinking` | `"minimal"` | Thinking level hint for step execution |
| `allow_skip_permissions` | `false` | Opt-in permission bypass flag for external CLI adapters that support it (disabled by default) |

When a profile sets `context_window` (e.g. `65536`, `131072`, `262144`) without explicit overrides, `flow` derives `max_prompt_tokens`, `max_files_per_step`, and `max_chars_per_file` automatically (anchored on `65K -> 16K/3/8K`, `131K -> 32K/6/16K`, `262K -> 65K/10/32K`, interpolated in between). Truncated files are focused around symbols named in the task rather than head+tail, the initial 120-file repository map ranks goal-named and source files before tests/docs/results, and the native runner emits turn events plus server-reported token usage.

### Workflows (Per-Phase Profile Mapping & Isolation)
Workflows under `[workflows.<name>]` map each of the five execution phases (`plan`, `step`, `triage`, `handoff`, `complete`) to a profile name:

```toml
[workflows.local]
plan = "local-fast"
step = "local-fast"
triage = "local-fast"
handoff = "local-fast"
complete = "local-fast"

[workflows.hybrid]
plan = "planner"
step = "local-fast"
triage = "local-fast"
handoff = "local-fast"
complete = "local-fast"
```

**Per-phase isolation:** Each phase resolves its own profile (`profile_for_phase`), its runner spec (`phase_runner_spec`), its provider (`provider_for_phase`), its timeout (`timeout_sec_for_phase`), and its prompt token budget (`max_prompt_tokens_for_phase`) strictly from the profile assigned to that phase. Providers configured for other phases are never leaked across phase boundaries.

Select a workflow, a single profile, or override individual phases from the CLI:

```bash
flow --workflow hybrid "Implement feature X"
flow --profile local-fast "Implement feature X"
flow --plan-profile planner --step-profile local-fast "Implement feature X"
flow config show --workflow hybrid
flow config show --profile local-fast
```

Note that `--profile` clears any active workflow so all phases run with that single profile, while `--plan-profile` / `--step-profile` override only those phases without mutating the other phases.

---

## 3. Declarative Hooks (`[hooks]`)

`flow` supports four optional declarative shell hooks in global `config.toml` under `[hooks]`. Hooks are executed via `sh -c <command>` with stdin closed (`/dev/null`) and captured stdout/stderr. Unconfigured hooks (empty `command`) are silent no-ops.

### Hook Lifecycle Points
- **`pre_exec`**: gates shell command execution (`run_cmd` tool in the native runner and verification commands).
- **`post_plan`**: runs after `PLAN.md` is generated and before the step loop begins.
- **`pre_complete`**: runs before the `flow complete` pipeline executes.
- **`memory_cmd`**: optional command hook for external memory or context integration.

### Hook Fields
Every hook entry accepts the same fields:

| Field | Default | Description |
|---|---|---|
| `command` | `""` | Shell command to run (empty disables the hook) |
| `mode` | `"observe"` | `"observe"` (log only, never blocks) or `"enforce"` (blocks when combined with `fail_open = false`) |
| `timeout_sec` | `30` | Timeout in seconds (`0` = no timeout) |
| `max_output_bytes` | `65536` | Maximum bytes kept from stdout and from stderr (truncated on UTF-8 boundaries) |
| `fail_open` | `true` | When `true`, non-zero exits, timeouts, or spawn errors log a warning and allow the workflow to proceed. When `false` (and `mode = "enforce"`), they block the workflow. |

### Hook Context & Environment Variables

When `flow` executes hooks via `run_hook_with_context`, it injects specific context into the child process environment. Additionally, if the repository root (`repo_dir`) is known, the hook's working directory (`current_dir`) is set to the repository root.

The following environment variables are available to hooks when the corresponding context is provided:

- **`FLOW_HOOK_REPO`**: The absolute path to the repository root directory.
- **`FLOW_HOOK_CMD`**: For the `pre_exec` hook, the exact shell command string that is about to be executed (either from the `run_cmd` tool or a verification command).
- **`FLOW_HOOK_GOAL`**: The high-level goal or prompt of the current task/run.

These variables allow hooks to make decisions based on the repository state, the specific command being gated, or the overall objective of the agent.

### Memory Command (`memory_cmd`)

The `memory_cmd` hook is unique in that it is designed to inject external context into the planning phase. It runs **during the plan phase** (before the LLM generates the plan).

If `memory_cmd` is configured and executes successfully (is "allowed") with non-empty stdout, `flow` appends the output to the plan prompt as a **`## Historical Context`** section. This allows you to feed previous run results, search results, or documentation snippets directly into the agent's planning context. It is subject to the same `mode` (observe/enforce), `timeout_sec`, and `fail_open` rules as other hooks.

### Practical Examples

```toml
# 1. External policy gate (fail-closed enforcement before commands run)
[hooks.pre_exec]
command = "./scripts/policy-check.sh"
mode = "enforce"
timeout_sec = 10
max_output_bytes = 16384
fail_open = false

# 2. Notification after planning completes (non-blocking)
[hooks.post_plan]
command = "notify-send 'flow' 'PLAN.md is ready for review'"
mode = "observe"
timeout_sec = 10
fail_open = true

# 3. Archive or upload a report before completing the run
[hooks.pre_complete]
command = "./scripts/archive-report.sh"
mode = "observe"
timeout_sec = 30
max_output_bytes = 65536
fail_open = true

# 4. External memory lookup/sync hook (optional, disabled when command is empty)
[hooks.memory_cmd]
command = ""
mode = "observe"
timeout_sec = 15
fail_open = true
```

---

## 4. Project Configuration (`.flow.toml`)

**`flow init`** creates `.flow.toml` in the current repository:

```toml
project = "my-app"
workflow = "local"
profile = "local-fast"
pinned_skills = []

[verify]
gate = "npm run type-check && npm run lint && npm run test && npm run build"
# error_profile = "auto" # "auto" | "generic" | "cargo" | "ts" | "python" | "java"

[git]
remote = "origin"
branch = "main"
auto_branch = true
branch_prefix = "flow/"
auto_commit_step = true
step_no_verify = true
merge_strategy = "no-ff" # "no-ff" | "squash" | "ff-only"

[complete]
steps = ["verify", "archive", "commit", "merge", "push", "deploy", "health"]

[deploy]
# cmd = "./scripts/deploy.sh"
# health_url = "http://localhost:3000/api/health"

[context]
file = "CONTEXT.md"
adr_dir = "docs/adr"
max_lines = 100
max_tokens = 2000
max_rule_tokens = 400
# rules = { "src/**/*.rs" = "docs/rules/rust.md" }
```

Tip: keep per-step `Verify:` commands fast and targeted (e.g. a single test file or `cargo check`). Leave `lint`, the full test suite, and `build` to `[verify].gate` in `flow complete`.

### Optional Planning & Execution Guardrails
All guardrail keys are optional and keep existing `.flow.toml` files backwards-compatible:

- **`max_turns_per_step = 25`**: per-step turn cap (default `25`). If exceeded, `flow` stops cleanly, records a diagnostic note in `PROGRESS.md`, and triggers handoff without corrupting `PLAN.md`.
- **`plan_gate_mode = "warn"`**: `"warn"` (default) or `"block"`. Flags tasks that mix a signature/concurrency contract change, call-site migration, and test updates in a single step.
- **`[verify].error_profile = "auto"`**: diagnostic extractor used on failed verify retries (`"auto"`, `"generic"`, `"cargo"`, `"ts"`, `"python"`, `"java"`): sends a concise head, top diagnostic lines, and short tail instead of noisy full logs.

---

## 5. Repository Context Layer (`flow context`)

`flow context` manages lightweight repository documentation (`CONTEXT.md`, ADRs under `docs/adr/`, and path-scoped rule files configured in `[context].rules`) so coding agents stay grounded within strict token budgets.

### Subcommands
- **`flow context init [--force]`**
  Creates a compact `CONTEXT.md` skeleton (or the path configured in `[context].file`). Pass `--force` to overwrite an existing file.
- **`flow context check`**
  Checks context file line/token budgets (`max_lines`, `max_tokens`), counts ADRs under `[context].adr_dir`, and verifies referenced rule files and globs in `[context].rules` against `git ls-files`. Exits non-zero if any error is reported.
- **`flow context adr <title>`**
  Creates the next sequentially numbered Architecture Decision Record in `[context].adr_dir` (default `docs/adr/`), using `[context].adr_template` if configured.
- **`flow context sync`**
  Prints a diff-driven "replace, don't append" prompt built from recent commits (`git log -n 5 --oneline` and `git diff --stat HEAD~3..HEAD`) to help you keep `CONTEXT.md` current.

### Typical usage
```bash
flow context init
flow context adr "Use single-runner profiles"
flow context check
flow context sync
```

---

## 6. Core Workflow (`PLAN -> STEP LOOP -> COMPLETE`)

1. **Git Branching**: `flow "<goal>"` creates `flow/<slug>-<date>` when `auto_branch = true`.
2. **`[1/3] PLAN`**: creates `PLAN.md` (focused micro-tasks, 1–3 files each) and initializes `PROGRESS.md` with a normalized single-line `## Goal` and `Next task:`. Runs the `post_plan` hook if configured.
3. **`[2/3] STEP LOOP`**: runs one micro-task per fresh context turn, verifies, updates `Next task:` in `PROGRESS.md`, and commits atomically (`feat(flow): <Tn> — <title>`) excluding `PLAN.md` and `PROGRESS.md`.
4. **`[3/3] COMPLETE`**: runs the `pre_complete` hook if configured, then executes `[complete].steps` deterministically. If `verify` fails, `flow complete` aborts **before** touching the target branch.

### Crash-Safe Recovery (`flow loop`)
- **Interrupted mid-step** (dirty tree, task still `[ ]`): `flow` warns and retries the pending task without committing partial work.
- **Interrupted after `[x]` before commit**: `flow` detects the missing commit in `git log` and reconciles it before moving on.

---

## 7. Commands Reference

All commands and flags below match `flow --help` and subcommand `--help` output:

| Command | Effect |
|---|---|
| `flow setup [--force \| --upgrade]` | Create or upgrade global `config.toml` |
| `flow init [--force]` | Create `.flow.toml` in the current repository |
| `flow config [show [-w\|--workflow NAME] [--profile NAME] \| upgrade]` | Print resolved TOML configuration or upgrade global `config.toml` in place |
| `flow context init [--force]` | Create a compact `CONTEXT.md` skeleton |
| `flow context check` | Validate context budgets, rule files, and globs |
| `flow context adr <title>` | Create the next numbered ADR in `docs/adr/` |
| `flow context sync` | Generate a diff-driven prompt to sync `CONTEXT.md` |
| `flow doctor` | Check dependencies, providers, and configured tools |
| `flow craft "<idea>" [--profile NAME]` | 1-shot read-only Q&A to refine a rough idea into a `flow` goal |
| `flow "<goal>" [-y\|--yes] [--resume] [--plan-only] [--complete] [--max-steps N] [--time-budget SECONDS] [--token-budget TOKENS] [--dry-run] [--bump [LEVEL]] [-w\|--workflow NAME] [--profile NAME] [--plan-profile NAME] [--step-profile NAME]` | Run the `PLAN -> STEP LOOP` workflow on an isolated branch |
| `flow loop [N] [--time-budget SECONDS] [--token-budget TOKENS] [--complete] [--dry-run] [-w\|--workflow NAME] [--profile NAME] [--step-profile NAME]` | Resume existing `PLAN.md` with crash-safe recovery |
| `flow complete [--bump [LEVEL]] [-y\|--yes] [--profile NAME]` | Run `[complete].steps` (`verify`, `archive`, `commit`, `merge`, `push`, `deploy`, `health`) |
| `flow archive [--keep]` | Archive `PLAN.md` and `PROGRESS.md` into `docs/specs/YYYY-MM-DD-<slug>.md` |
| `flow analyze "<query>" [--out FILE] [--profile NAME]` | Strict read-only analysis of the current project |
| `flow history` | Show recent runs from the local SQLite store (`~/.local/state/flow/runs.db`) |
| `flow benchmark schema` | Print the canonical `flow.benchmark.manifest/v1` JSON example |
| `flow benchmark manifest [--run-id ID] [--profile NAME] [--out FILE]` | Export a JSON benchmark manifest for a recorded run (defaults to latest run) |

`--bump [LEVEL]` accepts `auto` (default when the flag is given without a value), `patch`, `minor`, `major`, or `skip`.
