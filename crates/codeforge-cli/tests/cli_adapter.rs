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
fn build_fixture(executable: &Path) {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let fixture_source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/diagnostic_adapter.rs");
    let build = Command::new(rustc)
        .arg("--edition=2024")
        .arg(fixture_source)
        .arg("-o")
        .arg(executable)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
}

#[cfg(windows)]
#[test]
fn explicit_windows_probe_runs_only_the_granted_standalone_process() {
    use std::time::{Duration, Instant};

    let install = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let executable = install.path().join("fixture.exe");
    build_fixture(&executable);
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

#[cfg(windows)]
#[test]
fn windows_diagnose_grants_negotiate_and_publish_only_complete_diagnostics() {
    use std::time::{Duration, Instant};

    let install = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let program = install.path().join("diag_ok.exe");
    build_fixture(&program);
    manifest(root.path(), &install.path().join("diag_id.exe"));
    let started = install.path().join("adapter-started");
    let disclosed = install.path().join("adapter-received-source");
    let source = workspace.join("sample.txt");
    fs::write(&source, "é \n").unwrap();
    fs::write(root.path().join("outside.txt"), "outside workspace").unwrap();

    let base = |file: &Path| {
        let mut command = adapter(root.path(), "diagnose");
        command
            .args(["fixture", "--workspace"])
            .arg(&workspace)
            .arg("--file")
            .arg(file)
            .env("CODEFORGE_FIXTURE_SECRET", "not sent");
        command
    };
    let run = |program: &Path, grant: &Path, file: &Path| {
        base(file)
            .arg("--grant-executable")
            .arg(program)
            .arg("--grant-source-workspace")
            .arg(grant)
            .output()
            .unwrap()
    };
    let relative = Path::new("sample.txt");
    refused(
        base(relative)
            .arg("--grant-executable")
            .arg(&program)
            .output()
            .unwrap(),
        "--grant-source-workspace",
    );
    refused(
        base(relative)
            .arg("--grant-source-workspace")
            .arg(&workspace)
            .output()
            .unwrap(),
        "--grant-executable",
    );
    refused(
        run(Path::new("diag_ok.exe"), &workspace, relative),
        "absolute local .exe",
    );
    refused(run(&program, root.path(), relative), "exact workspace");
    let installed_inside = workspace.join("diag_ok.exe");
    fs::copy(&program, &installed_inside).unwrap();
    refused(
        run(&installed_inside, &workspace, relative),
        "installed outside the source workspace",
    );
    assert!(!workspace.join("adapter-started").exists());
    for file in [
        Path::new("../outside.txt"),
        Path::new("sample.txt:stream"),
        Path::new("NUL.txt"),
        &source,
    ] {
        refused(run(&program, &workspace, file), "normal relative file path");
    }
    fs::create_dir(workspace.join("directory")).unwrap();
    refused(
        run(&program, &workspace, Path::new("directory")),
        "regular file",
    );
    fs::write(&source, [0xff]).unwrap();
    refused(run(&program, &workspace, relative), "must be UTF-8");
    fs::write(&source, vec![b'x'; 65537]).unwrap();
    refused(run(&program, &workspace, relative), "byte limit");
    fs::write(&source, "é \n").unwrap();

    let policy_dir = workspace.join(".codeforge");
    fs::create_dir(&policy_dir).unwrap();
    let policy = policy_dir.join("policy.toml");
    for level in ["read", "analyze", "execute"] {
        fs::write(&policy, format!("[permissions]\n{level} = false\n")).unwrap();
        refused(
            run(&program, &workspace, relative),
            "denied for this workspace by repository policy",
        );
    }
    fs::write(&policy, "allowed_programs = ['another.exe']\n").unwrap();
    refused(
        run(&program, &workspace, relative),
        "excluded by the repository allow-list",
    );
    fs::remove_file(&policy).unwrap();
    assert!(!started.exists());
    assert!(!disclosed.exists());

    for (mode, message) in [
        ("id", "adapter ID mismatch"),
        ("version", "adapter protocol version mismatch"),
        (
            "capability",
            "must declare exactly the diagnostics capability",
        ),
    ] {
        let variant = install.path().join(format!("diag_{mode}.exe"));
        fs::copy(&program, &variant).unwrap();
        refused(run(&variant, &workspace, relative), message);
        assert_eq!(
            fs::read_to_string(&started).unwrap(),
            format!("diag_{mode}")
        );
        assert!(!disclosed.exists());
    }
    let result = json_output(run(&program, &workspace, relative));
    let request_id = result["request_id"].as_str().unwrap();
    assert_eq!(request_id.len(), 32);
    assert_eq!(
        result,
        json!({
            "type": "diagnostics", "request_id": request_id, "diagnostics": [{
                "id": "trailing-space", "severity": "info", "message": "Trailing space",
                "file_id": "source", "start_byte": 2, "end_byte": 3,
            }],
        })
    );
    assert!(disclosed.exists());
    assert!(!root.path().join("adapter-started").exists());
    assert_eq!(fs::read_to_string(&source).unwrap(), "é \n");

    for (mode, message) in [
        ("file", "adapter diagnostic file ID mismatch"),
        ("request", "adapter request ID mismatch"),
        ("severity", "invalid adapter diagnostic response"),
        ("duplicate", "duplicate adapter diagnostic ID"),
        ("bounds", "invalid adapter diagnostic UTF-8 byte range"),
        ("boundary", "invalid adapter diagnostic UTF-8 byte range"),
        ("overflow", "adapter response exceeds byte limit"),
        ("extra", "unexpected adapter stdout after result"),
        ("missing_lf", "LF-terminated JSON line"),
        ("failed_exit", "adapter exited unsuccessfully"),
        ("tool_error", "adapter tool error: unsupported_source"),
        ("stall", "adapter diagnosis timed out"),
    ] {
        fs::remove_file(&disclosed).unwrap();
        let variant = install.path().join(format!("diag_{mode}.exe"));
        fs::copy(&program, &variant).unwrap();
        let start = Instant::now();
        refused(run(&variant, &workspace, relative), message);
        assert!(disclosed.exists());
        if mode == "stall" {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(3400).saturating_sub(start.elapsed()));
            assert!(!install.path().join("adapter-late").exists());
        }
    }
}
