use std::fs;
use std::process::{Command, Output};

fn cli() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_codeforge"));
    for name in [
        "ALLOW_EXECUTE",
        "ALLOW_WRITE",
        "ALLOW_PUBLISH",
        "ALLOW_PROGRAMS",
        "GRANT_WORKSPACES",
        "POLICY_FILE",
    ] {
        for prefix in ["ERGONDESU", "CODEFORGE"] {
            c.env_remove(format!("{prefix}_{name}"));
        }
    }
    c
}

fn run(arguments: &[&str]) -> Output {
    cli().args(arguments).output().expect("run codeforge")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

#[test]
fn apply_history_and_undo_round_trip() {
    let workspace = tempfile::tempdir().expect("temporary workspace");
    let source = workspace.path().join("fixable.rs");
    fs::write(
        &source,
        "pub fn empty(values: &[i32]) -> bool {\n    values.len() == 0\n}\n",
    )
    .expect("write fixture");
    let root = workspace.path().to_string_lossy().into_owned();

    let preview = run(&[
        "apply",
        &root,
        "--rule",
        "RS-PERFORMANCE-001",
        "--file",
        "fixable.rs",
        "--json",
    ]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(stdout(&preview).contains("\"applied\": false"));
    assert!(
        fs::read_to_string(&source)
            .expect("read test fixture")
            .contains("values.len() == 0")
    );

    let authorized = |arguments: &[&str]| {
        cli()
            .args(arguments)
            .env("ERGONDESU_ALLOW_WRITE", "1")
            .env("ERGONDESU_GRANT_WORKSPACES", &root)
            .output()
            .expect("run authorized CLI")
    };
    let denied = run(&[
        "apply",
        &root,
        "--rule",
        "RS-PERFORMANCE-001",
        "--file",
        "fixable.rs",
        "--apply",
        "--allow-unsafe",
        "--json",
    ]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("CF_POLICY"));
    assert!(!workspace.path().join(".codeforge").exists());
    let apply = authorized(&[
        "apply",
        &root,
        "--rule",
        "RS-PERFORMANCE-001",
        "--file",
        "fixable.rs",
        "--apply",
        "--allow-unsafe",
        "--json",
    ]);
    assert!(
        apply.status.success(),
        "{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let applied: serde_json::Value = serde_json::from_str(&stdout(&apply)).expect("apply json");
    let transaction_id = applied["transaction"]["id"]
        .as_str()
        .expect("transaction id")
        .to_owned();
    assert_eq!(applied["applied"], true);
    assert!(
        fs::read_to_string(&source)
            .expect("read test fixture")
            .contains("values.is_empty()")
    );

    let history = run(&["history", &root, "--json"]);
    assert!(
        history.status.success(),
        "{}",
        String::from_utf8_lossy(&history.stderr)
    );
    let records: serde_json::Value = serde_json::from_str(&stdout(&history)).expect("history json");
    assert_eq!(records[0]["id"], transaction_id);

    let record = workspace
        .path()
        .join(".codeforge/history")
        .join(format!("{transaction_id}.json"));
    let bytes = fs::read(&record).unwrap();
    let journal: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let evidence = &journal["evidence"];
    for field in [
        "request_id",
        "operation_id",
        "workspace_hash",
        "evidence_id",
        "preview_id",
    ] {
        assert!(
            evidence[field].as_str().is_some_and(|s| !s.is_empty()),
            "{field}"
        );
    }
    assert_eq!(evidence["preview_id"], journal["patch"]["id"]);
    assert!(
        !run(&["undo", &root, "--transaction", &transaction_id])
            .status
            .success()
    );
    assert_eq!(fs::read(&record).unwrap(), bytes);
    let undo = authorized(&["undo", &root, "--transaction", &transaction_id, "--json"]);
    assert!(
        undo.status.success(),
        "{}",
        String::from_utf8_lossy(&undo.stderr)
    );
    assert!(
        fs::read_to_string(&source)
            .expect("read test fixture")
            .contains("values.len() == 0")
    );

    assert_eq!(fs::read(record.with_extension("revoked")).unwrap(), bytes);
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(record.with_extension("revocation")).unwrap()).unwrap();
    assert_eq!(receipt["status"], "revoked");
    assert_eq!(receipt["operation_id"], evidence["operation_id"]);
    assert_eq!(receipt["prev_hash"], journal["integrity"]);
    let history = run(&["history", &root, "--json"]);
    assert!(history.status.success());
    assert_eq!(stdout(&history), "[]\n");
}

#[test]
fn history_timestamp_text_and_json_preserve_precision() {
    let workspace = tempfile::tempdir().expect("temporary workspace");
    let directory = workspace.path().join(".codeforge/history");
    fs::create_dir_all(&directory).expect("history");
    let root = workspace.path().to_string_lossy().into_owned();
    let id = "00000000-0000-4000-8000-000000000001";
    for (input, expected) in [
        ("2026-12-16T20:34:56+08:00", "2026-12-16T12:34:56"),
        ("2026-12-16T20:34:56.12+08:00", "2026-12-16T12:34:56.120"),
        (
            "2026-12-16T20:34:56.1234+08:00",
            "2026-12-16T12:34:56.123400",
        ),
        (
            "2026-12-16T20:34:56.1234567+08:00",
            "2026-12-16T12:34:56.123456700",
        ),
        ("2016-12-31T23:59:60.12Z", "2016-12-31T23:59:60.120"),
        ("+10000-01-01T00:00:00Z", "+10000-01-01T00:00:00"),
    ] {
        let value = serde_json::json!({
            "id": id, "created_at": input, "title": "timestamp fixture",
            "patch": {"id": "fixed", "transformation_ids": [], "files": [], "additions": 0, "deletions": 0},
            "verification": codeforge_protocol::VerificationResult::default(),
            "benchmarks": [], "files": [],
        });
        let bytes = serde_json::to_vec(&value).expect("json");
        let path = directory.join(format!("{id}.json"));
        fs::write(&path, &bytes).expect("fixture");
        let text = run(&["history", &root]);
        assert!(
            text.status.success(),
            "{}",
            String::from_utf8_lossy(&text.stderr)
        );
        assert_eq!(
            stdout(&text),
            format!("{id}  {expected}+00:00  timestamp fixture  +0 -0  0 file(s)\n")
        );
        let json = run(&["history", &root, "--json"]);
        assert!(
            json.status.success(),
            "{}",
            String::from_utf8_lossy(&json.stderr)
        );
        let records: serde_json::Value =
            serde_json::from_str(&stdout(&json)).expect("history json");
        assert_eq!(records.as_array().expect("array").len(), 1);
        assert_eq!(records[0]["id"], id);
        assert_eq!(records[0]["created_at"], format!("{expected}Z"));
        assert!(records[0].get("integrity").is_none());
        assert_eq!(fs::read(&path).expect("unchanged fixture"), bytes);
    }
}

#[test]
fn ambiguous_apply_selector_is_refused() {
    let workspace = tempfile::tempdir().expect("temporary workspace");
    fs::write(
        workspace.path().join("one.rs"),
        "pub fn one(values: &[i32]) -> bool { values.len() == 0 }\n",
    )
    .expect("test fixture operation");
    fs::write(
        workspace.path().join("two.rs"),
        "pub fn two(values: &[i32]) -> bool { values.len() == 0 }\n",
    )
    .expect("test fixture operation");
    let root = workspace.path().to_string_lossy().into_owned();

    let output = run(&[
        "apply",
        &root,
        "--rule",
        "RS-PERFORMANCE-001",
        "--apply",
        "--allow-unsafe",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ambiguous fix selector"));
}
