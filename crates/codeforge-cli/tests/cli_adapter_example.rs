//! Interop with the standalone example adapter in `examples/adapters/todo-markers`.
//! The adapter is built by its own Cargo workspace and links no CodeForge crate;
//! only this host-side test uses the public `adapter_v1` types.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::OnceLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use codeforge_protocol::adapter_v1::{
    DiagnosticRequest, DiagnosticResponse, MAX_DIAGNOSTICS, Manifest, Request, Response, VERSION,
};
use serde_json::{Value, json};

// A fork in a sibling test can briefly inherit the writable descriptor for
// another fixture's executable before exec. Keep installation and the launch
// in one exclusive test scope to avoid ETXTBSY without retrying a failed run.
static INSTALL_AND_RUN: std::sync::Mutex<()> = std::sync::Mutex::new(());

const ID: &str = "todo-markers";
const REQUEST_ID: &str = "0123456789abcdef0123456789abcdef";

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/adapters/todo-markers")
}

fn example_program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("todo-markers-adapter");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let build = Command::new(cargo)
            .args(["build", "--locked", "--offline", "--manifest-path"])
            .arg(example_dir().join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .output()
            .unwrap();
        assert!(build.status.success(), "{build:?}");
        target
            .join("debug")
            .join(format!("todo-markers{}", std::env::consts::EXE_SUFFIX))
    })
}

/// Installs the built adapter and its manifest the way a third party ships them.
fn install(directory: &Path) -> PathBuf {
    let program = directory.join(format!("todo-markers{}", std::env::consts::EXE_SUFFIX));
    fs::copy(example_program(), &program).unwrap();
    fs::copy(
        example_dir().join("adapter.json"),
        directory.join("adapter.json"),
    )
    .unwrap();
    program
}

fn bounded<T>(probe: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(20), probe)
                .await
                .expect("example adapter deadline")
        })
}

fn spawn(
    program: &Path,
    stderr: Stdio,
) -> (tokio::process::Child, codeforge_verification::ProcessTree) {
    let mut command = tokio::process::Command::new(program);
    command
        .current_dir(program.parent().unwrap())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr);
    codeforge_verification::spawn_owned(&mut command, false).unwrap()
}

fn one_line(stdout: &str) -> &str {
    let (line, rest) = stdout.split_once('\n').expect("LF-terminated frame");
    assert!(rest.is_empty(), "extra stdout bytes: {rest:?}");
    line
}

fn probe_directly(program: &Path, hello: &str) -> Output {
    bounded(async {
        let (mut child, _tree) = spawn(program, Stdio::piped());
        child
            .stdin
            .take()
            .unwrap()
            .write_all(hello.as_bytes())
            .await
            .unwrap();
        child.wait_with_output().await.unwrap()
    })
}

/// One diagnostic session: hello, validated ack, then an optional request.
fn session(program: &Path, request: Option<&str>) -> (ExitStatus, String) {
    bounded(async {
        let (mut child, _tree) = spawn(program, Stdio::null());
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let hello = DiagnosticRequest::DiagnosticHello {
            adapter_id: ID.to_owned(),
            supported_versions: vec![VERSION],
        };
        stdin
            .write_all(format!("{}\n", serde_json::to_string(&hello).unwrap()).as_bytes())
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let mut ack = String::new();
        stdout.read_line(&mut ack).await.unwrap();
        let ack: Response = serde_json::from_str(&ack).unwrap();
        Request::hello(ID).unwrap().validate_ack(&ack).unwrap();
        if let Some(request) = request {
            stdin.write_all(request.as_bytes()).await.unwrap();
        }
        drop(stdin);
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.unwrap();
        (child.wait().await.unwrap(), rest)
    })
}

fn diagnose_frame(text: &str) -> String {
    let request = DiagnosticRequest::Diagnose {
        request_id: REQUEST_ID.to_owned(),
        file_id: "source".to_owned(),
        text: text.to_owned(),
    };
    serde_json::to_string(&request).unwrap() + "\n"
}

fn validated(text: &str, stdout: &str) -> DiagnosticResponse {
    let response: DiagnosticResponse = serde_json::from_str(one_line(stdout)).unwrap();
    response.validate(REQUEST_ID, "source", text).unwrap();
    response
}

fn findings<'a>(text: &'a str, response: &DiagnosticResponse) -> Vec<(&'a str, Value)> {
    let DiagnosticResponse::Diagnostics { diagnostics, .. } = response else {
        panic!("expected diagnostics");
    };
    diagnostics
        .iter()
        .map(|item| {
            (
                &text[item.start_byte..item.end_byte],
                serde_json::to_value(&item.severity).unwrap(),
            )
        })
        .collect()
}

#[test]
fn example_adapter_speaks_the_public_v1_contract() {
    let _fixture = INSTALL_AND_RUN.lock().unwrap();
    let install_dir = tempfile::tempdir().unwrap();
    let program = install(install_dir.path());

    let hello = Request::hello(ID).unwrap();
    let output = probe_directly(&program, &(serde_json::to_string(&hello).unwrap() + "\n"));
    assert!(output.status.success(), "{output:?}");
    let ack: Response =
        serde_json::from_str(one_line(&String::from_utf8(output.stdout).unwrap())).unwrap();
    hello.validate_ack(&ack).unwrap();

    let text = "é // TODO: \"quoted\" \u{1F600}\nlet TODOS = _TODO; // FIXME\r\n";
    let (status, stdout) = session(&program, Some(&diagnose_frame(text)));
    assert!(status.success());
    assert_eq!(
        findings(text, &validated(text, &stdout)),
        [("TODO", json!("info")), ("FIXME", json!("warning"))]
    );

    // Field order and escapes are the host's choice, not a fixed byte layout.
    let reordered = format!(
        "{{\"text\":\"\\u00e9 TODO \\ud83d\\ude00 FIXME\",\"file_id\":\"source\",\"request_id\":\"{REQUEST_ID}\",\"type\":\"diagnose\"}}\n"
    );
    let decoded = "é TODO \u{1F600} FIXME";
    let (status, stdout) = session(&program, Some(&reordered));
    assert!(status.success());
    assert_eq!(
        findings(decoded, &validated(decoded, &stdout)),
        [("TODO", json!("info")), ("FIXME", json!("warning"))]
    );

    let many = "TODO\n".repeat(MAX_DIAGNOSTICS + 8);
    let (status, stdout) = session(&program, Some(&diagnose_frame(&many)));
    assert!(status.success());
    assert_eq!(
        findings(&many, &validated(&many, &stdout)).len(),
        MAX_DIAGNOSTICS
    );

    let (status, stdout) = session(&program, Some(&diagnose_frame("binary\0data")));
    assert!(status.success());
    let DiagnosticResponse::ToolError { code, .. } = validated("binary\0data", &stdout) else {
        panic!("expected tool_error");
    };
    assert_eq!(code.to_string(), "unsupported_source");

    // A host that rejects the acknowledgement closes stdin without source.
    let (status, stdout) = session(&program, None);
    assert!(status.success());
    assert!(stdout.is_empty());

    for hello in [
        serde_json::to_string(&Request::hello("other").unwrap()).unwrap() + "\n",
        format!("{{\"type\":\"hello\",\"adapter_id\":\"{ID}\",\"supported_versions\":[2]}}\n"),
        "{\"type\":\"hello\"".to_owned(),
    ] {
        let output = probe_directly(&program, &hello);
        assert!(!output.status.success(), "{hello}: {output:?}");
        assert!(output.stdout.is_empty(), "{hello}: {output:?}");
    }
}

fn codeforge(directory: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeforge"));
    command.current_dir(directory).arg("adapter").args(args);
    command
}

fn json_output(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn example_adapter_registers_and_is_rediscovered_from_the_catalog() {
    let _fixture = INSTALL_AND_RUN.lock().unwrap();
    let install_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    install(install_dir.path());
    let shipped = install_dir.path().join("adapter.json");
    let manifest: Value = serde_json::from_slice(&fs::read(&shipped).unwrap()).unwrap();
    serde_json::from_value::<Manifest>(manifest.clone())
        .unwrap()
        .validate()
        .unwrap();

    let catalog_arg = catalog.path().to_str().unwrap();
    let mut register = codeforge(workspace.path(), &["register", "--catalog", catalog_arg]);
    register
        .arg("--workspace")
        .arg(workspace.path())
        .arg("--manifest")
        .arg(&shipped);
    assert_eq!(json_output(register.output().unwrap()), manifest);

    // Each query is a fresh process reading only the persisted catalog.
    let mut discover = codeforge(workspace.path(), &["discover", "--catalog", catalog_arg]);
    assert_eq!(json_output(discover.output().unwrap()), json!([manifest]));
    assert_eq!(
        json_output(
            codeforge(
                workspace.path(),
                &["describe", "--catalog", catalog_arg, ID]
            )
            .output()
            .unwrap()
        ),
        manifest
    );
    let entries = fs::read_dir(catalog.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(entries, [format!("registered-{ID}.json")]);
    let persisted = fs::read_to_string(catalog.path().join(&entries[0])).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&persisted).unwrap(), manifest);
    assert!(!persisted.contains(install_dir.path().to_str().unwrap()));
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn example_adapter_runs_through_the_cli_only_with_explicit_grants() {
    let _fixture = INSTALL_AND_RUN.lock().unwrap();
    let install_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let catalog = tempfile::tempdir().unwrap();
    let program = install(install_dir.path());
    let source = "// é TODO: tidy\nfn main() {} // FIXME \u{1F600}\n";
    fs::write(workspace.path().join("lib.rs"), source).unwrap();
    let catalog_arg = catalog.path().to_str().unwrap();
    let mut register = codeforge(workspace.path(), &["register", "--catalog", catalog_arg]);
    register
        .arg("--workspace")
        .arg(workspace.path())
        .arg("--manifest")
        .arg(install_dir.path().join("adapter.json"));
    json_output(register.output().unwrap());

    let refused = |output: Output, message: &str| {
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{output:?}"
        );
    };
    let probe = || codeforge(workspace.path(), &["probe", "--catalog", catalog_arg, ID]);
    refused(probe().output().unwrap(), "--grant-executable");
    assert_eq!(
        json_output(
            probe()
                .arg("--grant-executable")
                .arg(&program)
                .output()
                .unwrap()
        ),
        json!({"type":"hello_ack","adapter_id":ID,"version":1,"capabilities":["diagnostics"]})
    );

    let diagnose = |file: &str| {
        codeforge(
            workspace.path(),
            &["diagnose", "--catalog", catalog_arg, ID],
        )
        .arg("--grant-executable")
        .arg(&program)
        .arg("--workspace")
        .arg(workspace.path())
        .arg("--grant-source-workspace")
        .arg(workspace.path())
        .args(["--file", file])
        .output()
        .unwrap()
    };
    let result = json_output(diagnose("lib.rs"));
    assert_eq!(result["type"], "diagnostics");
    let request_id = result["request_id"].as_str().unwrap();
    assert_eq!(request_id.len(), 32);
    let spans = result["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let start = item["start_byte"].as_u64().unwrap() as usize;
            let end = item["end_byte"].as_u64().unwrap() as usize;
            (&source[start..end], item["severity"].as_str().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(spans, [("TODO", "info"), ("FIXME", "warning")]);

    fs::write(workspace.path().join("blob.txt"), "header\0payload").unwrap();
    refused(diagnose("blob.txt"), "adapter tool error");
    refused(diagnose("blob.txt"), "unsupported_source");

    let policy = workspace.path().join(".codeforge");
    fs::create_dir(&policy).unwrap();
    fs::write(
        policy.join("policy.toml"),
        "[permissions]\nexecute = false\n",
    )
    .unwrap();
    refused(
        diagnose("lib.rs"),
        "denied for this workspace by repository policy",
    );

    // A successful run stores no grant, and no adapter process outlives the CLI:
    // Windows refuses to delete the image of a running executable.
    refused(probe().output().unwrap(), "--grant-executable");
    fs::remove_file(&program).unwrap();
}
