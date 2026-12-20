# serde_with 3.25.0 and R-22

Tauri utilities enable the default serde_with features (macros and std,
including alloc). Cargo also resolves the optional Chrono dependency into the
lockfile via three weak feature forwards, even when no build uses it.

The [registry archive](https://static.crates.io/crates/serde_with/serde_with-3.25.0.crate)
has SHA-256 `56cb1ca7c93ae63d6439b5250f6b6b040f7e121f32e5dd2f5d523dd4149b3204`,
as recorded by the pre-patch workspace lock. All distributed files are retained
byte for byte including the Rust sources, tests, original manifest, both licenses
and VCS metadata, except the standalone development lock and three lines of the
normalized Cargo.toml. The only removed lines forward alloc, clock and std to
`chrono_0_4?`. This patch supports our locked graph only. Enabling upstream
Chrono adapters would change their feature behavior and must fail CI.

Run `python scripts/verify_serde_with.py` to verify the entire tree against the
archive, with optional `--archive PATH` for an offline copy. In a fresh location
without the vendor directory, `--materialize` reconstructs the vendored tree.
The security job checks the lockfile, full metadata and feature graph. Review
upstream advisories separately because the patched package is a local path and
registry tools can miss it. Restore the registry source when upstream resolves
without Chrono. Re-run all targets, desktop builds, frozen timestamp oracles,
historical byte checks and security jobs on any update.
