# Changelog

## v2.0.0-rc.4 - 2026-12-13

> Release candidate from the Genesis architecture reset (cut from `genesis/g1-implementation`, not `main`). Not for production. Supersedes the never-published rc.1, rc.2 and rc.3 candidates and is the first Genesis pre-release expected to publish.

### Fixed

- Release pipeline (Windows build): rc.3 routed prereleases to NSIS via `--bundles nsis`, but the flag was carried in a bash environment variable consumed by a step that defaults to PowerShell on the Windows runner, so it never expanded and Tauri fell back to `targets: "all"` and failed on the MSI bundler again. The bundle list is now resolved with a shell-agnostic GitHub Actions expression, so `--bundles nsis` reliably reaches `tauri build`. **No Rust, desktop or CLI source changed since rc.1.**

### Added

- New `codeforge-mcp` crate: a stdio JSON-RPC 2.0 MCP server exposing 12 tools (project/code intelligence, sourced diagnostics, change preview/apply, verification plan/run, evidence export) behind a unified success/error envelope with stable `CF_*` codes and honest capability limits.
- `verification_run` binds an optional `plan_hash` (`CF_VERIFY_PLAN_MISMATCH` on a swapped plan); verification checks now record structured `exit_code` and `reason` (`timeout`/`denied`/`unavailable`/`cancelled`).
- Reproducible offline acceptance harness `scripts/verify_mcp_agent_acceptance.py` (server-side G1 conditions; real-external-agent conditions remain BLOCKED).

### Changed

- Path boundary enforced (rejects absolute/`..`/final-component symlink escapes); permission engine unified in `codeforge-protocol` with **Write/Execute denied by default** and no self-authorization from untrusted repositories; transaction history integrity-hashed with atomic write + rename re-read; workspace exclusive lock; whole process-tree termination on timeout/cancel; verification no longer passes on a missing/skipped/unavailable required slot; `GO-PERFORMANCE-001` rewrites only exact `>= 0`; fleet evidence `latest()` orders by modification time.

### Removed

- Crates `codeforge-plugin` and `codeforge-scheduler`, the `core::ai` module, `protocol::TaskRecord`/`TaskStatus`, and orphan `engines/*/engine.toml` manifests (each verified zero in-repo `.rs` references). Cancellation/timeout now carried by `codeforge-protocol::CancellationToken`.

### Compatibility

- Breaking for external Rust consumers of the removed items and for workflows relying on out-of-workspace writes or self-authorized execution. Consumer-facing deltas and data-format notes: `docs/genesis/MIGRATION_NOTES.md`. CLI v1.1.1 subcommands/flags/JSON fields otherwise unchanged (additive only). Rust 1.90 MSRV retained.

## v2.0.0-rc.3 - 2026-12-13 (unpublished)

> **Withdrawn candidate.** Cut from `genesis/g1-implementation`; the preflight and Linux build passed but the Windows build still failed on the WiX `.msi` bundler. The rc.3 attempt passed `--bundles nsis` through a bash environment variable into a step that defaults to PowerShell, so the flag never reached `tauri build`. Superseded by v2.0.0-rc.4 (shell-agnostic bundle selection). No Rust, desktop or CLI source differed from rc.1.

## v2.0.0-rc.2 - 2026-12-13 (unpublished)

> **Withdrawn candidate.** Cut from `genesis/g1-implementation`; the Linux clippy fix landed and the preflight + Linux build passed, but the Windows build job failed because Tauri's WiX `.msi` bundler rejects the alphanumeric pre-release identifier in `2.0.0-rc.2`. Publish was skipped, so no pre-release or assets were produced. Superseded by v2.0.0-rc.3 (Windows prereleases now bundle as NSIS).

### Fixed

- Gated the windows-only `PathBuf` test import in `codeforge-workspace`, clearing the `-D unused-imports` failure on the Linux release-preflight runner (branch CI now green on ubuntu-latest, windows-latest and the Rust 1.90 MSRV job).

### Added

- New `codeforge-mcp` crate: a stdio JSON-RPC 2.0 MCP server exposing 12 tools (project/code intelligence, sourced diagnostics, change preview/apply, verification plan/run, evidence export) behind a unified success/error envelope with stable `CF_*` codes and honest capability limits.
- `verification_run` binds an optional `plan_hash` (`CF_VERIFY_PLAN_MISMATCH` on a swapped plan); verification checks now record structured `exit_code` and `reason` (`timeout`/`denied`/`unavailable`/`cancelled`).
- Reproducible offline acceptance harness `scripts/verify_mcp_agent_acceptance.py` (server-side G1 conditions; real-external-agent conditions remain BLOCKED).

### Changed

- Path boundary enforced (rejects absolute/`..`/final-component symlink escapes); permission engine unified in `codeforge-protocol` with **Write/Execute denied by default** and no self-authorization from untrusted repositories; transaction history integrity-hashed with atomic write + rename re-read; workspace exclusive lock; whole process-tree termination on timeout/cancel; verification no longer passes on a missing/skipped/unavailable required slot; `GO-PERFORMANCE-001` rewrites only exact `>= 0`; fleet evidence `latest()` orders by modification time.

### Removed

- Crates `codeforge-plugin` and `codeforge-scheduler`, the `core::ai` module, `protocol::TaskRecord`/`TaskStatus`, and orphan `engines/*/engine.toml` manifests (each verified zero in-repo `.rs` references). Cancellation/timeout now carried by `codeforge-protocol::CancellationToken`.

### Compatibility

- Breaking for external Rust consumers of the removed items and for workflows relying on out-of-workspace writes or self-authorized execution. Consumer-facing deltas and data-format notes: `docs/genesis/MIGRATION_NOTES.md`. CLI v1.1.1 subcommands/flags/JSON fields otherwise unchanged (additive only). Rust 1.90 MSRV retained.

## v2.0.0-rc.1 - 2026-12-13 (unpublished)

> **Withdrawn candidate.** This tag was cut from `genesis/g1-implementation` but its `release.yml` preflight failed the Linux clippy gate (dead `PathBuf` test import); Build/Publish were skipped, so no pre-release or assets were ever produced. Superseded by v2.0.0-rc.2.

> Release candidate from the Genesis architecture reset (cut from `genesis/g1-implementation`, not `main`). Not for production.

### Added

- New `codeforge-mcp` crate: a stdio JSON-RPC 2.0 MCP server exposing 12 tools (project/code intelligence, sourced diagnostics, change preview/apply, verification plan/run, evidence export) behind a unified success/error envelope with stable `CF_*` codes and honest capability limits.
- `verification_run` binds an optional `plan_hash` (`CF_VERIFY_PLAN_MISMATCH` on a swapped plan); verification checks now record structured `exit_code` and `reason` (`timeout`/`denied`/`unavailable`/`cancelled`).
- Reproducible offline acceptance harness `scripts/verify_mcp_agent_acceptance.py` (server-side G1 conditions; real-external-agent conditions remain BLOCKED).

### Changed

- Path boundary enforced (rejects absolute/`..`/final-component symlink escapes); permission engine unified in `codeforge-protocol` with **Write/Execute denied by default** and no self-authorization from untrusted repositories; transaction history integrity-hashed with atomic write + rename re-read; workspace exclusive lock; whole process-tree termination on timeout/cancel; verification no longer passes on a missing/skipped/unavailable required slot; `GO-PERFORMANCE-001` rewrites only exact `>= 0`; fleet evidence `latest()` orders by modification time.

### Removed

- Crates `codeforge-plugin` and `codeforge-scheduler`, the `core::ai` module, `protocol::TaskRecord`/`TaskStatus`, and orphan `engines/*/engine.toml` manifests (each verified zero in-repo `.rs` references). Cancellation/timeout now carried by `codeforge-protocol::CancellationToken`.

### Compatibility

- Breaking for external Rust consumers of the removed items and for workflows relying on out-of-workspace writes or self-authorized execution. Consumer-facing deltas and data-format notes: `docs/genesis/MIGRATION_NOTES.md`. CLI v1.1.1 subcommands/flags/JSON fields otherwise unchanged (additive only). Rust 1.90 MSRV retained.

## v1.1.1 - 2026-10-20

### Fixed

- Matched baseline entries created under an older rule-semantics version now enter human review instead of remaining silently accepted.
- Benchmark environment data now resolves Git revision and worktree state from the benchmark project root, and records a clean worktree explicitly.

## v1.1.0 - 2026-10-20

### Added

- Review responses include additive coverage metadata: selected scope and languages, indexed versus selected files, relevant engine availability, external-analysis intent, and explicit coverage limitations.
- The desktop review view shows the coverage strip before diagnostics so a small finding count is not mistaken for repository-wide assurance.
- Benchmark summaries now include P95 latency and record CodeForge/version, Git revision/worktree state, OS, architecture and local Rust tool versions when available.

### Fixed

- Baseline pruning now evaluates the current workspace, defaults to a dry run, removes only resolved entries, retains stale entries for review, requires `--complete-scan --apply`, and refuses writes on ambiguous matches or incomplete scan evidence.
- Rule lifecycle checks now compare an explicit rule semantics version instead of the CodeForge package version.
- Python `None` comparisons now use AST operands, avoiding string literals and chained-comparison rewrites.
- Java empty-catch detection now uses the catch body AST, catches whitespace-empty handlers and skips documented or nonempty handlers.

### Compatibility

- Old review reports without coverage deserialize with an explicit default; existing CLI and desktop consumers keep their previous fields.

## v1.0.0 - 2026-10-19

First stable release of the local, CLI-first analysis and change-verification
workflow. The release keeps optional context, impact and external-analysis paths
Experimental; it does not claim complete semantic resolution or CodeQL integration
certification.

### Added

- CLI `apply` with preview-first, uniquely matched fix selection, explicit approval for review-required fixes, syntax verification and persisted transactions.
- CLI `history` and `undo`, with hash checks that refuse recovery after later workspace edits.
- Standalone CLI archives for Windows x64 and Linux x64, with normalized asset names and SHA-256 checksums.
- Release preflight that verifies tag/version consistency, runs Rust format, Clippy and tests, and validates published asset names and bytes after upload.
- Declared Rust 1.90 MSRV check in CI, reflecting the locked Tree-sitter and Tauri dependency requirements.
- On-demand source context with exact positions, hashes and bounded output (Experimental).
- Heuristic code relations, change impact and related-test suggestions (Experimental).
- Bounded local SARIF finding/path import and optional user-supplied CodeQL CLI execution (Experimental).

### Changed

- Cargo workspace, desktop package, Tauri bundle and lockfile versions now identify the release as 1.0.0.
- Release publication uses the curated release note, a stable/prerelease tag-derived flag and exact normalized filenames.
- CLI transformation entry points share the core preview, verification, transaction and rollback semantics used by the desktop app.
- Current SARIF exports use standard camelCase fields while imports accept legacy CodeForge field names.
- Project documentation centers on analysis, context, transformation, verification and evidence; development history is archived without discarding it.

### Compatibility

- Baseline schema version remains 1; existing exact, structural and context-relocated fingerprints remain supported.
- Existing protocol JSON fields remain readable; new release behavior is additive at the CLI surface.
- SARIF 2.1.0 output remains the compatibility target; imported external evidence cannot authorize fixes.
- Experimental behavior and external-tool requirements remain opt-in.

### Performance

- Context and external analysis remain opt-in and outside default scan/review/Fleet execution.
- Recorded startup measurements show substantial environment variation; no default scan speedup is claimed.
- The earlier measured CLI size increase remains approximately 2.81%; no broader performance claim is made without comparable release measurements.

### Security

- Imported findings/path evidence cannot authorize fixes or replace build/test gates.
- CLI recovery refuses to overwrite files changed after application.
- External process timeout/output limits and SARIF input bounds are explicit; neither is described as an OS sandbox.

## v0.2.2 — 2026-10-13

Published prerelease strengthening Fleet automation and Rust review safety.

### Added

- Stable task identity, deterministic PR branches and task/evidence tracing.

### Changed

- PR retries inspect all PR states and refuse ambiguous lookup or unsafe branch reuse.
- Rust length-to-`is_empty()` proposals are medium-risk heuristic findings, excluded from automatic safe-fix application.

### Performance

- No new Rust dependencies or resident services; startup measurements do not establish a speedup.

### Security

- Fleet requires positive results for policy-required build/test checks and blocks explicit verification failures.
- Frontend source-map-js updated to 1.2.2.

## v0.2.1 - 2026-10-03

Precision and baseline maintenance release.

### Added

- Native `.codeforge/baseline.json` with reviewed dispositions and migration from Fleet baseline JSON.
- Stable exact, structural, and context-relocated finding fingerprints.
- Regression-only CI classification for new, known accepted, known false-positive, human-review, resolved, stale, and ambiguous findings.
- Separate execution status, finding status, source findings, tool gaps, verification failures, and configuration failures.
- `codeforge doctor` and `codeforge fleet doctor` with install hints and read-only toolchain snapshots.
- `tools.json` in evidence bundles.
- Source-context classification and native diagnostic provenance.
- Native machine-readable parsers for Clippy, Ruff, Dart analyze, and PSScriptAnalyzer.
- Precision regression fixtures and baseline lifecycle tests.

### Fixed

- TOML validation now respects real TOML table scope and no longer reports valid repeated keys across tables.
- Rust test and fixture findings are downgraded without blanket suppression.
- Unsafe Rust findings distinguish documented safety boundaries from unjustified unsafe blocks.

## v0.2.0 - 2026-10-02

Verification-driven repository fleet refactoring preview.

### Added

- `codeforge fleet` orchestration with `audit`, `format`, `review`, `refactor`, `optimize`, `verify`, and `report`.
- Stable `fleet.toml` configuration for repository selection, policy, protected paths, and branch naming.
- `codeforge-fleet` crate for discovery, project detection, independent repository transactions, partial-success scheduling, and evidence generation.
- Dart / Flutter and PowerShell adapters, plus Markdown, JSON, YAML, TOML, HTML, and CSS structural review.
- Unified local tool adapter descriptions for rustfmt, clippy, Ruff, Biome, Prettier, ESLint, Oxlint, clang-format, clang-tidy, gofmt, gofumpt, Staticcheck, google-java-format, Spotless, Dart, Flutter, PSScriptAnalyzer, and markdownlint.
- Transformation classes and risk policy: style-only, safe AST fix, dead code, complexity, API refactor, performance candidate, architecture change, and dependency update.
- Evidence bundles with Markdown, JSON, SARIF, patch, before/after snapshots, verification dimensions, and benchmark metadata.
- Read-only `codeforge ci` mode and a GitHub Actions example.
- Fleet dashboard in the Tauri desktop workbench.

### Safety

- Preview-first fleet transformations with explicit `--apply` or `--open-pr`.
- One repository per transaction and per pull request.
- Clean-tree apply policy, protected path checks, generated-code exclusion, diff budgets, and rollback evidence.
- No telemetry, source upload, LLM dependency, dependency upgrade, or fake quality score.

## v0.1.0 - 2026-10-01

Initial usable preview release.

### Added

- Rust workspace shared by CLI and Tauri desktop app.
- Workspace indexing, language detection, Git changed-file filtering.
- Built-in Tree-sitter adapters for Python, Rust, C, JavaScript, TypeScript, Java, and Go.
- Unified diagnostics, fixes, transformations, verification, benchmark, task, engine, and plugin contracts.
- Preview-first transactional edits with persistent Apply/Undo history.
- Sandbox optimization flow with verification and measured comparisons.
- SARIF 2.1.0 export and import model.
- Structured external process execution with timeout and output limits.
- Windows and Linux CI/release workflow configuration.
