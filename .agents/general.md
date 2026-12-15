# General rules

Use the [README](../README.md) for product context.

- Write code, documentation, commit messages and PR text in English.
- Keep changes within the requested scope. Use the
  [architecture rules](architecture.md) to place application and shared code.
- Preserve existing behavior and public APIs unless the requested change
  requires updating them. Follow the [release version rules](infrastructure.md#versions).
- Reuse existing patterns and helpers. Make the smallest change that satisfies
  the request.
- Run the applicable [CI gates](build-and-validation.md) before handoff.
  Report the commands you ran, their outcomes and any checks you could not run.
