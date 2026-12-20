# Changelog

## v2.0.0 — Genesis

- Introduce Ergondesu CLI, MCP and SDK names with transitional binaries and host grants.
- Add opt-in language-server definitions and references for Rust and TypeScript.
- Enforce write authorization for engine edits, stage transactions and retain undo records.
- See the [migration and recovery guide](docs/genesis/INTEGRATION.md) before upgrading.

- Continue changes across MCP calls with explicit, server-issued operation IDs. Bind each verification receipt to its actual source state and preserve prior runs.
- Drop the optional Chrono resolution through a pinned, independently checked serde_with patch.

- Support MCP 2026-07-28 discovery and per-request metadata alongside legacy stdio. Keep read-only defaults. Add explicit evidence retention status and authorized cleanup.
- Apply credential filtering to outbound reports, CLI, desktop and MCP views. Reacquire verification plans after restart. Treat displayed diffs as previews only.
- Exercise adapter v1 on Windows and Linux with separate program and source grants. Close workspaces and discard stale previews. Preserve native Windows paths for I/O.
- Add draft read-back, payload inventory and provenance verification to the release workflow. [Integration notes and limits](docs/genesis/INTEGRATION.md) describe upgrade procedures and remaining platform limits.

## v2.0.0-rc.5 - Prerelease

> Not a stable release or completion of Genesis. See the [rc.5 release notes](docs/releases/v2.0.0-rc.5.md) for the Timestamp migration and verification scope.

### Added and clarified

- Plan separate `codeforge-mcp.exe` / `codeforge-mcp` archives for Windows/Linux; **published rc.4 assets contain no MCP binary**. The 12-tool stdio server is **legacy-only at `2024-11-05`**: `initialize` → `notifications/initialized` → `tools/list` → `tools/call`. Legacy clients connect directly; dual-era clients can fall back after `server/discover` returns `-32601`; modern-only `2026-07-28` clients without fallback cannot connect. `cacheScope` is corrected from invalid `session` to `public`, not a claim of modern protocol support.
- Read-only `mcpServers` configuration and host-grant guidance are in the draft. Write/Execute require host `CODEFORGE_ALLOW_*`, explicit `CODEFORGE_GRANT_WORKSPACES` and program allowlists; repository content cannot self-elevate. Publish is separate from Execute. Static tool annotations are not authorization.
- Syntax-level dependency analysis distinguishes imports from manifest dependencies and reports ambiguity/coverage/limits. Evidence export uses server-ledger correlation and shared `_meta.request_id`, reports missing links and separates integrity/provenance/signature. The server-side success-flow script covers a success chain and seven rejection/recovery/cancellation paths; it is a repository harness, not an asset or autonomous Agent evidence.

### Changed and fixed

- Cumulative PB-06/PB-07 fixes reject Windows reserved device names; centralize checked paths; bind evidence artifact names, fleet evidence IDs and roots before access; and require authorized execution roots. The eight-item public Rust API/dependency migration record in the draft distinguishes surviving bound-path changes from later main restorations: `PreparedFile.path`, raw helpers and existing error-enum variants are not falsely reported as removed. Main-restored TaskRecord, plugin, scheduler and AI interfaces remain.
- Host program spelling recognizes variants of one executable without equating bare names with absolute paths. Source repository policy now narrows sandbox execution; repository tool-name entries no longer falsely reject resolved paths. Fleet verifies the actual post-format sandbox and refuses drift. Git spawns suppress repository-controlled monitors/hooks/local drivers and ambient VCS redirection; unknown driver sets cause refusal, while host-defined drivers remain a residual boundary.
- Fleet `gh pr list/create` requires Publish: Execute-only hosts are refused **before stage/commit/push**. Direct git branch/stage/commit requires Write; push requires Publish and bound authorization. Real remote acceptance is pending.
- `change_apply.require_verification` only supports syntax: other slots return `CF_VERIFY_UNAVAILABLE`; apply always verifies syntax, even with omitted/empty input. `allow_review_required` was never consumed and is removed from advertisement; risk advice is not an approval gate. `evidence_export.readOnlyHint=false` reflects path writes, which still require Write; inline mode remains read-only without elevating permissions.
- CLI verify/apply and external review/refactor (`--external`), optimize and benchmark support in-flight cancellation with **exit 7**, distinct from verification failure (2). In-process non-external analysis cannot be cancelled in flight. New engine cancellation variants preserve existing public methods; CLI wiring does not change MCP contracts.
- Transaction errors add `CF_STALE_PREVIEW` (conflict/non-retryable), `CF_UNDO_CONFLICT` and `CF_TRANSACTION_NOT_FOUND`; contention becomes `CF_WORKSPACE_BUSY` (conflict/**retryable true**) and five invalid-input cases become `CF_INVALID_INPUT`. Existing `CF_CHANGE_STALE_PREVIEW` means an unknown/expired preview ID, not changed workspace content. Clients should branch on code/kind/retryable; `details` remains unfilled, and MCP has no undo tool.
- **Breaking Rust time API migration:** 12 public time fields and the fleet constructor parameter now use `codeforge_protocol::Timestamp`. Use `Timestamp::now()` / `.parse::<Timestamp>()`; retain `parse_from_rfc3339` for strict legacy imports. No full Chrono API compatibility is promised. Existing JSON/CLI/storage bytes and the independent fixed history SHA remain unchanged; digest-free history stays unverified without upgrade or rewrite.

### Security

- `serde_json 1.0.154 → 1.0.157` fixes **RUSTSEC-2026-0649/0650/0659**; **published rc.4 assets still contain 1.0.154 and these advisories**. Integrated main fixes include `dompurify 3.5.1`, the Monaco editor filter patch and SHA-pinned actions across four workflows.
- CI runs cargo deny/audit; branch-head Security is distinct from PR merge-ref Security. Members declare `publish = false`; serde-family/pin-project-lite dependencies use unyanked versions without relaxing gates. Normal/build graphs have no Chrono, but protocol's dev oracle and lockfile retain `0.4.46`: **R-22 remains Open**, with the original ignore expiry **2027-06-30** unchanged.

### Evidence and pending delivery

- Accepted Timestamp code source is `1e497f6033b35a1931081b207bbc552be6104eba`; actual PR merge checkout `191e5fc8667db0630e8ae35fc2bbf35f38bfa16c` has the same tree. CI `50233055325`: Windows **323/0/3**, Ubuntu **320/0/3**, each 29 test binaries; Rust 1.90 check and targeted runtime **23/0/0** are separate. Unpacked Windows/Linux source archives passed programmatic harnesses **42/91/43** each. Branch-head Security `50233082827` checked the source; PR Security `50233055331` and GLib `50233055369` checked the merge. These are **not tests of the rc.5 metadata-revised source**; documentation HEAD `8fb1d7c` has separate automatically triggered checks.
- A real Codex 0.174.0 new-source session completed five read-only tools, parameter-denial recovery, Write denial and host `turn/interrupt` followed by a successful new turn on the same connection. The Agent did not receive the original interrupted verification result; the cancellation envelope is wire evidence only. Not physical-keyboard interruption, eight independent real scenarios or a real-project build/test.
- A further genuine Codex session at the same Timestamp source passed **15** predicates for an authorized synthetic Rust repair: unchanged test failed with Cargo exit101, preview did not write, apply changed one character, declared build/tests and independent Cargo test then passed. Tests/configuration/Cargo.toml stayed unchanged; manifest hashes were independently checked, with host-injected correlation, signature absent and first content integrity unverified. This is one Windows fixture, not rc.5 or eight real scenarios.
- Non-publishing run `50244999549` at `07dec52` built seven payloads and verified both packaged MCP servers programmatically. The downloaded Windows MCP separately passed the eight ROADMAP G1 conditions and an isolated Cargo repair with Codex 0.174.0. Tag run `50292938382` published seven payloads plus `checksums.txt`; all eight independently downloaded files were verified. The rehearsal does not attest to the public asset bytes. Windows prerelease uses **NSIS, not MSI**. Signing, desktop runtime interaction and real dual-server contention remain unverified.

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
