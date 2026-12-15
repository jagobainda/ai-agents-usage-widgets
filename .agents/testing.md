# Shared testing rules

- Keep unit tests next to the code they exercise in a `#[cfg(test)]` module.
  Cover observable behavior and the failure path of a bug fix.
- Store provider payload fixtures in `apps/*/tests/fixtures` and load them
  with `include_str!`, as in
  [Claude's `api.rs`](../apps/claude-usage-widget/src/api.rs).
- Use a temporary directory for filesystem tests, as in
  [Kimi's `auth.rs`](../apps/kimi-usage-widget/src/auth.rs).
- Reuse [`tests/fake_agy.cmd`](../apps/antigravity-usage-widget/tests/fake_agy.cmd)
  for Antigravity subprocess tests and the injected HTTP sender in
  [Claude's provider tests](../apps/claude-usage-widget/src/provider.rs) for
  testing requests and responses without live provider services.
- Use controlled providers for refresh and lifecycle tests, as in
  [`state.rs`](../packages/widget-common/src/state.rs).

Run package tests using [build and validation](build-and-validation.md#full-ci-gates).
