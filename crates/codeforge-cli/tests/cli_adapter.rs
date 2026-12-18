use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn adapter(root: &Path, subcommand: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeforge"));
    command
        .current_dir(root)
        .args(["adapter", subcommand, "--root"])
        .arg(root);
    command
}

fn manifest(root: &Path, executable: &Path) -> Value {
    let metadata = json!({
        "manifest_version": 1,
        "id": "fixture",
        "name": "Standalone diagnostics adapter",
        "capabilities": ["diagnostics"],
        "executable": executable,
    });
    fs::write(root.join("adapter.json"), metadata.to_string()).unwrap();
    metadata
}

fn json_output(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn refused(output: Output, message: &str) {
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "{output:?}"
    );
}

#[test]
fn discovery_reads_only_declared_metadata_and_refuses_ambiguity() {
    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("sample");
    fs::create_dir(&entry).unwrap();
    let metadata = manifest(&entry, Path::new("does-not-exist.exe"));
    assert_eq!(
        json_output(adapter(root.path(), "discover").output().unwrap()),
        json!([metadata])
    );
    assert_eq!(
        json_output(
            adapter(root.path(), "describe")
                .arg("fixture")
                .output()
                .unwrap()
        ),
        metadata
    );
    manifest(root.path(), Path::new("another.exe"));
    refused(
        adapter(root.path(), "discover").output().unwrap(),
        "duplicate adapter ID",
    );
    fs::write(root.path().join("adapter.json"), vec![b' '; 16 * 1024 + 1]).unwrap();
    refused(
        adapter(root.path(), "discover").output().unwrap(),
        "manifest exceeds byte limit",
    );
}

#[cfg(windows)]
#[test]
fn explicit_windows_probe_runs_only_the_granted_standalone_process() {
    use std::time::{Duration, Instant};

    let install = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let executable = install.path().join("fixture.exe");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let fixture_source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/diagnostic_adapter.rs");
    let build = Command::new(rustc)
        .arg("--edition=2024")
        .arg(fixture_source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    let started = install.path().join("adapter-started");
    let ungranted = install.path().join("wrong_id.exe");
    fs::copy(&executable, &ungranted).unwrap();
    let metadata = manifest(root.path(), &ungranted);

    assert_eq!(
        json_output(adapter(root.path(), "discover").output().unwrap()),
        json!([metadata])
    );
    assert_eq!(
        json_output(
            adapter(root.path(), "describe")
                .arg("fixture")
                .output()
                .unwrap()
        ),
        metadata
    );
    refused(
        adapter(root.path(), "probe")
            .arg("fixture")
            .output()
            .unwrap(),
        "--grant-executable",
    );
    refused(
        adapter(root.path(), "probe")
            .args(["fixture", "--grant-executable", "wrong_id.exe"])
            .output()
            .unwrap(),
        "must name an absolute local .exe",
    );
    assert!(!started.exists());
    assert!(!root.path().join("adapter-started").exists());

    let probe = |program: &Path| {
        adapter(root.path(), "probe")
            .args(["fixture", "--grant-executable"])
            .arg(program)
            .env("CODEFORGE_FIXTURE_SECRET", "not sent")
            .output()
            .unwrap()
    };
    assert_eq!(
        json_output(probe(&executable)),
        json!({
            "type": "hello_ack", "adapter_id": "fixture", "version": 1, "capabilities": ["diagnostics"],
        })
    );
    assert_eq!(fs::read_to_string(&started).unwrap(), "fixture");
    assert!(!root.path().join("adapter-started").exists());
    for (mode, message) in [
        ("wrong_id", "adapter ID mismatch"),
        ("wrong_version", "adapter protocol version mismatch"),
        (
            "wrong_capability",
            "must declare exactly the diagnostics capability",
        ),
        ("overflow", "adapter response exceeds byte limit"),
        ("extra", "exactly one LF-terminated JSON line"),
        ("failed_exit", "adapter exited unsuccessfully"),
        ("held_stdout", "adapter handshake timed out"),
        ("stall", "adapter handshake timed out"),
    ] {
        let variant = install.path().join(format!("{mode}.exe"));
        fs::copy(&executable, &variant).unwrap();
        let start = Instant::now();
        refused(probe(&variant), message);
        assert_eq!(fs::read_to_string(&started).unwrap(), mode);
        if mode == "held_stdout" {
            assert!(install.path().join("adapter-descendant").exists());
            assert!(start.elapsed() < Duration::from_secs(5));
        }
        if mode == "stall" {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(3400).saturating_sub(start.elapsed()));
            assert!(!install.path().join("adapter-late").exists());
        }
    }
}
