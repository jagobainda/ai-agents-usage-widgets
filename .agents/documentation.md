# Maintaining documentation

- Keep the root [AGENTS.md](../AGENTS.md) as the sole agent index. Give it
  reading conditions and links. Keep crate indexes and `CLAUDE.md` out of the
  repository.
- Put actionable instructions in `.agents/`, one topic per file. Link to the
  rule that owns a subject when another topic needs it.
- Put product behavior and technical decisions in `docs/<topic>.md` or the
  [README](../README.md). Keep rationale with its topic, without introducing
  formal ADRs.
- Verify claims against source, CI, manifests and relevant fixtures.
  Distinguish project policy from checks enforced by the build.
- Link to test files and Cargo manifests for coverage and dependencies. Avoid
  fixed test totals and dependency versions in agent rules.
- Update inbound links and anchors when moving or deleting a document.
  Check links and anchors when editing documentation.
