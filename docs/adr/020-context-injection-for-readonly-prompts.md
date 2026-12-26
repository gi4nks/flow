# ADR 020: Shared context injection for read-only prompts

- **Status**: accepted
- **Date**: 2026-12-26
- **Related**: ADR 021 consolidates the broader prompt-architecture invariants (KV-cache split, step/complete boundaries, repair error split).

## Context
PLAN, ANALYZE, and CRAFT phase 1 prompts all need the repository's `CONTEXT.md`,
ADR index, and file map so read-only reasoning starts from grounded context instead
of exploratory `ls`/`find` calls. Previously each call site assembled its own
injected prefix, risking divergent section ordering, duplicated `repo_file_map`
logic, and unstable prompt prefixes that defeat provider prefix caching. Read-only
prompt templates also needed explicit guidance to use the supplied context first,
native tool names, and adequately large file chunks rather than 100-line
micro-slices.

## Decision
1. **Single injection boundary** — `src/context/layer.rs` owns `repo_file_map`
   (deterministic sorted `git ls-files`, capped at 120 lines, graceful `None`) and
   `render_prompt_with_context(repo_dir, cfg, template, extra_prefix, dynamic_value)`.
   It splits the template at `$@`, appends `## Context Layer` (from
   `load_context_index`) and `## Repository Files` to the static prefix, optionally
   appends `extra_prefix` (e.g. `## Historical Context` from `memory_cmd`), and
   places the dynamic value at the tail with `$@` replaced (falling back to
   `Requirement:\n<dynamic_value>` when `$@` is absent).
2. **Deterministic prefix-cache order** — every caller uses the same
   `## Context Layer` → `## Repository Files` → optional `extra_prefix` → dynamic
   tail order, keeping the injected context in the static system prefix via
   `split_system_user_prompt` and leaving only the user request/idea dynamic.
   Migrated callers: `src/engine/mod.rs` (PLAN), `src/cli/analyze.rs` (standard
   and `--graph` templates, `$@` → `query`), and `src/cli/craft.rs` phase 1
   (`craft_questions`, `$@` → `idea`); the local `repo_file_map` duplicate is
   removed.
3. **Graceful degradation** — a missing `CONTEXT.md`, missing `docs/adr/`, or
   non-git directory simply omits the corresponding section; prompt rendering
   never fails and never opens `runs.db`.
4. **Read-only prompt guidance** — `prompts/analyze.md` and
   `prompts/craft_questions.md` use the provided Context Layer and Repository Files
   first (no exploratory `ls`/`find`), prefer native `read_file`/`list_files`
   tools, request chunks of at least 400 lines for files over 400 lines, check
   `CONTEXT.md` / `docs/adr/` drift in the analyze report when present, and keep
   `$@` as the sole tail placeholder. The analyze report follows the user request
   language while `flow` commands stay in English; `craft_questions.md` keeps its
   3–5 concrete questions and recommended option A format.

## Consequences
- Positive: one bounded, stack-agnostic injection helper removes duplicated file
  discovery, yields identical static prefixes across PLAN/ANALYZE/CRAFT for
  prefix-cache reuse, and gives read-only runners enough context to avoid wasteful
  exploration.
- Negative: context injection depends on `CONTEXT.md` and `git ls-files` freshness,
  so stale context or untracked files can mislead a read-only prompt; section caps
  (120 file-map lines and `ContextConfig` token budgets) intentionally bound detail.

## Scope / Files
- `src/context/layer.rs` (`repo_file_map`, `render_prompt_with_context`, unit tests)
- `src/engine/mod.rs` (PLAN migration, duplicate removal)
- `src/cli/analyze.rs`, `src/cli/craft.rs` (migration to shared helper)
- `prompts/analyze.md`, `prompts/craft_questions.md` (context-first read-only guidance)
- `tests/prompt_context_test.rs` (ordering, `$@` substitution, degradation,
  static-prefix placement, prompt rule assertions)
- `CONTEXT.md` (architecture/shared helpers/invariant lines and ADR Index)
