//! CN-03 acceptance for the MCP stdio transport against the real server binary.
//!
//! Everything here runs without an external agent: a long verification command is
//! started through a genuine stdio subprocess, cancelled mid-flight, and the test
//! asserts prompt termination, honest reporting, continued service, and teardown
//! when the client disconnects.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const RUN_SECONDS: u64 = 20;
const CANCEL_ALLOWANCE: Duration = Duration::from_secs(10);

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    parked: Vec<Value>,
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
            // A trusted session grant, exactly as a host would provide one. The
            // repository's own policy file is never the authority here.
            .env("CODEFORGE_ALLOW_EXECUTE", "1")
            .env("CODEFORGE_ALLOW_WRITE", "1")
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
            parked: Vec::new(),
        }
    }

    async fn send(&mut self, message: Value) {
        let line = serde_json::to_string(&message).expect("serialize");
        let stdin = self.stdin.as_mut().expect("stdin pipe");
        stdin
            .write_all(line.as_bytes())
            .await
            .expect("write request");
        stdin.write_all(b"\n").await.expect("write newline");
        stdin.flush().await.expect("flush");
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        id
    }

    async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await;
    }

    /// Reads the response for `id`, keeping any other message that arrives first.
    async fn response(&mut self, id: &Value, budget: Duration) -> Value {
        if let Some(position) = self
            .parked
            .iter()
            .position(|message| message.get("id") == Some(id))
        {
            return self.parked.remove(position);
        }
        let deadline = Instant::now() + budget;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut line = String::new();
            let read = tokio::time::timeout(left, self.stdout.read_line(&mut line))
                .await
                .expect("read within budget")
                .expect("stdout read");
            if read == 0 {
                panic!("the server closed the stream before answering id {id}");
            }
            let message: Value =
                serde_json::from_str(&line).expect("each response is one intact JSON line");
            if message.get("id") == Some(id) {
                return message;
            }
            self.parked.push(message);
        }
    }

    async fn close_input(&mut self) {
        // Dropping the handle is what closes the pipe. `shutdown` on a child's
        // stdin is a no-op on Windows, so the server would keep waiting for input
        // that can never arrive and never exit.
        drop(self.stdin.take());
        tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .expect("the server exits after the client disconnects")
            .expect("clean exit");
    }
}

/// The tool envelope is carried as JSON text inside the MCP content block.
fn envelope(response: &Value) -> Value {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("content text missing in {response}"));
    serde_json::from_str(text).expect("envelope is JSON")
}

#[cfg(unix)]
fn program_list() -> &'static str {
    "sh"
}

#[cfg(windows)]
fn program_list() -> &'static str {
    "ping"
}

/// A command that keeps running for about `RUN_SECONDS`. On unix the loop runs in
/// a detached descendant that writes one heartbeat line per second, so a kill that
/// stops only the direct child is still observable.
#[cfg(unix)]
fn write_long_command(root: &Path) {
    let script = format!(
        "for i in $(seq 1 {RUN_SECONDS}); do echo $i >> heartbeat.log; sleep 1; done & wait"
    );
    let config = format!(
        "[commands.syntax]\nprogram = \"sh\"\nargs = [\"-c\", \"{script}\"]\ncwd = \".\"\ntimeout_secs = 300\n"
    );
    std::fs::write(root.join(".codeforge.toml"), &config).expect("write config");
}

#[cfg(windows)]
fn write_long_command(root: &Path) {
    let config = format!(
        "[commands.syntax]\nprogram = \"ping\"\nargs = [\"-n\", \"{}\", \"127.0.0.1\"]\ncwd = \".\"\ntimeout_secs = 300\n",
        RUN_SECONDS + 1
    );
    std::fs::write(root.join(".codeforge.toml"), &config).expect("write config");
}

#[cfg(unix)]
fn heartbeat_lines(workspace: &Path) -> usize {
    match std::fs::read_to_string(workspace.join("heartbeat.log")) {
        Ok(content) => content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        Err(_) => 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_running_tool_call_over_stdio_terminates_it_and_keeps_serving() {
    let dir = tempfile::tempdir().expect("workspace");
    write_long_command(dir.path());
    let root = dir.path().to_string_lossy().into_owned();
    let mut session = Session::spawn(dir.path()).await;

    let init_id = session
        .request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "stdio-acceptance" },
            }),
        )
        .await;
    let init = session.response(&init_id, Duration::from_secs(30)).await;
    assert_eq!(
        init["result"]["protocolVersion"],
        json!("2024-11-05"),
        "handshake must agree on the advertised protocol version"
    );
    session.notify("notifications/initialized", json!({})).await;

    let call_id = session
        .request(
            "tools/call",
            json!({ "name": "verification_run", "arguments": { "root": root, "full": false } }),
        )
        .await;

    // The long call is in flight, so a second request proves intake no longer
    // waits for the first response.
    let list_id = session.request("tools/list", json!({})).await;
    let list = session.response(&list_id, CANCEL_ALLOWANCE).await;
    assert_eq!(
        list["result"]["tools"]
            .as_array()
            .expect("tools array")
            .len(),
        13,
        "tools/list must answer while another call is running"
    );

    // Give the child process time to start so cancellation is genuinely in-flight.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let started = Instant::now();
    session
        .notify(
            "notifications/cancelled",
            json!({ "requestId": call_id, "reason": "user aborted" }),
        )
        .await;
    let response = session.response(&call_id, CANCEL_ALLOWANCE).await;
    let cancel_to_answer = started.elapsed();
    let payload = envelope(&response);
    let results = payload["data"]["results"]
        .as_array()
        .unwrap_or_else(|| panic!("results array missing in {payload}"));
    let syntax = results
        .iter()
        .find(|check| check["id"] == json!("syntax"))
        .cloned()
        .unwrap_or_else(|| panic!("syntax slot missing from {payload}"));
    assert_eq!(
        syntax["reason"],
        json!("cancelled"),
        "an aborted run must be reported as cancelled, not passed or unavailable"
    );
    assert_eq!(
        payload["data"]["summary"]["passed"],
        json!(0),
        "a cancelled command must never be counted as a pass"
    );
    let duration_ms = response["result"]["_meta"]["duration_ms"]
        .as_u64()
        .unwrap_or_default();
    assert!(
        duration_ms >= 1_000,
        "the call must have been running when it was cancelled, took {duration_ms}ms"
    );
    assert!(
        cancel_to_answer < CANCEL_ALLOWANCE,
        "cancellation must stop the run well before its {RUN_SECONDS}s runtime, took {cancel_to_answer:?}"
    );

    #[cfg(unix)]
    {
        let at_cancel = heartbeat_lines(dir.path());
        tokio::time::sleep(Duration::from_secs(3)).await;
        let after = heartbeat_lines(dir.path());
        assert!(
            at_cancel > 0 && at_cancel < RUN_SECONDS as usize,
            "the descendant loop should still be mid-run at cancellation, saw {at_cancel}"
        );
        assert_eq!(
            at_cancel, after,
            "the descendant heartbeat must stop with the cancelled command, saw {after}"
        );
    }

    // The stream stays usable for later requests.
    let inspect_id = session
        .request(
            "tools/call",
            json!({ "name": "project_inspect", "arguments": { "root": root } }),
        )
        .await;
    let inspect = session.response(&inspect_id, CANCEL_ALLOWANCE).await;
    assert_eq!(
        inspect["error"],
        Value::Null,
        "a later request must still be served: {inspect}"
    );
    assert_eq!(
        envelope(&inspect)["ok"],
        json!(true),
        "project_inspect must succeed after a cancelled sibling call"
    );

    session.close_input().await;
}
