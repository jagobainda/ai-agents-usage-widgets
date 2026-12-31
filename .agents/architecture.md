# Shared architecture rules

- In each app's `main.rs`, pass its provider and `WIDGET_CONFIG` to
  `run_widget`. Keep app branding and settings in that app's `config.rs`.
- Keep provider-specific credentials, endpoints, CLI discovery, protocol and
  response parsing in the app under `apps/`.
- Implement [`UsageProvider`](../packages/widget-common/src/provider.rs) to
  return shared [`Usage`](../packages/widget-common/src/models.rs) data or a
  user-facing `ProviderError`. Implement `close` when the provider owns a
  client that needs explicit shutdown.
- Show exactly the limits each widget's
  [usage endpoint](../docs/provider-integration.md) returns. Apply this rule
  to every widget and every future change. Require no field or window. Show
  unknown limits without a widget update. Show all returned limits and
  [scroll the popup](../docs/windows-ui.md#popup-lifecycle-and-position) when
  they do not fit.
- Keep the Windows tray and event loop in `widget-common`'s
  [`app.rs`](../packages/widget-common/src/app.rs), the popup in
  [`popup.rs`](../packages/widget-common/src/popup.rs), and snapshots, refresh
  scheduling and retry backoff in [`state.rs`](../packages/widget-common/src/state.rs).
  Keep the popup on the UI thread. Let state dispatch provider fetches to
  background threads.
- Reuse [`HiddenProcess`](../packages/widget-common/src/process.rs) for hidden
  CLI processes and their cleanup. Use the shared
  [HTTP client and configuration](../packages/widget-common/src/http.rs) for
  transport, keeping request details and per-client timeouts with the integration.

See [provider integration](../docs/provider-integration.md) and
[Windows UI](../docs/windows-ui.md) for the decisions behind these boundaries.
