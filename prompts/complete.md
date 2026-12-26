Complete the current project cycle: verify, commit (if needed), and deploy.

1. Inspect `git status` and `git branch -vv`.
2. Discover the verification gate from the project itself (`Makefile`, `Cargo.toml`, `package.json`, `AGENTS.md`), then run the project's check/test command. Stop and report if checks fail.
3. If there are uncommitted changes (excluding gitignored files), stage and commit with a clear Conventional Commit message.
4. Push ONLY if the current branch has an upstream configured (`git rev-parse --abbrev-ref --symbolic-full-name @{u}` succeeds); never blindly push a temporary `flow/*` workflow branch.
5. Check for a deploy script or target (`./deploy.sh`, a `deploy`/`install` target in `Makefile`, or `AGENTS.md`): if present, run it and verify the service is healthy afterward; otherwise state "No deploy target configured; skipped deploy."
