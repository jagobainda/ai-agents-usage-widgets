# Shared infrastructure

- Keep the six-package matrix in [CI](../.github/workflows/ci.yml) aligned
  with the [workspace](../Cargo.toml). Use `windows-latest` for widget jobs.
  Preserve the Cargo registry and Git cache keyed by runner OS, architecture
  and `Cargo.lock`.
- When changing CI commands or matrix entries, update
  [build and validation](build-and-validation.md) to match.
- Keep Cargo and GitHub Actions coverage when editing
  [Dependabot](../.github/dependabot.yml). Preserve the owned paths when
  moving files covered by [CODEOWNERS](../.github/CODEOWNERS). See the
  [review workflow](workflow.md#review) for how both are used.
- Preserve Markdown language detection in [.gitattributes](../.gitattributes).
  Keep Cargo output, release artifacts and local environment files covered
  by [.gitignore](../.gitignore).
- Keep Windows executable resource generation in the shared
  [`widget-resources.rs`](../scripts/widget-resources.rs) build script.
  Name each app's `.ico` file in `assets/` after its package description
  with spaces removed.
- Make shared installer changes in
  [`WidgetInstaller.iss`](../installer/WidgetInstaller.iss). Keep each app's
  name, package and stable ID in its own `.iss` file that includes the template.

## Versions

Change versions only as part of a requested release.
Check `[workspace.package] version` in [Cargo.toml](../Cargo.toml),
the default `#define AppVersion` in
[`WidgetInstaller.iss`](../installer/WidgetInstaller.iss), the default
`-Version` in [`build-release.ps1`](../scripts/build-release.ps1), and the
[README download links](../README.md#download-and-install) for release versions.
