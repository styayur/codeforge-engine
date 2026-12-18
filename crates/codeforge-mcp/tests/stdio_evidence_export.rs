//! ADR-0010 acceptance for evidence export over the real stdio transport.
//!
//! The tests in `src/tools.rs` drive `McpServer` in-process, so a manifest they
//! write could only be read back by the same object that wrote it. This spawns a
//! genuine `codeforge-mcp` subprocess, walks preview -> apply -> plan -> run ->
//! export over stdio, and then re-hashes what landed on disk with an independent
//! SHA-256 — the way an auditor who was not the server would have to do it.
//!
//! No external agent is involved: authorization comes from the host session
//! environment, exactly as a real client would receive it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// One id shared by every call in the chain. The server's ledger is indexed by
/// this id, so a client that mints a fresh one per call gets a chain of nothing.
const REQUEST_ID: &str = "stdio-evidence-chain";
const RESPONSE_BUDGET: Duration = Duration::from_secs(90);

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Never leave a server running because an assertion fired.
        let _ = self.child.start_kill();
    }
}

impl Session {
    async fn spawn(root: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeforge-mcp"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            // A trusted session grant, as a host would provide it. The workspace
            // under test is a tempdir with no policy file of its own, so nothing
            // here can be authorized by repository content.
            .env("CODEFORGE_ALLOW_WRITE", "1")
            .env("CODEFORGE_ALLOW_EXECUTE", "1")
            .env("CODEFORGE_ALLOW_PROGRAMS", program_list())
            .env(
                "CODEFORGE_GRANT_WORKSPACES",
                root.to_string_lossy().as_ref(),
            )
            .kill_on_drop(true);
        let mut child = command.spawn().expect("spawn codeforge-mcp");
        let stdin = child.stdin.take().expect("stdin pipe");
        let stdout = child.stdout.take().expect("stdout pipe");
        Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: 0,
        }
    }

    async fn send(&mut self, message: Value) {
        let line = serde_json::to_string(&message).expect("serialize");
        let stdin = self.stdin.as_mut().expect("stdin pipe");
        stdin.write_all(line.as_bytes()).await.expect("write");
        stdin.write_all(b"\n").await.expect("newline");
        stdin.flush().await.expect("flush");
    }

    async fn read_response(&mut self, id: &Value) -> Value {
        let deadline = tokio::time::Instant::now() + RESPONSE_BUDGET;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let mut line = String::new();
            let read = tokio::time::timeout(left, self.stdout.read_line(&mut line))
                .await
                .expect("a response within budget")
                .expect("stdout read");
            assert_ne!(
                read, 0,
                "the server closed the stream before answering {id}"
            );
            let message: Value = serde_json::from_str(&line).expect("one intact JSON line");
            if message.get("id") == Some(id) {
                return message;
            }
        }
    }

    async fn initialize(&mut self) {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "stdio-evidence-acceptance" },
            },
        }))
        .await;
        let response = self.read_response(&id).await;
        assert_eq!(
            response["result"]["protocolVersion"],
            json!("2024-11-05"),
            "the handshake must agree on the advertised version"
        );
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {},
        }))
        .await;
    }

    /// One `tools/call`, correlated under `request_id`. `None` omits `_meta`
    /// entirely, which is what a client that never learned about correlation sends.
    async fn call(&mut self, name: &str, arguments: Value, request_id: Option<&str>) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        let mut params = json!({ "name": name, "arguments": arguments });
        if let Some(request_id) = request_id {
            params["_meta"] = json!({ "request_id": request_id });
        }
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }))
            .await;
        self.read_response(&id).await
    }

    /// A call the chain depends on succeeding. Panicking with the whole envelope
    /// is the point: a silently failed step would otherwise surface later as a
    /// correlation gap that looks like a server defect rather than a test setup
    /// problem.
    async fn call_ok(&mut self, name: &str, arguments: Value, request_id: Option<&str>) -> Value {
        unwrap_ok(&self.call(name, arguments, request_id).await)
    }

    async fn close_input(&mut self) {
        // Dropping the handle closes the pipe; `shutdown` is a no-op on Windows,
        // so the server would keep waiting for input that can never arrive.
        drop(self.stdin.take());
        tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .expect("the server exits after the client disconnects")
            .expect("clean exit");
    }
}

/// The tool envelope travels as JSON text inside the MCP content block.
fn payload(response: &Value) -> Value {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("content text missing in {response}"));
    serde_json::from_str(text).expect("envelope is JSON")
}

fn unwrap_ok(response: &Value) -> Value {
    let envelope = payload(response);
    assert_eq!(
        envelope["ok"],
        json!(true),
        "the call must succeed, got {envelope}"
    );
    envelope["data"].clone()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(unix)]
fn program_list() -> &'static str {
    "sh"
}

#[cfg(windows)]
fn program_list() -> &'static str {
    "ping"
}

/// A command that finishes immediately, so the verification stage is really
/// executed without the acceptance run depending on a compiler or test suite.
///
/// `full: false` keeps the plan to the configured commands only, so nothing here
/// probes for `cargo`, `python` or a package manager.
#[cfg(unix)]
fn write_fast_command(root: &Path) {
    let config = "[commands.syntax]\nprogram = \"sh\"\nargs = [\"-c\", \"exit 0\"]\ncwd = \".\"\ntimeout_secs = 30\n";
    std::fs::write(root.join(".codeforge.toml"), config).expect("write config");
}

#[cfg(windows)]
fn write_fast_command(root: &Path) {
    let config = "[commands.syntax]\nprogram = \"ping\"\nargs = [\"-n\", \"1\", \"127.0.0.1\"]\ncwd = \".\"\ntimeout_secs = 30\n";
    std::fs::write(root.join(".codeforge.toml"), config).expect("write config");
}

fn evidence_dir(root: &Path) -> std::path::PathBuf {
    root.join(".codeforge").join("evidence")
}

fn manifests(root: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(evidence_dir(root)) else {
        return Vec::new();
    };
    let mut found = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("manifest-")
                    && name.to_string_lossy().ends_with(".json")
            })
        })
        .collect::<Vec<_>>();
    found.sort();
    found
}

/// Re-derives every recorded hash from the bytes now on disk, with a hasher the
/// server does not share. This is the claim the ADR makes about a third party:
/// an export is only evidence if someone who was not there can check it.
fn verify_manifest_against_disk(manifest_path: &Path, root: &Path) -> Value {
    let text = std::fs::read_to_string(manifest_path).expect("read manifest");
    let manifest: Value = serde_json::from_str(&text).expect("manifest is JSON");
    assert_eq!(
        manifest["schema_version"],
        json!(2),
        "the manifest on disk carries the version the export reported"
    );

    let artifacts = manifest["artifacts"].as_array().expect("artifacts");
    assert!(!artifacts.is_empty(), "an export must record what it wrote");
    for artifact in artifacts {
        let name = artifact["name"].as_str().expect("artifact name");
        let path = evidence_dir(root).join(name);
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("artifact {name} must exist on disk: {error}"));
        let recomputed = sha256_hex(&bytes);
        assert_eq!(
            artifact["sha256"].as_str().expect("sha256"),
            recomputed,
            "{name}: the hash the server recorded must match the bytes on disk"
        );
        assert_eq!(
            artifact["bytes"].as_u64().expect("bytes"),
            bytes.len() as u64,
            "{name}: the recorded size must match the file"
        );
        // Content addressing is only honest if the name really carries the hash.
        let stem = name.rsplit_once('.').map(|(stem, _)| stem.to_owned());
        let prefix = stem.and_then(|stem| stem.rsplit_once('-').map(|(_, hash)| hash.to_owned()));
        assert!(
            prefix
                .as_ref()
                .is_some_and(|hash| hash.len() == 12 && recomputed.starts_with(hash.as_str())),
            "{name}: the file name must carry the first 12 hex of its own hash, got {prefix:?}"
        );
    }

    let bundle_hash = sha256_hex(
        serde_json::to_string(&manifest["artifacts"])
            .expect("serialize artifacts")
            .as_bytes(),
    );
    assert_eq!(
        manifest["bundle_hash"].as_str().expect("bundle_hash"),
        bundle_hash,
        "the bundle hash must be recomputable from the artifact index alone"
    );
    assert_eq!(
        manifest["signature"],
        json!("absent"),
        "unsigned must be stated on disk, not omitted"
    );
    assert_eq!(manifest["provenance"]["category"], json!("repository"));
    assert_eq!(manifest["redaction"]["applied"], json!(false));
    manifest
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chain_exported_over_stdio_can_be_rehashed_by_a_third_party() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write a.py");
    write_fast_command(dir.path());
    let root = dir.path().to_path_buf();
    let root_argument = root.to_string_lossy().into_owned();
    let mut session = Session::spawn(&root).await;
    session.initialize().await;

    let preview = session
        .call_ok(
            "change_preview",
            json!({
                "root": root_argument,
                "source": {
                    "kind": "edits",
                    "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                }
            }),
            Some(REQUEST_ID),
        )
        .await;
    let preview_id = preview["preview_id"]
        .as_str()
        .expect("preview_id")
        .to_owned();

    let applied = session
        .call_ok(
            "change_apply",
            json!({ "root": root_argument, "preview_id": preview_id }),
            Some(REQUEST_ID),
        )
        .await;
    let transaction_id = applied["transaction_id"]
        .as_str()
        .expect("transaction_id")
        .to_owned();
    assert_eq!(
        std::fs::read_to_string(root.join("a.py")).expect("read a.py"),
        "x = 11\n",
        "the apply must have really changed the file the export will describe"
    );

    let plan = session
        .call_ok(
            "verification_plan",
            json!({ "root": root_argument, "full": false }),
            Some(REQUEST_ID),
        )
        .await;
    let plan_hash = plan["plan_hash"].as_str().expect("plan_hash").to_owned();
    let run = session
        .call_ok(
            "verification_run",
            json!({ "root": root_argument, "full": false, "plan_hash": plan_hash }),
            Some(REQUEST_ID),
        )
        .await;
    assert!(
        !run["results"].as_array().expect("results").is_empty(),
        "a verification stage must have been executed for the chain to resolve"
    );

    let export_arguments = json!({
        "root": root_argument,
        "format": "json",
        "destination": { "kind": "path" },
    });
    let exported = session
        .call_ok(
            "evidence_export",
            export_arguments.clone(),
            Some(REQUEST_ID),
        )
        .await;

    let correlation = &exported["correlation"];
    assert_eq!(correlation["request_id"], json!(REQUEST_ID));
    let resolved: Vec<String> = correlation["resolved"]
        .as_array()
        .expect("resolved")
        .iter()
        .map(|stage| stage.as_str().expect("stage").to_owned())
        .collect();
    for stage in ["workspace", "preview", "transaction", "verification"] {
        assert!(
            resolved.iter().any(|entry| entry == stage),
            "{stage} must be resolved over real stdio, got {resolved:?}"
        );
    }
    assert!(
        correlation["missing"]
            .as_array()
            .expect("missing")
            .is_empty(),
        "a complete chain must not report a gap"
    );
    assert_eq!(correlation["previews"][0], json!(preview_id));
    assert_eq!(
        correlation["transactions"][0]["transaction_id"],
        json!(transaction_id)
    );
    assert_eq!(
        correlation["verification"]["plan_hash"],
        json!(plan_hash),
        "the export must name the plan this request really ran"
    );
    assert_eq!(
        correlation["transactions"][0]["files"],
        json!(applied["applied"].as_array().expect("applied").len()),
        "the ledger must record as many files as the apply reported"
    );

    assert_eq!(exported["content_integrity"], json!("unverified"));
    assert_eq!(exported["signature"], json!("absent"));
    assert_eq!(exported["manifest"]["prev_hash"], Value::Null);
    assert_eq!(exported["duplicate"], json!(false));
    let categories = exported["categories"].as_array().expect("categories");
    // The contract is per-slot, not per-category: `syntax`, `typecheck` and `fuzz`
    // all belong to `static_analysis` but keep their own status, so the array is
    // 8 slot entries plus `heuristic`, plus `unverified` only when nothing passed.
    let slot_entries = categories
        .iter()
        .filter(|entry| entry["slot"].is_string())
        .count();
    assert_eq!(
        slot_entries, 8,
        "every verification slot contributes its own unfolded entry"
    );
    for expected in [
        "static_analysis",
        "compiler_verified",
        "test_verified",
        "differential_verified",
        "equivalence_verified",
        "benchmark_evidence",
        "heuristic",
    ] {
        assert!(
            categories
                .iter()
                .any(|entry| entry["category"] == json!(expected)),
            "category {expected} must be listed even when no slot produced it"
        );
    }
    assert!(
        !categories
            .iter()
            .any(|entry| entry["category"] == json!("unverified")),
        "the syntax slot passed, so `unverified` must not be listed"
    );
    let heuristic = categories
        .iter()
        .find(|entry| entry["category"] == json!("heuristic"))
        .expect("heuristic entry");
    assert_eq!(heuristic["status"], json!("not_run"));
    assert!(
        heuristic["reason"].is_string(),
        "a category no slot produces must say why instead of being omitted"
    );

    // The third-party check: re-derive every hash from the bytes on disk.
    let written = manifests(&root);
    assert_eq!(
        written.len(),
        1,
        "the first export writes exactly one manifest"
    );
    let manifest = verify_manifest_against_disk(&written[0], &root);
    assert_eq!(
        manifest["bundle_hash"], exported["manifest"]["bundle_hash"],
        "the hash reported to the caller must be the hash on disk"
    );

    // A second export chains onto the first and does not rewrite identical bytes.
    let second = session
        .call_ok(
            "evidence_export",
            export_arguments.clone(),
            Some(REQUEST_ID),
        )
        .await;
    assert_eq!(
        second["content_integrity"],
        json!("verified"),
        "the artifacts the first manifest recorded are still on disk unchanged"
    );
    assert_eq!(second["duplicate"], json!(true));
    assert!(
        second["generated_at"].as_u64().expect("second stamp")
            > exported["generated_at"].as_u64().expect("first stamp")
    );
    assert_eq!(
        second["manifest"]["prev_hash"], manifest["bundle_hash"],
        "the second manifest must chain onto the first"
    );
    assert_eq!(manifests(&root).len(), 2, "manifests are append-only");

    // Tampering is reported, not silently re-stamped.
    let tampered = second["artifacts"][0]["name"]
        .as_str()
        .expect("artifact name")
        .to_owned();
    let tampered_path = evidence_dir(&root).join(&tampered);
    std::fs::write(&tampered_path, b"tampered").expect("tamper");
    let before_share = manifests(&root)
        .into_iter()
        .map(|path| (std::fs::read(&path).expect("manifest"), path))
        .collect::<Vec<_>>();
    let shared = session
        .call_ok(
            "evidence_export",
            json!({ "root": root_argument, "mode": "share" }),
            Some(REQUEST_ID),
        )
        .await;
    let summary = &shared["share_summary"];
    let statuses = exported["categories"]
        .as_array()
        .expect("categories")
        .iter()
        .map(|entry| {
            json!({
                "category": entry["category"], "slot": entry["slot"], "status": entry["status"],
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(summary["categories"], json!(statuses));
    assert_eq!(
        summary["stages"],
        json!({ "resolved": correlation["resolved"], "missing": [] })
    );
    assert_eq!(manifests(&root).len(), before_share.len());
    for (bytes, path) in before_share {
        assert_eq!(std::fs::read(path).expect("manifest after share"), bytes);
    }
    assert_eq!(
        std::fs::read(tampered_path).expect("unmodified artifact"),
        b"tampered"
    );
    let third = session
        .call_ok("evidence_export", export_arguments, Some(REQUEST_ID))
        .await;
    assert_eq!(
        third["content_integrity"],
        json!("corrupted"),
        "an artifact whose bytes no longer match its manifest is corruption"
    );
    let mismatches = third["integrity_mismatches"]
        .as_array()
        .expect("mismatches");
    assert_eq!(mismatches.len(), 1, "the tampered artifact must be named");
    assert_eq!(mismatches[0]["artifact"], json!(tampered));
    assert_eq!(mismatches[0]["status"], "hash_mismatch");
    assert_eq!(
        mismatches[0]["found"].as_str().expect("found"),
        sha256_hex(b"tampered"),
        "the mismatch records the hash of the tampered copy"
    );

    session.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capped_export_counts_disk_history_after_restart_and_refuses_overwrites() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut first = Session::spawn(root).await;
    first.initialize().await;
    let mut args =
        json!({ "root": root, "destination": { "kind": "path" }, "max_retained_bytes": 0 });
    let response = first.call("evidence_export", args.clone(), None).await;
    assert_eq!(
        payload(&response)["error"]["code"],
        "CF_EVIDENCE_QUOTA_EXCEEDED"
    );
    assert!(!evidence_dir(root).exists());
    args["max_retained_bytes"] = json!(1_000_000);
    let original = first.call_ok("evidence_export", args.clone(), None).await;
    first.close_input().await;
    let files = std::fs::read_dir(evidence_dir(root))
        .expect("evidence")
        .map(|entry| {
            let path = entry.expect("entry").path();
            let bytes = std::fs::read(&path).expect("bytes");
            (path, bytes)
        })
        .collect::<Vec<_>>();
    let occupancy = files
        .iter()
        .map(|(_, bytes)| bytes.len() as u64)
        .sum::<u64>();
    args["max_retained_bytes"] = json!(occupancy);
    let mut second = Session::spawn(root).await;
    second.initialize().await;
    let response = second.call("evidence_export", args.clone(), None).await;
    let err = &payload(&response)["error"];
    assert_eq!(err["code"], "CF_EVIDENCE_QUOTA_EXCEEDED");
    assert_eq!(err["details"]["occupied_bytes"], occupancy);
    assert!(
        err["details"]["projected_bytes"]
            .as_u64()
            .expect("projected bytes")
            > occupancy
    );
    assert_eq!(
        std::fs::read_dir(evidence_dir(root))
            .expect("evidence")
            .count(),
        files.len()
    );
    for (path, bytes) in files {
        assert_eq!(std::fs::read(path).expect("unchanged evidence"), bytes);
    }
    args["max_retained_bytes"] = json!(1_000_000);
    let reused = second.call_ok("evidence_export", args.clone(), None).await;
    assert_eq!(reused["duplicate"], true);
    assert_eq!(
        reused["manifest"]["prev_hash"],
        original["manifest"]["bundle_hash"]
    );
    let artifact =
        evidence_dir(root).join(original["artifacts"][0]["name"].as_str().expect("name"));
    std::fs::write(&artifact, b"fixture mutation").expect("fixture mutation");
    let response = second.call("evidence_export", args, None).await;
    assert_eq!(
        payload(&response)["error"]["code"],
        "CF_EVIDENCE_QUOTA_CONFLICT"
    );
    assert_eq!(
        std::fs::read(artifact).expect("retained bytes"),
        b"fixture mutation"
    );
    assert_eq!(manifests(root).len(), 2);
    second.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_export_does_not_confuse_unreadable_history_with_an_empty_chain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let args = json!({ "root": root, "destination": { "kind": "path" } });
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let first = session.call_ok("evidence_export", args.clone(), None).await;
    assert_eq!(first["content_integrity"], "unverified");
    let original = manifests(root).pop().expect("first manifest");
    let bytes = std::fs::read(&original).expect("original bytes");
    let bad = evidence_dir(root).join("manifest-fixture.json");
    std::fs::write(&bad, b"not JSON").expect("malformed manifest fixture");
    let response = session.call("evidence_export", args.clone(), None).await;
    assert_eq!(
        payload(&response)["error"]["code"],
        "CF_EVIDENCE_HISTORY_INVALID"
    );
    assert_eq!(
        std::fs::read(&bad).expect("unchanged malformed file"),
        b"not JSON"
    );
    std::fs::remove_file(&bad).expect("remove malformed fixture");
    std::fs::create_dir(&bad).expect("non-regular manifest fixture");
    let response = session.call("evidence_export", args.clone(), None).await;
    assert_eq!(
        payload(&response)["error"]["code"],
        "CF_EVIDENCE_HISTORY_UNREADABLE"
    );
    assert_eq!(
        std::fs::read_dir(evidence_dir(root))
            .expect("evidence")
            .count(),
        3
    );
    assert_eq!(std::fs::read(&original).expect("unchanged original"), bytes);
    std::fs::remove_dir(&bad).expect("remove directory fixture");
    let next = session.call_ok("evidence_export", args, None).await;
    assert_eq!(
        next["manifest"]["prev_hash"],
        first["manifest"]["bundle_hash"]
    );
    assert_eq!(next["content_integrity"], "verified");
    session.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_servers_retry_path_exports_after_workspace_contention() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("a.py"), "x = 1\n").expect("write fixture");
    let workspace = codeforge_workspace::WorkspaceManager::open(root).expect("workspace");
    let lock = workspace.lock_artifacts().expect("hold publication lock");
    let mut first = Session::spawn(root).await;
    let mut second = Session::spawn(root).await;
    first.initialize().await;
    second.initialize().await;
    let json_args = json!({ "root": root, "format": "json", "destination": { "kind": "path" } });
    let markdown_args =
        json!({ "root": root, "format": "markdown", "destination": { "kind": "path" } });
    for (primary, args, request, artifact) in [
        (true, &json_args, REQUEST_ID, "evidence.json"),
        (false, &json_args, REQUEST_ID, "evidence.json"),
        (false, &markdown_args, "another-request", "report.md"),
    ] {
        let session = if primary { &mut first } else { &mut second };
        let response = session
            .call("evidence_export", args.clone(), Some(request))
            .await;
        let error = &payload(&response)["error"];
        assert_eq!(error["code"], "CF_WORKSPACE_BUSY");
        assert_eq!(error["retryable"], true);
        assert_eq!(
            error["details"],
            json!({ "written": [], "pending": [artifact] })
        );
        assert!(!evidence_dir(root).exists());
    }
    drop(lock);
    let published = first
        .call_ok("evidence_export", json_args.clone(), Some(REQUEST_ID))
        .await;
    let reused = second
        .call_ok("evidence_export", json_args, Some(REQUEST_ID))
        .await;
    let next = second
        .call_ok("evidence_export", markdown_args, Some("another-request"))
        .await;
    assert_eq!(reused["duplicate"], true);
    assert_eq!(
        reused["manifest"]["prev_hash"],
        published["manifest"]["bundle_hash"]
    );
    assert_eq!(
        next["manifest"]["prev_hash"],
        reused["manifest"]["bundle_hash"]
    );
    assert_eq!(next["content_integrity"], "verified");
    for path in manifests(root) {
        verify_manifest_against_disk(&path, root);
    }
    assert_eq!(manifests(root).len(), 3);
    first.close_input().await;
    second.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn share_summary_omits_private_fields_and_never_writes_artifacts() {
    let dir = tempfile::Builder::new()
        .prefix("fixture_root_marker_")
        .tempdir()
        .expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("fixture_filename_marker.rs"),
        "pub fn empty(fixture_receiver_marker: &str) -> bool { fixture_receiver_marker.len() == 0 }\n",
    ).expect("write Rust source");
    let request = "fixture_request_marker";
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let full = session
        .call_ok("evidence_export", json!({ "root": root }), Some(request))
        .await;
    let full = full.to_string();
    let shared = session
        .call_ok(
            "evidence_export",
            json!({ "root": root, "mode": "share" }),
            Some(request),
        )
        .await;
    for marker in [
        "fixture_root_marker_",
        "fixture_filename_marker.rs",
        "fixture_receiver_marker.is_empty()",
        request,
    ] {
        assert!(full.contains(marker), "full export lacks {marker}");
        assert!(
            !shared.to_string().contains(marker),
            "share data leaks {marker}"
        );
    }
    let summary = &shared["share_summary"];
    assert_eq!(shared.as_object().expect("share data").len(), 1);
    assert_eq!(summary.as_object().expect("summary").len(), 5);
    assert_eq!(summary["schema_version"], 1);
    assert_eq!(
        summary["privacy"],
        "fields omitted; no credential scan performed"
    );
    assert_eq!(
        summary["diagnostics_by_severity"],
        json!({"hint": 0, "info": 1, "warning": 0, "error": 0})
    );
    assert_eq!(
        summary["stages"],
        json!({"resolved": [], "missing": ["workspace", "preview", "transaction", "verification"]})
    );
    for (options, code) in [
        (json!({"format": "sarif"}), "CF_EVIDENCE_SHARE_OPTIONS"),
        (
            json!({"destination": {"kind": "path"}}),
            "CF_EVIDENCE_SHARE_OPTIONS",
        ),
        (
            json!({"correlation": {"preview_id": "unbacked"}}),
            "CF_EVIDENCE_CORRELATION",
        ),
    ] {
        let mut args = json!({ "root": root, "mode": "share" });
        args.as_object_mut()
            .expect("args")
            .extend(options.as_object().expect("options").clone());
        let response = session.call("evidence_export", args, Some(request)).await;
        assert_eq!(payload(&response)["error"]["code"], code);
    }
    assert!(!evidence_dir(root).exists());
    session.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_export_under_an_unrelated_request_id_is_not_treated_as_correlated() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write a.py");
    let root = dir.path().to_path_buf();
    let root_argument = root.to_string_lossy().into_owned();
    let mut session = Session::spawn(&root).await;
    session.initialize().await;

    let preview = session
        .call_ok(
            "change_preview",
            json!({
                "root": root_argument,
                "source": {
                    "kind": "edits",
                    "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                }
            }),
            Some(REQUEST_ID),
        )
        .await;
    let preview_id = preview["preview_id"]
        .as_str()
        .expect("preview_id")
        .to_owned();
    let applied = session
        .call_ok(
            "change_apply",
            json!({ "root": root_argument, "preview_id": preview_id }),
            Some(REQUEST_ID),
        )
        .await;
    let transaction_id = applied["transaction_id"]
        .as_str()
        .expect("transaction_id")
        .to_owned();

    // Same workspace, same session, different request id: the ledger is keyed by
    // request, so none of this work belongs to the exported chain.
    let exported = session
        .call_ok(
            "evidence_export",
            json!({ "root": root_argument, "format": "json" }),
            Some("an-unrelated-request"),
        )
        .await;
    assert_eq!(
        exported["correlation"]["request_id"],
        json!("an-unrelated-request")
    );
    assert!(
        exported["correlation"]["resolved"]
            .as_array()
            .expect("resolved")
            .is_empty(),
        "work recorded under another request id must not be joined by root path"
    );
    let missing: Vec<(String, String)> = exported["correlation"]["missing"]
        .as_array()
        .expect("missing")
        .iter()
        .map(|entry| {
            (
                entry["stage"].as_str().expect("stage").to_owned(),
                entry["reason"].as_str().expect("reason").to_owned(),
            )
        })
        .collect();
    for stage in ["workspace", "preview", "transaction", "verification"] {
        assert!(
            missing.contains(&(stage.to_owned(), "no_record".to_owned())),
            "{stage} must be reported missing with a reason, got {missing:?}"
        );
    }

    // Claiming the real ids under the unrelated request is refused, and refused
    // before anything is written.
    let claimed = session
        .call(
            "evidence_export",
            json!({
                "root": root_argument,
                "format": "json",
                "correlation": {
                    "preview_id": preview_id,
                    "transaction_id": transaction_id,
                },
            }),
            Some("an-unrelated-request"),
        )
        .await;
    let envelope = payload(&claimed);
    assert_eq!(
        envelope["ok"],
        json!(false),
        "a self-reported chain must be refused"
    );
    assert_eq!(
        envelope["error"]["code"],
        json!("CF_EVIDENCE_CORRELATION"),
        "the refusal must name the correlation check, got {envelope}"
    );
    assert!(
        !evidence_dir(&root).exists(),
        "the refusal happens before any artifact is written"
    );

    session.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_server_does_not_restore_correlation_from_workspace_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let root_argument = root.to_string_lossy().into_owned();
    std::fs::write(root.join("a.py"), "x = 1\n").expect("write source");
    write_fast_command(root);
    let mut first = Session::spawn(root).await;
    first.initialize().await;
    let preview = first
        .call_ok(
            "change_preview",
            json!({
                "root": root_argument,
                "source": {
                    "kind": "edits",
                    "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                },
            }),
            Some(REQUEST_ID),
        )
        .await;
    let applied = first
        .call_ok(
            "change_apply",
            json!({ "root": root_argument, "preview_id": preview["preview_id"] }),
            Some(REQUEST_ID),
        )
        .await;
    let plan = first
        .call_ok(
            "verification_plan",
            json!({ "root": root_argument, "full": false }),
            Some(REQUEST_ID),
        )
        .await;
    first
        .call_ok(
            "verification_run",
            json!({ "root": root_argument, "full": false, "plan_hash": plan["plan_hash"] }),
            Some(REQUEST_ID),
        )
        .await;
    let export_arguments = json!({
        "root": root_argument,
        "format": "json",
        "destination": { "kind": "path" },
    });
    let exported = first
        .call_ok(
            "evidence_export",
            export_arguments.clone(),
            Some(REQUEST_ID),
        )
        .await;
    assert_eq!(exported["correlation"]["missing"], json!([]));
    first.close_input().await;
    let original = manifests(root);
    assert_eq!(original.len(), 1);
    let original_bytes = std::fs::read(&original[0]).expect("original manifest");
    let original_manifest = verify_manifest_against_disk(&original[0], root);
    let original_count = std::fs::read_dir(evidence_dir(root))
        .expect("evidence")
        .count();

    let mut second = Session::spawn(root).await;
    second.initialize().await;
    for claimed in [
        json!({ "preview_id": preview["preview_id"] }),
        json!({ "transaction_id": applied["transaction_id"] }),
        json!({ "plan_hash": plan["plan_hash"] }),
    ] {
        let mut arguments = export_arguments.clone();
        arguments["correlation"] = claimed;
        let response = second
            .call("evidence_export", arguments, Some(REQUEST_ID))
            .await;
        let envelope = payload(&response);
        assert_eq!(envelope["ok"], json!(false));
        assert_eq!(envelope["error"]["code"], json!("CF_EVIDENCE_CORRELATION"));
        assert_eq!(
            std::fs::read_dir(evidence_dir(root))
                .expect("evidence")
                .count(),
            original_count
        );
        assert_eq!(
            std::fs::read(&original[0]).expect("manifest"),
            original_bytes
        );
    }

    let next = second
        .call_ok("evidence_export", export_arguments, Some(REQUEST_ID))
        .await;
    let correlation = &next["correlation"];
    assert_eq!(correlation["scope"], json!("single_session"));
    assert_eq!(correlation["resolved"], json!([]));
    assert_eq!(correlation["previews"], json!([]));
    assert_eq!(correlation["transactions"], json!([]));
    assert_eq!(correlation["verification"], Value::Null);
    for stage in ["workspace", "preview", "transaction", "verification"] {
        assert!(
            correlation["missing"]
                .as_array()
                .expect("missing")
                .iter()
                .any(|entry| entry["stage"] == stage && entry["reason"] == "no_record")
        );
    }
    assert!(
        next["categories"]
            .as_array()
            .expect("categories")
            .iter()
            .filter(|entry| entry["slot"].is_string())
            .all(|entry| entry["status"] == "not_run")
    );
    assert_eq!(
        next["manifest"]["prev_hash"],
        original_manifest["bundle_hash"]
    );
    let written = manifests(root);
    assert_eq!(written.len(), 2);
    let new_path = written
        .iter()
        .find(|path| **path != original[0])
        .expect("new manifest");
    let new_manifest = verify_manifest_against_disk(new_path, root);
    assert_eq!(new_manifest["prev_hash"], original_manifest["bundle_hash"]);
    assert_eq!(new_manifest["correlation"], next["correlation"]);
    assert_eq!(new_manifest["categories"], next["categories"]);
    assert_eq!(
        std::fs::read(&original[0]).expect("manifest"),
        original_bytes
    );
    verify_manifest_against_disk(&original[0], root);
    second.close_input().await;
}
