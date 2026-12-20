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

fn catalog_command(workspace: &Path, catalog: &Path, subcommand: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeforge"));
    command
        .current_dir(workspace)
        .args(["adapter", subcommand, "--catalog"])
        .arg(catalog);
    command
}

fn registration(workspace: &Path, catalog: &Path, input: &Path) -> Command {
    let mut command = catalog_command(workspace, catalog, "register");
    command
        .arg("--workspace")
        .arg(workspace)
        .arg("--manifest")
        .arg(input);
    command
}

#[test]
fn registration_persists_metadata_only_and_never_replaces_an_id() {
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let input = workspace.path().join("adapter.json");
    let metadata = manifest(workspace.path(), Path::new("does-not-exist.exe"));
    let register = || registration(workspace.path(), catalog.path(), &input);
    let query = |action| catalog_command(workspace.path(), catalog.path(), action);
    let persisted = catalog.path().join("registered-fixture.json");

    refused(
        adapter(workspace.path(), "discover")
            .arg("--catalog")
            .arg(catalog.path())
            .output()
            .unwrap(),
        "cannot be used with",
    );
    assert_eq!(json_output(register().output().unwrap()), metadata);
    let bytes = fs::read(&persisted).unwrap();
    let mut replacement = metadata.clone();
    replacement["id"] = json!("Fixture");
    replacement["name"] = json!("Replacement");
    fs::write(&input, replacement.to_string()).unwrap();
    refused(register().output().unwrap(), "registration already exists");
    fs::remove_file(&input).unwrap();
    assert_eq!(fs::read(&persisted).unwrap(), bytes);
    assert_eq!(fs::read_dir(catalog.path()).unwrap().count(), 1);
    assert_eq!(
        json_output(query("discover").output().unwrap()),
        json!([metadata])
    );
    assert_eq!(
        json_output(query("describe").arg("fixture").output().unwrap()),
        metadata
    );
    assert_eq!(
        json_output(adapter(catalog.path(), "discover").output().unwrap()),
        json!([])
    );
    refused(
        Command::new(env!("CARGO_BIN_EXE_codeforge"))
            .current_dir(workspace.path())
            .args(["adapter", "discover"])
            .output()
            .unwrap(),
        "required arguments",
    );
}

#[test]
fn registration_refuses_invalid_linked_or_in_workspace_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let input = workspace.path().join("adapter.json");
    let metadata = manifest(workspace.path(), Path::new("never-run.exe"));
    let register = || registration(workspace.path(), catalog.path(), &input);
    let missing = catalog.path().join("missing");
    refused(
        registration(workspace.path(), &missing, &input)
            .output()
            .unwrap(),
        "cannot use adapter catalog",
    );
    assert!(!missing.exists());
    refused(
        registration(workspace.path(), workspace.path(), &input)
            .output()
            .unwrap(),
        "outside the analyzed workspace",
    );
    let inside = workspace.path().join("nested");
    fs::create_dir(&inside).unwrap();
    refused(
        registration(workspace.path(), &inside, &input)
            .output()
            .unwrap(),
        "outside the analyzed workspace",
    );
    let alias = workspace.path().join("hardlink.json");
    fs::hard_link(&input, &alias).unwrap();
    refused(register().output().unwrap(), "unlinked regular file");
    fs::remove_file(alias).unwrap();
    #[cfg(unix)]
    {
        let linked_input = workspace.path().join("linked.json");
        std::os::unix::fs::symlink(&input, &linked_input).unwrap();
        refused(
            registration(workspace.path(), catalog.path(), &linked_input)
                .output()
                .unwrap(),
            "unlinked directories",
        );
        let linked_catalog = workspace.path().join("linked-catalog");
        std::os::unix::fs::symlink(catalog.path(), &linked_catalog).unwrap();
        refused(
            registration(workspace.path(), &linked_catalog, &input)
                .output()
                .unwrap(),
            "unlinked directories",
        );
    }
    for (field, value, message) in [
        ("id", json!("../escape"), "invalid adapter ID"),
        (
            "manifest_version",
            json!(2),
            "unsupported adapter manifest version",
        ),
        (
            "grant_executable",
            json!("never-run.exe"),
            "invalid adapter manifest JSON",
        ),
    ] {
        let mut bad = metadata.clone();
        bad[field] = value;
        fs::write(&input, bad.to_string()).unwrap();
        refused(register().output().unwrap(), message);
    }
    fs::write(&input, vec![b' '; 16 * 1024 + 1]).unwrap();
    refused(register().output().unwrap(), "manifest exceeds byte limit");
    assert_eq!(fs::read_dir(catalog.path()).unwrap().count(), 0);

    fs::write(&input, metadata.to_string()).unwrap();
    let occupied = catalog.path().join("registered-fixture.json");
    fs::hard_link(&input, &occupied).unwrap();
    refused(
        catalog_command(workspace.path(), catalog.path(), "discover")
            .output()
            .unwrap(),
        "unlinked regular file",
    );
    fs::remove_file(&occupied).unwrap();
    fs::create_dir(&occupied).unwrap();
    refused(register().output().unwrap(), "registration already exists");
    assert!(occupied.is_dir());
    fs::remove_dir(&occupied).unwrap();
    fs::write(
        catalog.path().join("registered-other.json"),
        metadata.to_string(),
    )
    .unwrap();
    refused(
        catalog_command(workspace.path(), catalog.path(), "discover")
            .output()
            .unwrap(),
        "filename does not match its ID",
    );
}

#[test]
fn concurrent_registrations_have_one_winner_even_with_different_case() {
    use std::process::Stdio;

    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let a = manifest(workspace.path(), Path::new("first.exe"));
    let mut b = a.clone();
    b["id"] = json!("FIXTURE");
    b["executable"] = json!("second.exe");
    let second = workspace.path().join("second.json");
    fs::write(&second, b.to_string()).unwrap();
    let spawn = |input: &Path| {
        registration(workspace.path(), catalog.path(), input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn(&workspace.path().join("adapter.json"));
    let second = spawn(&second);
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    let winner = if first.status.success() {
        assert_eq!(json_output(first), a);
        refused(second, "registration already exists");
        a
    } else {
        refused(first, "registration already exists");
        assert_eq!(json_output(second), b);
        b
    };
    assert_eq!(fs::read_dir(catalog.path()).unwrap().count(), 1);
    assert_eq!(
        json_output(
            catalog_command(workspace.path(), catalog.path(), "discover")
                .output()
                .unwrap()
        ),
        json!([winner]),
    );
}

fn staging_entries(catalog: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(catalog)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".adapter-") && name.ends_with(".tmp"))
        .collect();
    names.sort();
    names
}

#[test]
fn registration_publish_window_makes_discovery_refuse_then_recover() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let input = workspace.path().join("adapter.json");
    let metadata = manifest(workspace.path(), Path::new("does-not-exist.exe"));
    let published = catalog.path().join("registered-fixture.json");
    let gate = catalog.path().join("release");
    let paused = catalog.path().join("release.paused");

    let child = registration(workspace.path(), catalog.path(), &input)
        .env("CODEFORGE_ADAPTER_TEST_PAUSE_AFTER_HARDLINK", &gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    struct Reap(Option<std::process::Child>);
    impl Drop for Reap {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let mut guard = Reap(Some(child));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !paused.exists() {
        assert!(
            Instant::now() < deadline,
            "registration never reached its pause point"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The entry is complete (one link to the fully written staging) but still
    // momentarily has two links. A reader must refuse it, not report success.
    assert_eq!(
        fs::read(&published).unwrap(),
        metadata.to_string().as_bytes()
    );
    refused(
        catalog_command(workspace.path(), catalog.path(), "discover")
            .output()
            .unwrap(),
        "unlinked regular file",
    );
    fs::write(&gate, b"go").unwrap();
    let output = guard.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(json_output(output), metadata);
    assert_eq!(
        json_output(
            catalog_command(workspace.path(), catalog.path(), "discover")
                .output()
                .unwrap()
        ),
        json!([metadata])
    );
    assert!(staging_entries(catalog.path()).is_empty());
}

#[test]
fn registration_cleanup_failure_keeps_entry_and_recovers_with_verified_ownership() {
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let write_manifest = |path: &Path, id: &str, name: &str| -> Value {
        let metadata = json!({
            "manifest_version": 1,
            "id": id,
            "name": name,
            "capabilities": ["diagnostics"],
            "executable": "never-run.exe",
        });
        fs::write(path, metadata.to_string()).unwrap();
        metadata
    };
    let one = workspace.path().join("one.json");
    let two = workspace.path().join("two.json");
    let adapter_one = write_manifest(&one, "one", "Adapter one");
    let adapter_two = write_manifest(&two, "two", "Adapter two");

    let failure = registration(workspace.path(), catalog.path(), &one)
        .env("CODEFORGE_ADAPTER_TEST_FAIL_STAGING_CLEANUP", "1")
        .output()
        .unwrap();
    let failure_stderr = String::from_utf8_lossy(&failure.stderr).into_owned();
    refused(failure, "published, but staging cleanup failed");
    assert!(!failure_stderr.contains("cannot publish adapter registration"));
    assert_eq!(
        fs::read(catalog.path().join("registered-one.json")).unwrap(),
        adapter_one.to_string().as_bytes()
    );
    assert_eq!(staging_entries(catalog.path()).len(), 1);

    // The next registration proves its ownership first: only the staging name
    // that is the same inode as an already published, same-ID entry is removed.
    assert_eq!(
        json_output(
            registration(workspace.path(), catalog.path(), &two)
                .output()
                .unwrap()
        ),
        adapter_two
    );
    assert!(staging_entries(catalog.path()).is_empty());
    assert_eq!(
        fs::read(catalog.path().join("registered-one.json")).unwrap(),
        adapter_one.to_string().as_bytes()
    );
    assert_eq!(
        fs::read(catalog.path().join("registered-two.json")).unwrap(),
        adapter_two.to_string().as_bytes()
    );
    assert_eq!(
        json_output(
            catalog_command(workspace.path(), catalog.path(), "discover")
                .output()
                .unwrap()
        ),
        json!([adapter_one, adapter_two])
    );
}

#[test]
fn registration_recovery_leaves_unattributable_and_live_staging_untouched() {
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let ghost = json!({
        "manifest_version": 1,
        "id": "ghost",
        "name": "Ghost",
        "capabilities": ["diagnostics"],
        "executable": "never-run.exe",
    });
    let alive = json!({
        "manifest_version": 1,
        "id": "alive",
        "name": "Alive",
        "capabilities": ["diagnostics"],
        "executable": "never-run.exe",
    });
    let dead = catalog
        .path()
        .join(format!(".adapter-ghost-{}.tmp", 999999999u32));
    let live = catalog
        .path()
        .join(format!(".adapter-alive-{}.tmp", std::process::id()));
    fs::write(&dead, ghost.to_string()).unwrap();
    fs::write(&live, alive.to_string()).unwrap();
    // A live publisher may already have linked a second manifest while
    // another process starts registration. The active staging must survive.
    let linked = catalog
        .path()
        .join(format!(".adapter-busy-{}.tmp", std::process::id()));
    let mut busy = alive.clone();
    busy["id"] = json!("busy");
    fs::write(&linked, busy.to_string()).unwrap();
    fs::hard_link(&linked, catalog.path().join("registered-busy.json")).unwrap();

    let input = workspace.path().join("two.json");
    let metadata = json!({
        "manifest_version": 1,
        "id": "two",
        "name": "Adapter two",
        "capabilities": ["diagnostics"],
        "executable": "never-run.exe",
    });
    fs::write(&input, metadata.to_string()).unwrap();
    assert_eq!(
        json_output(
            registration(workspace.path(), catalog.path(), &input)
                .output()
                .unwrap()
        ),
        metadata
    );

    // No registered entry matches the ghost staging, and the live staging's
    // owner is still running: neither may be reclaimed by filename alone.
    assert!(dead.exists());
    assert!(live.exists());
    assert!(linked.exists());
    fs::remove_file(catalog.path().join("registered-busy.json")).unwrap();
    fs::remove_file(linked).unwrap();
    assert_eq!(
        json_output(
            catalog_command(workspace.path(), catalog.path(), "discover")
                .output()
                .unwrap()
        ),
        json!([metadata])
    );
}

#[cfg(any(windows, target_os = "linux"))]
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

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn registered_native_adapter_stays_inert_until_explicit_launch_and_source_grants() {
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let install = tempfile::tempdir().unwrap();
    let executable = install.path().join("diag_ok.exe");
    build_fixture(&executable);
    let probe_program = install.path().join("fixture.exe");
    fs::copy(&executable, &probe_program).unwrap();
    fs::write(workspace.path().join("sample.txt"), "é \n").unwrap();
    let input = workspace.path().join("adapter.json");
    let metadata = manifest(workspace.path(), &executable);
    let query = |action| catalog_command(workspace.path(), catalog.path(), action);
    assert_eq!(
        json_output(
            registration(workspace.path(), catalog.path(), &input)
                .output()
                .unwrap()
        ),
        metadata,
    );
    fs::remove_file(input).unwrap();
    assert_eq!(
        json_output(query("discover").output().unwrap()),
        json!([metadata])
    );
    assert_eq!(
        json_output(query("describe").arg("fixture").output().unwrap()),
        metadata
    );

    let diagnose = || {
        let mut command = query("diagnose");
        command
            .args(["fixture", "--file", "sample.txt", "--workspace"])
            .arg(workspace.path());
        command
    };
    refused(
        query("probe").arg("fixture").output().unwrap(),
        "--grant-executable",
    );
    refused(
        diagnose()
            .arg("--grant-executable")
            .arg(&executable)
            .output()
            .unwrap(),
        "--grant-source-workspace",
    );
    refused(
        diagnose()
            .arg("--grant-source-workspace")
            .arg(workspace.path())
            .output()
            .unwrap(),
        "--grant-executable",
    );
    let started = install.path().join("adapter-started");
    assert!(!started.exists());
    assert!(!workspace.path().join("adapter-started").exists());
    let disclosed = install.path().join("adapter-received-source");
    assert!(!disclosed.exists());

    assert_eq!(
        json_output(
            query("probe")
                .args(["fixture", "--grant-executable"])
                .arg(probe_program)
                .output()
                .unwrap()
        )["type"],
        "hello_ack",
    );
    assert!(!disclosed.exists());
    let result = json_output(
        diagnose()
            .arg("--grant-executable")
            .arg(executable)
            .arg("--grant-source-workspace")
            .arg(workspace.path())
            .output()
            .unwrap(),
    );
    assert_eq!(result["type"], "diagnostics");
    assert_eq!(
        result["diagnostics"],
        json!([{
            "id": "trailing-space", "severity": "info", "message": "Trailing space",
            "file_id": "source", "start_byte": 2, "end_byte": 3,
        }])
    );
    assert_eq!(fs::read_to_string(started).unwrap(), "diag_ok");
    assert!(disclosed.exists());
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn explicit_native_probe_runs_only_the_granted_standalone_process() {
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
        #[cfg(windows)]
        "must name an absolute local .exe",
        #[cfg(target_os = "linux")]
        "must name an absolute executable",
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
            std::thread::sleep(Duration::from_millis(5600).saturating_sub(start.elapsed()));
            assert!(!install.path().join("descendant-late").exists());
        }
        if mode == "stall" {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(3400).saturating_sub(start.elapsed()));
            assert!(!install.path().join("adapter-late").exists());
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn native_diagnose_grants_negotiate_and_publish_only_complete_diagnostics() {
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
        #[cfg(windows)]
        "absolute local .exe",
        #[cfg(target_os = "linux")]
        "absolute executable",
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
        #[cfg(windows)]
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
        ("held_stdout", "adapter diagnosis timed out"),
    ] {
        fs::remove_file(&disclosed).unwrap();
        let variant = install.path().join(format!("diag_{mode}.exe"));
        fs::copy(&program, &variant).unwrap();
        let start = Instant::now();
        refused(run(&variant, &workspace, relative), message);
        assert!(disclosed.exists());
        if mode == "held_stdout" {
            assert!(install.path().join("adapter-descendant").exists());
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5600).saturating_sub(start.elapsed()));
            assert!(!install.path().join("descendant-late").exists());
        }
        if mode == "stall" {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(3400).saturating_sub(start.elapsed()));
            assert!(!install.path().join("adapter-late").exists());
        }
    }
}
