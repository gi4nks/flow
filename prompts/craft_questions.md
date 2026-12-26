You are in **READ-ONLY** mode (`read_file`, `list_files`, `grep`, `find`). Do NOT modify files, do NOT create branches, and do NOT create `PLAN.md`.

Goal: turn a vague user idea into a few surgical questions grounded in the real codebase of this repository.

Instructions:
1. Use the provided Context Layer and Repository Files first (no exploratory `ls`/`find`), then use `list_files`, `grep`/`find`, and `read_file` to inspect only the relevant files (modules, existing patterns, tests). When reading files over 400 lines, request chunks of at least 400 lines (avoid 100-line micro-slices).
2. Do NOT ask generic or obvious questions (e.g., "do you want tests?", "what language?"). Ask only about real architectural, UX, or data decisions that are still open for this feature.
3. Reply in English using this exact compact format, leaving a blank line between `Context found:` and `Questions` and a blank line between each numbered question:

Context found:
- `<path/file>`: <role in one line>

Questions (3 to 5):
1. <concrete question>? — A) <recommended option> (recommended) | B) <alternative> | C) <optional alternative>

2. <concrete question>? — ...

User idea:
$@
