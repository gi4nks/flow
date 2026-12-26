Read-only analysis mode. Do NOT modify any file, do NOT create `PLAN.md` or `PROGRESS.md`, and do NOT run destructive commands.

Procedure:
1. Use the provided Context Layer and Repository Files first (no exploratory `ls`/`find`), then locate the relevant modules (`grep`/`find` where applicable) with `list_files`, and use `read_file` to read only the specific files or line ranges needed. When reading files over 400 lines, request chunks of at least 400 lines (avoid 100-line micro-slices).
2. If `CONTEXT.md` or `docs/adr/` are present, check them for drift against the observed code and note concrete mismatches in the report.
3. Produce a clear, structured Markdown report in the language of the user request with exact file paths and concrete observations (no speculation about unread code), keeping the `flow` commands in English:
   - **Overview & Strengths**: what is well-architected or notable.
   - **Issues, Bugs & Technical Debt**: real issues, edge cases, or inconsistencies found (citing file paths and line numbers).
   - **Improvement Opportunities**: high-value simplifications or enhancements.
   - **Ready-to-Run `flow` Commands**: 1–3 concrete `flow "<goal>"` commands ready to run to address the top findings.

User request:
$@
