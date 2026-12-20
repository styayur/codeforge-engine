use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient,
    model::{
        CallToolRequest, CallToolRequestParams, ClientJsonRpcMessage, ClientRequest,
        ProtocolVersion, ServerJsonRpcMessage,
    },
    object,
    service::PeerRequestOptions,
    transport::{TokioChildProcess, Transport},
};
use serde_json::Value;
use std::{
    error::Error,
    path::PathBuf,
    sync::{Arc, Mutex},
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(20), run()).await??;
    Ok(())
}

async fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let server = PathBuf::from(args.next().ok_or("server path required")?).canonicalize()?;
    let workspace =
        PathBuf::from(args.next().ok_or("fixture workspace required")?).canonicalize()?;
    let missing = workspace.join("absent-probe-subdirectory");
    assert!(!missing.exists());
    use std::io::Write;
    std::fs::File::create_new(workspace.join(".codeforge.toml"))?.write_all(
        b"[commands.syntax]\nprogram = \"ping\"\nargs = [\"-n\", \"21\", \"127.0.0.1\"]\ncwd = \".\"\ntimeout_secs = 60\n",
    )?;
    let transport = || {
        let mut command = tokio::process::Command::new(&server);
        command
            .env("CODEFORGE_ALLOW_EXECUTE", "1")
            .env("CODEFORGE_ALLOW_WRITE", "0")
            .env("CODEFORGE_ALLOW_PROGRAMS", "ping")
            .env("CODEFORGE_GRANT_WORKSPACES", &workspace);
        TokioChildProcess::new(command)
    };
    let trace = Trace::default();
    let modern_only = ()
        .serve_with_lifecycle(
            transport()?,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await;
    match modern_only {
        Ok(_) => return Err("modern discovery unexpectedly succeeded".into()),
        Err(error) => {
            println!("modern-only: {error:?}");
            assert!(format!("{error:?}").contains("-32601"));
        }
    }
    let client = ()
        .serve_with_lifecycle(
            Traced(transport()?, trace.clone()),
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                legacy_version: Some(ProtocolVersion::V_2024_11_05),
            },
        )
        .await?;
    let info = client.peer_info().ok_or("missing initialize result")?;
    let version = serde_json::to_value(&info.protocol_version)?;
    println!("negotiated: {version}");
    assert_eq!(version, "2024-11-05");
    let (tools, good, bad) = tokio::join!(
        client.list_all_tools(),
        client.call_tool(
            CallToolRequestParams::new("project_inspect")
                .with_arguments(object!({"root": workspace, "max_files": 8}))
        ),
        client.call_tool(
            CallToolRequestParams::new("project_inspect")
                .with_arguments(object!({"root": missing, "max_files": 8}))
        ),
    );
    let tools = tools?;
    assert!(tools.iter().any(|tool| tool.name == "project_inspect"));
    println!("listed tools: {}", tools.len());
    assert_ne!(good?.is_error, Some(true));
    let bad = serde_json::to_value(bad?)?;
    assert_eq!(bad["isError"], true);
    println!("same connection: list, successful inspect, tool error");
    let slow = client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(
                CallToolRequestParams::new("verification_run")
                    .with_arguments(object!({"root": workspace, "full": false})),
            )),
            PeerRequestOptions::no_options(),
        )
        .await?;
    let id = serde_json::to_value(&slow.id)?;
    let listed = tokio::time::timeout(Duration::from_secs(3), client.list_all_tools()).await??;
    assert_eq!(listed.len(), tools.len());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !trace
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(dir, v)| *dir == "in" && v["id"] == id)
    );
    slow.cancel(Some("SDK acceptance probe".into())).await?;
    let payload = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let Some(frame) = trace
                .0
                .lock()
                .unwrap()
                .iter()
                .find_map(|(dir, v)| (*dir == "in" && v["id"] == id).then(|| v.clone()))
            {
                return serde_json::from_str::<Value>(
                    frame["result"]["content"][0]["text"]
                        .as_str()
                        .expect("tool envelope"),
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert_eq!(payload["data"]["summary"]["passed"], 0);
    assert!(
        payload["data"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "syntax" && r["reason"] == "cancelled")
    );
    assert!(trace.0.lock().unwrap().iter().any(|(dir, v)| *dir == "out"
        && v["method"] == "notifications/cancelled"
        && v["params"]["requestId"] == id));
    println!(
        "request {id}: concurrent list, matching cancel notification, cancelled syntax with zero passes"
    );
    let recovered = client
        .call_tool(
            CallToolRequestParams::new("project_inspect")
                .with_arguments(object!({"root": workspace})),
        )
        .await?;
    assert_ne!(recovered.is_error, Some(true));
    println!("same connection survived cancellation");
    client.cancel().await?;
    Ok(())
}
