# Code style

## Formatting and lints

- Use the default rustfmt configuration. Keep formatting and Clippy aligned
  with [the CI gates](build-and-validation.md), including `-D warnings` for
  Clippy. The repository has no `rustfmt.toml` or `clippy.toml`; shared
  `unsafe` lints are configured in `[workspace.lints]` in the
  [workspace root](../Cargo.toml) and inherited via `[lints] workspace = true`
  in each crate manifest.

## Language usage

- Inherit edition 2024 in each crate. Keep resolver `3` at the
  [workspace root](../Cargo.toml).
- Use `PascalCase` for types, `snake_case` for functions and
  `SCREAMING_SNAKE_CASE` for constants. See `AppState`, `truncate_title` and
  `FETCH_DEADLINE` in [`state.rs`](../packages/widget-common/src/state.rs).
- Keep app modules private by default, as in
  [Codex's `main.rs`](../apps/codex-usage-widget/src/main.rs). Use the narrowest
  visibility the caller needs, as with `pub(crate)` on `truncate_title`.
- Use `Option` for missing values and `Result` for fallible operations.
  Propagate errors with `?` and map them at the provider boundary, as in
  [Codex's `provider.rs`](../apps/codex-usage-widget/src/provider.rs).

## Comments and docs

Follow the [no-comments policy](no-comments-policy.md).
