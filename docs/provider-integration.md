# Provider integration

The widgets share HTTP and process helpers while each provider interprets its
own CLI or API response. These behaviors keep quota values, credential
ownership, and error messages consistent at those boundaries.

## Usage limits and session changes

Usage endpoints can change the set of windows when a plan or provider changes.
Each widget renders all the limits the response actually provides. Known
windows retain their labels and relative order, and newly reported limits
follow in response order. A malformed window is skipped individually. A
recognized response with no windows still supplies any available details.
In Claude and Codex, a known window without a percentage shows 0%, while an
unknown entry needs a valid percentage to be shown.
See the [shared Windows UI behavior](windows-ui.md#popup-lifecycle-and-position).

- [Claude](../apps/claude-usage-widget/src/api.rs) uses the `limits` array
  when it contains usable entries. Otherwise it reads the present legacy
  usage blocks, including new blocks with numeric `utilization`. The
  [provider](../apps/claude-usage-widget/src/provider.rs) reloads credentials
  on every fetch and can reuse a rotated token for matching source credentials,
  including when Windows Credential Manager still holds the pre-rotation token.
- [Codex](../apps/codex-usage-widget/src/usage.rs) prefers the per-limit
  snapshots and falls back to the single snapshot if no per-limit object is
  usable. Additional slots can report used or remaining percentages.
  Unlimited spend caps omit the display percentage. After a response without
  windows, [the provider](../apps/codex-usage-widget/src/provider.rs) checks
  whether the session is signed in and keeps the response details when it is.
- [Kimi](../apps/kimi-usage-widget/src/api.rs) reads the `usages` object.
  The shared and Code monthly windows have distinct labels.
- [OpenCode Go](../apps/opencode-usage-widget/src/api.rs) reads the `usage`
  object, including slots beyond rolling, weekly, and monthly quotas.
- [Antigravity](../apps/antigravity-usage-widget/src/usage.rs) accepts empty
  groups and shows buckets with a valid remaining fraction, including
  unnamed buckets. The exhausted-bucket rule below also applies.

[The Codex app-server client](../apps/codex-usage-widget/src/app_server.rs)
retires the originating process on a sign-in or unsupported-method RPC error
and retries the failed request once. The limit read and account check share
one stale-server retry per refresh. The client also compares the modification
time of `auth.json` in `CODEX_HOME` or `~/.codex` to the metadata recorded
before launch. A timestamp change replaces the server before the next request.
Keyring sessions can operate with no file.

## Antigravity exhausted buckets

An exhausted bucket can arrive with `remaining_fraction` omitted. When that
field is absent and `reset_time` is a nonblank string, the parser uses zero
remaining and reports 100% usage. It parses the reset timestamp separately.
An explicit fraction goes through the normal fraction parser. Keep exhausted
buckets visible when the CLI omits the zero. See
[Antigravity usage parsing](../apps/antigravity-usage-widget/src/usage.rs).

## Claude Credential Manager ownership

`CredReadW` returns the allocation backing the username and credential blob.
The reader copies them into an owned `String` and `Vec<u8>` before calling
`CredFree`, so the returned credential can outlive that allocation. Keep
both copies before the release. See
[Claude's Credential Manager reader](../apps/claude-usage-widget/src/keyring.rs).

## HTTP verification, status and timeouts

The shared agent selects the platform TLS verifier for Windows certificate
trust and keeps 4xx and 5xx statuses available to providers as HTTP responses.
This lets providers handle server statuses separately from transport failures.
The callers set their timeout policies. The shared client sets connect,
response and body timeouts, while Claude sets connect and per-read timeouts.
See the [shared HTTP client](../packages/widget-common/src/http.rs) and
[Claude HTTP client](../apps/claude-usage-widget/src/http.rs).

## Batch launcher arguments

The shared launcher invokes `.cmd` and `.bat` through `cmd.exe`. Its argument
allowlist accepts only nonempty tokens made of ASCII letters, digits, hyphens,
underscores and slashes. The fixed CLI arguments and fixture modes fit this
set. Keep arbitrary input out of the batch command line. See the
[process launcher](../packages/widget-common/src/process.rs),
[Antigravity CLI](../apps/antigravity-usage-widget/src/cli.rs) and
[Codex app server](../apps/codex-usage-widget/src/app_server.rs).

## Errors shown to the user

`ProviderError` carries display text. The state keeps the message for the
popup and uses it in the tray tooltip, where the title is truncated to fit.
Supply a message suitable for both surfaces and keep credentials and raw
diagnostic data out of it. See
[`ProviderError`](../packages/widget-common/src/provider.rs),
[error publication](../packages/widget-common/src/state.rs) and the
[popup](../packages/widget-common/src/popup.rs).
