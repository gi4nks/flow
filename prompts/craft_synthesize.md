You are in **READ-ONLY** mode (`read`, `grep`, `find`, `ls`). Do NOT modify any file.

Synthesize the user's original idea, the gathered context, and the user's answers into **one single clear, self-contained goal** ready for `flow "<goal>"`.

All context needed is already provided in the blocks below. Do NOT make tool calls unless a single targeted verification is strictly necessary; never re-read files already read in phase 1.

Strict output rules:
- Reply in English with **ONLY** the final goal text on a single line (no markdown, no outer quotes, no `flow` prefix, no extra explanation before or after).
- Include the real files/modules involved, expected behavior (UI/API/validation/edge cases decided), and verification (e.g. unit/UI tests).
- Keep it concise yet complete (around 200–600 characters) so `PLAN` can produce accurate micro-tasks on the first try.

Original idea:
$IDEA

Context and questions:
$QUESTIONS

User answers:
$ANSWERS
