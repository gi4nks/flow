# ADR 013: Raw ANSI in persistent queue logs and detached color forcing

- **Status**: accepted
- **Date**: 2026-12-25

## Context
Persistent queue workers run detached (systemd/user bridge, no TTY). Earlier
queue logging stripped ANSI before writing `<state_dir>/queue-logs/<id>.log`
and set `CLICOLOR_FORCE=1` on children only when the parent stdout was a TTY.
Both assumptions broke flowstate's Live log view: detached children emitted no
SGR sequences and the saved log contained no colors to render. Historical
specs describing the stripped-log contract are retained as-is; this ADR
supersedes that contract without rewriting them.

## Decision
1. **Raw ANSI log contract** — `tee_stream` (`src/cli/queue.rs`) writes each
   raw `chunk` (including SGR/CSI/OSC escapes) to the parent stream and to the
   mutex-serialized log writer. `--quiet` file-only `Stdio` redirection writes
   the child's raw bytes directly to the same `queue-logs/<id>.log`.
   `strip_ansi` stays public only for table alignment and other display uses.
2. **Detached color forcing** — `execute_job` sets `CLICOLOR_FORCE=1` on the
   child whenever `NO_COLOR` is unset and neither `CLICOLOR_FORCE` nor
   `FORCE_COLOR` is explicitly `"0"`, with no TTY or `--quiet` condition.
3. **Disable precedence** — `NO_COLOR` (any presence) wins over forced color;
   `CLICOLOR_FORCE=0` or `FORCE_COLOR=0` are hard disables, matching
   `src/ui/color.rs` (`use_color`).
4. **Streaming guarantees** — `tee_stream` flushes every chunk immediately to
   parent and log; a single `Arc<Mutex<File>>` serializes stdout/stderr log
   writes so interleaved chunks never tear; broken parent pipes stop parent
   mirroring without stopping log writes. Existing FIFO order, `flock`
   exclusion, stale `running -> interrupted` recovery, and `--quiet` silence
   are unchanged.

## Consequences
- Positive: Live log consumers can render real console colors from detached
  queue runs, and saved logs match the live terminal byte-for-byte.
- Positive: color remains deterministic under no-TTY workers and explicit
  `NO_COLOR`/`=0` preferences are still honored.
- Negative: log files are no longer grep/editor-clean; consumers must parse or
  escape SGR sequences safely before displaying or indexing them.

## Scope / Files
- `src/cli/queue.rs` (`tee_stream`, `execute_job`, `strip_ansi`, unit tests)
- `tests/queue_cli_test.rs` (raw-ANSI and color-env integration tests)
- `src/ui/color.rs` (`use_color` precedence reference)
- `CONTEXT.md` (architecture/invariant lines and ADR Index)
