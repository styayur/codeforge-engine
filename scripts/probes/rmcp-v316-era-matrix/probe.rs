//! Observes client-era outcomes against one CodeForge MCP stdio binary.
//! Usage: probe <codeforge-mcp-exe> <empty-fixture-directory>; prints one JSON object.

use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient,
    model::{
        CallToolRequestParams, ClientConfig, ClientJsonRpcMessage, ProtocolVersion,
        ServerJsonRpcMessage,
    },
    object,
    transport::{TokioChildProcess, Transport},
};
use serde_json::{Value, json};
use std::{
    error::Error,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<(&'static str, Value)>>>);

struct Traced(TokioChildProcess, Trace);

impl Transport<RoleClient> for Traced {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: ClientJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let value = serde_json::to_value(&item).unwrap();
        let trace = self.1.clone();
        let sent = self.0.send(item);
        async move {
            sent.await?;
            trace.0.lock().unwrap().push(("out", value));
            Ok(())
        }
    }

    async fn receive(&mut self) -> Option<ServerJsonRpcMessage> {
        let item = self.0.receive().await?;
        self.1
            .0
            .lock()
            .unwrap()
            .push(("in", serde_json::to_value(&item).unwrap()));
        Some(item)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.0.close().await
    }
}

fn command(server: &Path, workspace: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(server);
    command
        .kill_on_drop(true)
        .env("CODEFORGE_ALLOW_EXECUTE", "0")
        .env("CODEFORGE_ALLOW_WRITE", "0")
        .env("CODEFORGE_GRANT_WORKSPACES", workspace);
    command
}

fn wire(trace: &Trace) -> Vec<Value> {
    trace
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(direction, message)| {
            json!({
                "direction": direction,
                "method": message.get("method"),
                "error_code": message.pointer("/error/code"),
                "result_protocol_version": message.pointer("/result/protocolVersion"),
            })
        })
        .collect()
}

fn legacy_client(version: Option<ProtocolVersion>) -> ClientConfig {
    let mut config = ClientConfig::default();
    if let Some(version) = version {
        config.protocol_version = version;
    }
    config
}

async fn sdk_row(
    label: &str,
    client: ClientConfig,
    lifecycle: ClientLifecycleMode,
    server: &Path,
    workspace: &Path,
) -> Result<Value, Box<dyn Error>> {
    let requested = serde_json::to_value(&client.protocol_version)?;
    let trace = Trace::default();
    let transport = Traced(
        TokioChildProcess::new(command(server, workspace))?,
        trace.clone(),
    );
    let started = tokio::time::timeout(
        Duration::from_secs(20),
        client.serve_with_lifecycle(transport, lifecycle),
    )
    .await;
    let mut row = json!({"row": label, "initialize_protocol_version": requested});
    match started {
        Err(_) => row["outcome"] = json!("timeout"),
        Ok(Err(error)) => {
            row["outcome"] = json!("fails");
            row["error"] = json!(format!("{error:?}").chars().take(400).collect::<String>());
        }
        Ok(Ok(running)) => {
            let info = running.peer_info().ok_or("missing peer info")?;
            row["outcome"] = json!("works");
            row["negotiated"] = serde_json::to_value(&info.protocol_version)?;
            let deadline = Duration::from_secs(20);
            let tools = tokio::time::timeout(deadline, running.list_all_tools()).await??;
            row["listed_tools"] = json!(tools.len());
            let inspect = tokio::time::timeout(
                deadline,
                running.call_tool(
                    CallToolRequestParams::new("project_inspect")
                        .with_arguments(object!({"root": workspace, "max_files": 8})),
                ),
            )
            .await??;
            row["inspect_is_error"] = json!(inspect.is_error);
            tokio::time::timeout(deadline, running.cancel()).await??;
        }
    }
    row["wire"] = json!(wire(&trace));
    Ok(row)
}

/// A modern-only client that skips `server/discover` and sends a self-describing request.
fn inline_modern_row(server: &Path, workspace: &Path) -> Result<Value, Box<dyn Error>> {
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "era-matrix-probe", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":meta}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"project_inspect","arguments":{"root":workspace,"max_files":8},"_meta":meta}}),
    ];
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Reap(
        std::process::Command::new(server)
            .env("CODEFORGE_ALLOW_EXECUTE", "0")
            .env("CODEFORGE_ALLOW_WRITE", "0")
            .env("CODEFORGE_GRANT_WORKSPACES", workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut stdin = child.0.stdin.take().ok_or("stdin")?;
    let stdout = child.0.stdout.take().ok_or("stdout")?;
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut responses = Vec::new();
    for request in &requests {
        writeln!(stdin, "{request}")?;
        stdin.flush()?;
        let response = match received.recv_timeout(Duration::from_secs(10)) {
            Ok(line) => {
                let value: Value = serde_json::from_str(&line)?;
                json!({
                    "method": request["method"],
                    "error_code": value.pointer("/error/code"),
                    "has_result": value.get("result").is_some(),
                    "listed_tools": value.pointer("/result/tools").and_then(Value::as_array).map(Vec::len),
                    "is_error": value.pointer("/result/isError"),
                })
            }
            Err(_) => json!({"method": request["method"], "silent": true}),
        };
        responses.push(response);
    }
    drop(stdin);
    drop(child);
    Ok(json!({"row": "modern_inline_without_discover", "responses": responses}))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let server = PathBuf::from(args.next().ok_or("server path required")?).canonicalize()?;
    let workspace =
        PathBuf::from(args.next().ok_or("fixture workspace required")?).canonicalize()?;
    let modern = vec![ProtocolVersion::V_2026_07_28];
    let rows = vec![
        sdk_row(
            "legacy_initialize_2024_11_05",
            legacy_client(Some(ProtocolVersion::V_2024_11_05)),
            ClientLifecycleMode::Initialize,
            &server,
            &workspace,
        )
        .await?,
        sdk_row(
            "legacy_initialize_2025_11_25",
            legacy_client(Some(ProtocolVersion::V_2025_11_25)),
            ClientLifecycleMode::Initialize,
            &server,
            &workspace,
        )
        .await?,
        sdk_row(
            "initialize_with_sdk_default_version",
            legacy_client(None),
            ClientLifecycleMode::Initialize,
            &server,
            &workspace,
        )
        .await?,
        sdk_row(
            "dual_era_auto_legacy_2024_11_05",
            legacy_client(None),
            ClientLifecycleMode::Auto {
                preferred_versions: modern.clone(),
                legacy_version: Some(ProtocolVersion::V_2024_11_05),
            },
            &server,
            &workspace,
        )
        .await?,
        sdk_row(
            "dual_era_auto_sdk_default_legacy",
            legacy_client(None),
            ClientLifecycleMode::Auto {
                preferred_versions: modern.clone(),
                legacy_version: None,
            },
            &server,
            &workspace,
        )
        .await?,
        sdk_row(
            "modern_only_discover",
            legacy_client(None),
            ClientLifecycleMode::Discover {
                preferred_versions: modern,
            },
            &server,
            &workspace,
        )
        .await?,
        inline_modern_row(&server, &workspace)?,
    ];
    println!("{}", serde_json::to_string_pretty(&json!({"rows": rows}))?);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--require-dual-era")) {
        for (index, row) in rows.iter().take(6).enumerate() {
            let expected = if index < 3 {
                "2024-11-05"
            } else {
                "2026-07-28"
            };
            assert_eq!(row["outcome"], "works");
            assert_eq!(row["negotiated"], expected);
            assert_eq!(row["listed_tools"], 13);
            assert_eq!(row["inspect_is_error"], false);
            if index >= 3 {
                let wire = row["wire"].as_array().unwrap();
                assert!(wire.iter().any(|v| v["method"] == "server/discover"));
                assert!(!wire.iter().any(|v| v["method"] == "initialize"));
            }
        }
        assert_eq!(rows[6]["responses"][0]["listed_tools"], 13);
        assert_eq!(rows[6]["responses"][1]["is_error"], false);
    }
    Ok(())
}
