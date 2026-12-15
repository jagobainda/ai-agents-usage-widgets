# Build and validation

Run commands from the repository root in PowerShell on Windows. Set up the
Windows toolchain using the [README](../README.md#build-from-source).

## Full CI gates

Run these commands in the order used by [CI](../.github/workflows/ci.yml).
Substitute the package and app names below for the placeholders.

```powershell
cargo fmt --all --check
cargo clippy -p <package> --all-targets --locked -- -D warnings
cargo test -p <package> --locked
.\scripts\build-release.ps1 -App <app> -Version "ci"
```

- Check formatting once for the whole workspace.
- Run Clippy and tests for `widget-common`,
  `antigravity-usage-widget`, `claude-usage-widget`, `codex-usage-widget`,
  `kimi-usage-widget` and `opencode-usage-widget`.
- Build the unsigned portable executable for `antigravity`,
  `claude`, `codex`, `kimi` and `opencode`. CI uploads these executables
  from `releases/`.

## Release options

Use [`build-release.ps1`](../scripts/build-release.ps1) with `-Installer`
to package with Inno Setup and a numeric `-Version`. To sign artifacts, use
`-Sign` with `-CertThumbprint` and set `-KeyInfoFile` if needed. These are
optional release operations outside the CI gates.

Distribute releases only through GitHub: attach the signed installers and
portable executables from `releases/` to a GitHub release tagged
`v<version>`, and point the
[README download links](../README.md#download-and-install) at those assets.
