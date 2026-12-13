# Engine extensions and adapters

CodeForge ships shared contracts, native Tree-sitter grammars and built-in tool
adapters discovered from the local `PATH`. It does **not** install arbitrary
third-party plugins and does not expose a worker SDK: adding a language or tool
means extending `codeforge-engines`, not dropping a manifest into a directory.
A declared tool name is only metadata surfaced by `project_inspect`; it
authorizes nothing by itself. Execution is gated by application policy, not by
any manifest, and there is no manifest permission model to configure.

## How adapters work

An adapter reuses a native parser or an explicitly configured local executable.
`codeforge-engines` registers each adapter, discovers its executable, builds a
structured argument-vector command (never a shell), runs it through the bounded
process runner, and converts validated output into protocol diagnostics and
verification results. The application policy layer — not the adapter — decides
whether a command may execute and within which workspace boundary. See
[Engines](ENGINES.md) and [Tool adapters](tool-adapters.md).

## Adding an adapter

1. Reuse a native parser or an explicitly configured local executable.
2. Add discovery and implementation through `codeforge-engines`.
3. Build structured executable/argument commands through the existing runner.
4. Validate untrusted output and convert it into protocol diagnostics/evidence.
5. Produce previews through existing transformation/transaction boundaries.
6. Test unavailable tools, timeout, malformed output and path handling.
7. Document tool installation, license and what its results do not establish.

Do not promote a tool finding to successful build/test/equivalence evidence.
Keep heavy runtimes external and opt-in. Do not require a service, network or a
shared LCE crate. See [Engines](ENGINES.md), [Security](SECURITY.md) and
[Development](DEVELOPMENT.md).
