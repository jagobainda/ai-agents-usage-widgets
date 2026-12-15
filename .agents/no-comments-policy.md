# Mandatory rule: no comments in code

Never write a single comment in source code: no `//`, `///`, `//!` or `/* */`
in Rust (including tests and
[scripts/widget-resources.rs](../scripts/widget-resources.rs)), `#` in TOML,
YAML, `.gitignore`, `.gitattributes` or `CODEOWNERS`, `;` in Inno Setup `.iss`
scripts, or `#` and `<# #>` in PowerShell. This includes tests, build files,
configuration and scripts.

- If a comment would excuse or explain confusing code, fix the code instead in
  the simplest way (rename, extract, simplify) without changing behavior.
- If it would record a technical decision that is not obvious from the code,
  write it down where [documentation.md](documentation.md) places rationale: a
  topic file in [docs/](../docs/) or the root [README](../README.md).
- Separate arrange, act and assert in tests with blank lines, not labels.
- When you change code that carries an existing comment, remove the comment.

Not comments, never remove them: Rust attributes (`#[...]`, `#![...]`) and Inno
Setup preprocessor directives (`#define`, `#include`, `#if`).

Exceptions:

- Rust `unsafe` code: a `// SAFETY:` comment directly above each `unsafe`
  block, and a `# Safety` section in the documentation of an `unsafe fn` that
  needs one. They are the safety contract of the `unsafe` code and stay.
- [scripts/build-release.ps1](../scripts/build-release.ps1) keeps its
  `<# .SYNOPSIS ... .EXAMPLE ... #>` help block. Do not add, remove or rewrite
  it unless asked. Every other comment in that script is removed.
- Generated or vendored files that are not edited by hand, such as
  `Cargo.lock`.

Why: agents read comments instead of the code, trust them and stop reviewing
the code critically, so bugs that contradict a comment go unnoticed.
