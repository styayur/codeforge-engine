# Ergondesu — Agent Engineering Infrastructure

[Unreleased Genesis changes and compatibility notes (中文)](docs/genesis/INTEGRATION.md)

Ergondesu continues CodeForge Engine. It gives agents local project analysis, authorized changes, verification and auditable transactions. Built-in analysis works offline.

Build the Genesis source with `cargo build --locked -p ergondesu-cli -p ergondesu-mcp`. Run `ergondesu scan .` or configure your MCP client with the absolute path to `ergondesu-mcp`. The Rust SDK lives in `crates/ergondesu-sdk`. Language servers require separate configuration and execution grants. Windows development builds have no verified signature.

[Download v1.1.1](https://github.com/styayur/Ergondesu/releases/tag/v1.1.1) · [Genesis rc.5 prerelease](https://github.com/styayur/Ergondesu/releases/tag/v2.0.0-rc.5) · [Guides](docs/README.md) · [简体中文](README.zh-CN.md)

[![CI](https://github.com/styayur/Ergondesu/actions/workflows/ci.yml/badge.svg)](https://github.com/styayur/Ergondesu/actions/workflows/ci.yml)
[![Security](https://github.com/styayur/Ergondesu/actions/workflows/security.yml/badge.svg)](https://github.com/styayur/Ergondesu/actions/workflows/security.yml)

**Alpha.** Independent installation, upgrades and sustained use still need validation.
Examples use v1.1.1. Features on the default branch may differ.

## First scan

Download the Windows or Linux x86-64 CLI archive, check it against
`checksums.txt` and extract the executable to a directory on your PATH.
Desktop packages require WebView2 on Windows or WebKitGTK on Linux.
Install optional [language tools](docs/ENGINES.md) separately.

From a trusted repository, run:

```sh
codeforge --version
codeforge scan .
codeforge review . --json
```

Excerpt from `codeforge scan .` with v1.1.1 in a folder containing one Python file:

```text
Languages:
  Python           1 files          16 bytes
Engines:
  Python Tree-sitter Adapter available
```

Use the JSON report to inspect findings alongside the source. To share results
with a SARIF consumer, run `codeforge review . --sarif > codeforge.sarif`.
Review paths, source excerpts and tool output before sharing reports.

## From finding to patch

- Preview candidates with `codeforge refactor .` and inspect the diff before
  [applying a transaction](docs/transformation-safety.md).
- Review project commands before running `codeforge verify .`. A successful
  check establishes only what it tested. [Evidence](docs/EVIDENCE_MODEL.md)
  distinguishes skipped checks, heuristic suggestions and test results.
- Review a [baseline](docs/baseline.md) before using it in CI.
  [Fleet](docs/FLEET.md) handles each repository independently.
  Publishing to GitHub requires explicit PR mode.

[Context and impact](docs/source-context.md) use bounded heuristics.
Treat [external SARIF](docs/SARIF.md) as untrusted. The experimental CodeQL
adapter still needs real integration testing.

## Trust boundaries

Tool discovery may run version probes. External commands inherit host permissions
and environment, can write files and access the network, and run without an OS sandbox.
No account, telemetry or hosted model is required.

On the default branch, writes, verification commands and publication require
[host authorization](docs/genesis/SECURITY_MODEL.md). Workspace policy can only
restrict it. Check the [security guide](docs/SECURITY.md) for details and
[report vulnerabilities privately](SECURITY.md).

## Development

Build the tagged CLI with Cargo from a checkout of v1.1.1:

```sh
cargo install --locked --path crates/codeforge-cli
```

See [Architecture](docs/ARCHITECTURE.md), [Development](docs/DEVELOPMENT.md),
[Contributing](CONTRIBUTING.md) and the [changelog](CHANGELOG.md).

[Apache-2.0](LICENSE) · [Notice](NOTICE) · [Third-party licenses](THIRD_PARTY_LICENSES.md) · [License history](docs/LICENSE_HISTORY.md)
