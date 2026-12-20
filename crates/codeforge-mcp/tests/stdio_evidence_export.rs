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
        Self::spawn_with_env(root, &[]).await
    }

    async fn spawn_with_env(root: &Path, variables: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeforge-mcp"));
        for name in [
            "ALLOW_EXECUTE",
            "ALLOW_WRITE",
            "ALLOW_PUBLISH",
            "ALLOW_PROGRAMS",
            "GRANT_WORKSPACES",
            "POLICY_FILE",
        ] {
            for prefix in ["ERGONDESU", "CODEFORGE"] {
                command.env_remove(format!("{prefix}_{name}"));
            }
        }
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
            .kill_on_drop(true)
            .envs(variables.iter().copied());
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
    assert_eq!(manifest["redaction"]["applied"], json!(true));
    assert!(manifest["redaction"]["scanned_bytes"].as_u64().unwrap() > 0);
    manifest
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redaction_stdio_keeps_raw_apply_and_history_but_projects_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let original = "password = \"synthetic-private-original\"\n";
    let replacement = "password = \"synthetic-private-applied\"\n";
    std::fs::write(dir.path().join("a.py"), original).unwrap();
    let evidence_dir = dir.path().join(".codeforge/evidence");
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let historical = b"password=synthetic-historical-evidence";
    std::fs::write(evidence_dir.join("legacy.txt"), historical).unwrap();
    let mut session = Session::spawn(dir.path()).await;
    session.initialize().await;
    let root = dir.path().to_string_lossy().into_owned();
    let search = session
        .call_ok("code_search", json!({"root":root,"query":"password"}), None)
        .await;
    assert!(!search.to_string().contains("synthetic-private-original"));
    assert!(search.to_string().contains("[REDACTED]"));
    let preview = session.call_ok("change_preview", json!({"root":root,"source":{"kind":"edits","edits":[{"path":"a.py","replacement":replacement}]}}), None).await;
    assert!(!preview.to_string().contains("synthetic-private-original"));
    assert!(!preview.to_string().contains("synthetic-private-applied"));
    let applied = session
        .call_ok(
            "change_apply",
            json!({"root":root,"preview_id":preview["preview_id"]}),
            None,
        )
        .await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.py")).unwrap(),
        replacement
    );
    assert_eq!(
        applied["applied"][0]["after_hash"],
        sha256_hex(replacement.as_bytes())
    );
    let inline = session
        .call_ok(
            "evidence_export",
            json!({"root":root,"format":"json"}),
            None,
        )
        .await;
    for artifact in inline["artifacts"].as_array().unwrap() {
        let name = artifact["kind"].as_str().unwrap();
        let hash = inline["hashes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["artifact"] == name)
            .unwrap();
        assert_eq!(
            hash["sha256"],
            sha256_hex(artifact["content"].as_str().unwrap().as_bytes())
        );
    }
    let exported = session
        .call_ok(
            "evidence_export",
            json!({"root":root,"format":"json","destination":{"kind":"path"}}),
            None,
        )
        .await;
    let manifest = std::path::PathBuf::from(exported["manifest"]["path"].as_str().unwrap());
    verify_manifest_against_disk(&manifest, dir.path());
    assert_eq!(
        std::fs::read(evidence_dir.join("legacy.txt")).unwrap(),
        historical
    );
    let shared = session
        .call_ok(
            "evidence_export",
            json!({"root":root,"format":"json","mode":"share"}),
            None,
        )
        .await;
    assert_eq!(shared["share_summary"]["redaction"]["applied"], true);
    let mut surfaces = vec![
        inline.to_string(),
        exported.to_string(),
        shared.to_string(),
        std::fs::read_to_string(&manifest).unwrap(),
    ];
    for item in exported["path"].as_array().unwrap() {
        surfaces.push(std::fs::read_to_string(item.as_str().unwrap()).unwrap());
    }
    for surface in surfaces {
        for secret in [
            "synthetic-private-original",
            "synthetic-private-applied",
            "synthetic-historical-evidence",
        ] {
            assert!(!surface.contains(secret));
        }
    }
    session.close_input().await;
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
async fn partial_deletion_failure_reports_actual_bytes_and_retries_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let path = clock.to_str().unwrap();
    let mut failing = Session::spawn_with_env(
        &root,
        &[
            ("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path),
            ("CODEFORGE_TEST_FAIL_CLEANUP_COUNT", "1"),
        ],
    )
    .await;
    failing.initialize().await;
    let args = json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:01:00Z"});
    let json_export = failing.call_ok("evidence_export", args.clone(), None).await;
    let mut md_args = args;
    md_args["format"] = json!("markdown");
    let md_export = failing.call_ok("evidence_export", md_args, None).await;
    let unknown = evidence_dir(&root).join("operator-notes.txt");
    std::fs::write(&unknown, b"unattributable object").unwrap();
    let artifacts = [&json_export["artifacts"][0], &md_export["artifacts"][0]];
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    let error = payload(&retention_cleanup(&mut failing, &root).await);
    assert_eq!(error["error"]["code"], "CF_EVIDENCE_CLEANUP_FAILED");
    let deleted = error["error"]["details"]["deleted"].as_array().unwrap();
    assert_eq!(deleted.len(), 1);
    let removed = artifacts.iter().find(|a| a["name"] == deleted[0]).unwrap();
    assert_eq!(
        error["error"]["details"]["released_bytes"],
        removed["bytes"]
    );
    assert_eq!(
        error["error"]["details"]["occupied_bytes"],
        disk_occupancy(&root)
    );
    assert_eq!(
        artifacts
            .iter()
            .filter(|a| evidence_dir(&root)
                .join(a["name"].as_str().unwrap())
                .exists())
            .count(),
        1
    );
    failing.close_input().await;
    let mut retry =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path)]).await;
    retry.initialize().await;
    let result = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(result["deleted"].as_array().unwrap().len(), 1);
    assert_eq!(result["occupied_bytes"], disk_occupancy(&root));
    assert_eq!(std::fs::read(unknown).unwrap(), b"unattributable object");
    assert!(
        retention_status(&mut retry, &root).await["references"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["artifact_status"] == "cleaned")
    );
    retry.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cleanup_refuses_linked_and_foreign_records_and_reports_corruption() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let path = clock.to_str().unwrap();
    let mut session =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path)]).await;
    session.initialize().await;
    let export = session.call_ok("evidence_export", json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:01:00Z"}), None).await;
    let artifact = evidence_dir(&root).join(export["artifacts"][0]["name"].as_str().unwrap());
    let bytes = std::fs::read(&artifact).unwrap();
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    std::fs::write(&artifact, b"corrupted bytes").unwrap();
    let skipped = unwrap_ok(&retention_cleanup(&mut session, &root).await);
    assert_eq!(skipped["complete"], false);
    assert_eq!(skipped["skipped"][0]["reason"], "corrupted");
    assert_eq!(skipped["released_bytes"], 0);
    assert_eq!(std::fs::read(&artifact).unwrap(), b"corrupted bytes");
    std::fs::write(&artifact, &bytes).unwrap();
    let alias = temp.path().join("hardlink");
    std::fs::hard_link(&artifact, &alias).unwrap();
    let linked = payload(&retention_cleanup(&mut session, &root).await);
    assert_eq!(linked["error"]["code"], "CF_EVIDENCE_LIFECYCLE_INVALID");
    assert_eq!(std::fs::read(&alias).unwrap(), bytes);
    assert!(artifact.exists());
    std::fs::remove_file(alias).unwrap();
    let lease_path = std::fs::read_dir(evidence_dir(&root))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("retention-")
        })
        .unwrap();
    let lease_bytes = std::fs::read(&lease_path).unwrap();
    let mut lease: Value = serde_json::from_slice(&lease_bytes).unwrap();
    lease["repository"] = json!(temp.path());
    std::fs::write(&lease_path, serde_json::to_vec_pretty(&lease).unwrap()).unwrap();
    let foreign = payload(&retention_cleanup(&mut session, &root).await);
    assert_eq!(foreign["error"]["code"], "CF_EVIDENCE_LIFECYCLE_INVALID");
    assert!(artifact.exists());
    std::fs::write(&lease_path, b"{incomplete").unwrap();
    let invalid = payload(&retention_cleanup(&mut session, &root).await);
    assert_eq!(invalid["error"]["code"], "CF_EVIDENCE_LIFECYCLE_INVALID");
    assert!(artifact.exists());
    std::fs::write(&lease_path, lease_bytes).unwrap();
    assert_eq!(
        unwrap_ok(&retention_cleanup(&mut session, &root).await)["deleted"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    session.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_flight_publication_pins_shared_artifact_against_another_process_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    let barrier = temp.path().join("publication");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let path = clock.to_str().unwrap();
    let mut cleaner =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path)]).await;
    cleaner.initialize().await;
    let args = json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:01:00Z"});
    let old = cleaner.call_ok("evidence_export", args.clone(), None).await;
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    let mut exporter = Session::spawn_with_env(
        &root,
        &[
            ("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path),
            (
                "CODEFORGE_TEST_EVIDENCE_PUBLICATION_BARRIER",
                barrier.to_str().unwrap(),
            ),
        ],
    )
    .await;
    exporter.initialize().await;
    let mut new_args = args;
    new_args["expires_at"] = json!("2026-12-19T00:02:00Z");
    exporter.send(json!({"jsonrpc": "2.0", "id": "paused-export", "method": "tools/call", "params": {"name": "evidence_export", "arguments": new_args}})).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !barrier.with_extension("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("export paused while holding the shared workspace lock");
    let denied = payload(&retention_cleanup(&mut cleaner, &root).await);
    assert_eq!(denied["error"]["code"], "CF_WORKSPACE_BUSY");
    let artifact = evidence_dir(&root).join(old["artifacts"][0]["name"].as_str().unwrap());
    assert!(artifact.exists());
    std::fs::write(barrier.with_extension("release"), b"continue").unwrap();
    let new = unwrap_ok(&exporter.read_response(&json!("paused-export")).await);
    assert_eq!(new["artifacts"], old["artifacts"]);
    assert_eq!(
        unwrap_ok(&retention_cleanup(&mut cleaner, &root).await)["deleted"],
        json!([])
    );
    assert!(artifact.exists());
    let status = retention_status(&mut cleaner, &root).await;
    assert_eq!(
        status["references"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["reference_status"] == "valid" && r["artifact_status"] == "present")
            .count(),
        1
    );
    exporter.close_input().await;
    cleaner.close_input().await;
}

fn disk_occupancy(root: &Path) -> u64 {
    std::fs::read_dir(evidence_dir(root))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum()
}

async fn retention_status(session: &mut Session, root: &Path) -> Value {
    session
        .call_ok(
            "evidence_retention",
            json!({"root": root, "action": "status"}),
            None,
        )
        .await
}

async fn retention_cleanup(session: &mut Session, root: &Path) -> Value {
    session
        .call(
            "evidence_retention",
            json!({"root": root, "action": "cleanup", "authorize_cleanup": true}),
            None,
        )
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_retention_restart_boundary_failure_retry_and_reexport() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let clock_path = clock.to_str().unwrap();
    let args = json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:10:00Z"});
    let mut first =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", clock_path)]).await;
    first.initialize().await;
    let original = first
        .call_ok("evidence_export", args.clone(), Some("old-reference"))
        .await;
    let mut markdown = args.clone();
    markdown["format"] = json!("markdown");
    let md = first.call_ok("evidence_export", markdown, None).await;
    let mut shared = args.clone();
    shared["expires_at"] = json!("2026-12-19T00:20:00Z");
    let newer = first.call_ok("evidence_export", shared, None).await;
    assert_eq!(newer["artifacts"], original["artifacts"]);
    let immutable = manifests(&root)
        .iter()
        .map(|p| (p.clone(), std::fs::read(p).unwrap()))
        .collect::<Vec<_>>();
    first.close_input().await;

    std::fs::write(&clock, "2026-12-19T00:09:59.999999999Z").unwrap();
    let mut failing = Session::spawn_with_env(
        &root,
        &[
            ("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", clock_path),
            ("CODEFORGE_TEST_FAIL_CLEANUP_COUNT", "0"),
        ],
    )
    .await;
    failing.initialize().await;
    let before = retention_status(&mut failing, &root).await;
    assert!(
        before["references"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["reference_status"] == "valid")
    );
    std::fs::write(&clock, "2026-12-19T00:10:00Z").unwrap();
    let at = retention_status(&mut failing, &root).await;
    assert_eq!(
        at["references"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["reference_status"] == "expired")
            .count(),
        2
    );
    let failed = payload(&retention_cleanup(&mut failing, &root).await);
    assert_eq!(failed["error"]["code"], "CF_EVIDENCE_CLEANUP_FAILED");
    assert_eq!(failed["error"]["retryable"], true);
    assert_eq!(failed["error"]["details"]["released_bytes"], 0);
    assert_eq!(
        failed["error"]["details"]["occupied_bytes"],
        disk_occupancy(&root)
    );
    let md_name = md["artifacts"][0]["name"].as_str().unwrap();
    assert!(evidence_dir(&root).join(md_name).is_file());
    failing.close_input().await;

    std::fs::write(&clock, "2026-12-19T00:10:00.000000001Z").unwrap();
    let mut retry =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", clock_path)]).await;
    retry.initialize().await;
    let cleaned = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(cleaned["deleted"], json!([md_name]));
    assert_eq!(cleaned["released_bytes"], md["artifacts"][0]["bytes"]);
    assert_eq!(cleaned["occupied_bytes"], disk_occupancy(&root));
    assert!(!evidence_dir(&root).join(md_name).exists());
    let json_name = original["artifacts"][0]["name"].as_str().unwrap();
    assert!(evidence_dir(&root).join(json_name).is_file());
    let after = retention_status(&mut retry, &root).await;
    assert_eq!(
        after["references"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["artifact_status"] == "cleaned")
            .count(),
        1
    );
    for (path, bytes) in &immutable {
        assert_eq!(std::fs::read(path).unwrap(), *bytes);
    }

    std::fs::write(&clock, "2026-12-18T23:59:59Z").unwrap();
    let backwards = payload(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(backwards["error"]["code"], "CF_EVIDENCE_CLOCK_BACKWARDS");
    assert!(evidence_dir(&root).join(json_name).is_file());
    std::fs::write(&clock, "2026-12-19T00:20:00Z").unwrap();
    let all = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(all["deleted"], json!([json_name]));
    let old_status = retention_status(&mut retry, &root).await;
    assert!(
        old_status["references"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["artifact_status"] == "cleaned")
    );
    let frozen = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(frozen["deleted"], json!([]));
    let mut reexport = args;
    reexport["expires_at"] = json!("2026-12-19T00:30:00Z");
    let recreated = retry
        .call_ok("evidence_export", reexport.clone(), None)
        .await;
    assert_eq!(recreated["artifacts"], original["artifacts"]);
    assert_eq!(recreated["content_integrity"], "unverified");
    let now = retention_status(&mut retry, &root).await;
    let refs = now["references"].as_array().unwrap();
    assert_eq!(
        refs.iter()
            .filter(|r| r["artifact_status"] == "cleaned")
            .count(),
        3
    );
    assert_eq!(
        refs.iter()
            .filter(|r| r["reference_status"] == "valid" && r["artifact_status"] == "present")
            .count(),
        1
    );
    reexport["max_retained_bytes"] = json!(disk_occupancy(&root));
    let quota = payload(&retry.call("evidence_export", reexport, None).await);
    assert_eq!(quota["error"]["code"], "CF_EVIDENCE_QUOTA_EXCEEDED");
    assert_eq!(
        quota["error"]["details"]["occupied_bytes"],
        disk_occupancy(&root)
    );
    for (path, bytes) in immutable {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    retry.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deletion_without_completion_recovers_from_persisted_intent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let path = clock.to_str().unwrap();
    let mut failing = Session::spawn_with_env(
        &root,
        &[
            ("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path),
            ("CODEFORGE_TEST_FAIL_DISPOSAL_COMPLETION", "1"),
        ],
    )
    .await;
    failing.initialize().await;
    let export = failing.call_ok("evidence_export", json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:01:00Z"}), None).await;
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    let error = payload(&retention_cleanup(&mut failing, &root).await);
    assert_eq!(error["error"]["code"], "CF_EVIDENCE_CLEANUP_FAILED");
    assert_eq!(
        error["error"]["details"]["released_bytes"],
        export["artifacts"][0]["bytes"]
    );
    assert_eq!(
        retention_status(&mut failing, &root).await["references"][0]["artifact_status"],
        "cleanup_pending"
    );
    failing.close_input().await;
    let mut retry =
        Session::spawn_with_env(&root, &[("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path)]).await;
    retry.initialize().await;
    let reexport = payload(&retry.call("evidence_export", json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:02:00Z"}), None).await);
    assert_eq!(reexport["error"]["code"], "CF_EVIDENCE_CLEANUP_PENDING");
    assert_eq!(manifests(&root).len(), 1);
    assert!(
        !evidence_dir(&root)
            .join(export["artifacts"][0]["name"].as_str().unwrap())
            .exists()
    );
    let result = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(result["released_bytes"], 0);
    assert_eq!(result["deleted"], json!([]));
    assert_eq!(result["completed"].as_array().unwrap().len(), 1);
    assert_eq!(
        retention_status(&mut retry, &root).await["references"][0]["artifact_status"],
        "cleaned"
    );
    retry.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cleanup_lock_grants_unleased_references_and_corruption_are_distinct() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let path = clock.to_str().unwrap();
    let vars = [("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path)];
    let mut exporter = Session::spawn_with_env(&root, &vars).await;
    let mut cleaner = Session::spawn_with_env(&root, &vars).await;
    exporter.initialize().await;
    cleaner.initialize().await;
    let args = json!({"root": root, "destination": {"kind": "path"}, "expires_at": "2026-12-19T00:01:00Z"});
    let original = exporter
        .call_ok("evidence_export", args.clone(), None)
        .await;
    let name = original["artifacts"][0]["name"].as_str().unwrap();
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    let workspace = codeforge_workspace::WorkspaceManager::open(&root).unwrap();
    let lock = workspace.lock_artifacts().unwrap();
    let busy = payload(&retention_cleanup(&mut cleaner, &root).await);
    assert_eq!(busy["error"]["code"], "CF_WORKSPACE_BUSY");
    assert!(evidence_dir(&root).join(name).is_file());
    drop(lock);
    exporter
        .call_ok(
            "evidence_export",
            json!({"root": root, "destination": {"kind": "path"}}),
            None,
        )
        .await;
    let consent = payload(
        &cleaner
            .call(
                "evidence_retention",
                json!({"root": root, "action": "cleanup"}),
                None,
            )
            .await,
    );
    assert_eq!(
        consent["error"]["code"],
        "CF_EVIDENCE_CLEANUP_AUTHORIZATION"
    );
    let pinned = unwrap_ok(&retention_cleanup(&mut cleaner, &root).await);
    assert_eq!(pinned["deleted"], json!([]));
    std::fs::write(evidence_dir(&root).join(name), b"changed bytes").unwrap();
    let states = retention_status(&mut cleaner, &root).await;
    assert!(
        states["references"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["artifact_status"] == "corrupted")
    );
    let mut future = args;
    future["expires_at"] = json!("2026-12-19T00:02:00Z");
    let conflict = payload(&exporter.call("evidence_export", future, None).await);
    assert_eq!(
        conflict["error"]["code"],
        "CF_EVIDENCE_PUBLICATION_CONFLICT"
    );
    assert_eq!(
        std::fs::read(evidence_dir(&root).join(name)).unwrap(),
        b"changed bytes"
    );
    std::fs::remove_file(evidence_dir(&root).join(name)).unwrap();
    assert!(
        retention_status(&mut cleaner, &root).await["references"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["artifact_status"] == "missing")
    );
    exporter.close_input().await;
    cleaner.close_input().await;
    let mut denied = Session::spawn_with_env(
        &root,
        &[
            ("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE", path),
            ("CODEFORGE_ALLOW_WRITE", "0"),
        ],
    )
    .await;
    denied.initialize().await;
    let error = payload(&retention_cleanup(&mut denied, &root).await);
    assert_eq!(error["error"]["kind"], "denied");
    denied.close_input().await;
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
    let mut unsupported: Value = serde_json::from_slice(&bytes).unwrap();
    unsupported["schema_version"] = json!(99);
    // Preserve the original valid timestamp to isolate the schema check.
    std::fs::write(&bad, serde_json::to_vec(&unsupported).unwrap()).unwrap();
    let rejected = session.call("evidence_export", args.clone(), None).await;
    assert_eq!(
        payload(&rejected)["error"]["code"],
        "CF_EVIDENCE_HISTORY_INVALID"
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
    assert_eq!(summary.as_object().expect("summary").len(), 6);
    assert_eq!(summary["redaction"]["applied"], true);
    assert_eq!(summary["schema_version"], 1);
    assert_eq!(
        summary["privacy"],
        "allow-listed fields plus bounded credential redaction; not all-secret detection"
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killed_after_unlink_requires_lock_recovery_then_completes_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    let barrier = temp.path().join("deletion");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let clock_var = (
        "CODEFORGE_TEST_EVIDENCE_CLOCK_FILE",
        clock.to_str().unwrap(),
    );
    let mut victim = Session::spawn_with_env(
        &root,
        &[
            clock_var,
            ("CODEFORGE_TEST_DISPOSAL_BARRIER", barrier.to_str().unwrap()),
        ],
    )
    .await;
    victim.initialize().await;
    let export = victim
        .call_ok(
            "evidence_export",
            json!({"root": root, "destination": {"kind": "path"},
        "expires_at": "2026-12-19T00:01:00Z"}),
            None,
        )
        .await;
    std::fs::write(&clock, "2026-12-19T00:01:00Z").unwrap();
    victim.send(json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{
        "name":"evidence_retention","arguments":{"root":root,"action":"cleanup","authorize_cleanup":true}
    }})).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !barrier.with_extension("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !evidence_dir(&root)
            .join(export["artifacts"][0]["name"].as_str().unwrap())
            .exists()
    );
    let lock = root.join(".codeforge/workspace.lock");
    let token = std::fs::read_to_string(&lock).unwrap();
    assert!(token.starts_with(&format!("{}-", victim.child.id().unwrap())));
    victim.child.kill().await.unwrap();
    assert!(!victim.child.wait().await.unwrap().success());
    let mut retry = Session::spawn_with_env(&root, &[clock_var]).await;
    retry.initialize().await;
    assert_eq!(
        payload(&retention_cleanup(&mut retry, &root).await)["error"]["code"],
        "CF_WORKSPACE_BUSY"
    );
    // Operator intervention in an isolated store, after reaping the exact owner.
    // A PID or the age of a lock alone is never authority to break it.
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), token);
    std::fs::rename(lock, temp.path().join("dead-owner.lock")).unwrap();
    let recovered = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(recovered["completed"].as_array().unwrap().len(), 1);
    assert_eq!(recovered["released_bytes"], 0);
    let repeated = unwrap_ok(&retention_cleanup(&mut retry, &root).await);
    assert_eq!(repeated["completed"], json!([]));
    assert_eq!(repeated["deleted"], json!([]));
    assert_eq!(
        retention_status(&mut retry, &root).await["references"][0]["artifact_status"],
        "cleaned"
    );
    assert_eq!(manifests(&root).len(), 1);
    retry.close_input().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killed_after_lease_recovers_verified_manifest_once_and_refuses_tampering() {
    interrupted_lease(false).await;
    interrupted_lease(true).await;
}

async fn interrupted_lease(with_history: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    if with_history {
        let mut initial = Session::spawn(&root).await;
        initial.initialize().await;
        initial
            .call_ok(
                "evidence_export",
                json!({"root":root,"destination":{"kind":"path"}}),
                None,
            )
            .await;
        initial.close_input().await;
    }
    let original = manifests(&root);
    assert_eq!(original.len(), usize::from(with_history));
    let barrier = temp.path().join("leased");
    let mut victim = Session::spawn_with_env(
        &root,
        &[("CODEFORGE_TEST_LEASE_BARRIER", barrier.to_str().unwrap())],
    )
    .await;
    victim.initialize().await;
    victim
        .send(
            json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{
                "name":"evidence_export","arguments":{"root":root,"destination":{"kind":"path"},
                "expires_at":"2099-12-19T00:01:00Z"}
            }}),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !barrier.with_extension("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let lock = root.join(".codeforge/workspace.lock");
    let token = std::fs::read_to_string(&lock).unwrap();
    assert!(token.starts_with(&format!("{}-", victim.child.id().unwrap())));
    victim.child.kill().await.unwrap();
    assert!(!victim.child.wait().await.unwrap().success());
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), token);
    std::fs::rename(lock, temp.path().join("dead-owner.lock")).unwrap();
    assert_eq!(manifests(&root), original);
    let dir = evidence_dir(&root);
    let stage = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|v| v == "pending"))
        .unwrap();
    let bytes = std::fs::read(&stage).unwrap();
    let path = dir.join(format!("manifest-{}.json", &sha256_hex(&bytes)[..12]));
    let mut retry = Session::spawn(&root).await;
    retry.initialize().await;
    let args = json!({"root":root,"destination":{"kind":"path"}});
    let mut capped = args.clone();
    capped["max_retained_bytes"] = json!(0);
    let refused = retry.call("evidence_export", capped, None).await;
    assert_eq!(
        payload(&refused)["error"]["code"],
        "CF_EVIDENCE_RECOVERY_REQUIRED"
    );
    assert_eq!(std::fs::read(&stage).unwrap(), bytes);
    assert_eq!(manifests(&root), original);
    std::fs::write(&stage, b"{}").unwrap();
    let rejected = retry.call("evidence_export", args.clone(), None).await;
    assert_eq!(
        payload(&rejected)["error"]["code"],
        "CF_EVIDENCE_LIFECYCLE_INVALID"
    );
    assert_eq!(manifests(&root), original);
    std::fs::write(&stage, &bytes).unwrap();
    let next = retry.call_ok("evidence_export", args.clone(), None).await;
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let recovered = verify_manifest_against_disk(&path, &root);
    assert_eq!(next["manifest"]["prev_hash"], recovered["bundle_hash"]);
    assert_eq!(manifests(&root).len(), original.len() + 2);
    assert!(!stage.exists());
    retry.call_ok("evidence_export", args, None).await;
    assert_eq!(manifests(&root).len(), original.len() + 3);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    retry.close_input().await;
}

#[tokio::test]
async fn altered_intermediate_manifest_blocks_further_publication() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::spawn(temp.path()).await;
    session.initialize().await;
    let args = json!({"root":temp.path(),"destination":{"kind":"path"}});
    session.call_ok("evidence_export", args.clone(), None).await;
    let first = manifests(temp.path()).pop().unwrap();
    session.call_ok("evidence_export", args.clone(), None).await;
    let mut value: Value = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
    value["bundle_hash"] = json!("0".repeat(64));
    std::fs::write(&first, serde_json::to_vec(&value).unwrap()).unwrap();
    let response = session.call("evidence_export", args, None).await;
    assert_eq!(
        payload(&response)["error"]["code"],
        "CF_EVIDENCE_HISTORY_INVALID"
    );
    assert_eq!(manifests(temp.path()).len(), 2);
    let denied = retention_cleanup(&mut session, temp.path()).await;
    assert_eq!(
        payload(&denied)["error"]["code"],
        "CF_EVIDENCE_LIFECYCLE_INVALID"
    );
    assert_eq!(manifests(temp.path()).len(), 2);
    session.close_input().await;
}

#[tokio::test]
async fn a_modified_retention_clock_cannot_shorten_a_lease() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::spawn(temp.path()).await;
    session.initialize().await;
    session.call_ok("evidence_export",json!({"root":temp.path(),"destination":{"kind":"path"},"expires_at":"2099-01-01T00:00:00Z"}),None).await;
    let lease = std::fs::read_dir(evidence_dir(temp.path()))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("retention-")
        })
        .unwrap();
    let mut data: Value = serde_json::from_slice(&std::fs::read(&lease).unwrap()).unwrap();
    data["expires_at"] = json!("2098-01-01T00:00:00Z");
    std::fs::write(&lease, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
    let result = retention_cleanup(&mut session, temp.path()).await;
    assert_eq!(
        payload(&result)["error"]["code"],
        "CF_EVIDENCE_LIFECYCLE_INVALID"
    );
    verify_manifest_against_disk(&manifests(temp.path())[0], temp.path());
    session.close_input().await;
}

#[tokio::test]
async fn a_missing_duplicate_export_breaks_manifest_continuity() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::spawn(temp.path()).await;
    session.initialize().await;
    let args = json!({"root":temp.path(),"destination":{"kind":"path"}});
    let mut history = vec![];
    for _ in 0..3 {
        history.push(session.call_ok("evidence_export", args.clone(), None).await);
    }
    assert_eq!(
        history[0]["manifest"]["bundle_hash"],
        history[1]["manifest"]["bundle_hash"]
    );
    std::fs::rename(
        history[1]["manifest"]["path"].as_str().unwrap(),
        temp.path().join("held.txt"),
    )
    .unwrap();
    let result = session.call("evidence_export", args, None).await;
    assert_eq!(
        payload(&result)["error"]["code"],
        "CF_EVIDENCE_HISTORY_INVALID"
    );
    session.close_input().await;
}

#[tokio::test]
async fn retroactive_lease_cannot_expire_a_legacy_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = evidence_dir(root);
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let export = session
        .call_ok(
            "evidence_export",
            json!({"root":root,"destination":{"kind":"path"},"expires_at":"2099-01-01T00:00:00Z"}),
            None,
        )
        .await;
    let path = manifests(root).pop().unwrap();
    let mut original: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    original
        .as_object_mut()
        .unwrap()
        .remove("retention_binding");
    original
        .as_object_mut()
        .unwrap()
        .remove("prev_manifest_sha256");
    let bytes = serde_json::to_vec_pretty(&original).unwrap();
    let digest = sha256_hex(&bytes);
    let name = format!("manifest-{}.json", &digest[..12]);
    let sidecar = root.join(export["retention"]["relative_path"].as_str().unwrap());
    let mut lease: Value = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(dir.join(&name), bytes).unwrap();
    lease["manifest"] = json!(name);
    lease["manifest_sha256"] = json!(digest);
    lease["observed_at"] = json!("2001-01-01T00:00:00Z");
    lease["expires_at"] = json!("2002-01-01T00:00:00Z");
    std::fs::write(
        dir.join(format!("retention-{digest}.json")),
        serde_json::to_vec_pretty(&lease).unwrap(),
    )
    .unwrap();
    let before = disk_occupancy(root);
    let cleaned = unwrap_ok(&retention_cleanup(&mut session, root).await);
    assert_eq!(cleaned["released_bytes"], 0);
    assert_eq!(disk_occupancy(root), before);
    verify_manifest_against_disk(&dir.join(name), root);
    session.close_input().await;
}

#[tokio::test]
async fn capped_publication_reserves_space_for_the_staged_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let clock = temp.path().join("clock");
    std::fs::write(&clock, "2026-12-19T00:00:00Z").unwrap();
    let mut session = Session::spawn_with_env(
        &root,
        &[(
            "CODEFORGE_TEST_EVIDENCE_CLOCK_FILE",
            clock.to_str().unwrap(),
        )],
    )
    .await;
    session.initialize().await;
    let mut args = json!({"root":root,"destination":{"kind":"path"},"expires_at":"2099-01-01T00:00:00Z","max_retained_bytes":0});
    let failed = payload(&session.call("evidence_export", args.clone(), None).await);
    assert_eq!(failed["error"]["code"], "CF_EVIDENCE_QUOTA_EXCEEDED");
    assert!(!evidence_dir(&root).exists());
    let projected = failed["error"]["details"]["projected_bytes"]
        .as_u64()
        .unwrap();
    args["max_retained_bytes"] = json!(projected);
    session.call_ok("evidence_export", args, None).await;
    let manifest = manifests(&root).pop().unwrap();
    assert_eq!(
        projected,
        disk_occupancy(&root) + std::fs::metadata(manifest).unwrap().len()
    );
    session.close_input().await;
}

#[tokio::test]
async fn explicit_operations_survive_restart_and_never_lend_results() {
    let temp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fast_command(root);
    std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let start = json!({"root":root,"start_operation":true});
    let a = session
        .call_ok("project_inspect", start.clone(), None)
        .await["operation_id"]
        .clone();
    let b = session.call_ok("project_inspect", start, None).await["operation_id"].clone();
    assert!(a.is_string() && b.is_string() && a != b);
    let preview = |id: &Value, n: u32| json!({"root":root,"operation_id":id,"source":{"kind":"edits","edits":[{"path":"a.py","replacement":format!("x = {n}\n")}] }});
    let apply = |id: &Value, p: &Value| json!({"root":root,"operation_id":id,"preview_id":p});
    let plan = |id: &Value| json!({"root":root,"full":false,"operation_id":id});
    let run =
        |id: &Value, h: &Value| json!({"root":root,"full":false,"operation_id":id,"plan_hash":h});
    let export = |id: &Value| json!({"root":root,"operation_id":id});
    let first = session
        .call_ok("change_preview", preview(&a, 2), None)
        .await;
    assert_eq!(first["operation_state"], "memory");
    let p = &first["preview_id"];
    let bpreview = session
        .call_ok("change_preview", preview(&b, 99), None)
        .await;
    assert_ne!(*p, bpreview["preview_id"]);
    let hp = session.call_ok("verification_plan", plan(&a), None).await;
    let hash = &hp["plan_hash"];
    assert_ne!(
        *hash,
        session.call_ok("verification_plan", plan(&b), None).await["plan_hash"]
    );
    for (tool, args, meta) in [
        ("change_apply", apply(&b, p), None),
        ("change_apply", json!({"root":root,"preview_id":p}), None),
        ("change_apply", apply(&a, p), Some("competing")),
        ("verification_run", run(&b, hash), None),
        (
            "evidence_export",
            json!({"root":other.path(),"operation_id":a}),
            None,
        ),
        (
            "evidence_export",
            json!({"root":root,"operation_id":"bad"}),
            None,
        ),
    ] {
        assert_eq!(payload(&session.call(tool, args, meta).await)["ok"], false);
    }
    assert!(!root.join(".codeforge").exists());
    let config = root.join(".codeforge.toml");
    let original = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        original.replace("timeout_secs = 30", "timeout_secs = 31"),
    )
    .unwrap();
    let mismatch = payload(&session.call("verification_run", run(&a, hash), None).await);
    assert_eq!(mismatch["error"]["code"], "CF_VERIFY_PLAN_MISMATCH");
    std::fs::write(config, original).unwrap();
    assert!(!root.join(".codeforge").exists());
    let pre = session
        .call_ok("verification_run", run(&a, hash), None)
        .await;
    assert_eq!(pre["source_unchanged"], true);
    let committed = session.call_ok("change_apply", apply(&a, p), None).await;
    assert_eq!(committed["replayed"], false);
    assert_eq!(std::fs::read(root.join("a.py")).unwrap(), b"x = 2\n");
    let stale = session.call_ok("evidence_export", export(&a), None).await;
    assert!(stale["correlation"]["verification"].is_null());
    assert_eq!(stale["correlation"]["executions"][0]["current"], false);
    let other_chain = session.call_ok("evidence_export", export(&b), None).await;
    assert_eq!(other_chain["correlation"]["transactions"], json!([]));
    assert_eq!(other_chain["correlation"]["executions"], json!([]));
    let after = session
        .call_ok("verification_run", run(&a, hash), None)
        .await;
    let again = session
        .call_ok("verification_run", run(&a, hash), None)
        .await;
    assert_ne!(after["execution_id"], again["execution_id"]);
    assert_eq!(again["results"][0]["status"], "passed");
    session.close_input().await;
    let mut denied = Session::spawn_with_env(root, &[("CODEFORGE_ALLOW_WRITE", "0")]).await;
    denied.initialize().await;
    assert_eq!(
        payload(&denied.call("change_apply", apply(&a, p), None).await)["ok"],
        false
    );
    denied.close_input().await;

    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let replay = session.call_ok("change_apply", apply(&a, p), None).await;
    assert_eq!(replay["transaction_id"], committed["transaction_id"]);
    assert_eq!(replay["replayed"], true);
    let mut to_disk = export(&a);
    to_disk["destination"] = json!({"kind":"path"});
    let saved = session.call_ok("evidence_export", to_disk, None).await;
    let path = Path::new(saved["manifest"]["path"].as_str().unwrap());
    let disk = verify_manifest_against_disk(path, root);
    let chain = &disk["correlation"];
    assert_eq!(chain["missing"], json!([]));
    assert_eq!(chain["executions"].as_array().unwrap().len(), 3);
    assert_eq!(
        chain["executions"][1]["content_hash"],
        chain["executions"][2]["prev_hash"]
    );
    assert_eq!(chain["verification"]["execution_id"], again["execution_id"]);
    assert_eq!(
        chain["transactions"][0]["evidence_id"],
        committed["evidence_id"]
    );
    let p2 = session
        .call_ok("change_preview", preview(&a, 3), None)
        .await;
    let second = session
        .call_ok("change_apply", apply(&a, &p2["preview_id"]), None)
        .await;
    let stale = session.call_ok("evidence_export", export(&a), None).await;
    assert_eq!(
        stale["correlation"]["transactions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(stale["correlation"]["verification"].is_null());
    assert_eq!(stale["correlation"]["executions"][2]["current"], false);
    // The restarted session must issue a fresh plan before running it.
    let refreshed = session.call_ok("verification_plan", plan(&a), None).await;
    let hash = &refreshed["plan_hash"];
    let latest = session
        .call_ok("verification_run", run(&a, hash), None)
        .await;
    let claim = |tx: &Value| json!({"root":root,"operation_id":a,"correlation":{"transaction_id":tx,"plan_hash":hash}});
    assert_eq!(
        payload(
            &session
                .call("evidence_export", claim(&committed["transaction_id"]), None)
                .await
        )["ok"],
        false
    );
    let bound = session
        .call_ok("evidence_export", claim(&second["transaction_id"]), None)
        .await;
    assert_eq!(
        bound["correlation"]["verification"]["execution_id"],
        latest["execution_id"]
    );
    let tx = second["transaction_id"].as_str().unwrap();
    let manager = codeforge_transform::TransactionManager::new(root).unwrap();
    manager.undo(tx).unwrap();
    assert!(
        manager
            .history_path(tx)
            .with_extension("revocation")
            .exists()
    );
    let undone = session.call_ok("evidence_export", export(&a), None).await;
    assert!(undone["correlation"]["verification"].is_null());
    assert!(
        undone["correlation"]["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["status"] == "revoked")
    );
    let receipt_dir = root
        .join(".codeforge/history/operations")
        .join(a.as_str().unwrap());
    let mut receipts: Vec<_> = std::fs::read_dir(receipt_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "run"))
        .collect();
    receipts.sort();
    assert_eq!(receipts.len(), 4);
    let mut false_pair = export(&a);
    false_pair["correlation"] = json!({"preview_id":p,"transaction_id":tx});
    assert_eq!(
        payload(&session.call("evidence_export", false_pair, None).await)["ok"],
        false
    );
    let tail = std::fs::read(&receipts[3]).unwrap();
    std::fs::remove_file(&receipts[3]).unwrap();
    let incomplete = session.call_ok("evidence_export", export(&a), None).await;
    assert_eq!(
        incomplete["correlation"]["executions"][3]["receipt"],
        "unconfirmed"
    );
    assert!(incomplete["correlation"]["verification"].is_null());
    std::fs::write(&receipts[3], tail).unwrap();
    let original = std::fs::read(&receipts[1]).unwrap();
    let mut altered: Value = serde_json::from_slice(&original).unwrap();
    altered["summary"]["passed"] = json!(99);
    std::fs::write(&receipts[1], serde_json::to_vec(&altered).unwrap()).unwrap();
    let bad = payload(&session.call("evidence_export", export(&a), None).await);
    assert_eq!(bad["error"]["code"], "CF_EVIDENCE_CORRUPTED");
    std::fs::remove_file(&receipts[1]).unwrap();
    assert_eq!(
        payload(&session.call("evidence_export", export(&a), None).await)["ok"],
        false
    );
    session.close_input().await;
}

#[tokio::test]
async fn operation_cancellation_has_a_durable_non_passing_receipt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    #[cfg(windows)]
    let args = r#"["-n","21","127.0.0.1"]"#;
    #[cfg(unix)]
    let args = r#"["-c","sleep 20"]"#;
    std::fs::write(
        root.join(".codeforge.toml"),
        format!(
            "[commands.syntax]\nprogram = \"{}\"\nargs = {args}\ncwd = \".\"\ntimeout_secs = 90\n",
            program_list()
        ),
    )
    .unwrap();
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let plan = session
        .call_ok(
            "verification_plan",
            json!({"root":root,"start_operation":true,"full":false}),
            None,
        )
        .await;
    let op = &plan["operation_id"];
    assert!(!root.join(".codeforge").exists());
    let id = json!(41);
    session.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"verification_run","arguments":{
        "root":root,"operation_id":op,"plan_hash":plan["plan_hash"],"full":false}}})).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    session.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id,"reason":"cancel test"}})).await;
    let result = unwrap_ok(&session.read_response(&id).await);
    assert_eq!(result["results"][0]["status"], "cancelled");
    assert_eq!(result["summary"]["passed"], 0);
    session.close_input().await;
    let mut restarted = Session::spawn(root).await;
    restarted.initialize().await;
    let export = restarted
        .call_ok(
            "evidence_export",
            json!({"root":root,"operation_id":op}),
            None,
        )
        .await;
    assert_eq!(
        export["correlation"]["verification"]["execution_id"],
        result["execution_id"]
    );
    assert_eq!(
        export["correlation"]["verification"]["summary"]["cancelled"],
        1
    );
    assert!(
        export["missing"]
            .as_array()
            .unwrap()
            .contains(&json!("TestVerified"))
    );
    restarted.close_input().await;
}

#[tokio::test]
async fn built_in_syntax_is_selected_without_a_configured_command() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
    let mut session = Session::spawn(root).await;
    session.initialize().await;
    let plan = session
        .call_ok(
            "verification_plan",
            json!({"root":root,"start_operation":true,"full":false}),
            None,
        )
        .await;
    assert_eq!(plan["slots"][0]["selected"], true);
    assert!(
        plan["slots"][0]["rationale"]
            .as_str()
            .unwrap()
            .contains("built-in")
    );
    let run=session.call_ok("verification_run",json!({"root":root,"operation_id":plan["operation_id"],"full":false,"plan_hash":plan["plan_hash"]}),None).await;
    assert_eq!(run["results"][0]["status"], "passed");
    assert_eq!(plan["slots"][0]["id"], run["results"][0]["id"]);
    session.close_input().await;
}
