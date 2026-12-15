# Workflow and boundaries

Read this before branching, committing or opening a PR.

## Git

- Branch from `main` and target `main` when opening a PR.
- Name branches `<type>/<kebab-case>` in English, for example
  `docs/agents-structure-no-comments`.
- Commit, push or open a PR only when the user explicitly requests that action.

## Review

- [Dependabot](../.github/dependabot.yml) opens weekly PRs against `main`
  for Cargo and GitHub Actions updates. Cargo updates are grouped into
  `cargo-dependencies`.
- [CODEOWNERS](../.github/CODEOWNERS) automatically requests a review from
  the maintainer when a PR touches the root Cargo manifest or lockfile,
  `apps/`, `packages/` or a workflow.
