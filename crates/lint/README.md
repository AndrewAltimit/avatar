# avatar-lint

The SDK3 diagnostics engine. Package `avatar-lint` · library `avatar_lint`. Part of the
[avatar](../../README.md) monorepo.

## What it does

Discovers a Unity/VPM project, scans its VRChat assets, and reports SDK3 compliance problems:
expression-parameter sync budget, count and duplicates, menu size, dangling parameter and sub-menu
references, the
Avatar Descriptor (expression/playable-layer reference resolution via a guid→path `.meta` index,
visemes, eye-look, parameter↔animator wiring), and animator-controller contents — plus project/SDK
info. The newer bands cover cross-layer Write Defaults consistency (VRC045), state/blend-tree
motion references (VRC046/048), FX clips animating transforms or muscles (VRC047), empty clips
(VRC049), PhysBone/Avatar-Dynamics problems (VRC050–052), mobile hard caps (VRC053), hard component limits
(VRC054), contacts (VRC055–059), missing scripts (VRC060), a Quest
shader advisory (VRC061), blendshape drift between clips and the source mesh (VRC062),
unreadable files (VRC063), components VRChat drops (VRC064–066), and writes to read-only built-in
parameters (VRC024, VRC070).

Rules are intentionally conservative: **errors** are things VRChat will reject or that break the
avatar; **warnings** are likely-but-not-certain problems (e.g. a menu referencing a parameter we
can't find a declaration for, which another tool may generate at build time).

## Key API

- `run(path) -> Result<LintReport>` — discover + lint a project.
- `run_in(source, project)` — the same over any `ProjectSource`; `run_loose(source, label)` lints a
  set of files with no project around them (a `.unitypackage`), without the missing-SDK warning.
- `LintReport` — counts + `diagnostics`, with `error_count()` / `warn_count()`.
- `RULES` — every rule's code, default severity, and summary. `RuleControl` — drop findings by rule
  (optionally under one path) or raise them to errors; `apply` it to a finished report.
- `Diagnostic` (code, `Severity`, message, file, hint) and `Severity` (Error / Warn / Info).

It composes [`avatar-vpm`](../vpm/README.md), [`avatar-vrc-descriptor`](../vrc-descriptor/README.md),
and [`avatar-unity-asset`](../unity-asset/README.md) over
[`avatar-unity-yaml`](../unity-yaml/README.md).

## Status

Built: **M2**; the clip-content, cross-layer, Avatar-Dynamics, and Android/Quest-hygiene rules
(VRC045–066, VRC070) landed after, alongside the features they check.

## Features

- `schema` (off by default) — derive [`schemars::JsonSchema`](https://crates.io/crates/schemars) on
  `LintReport` (and `Diagnostic`/`Severity`/`PackageInfo`) so a consumer can emit a JSON Schema for
  the report. The `avatar` CLI enables it (on by default) to back `avatar schema lint`.

## See also

- [`docs/reference/sdk3-lint-rules.md`](../../docs/reference/sdk3-lint-rules.md) — the full rule
  table (`VRC001`–`VRC070`) and how assets are identified.
