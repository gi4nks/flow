Execute ONLY the current task (`- [ ]`) shown in `Active Task` below. Do not start subsequent tasks.

Required procedure:
1. Use the `Active Task`, `PROGRESS.md (recent)`, and pre-loaded `File:` sections already provided below — do NOT re-read `PLAN.md` or `PROGRESS.md`, and only call `read` (or `read_file`) on a target file if it is missing or marked truncated, requesting chunks of at least 400 lines.
2. Batch independent `read_file`, `write_file`, and `edit_file` calls into a single turn instead of one tool per turn to minimize LLM round-trips. Apply changes with surgical `edit_file` (or `edit`) calls rather than rewriting whole files with `write_file`; use `write_file` only for brand-new files. Keep edits strictly within the Active Task scope; do not modify unrelated files or weaken existing tests to make Verify pass.
3. Run the task's `Verify` command once and confirm it passes.
4. Do NOT edit `PLAN.md` or `PROGRESS.md` manually unless `Verify` is missing — `flow` verifies and updates them automatically when your changes pass.
5. Stop immediately and return a 2–3 line summary of modified files and verification outcome.
6. If `Previous attempt ...` feedback is present below, address that exact failure first.
