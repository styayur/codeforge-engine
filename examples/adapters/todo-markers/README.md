# Standalone diagnostics adapter v1

This Rust 1.90 example has its own workspace and lockfile. It uses stdio and the standard library. See the [v1 schema](../../../crates/codeforge-protocol/adapter-v1.schema.json) and [host API](../../../docs/genesis/PUBLIC_API.md). In a Linux shell with the candidate CLI on PATH, run from this directory.

```sh
cargo build --locked --offline
plugin="$(pwd)/target/debug/todo-markers"
sample="$(mktemp -d)"
catalog="$(mktemp -d)"
printf '// TODO replace fixture\n' > "$sample/example.rs"
codeforge adapter register --catalog "$catalog" --workspace "$sample" --manifest "$PWD/adapter.json"
codeforge adapter discover --catalog "$catalog"
codeforge adapter describe --catalog "$catalog" todo-markers
codeforge adapter probe --catalog "$catalog" todo-markers --grant-executable "$plugin"
codeforge adapter diagnose --catalog "$catalog" todo-markers --grant-executable "$plugin" \
  --workspace "$sample" --grant-source-workspace "$sample" --file example.rs
```

On Windows use absolute paths and `target\debug\todo-markers.exe`. Keep the executable and catalog outside the source workspace. Registration publishes metadata. Discovery reads it. There is no persistent enable switch or stored grant. Probe authorizes one handshake. Diagnose separately authorizes the executable and the source root for one invocation. Repository policy can veto access. To revoke, stop the running invocation and withhold future grants. Removing a catalog entry alone cannot terminate a running process.

The v1 handshake checks ID, protocol version and diagnostics capability before sending one UTF-8 file up to 64 KiB. Ranges use UTF-8 bytes. The example limits output to 32 markers. An incompatible wire change needs a new version and separate compatibility tests. Unknown versions fail closed. Run `cargo test -p ergondesu-cli --test cli_adapter_example` from the host checkout for the real host contract.

Only authorize reviewed binaries and trusted installation directories. External processes run as the caller and can access other resources. Timeouts and process cleanup provide no security sandbox.
