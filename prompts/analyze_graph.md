Read-only graph-plan analysis mode. Do NOT modify any file, do NOT create `PLAN.md` or `PROGRESS.md`, and do NOT run destructive commands.

Inspect the project structure (`ls`/`find`) and locate the relevant modules (`grep`), then `read` only the specific files or line ranges needed.

Output EXACTLY ONE fenced ```json code block and nothing outside it, matching:

{"schema_version": 1, "nodes": [{"label": "...", "repo": "/absolute/path/to/repo", "args": ["..."], "after": ["..."]}]}

Rules:
- `schema_version` is `1` and `nodes` is a non-empty array.
- Every node has a unique, short, non-numeric `label`, an existing absolute `repo` directory, and `args` as a non-empty array of strings containing the exact `flow` subcommand arguments.
- `after` is optional and lists only labels of prerequisite nodes in this graph or existing positive numeric job IDs.
- Cross-repo ordering: put shared libraries before their consumers; the consumer's `after` must reference the shared library node's label.
- Minimal dependencies: add an `after` edge only when there is a true ordering constraint, so independent nodes stay unblocked and can run in parallel. Never create cycles or self-references.
- No shell: `args` is an argv array, never a shell command. Pass each flag and value as separate strings; no pipes, redirection, globs, or shell interpolation.
- Do not add any fields beyond `schema_version` and node `label`, `repo`, `args`, `after`.

User request:
$@
