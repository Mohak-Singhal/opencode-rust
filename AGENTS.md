# Repository instructions for all agents

These rules apply to Codex, delegated subagents, automation and any other contributor. Pass them explicitly to delegated agents before they write or commit changes.

## Commit naming and grouping

- Use a concise, specific, outcome-based subject in imperative form, for example: `Bound config watcher notifications to prevent memory growth` or `Recover TUI connections after service restarts`.
- Never use phase identifiers (`Phase 70`, `P76`, `wave1`) in commit subjects.
- Never use conventional-commit prefixes such as `docs:`, `chore:`, `fix:`, `feat:`, `test:`, `style:` or scoped forms such as `fix(tui):`.
- Do not make documentation-only commits. Commit supporting documentation with the implementation, regression test or other substantive verified change it describes.
- Do not commit reports just to record progress, build attempts or status. Update working notes without committing until a related verified code/test change is ready.
- Use a single focused commit per coherent, verified outcome; do not split implementation, tests and documentation into separate commits for the same change.
- Do not rewrite existing history, amend another contributor's commit, force push or push without explicit authorization.
- Before every commit, inspect staged files and run `scripts/check-commit-policy.sh --staged` and `scripts/check-commit-policy.sh --message "<subject>"`.
- If a delegated agent cannot meet the rules, it must leave changes uncommitted and report the reason rather than making an exception.
