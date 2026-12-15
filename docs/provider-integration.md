# Provider integration

The widgets share HTTP and process helpers while each provider interprets its
own CLI or API response. These behaviors keep quota values, credential
ownership, and error messages consistent at those boundaries.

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
