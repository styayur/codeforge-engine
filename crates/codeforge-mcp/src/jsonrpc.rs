//! JSON-RPC 2.0 message types and the newline-delimited stdio transport.
//!
//! A message is read, dispatched and written by three cooperating parts: the
//! intake loop on the caller's task, one task per in-flight request, and a
//! single writer task that owns the output stream. Splitting them this way is
//! what lets `notifications/cancelled` reach a tool call that is still waiting
//! on a child process, while each response stays one intact line.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

/// Largest single frame accepted from a client, in bytes.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Tool calls that run at the same time; further requests wait for a permit.
const MAX_CONCURRENT_REQUESTS: usize = 8;
/// Requests accepted while every permit is busy, before the server answers busy.
const MAX_QUEUED_REQUESTS: usize = 64;
/// How long shutdown waits for in-flight requests before dropping them.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Request {
    pub id: Option<Value>,
    pub method: String,
    pub params: Option<Value>,
}

impl Request {
    pub fn parse(line: &str) -> Result<Option<Self>, ParseFailure> {
        if line.trim().is_empty() {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(line).map_err(|error| ParseFailure {
            id: None,
            code: -32700,
            details: error.to_string(),
        })?;
        let Some(object) = value.as_object() else {
            return Err(ParseFailure {
                id: None,
                code: -32600,
                details: "request must be a JSON object".to_owned(),
            });
        };
        // A null id cannot address a response, so it is read as a notification
        // instead of a request that would be answered with `"id": null`.
        let id = object.get("id").filter(|id| !id.is_null()).cloned();
        if id
            .as_ref()
            .is_some_and(|id| !id.is_string() && !id.is_i64() && !id.is_u64())
        {
            return Err(ParseFailure {
                id: None,
                code: -32600,
                details: "request id must be an integer or string".into(),
            });
        }
        if let Some(version) = object.get("jsonrpc")
            && version != "2.0"
        {
            return Err(ParseFailure {
                id,
                code: -32600,
                details: "jsonrpc must be \"2.0\"".to_owned(),
            });
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Err(ParseFailure {
                id,
                code: -32600,
                details: "missing string method".to_owned(),
            });
        };
        Ok(Some(Self {
            id,
            method: method.to_owned(),
            params: object.get("params").cloned(),
        }))
    }

    /// A message with no addressable id must never be answered.
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

#[derive(Debug)]
pub struct ParseFailure {
    pub id: Option<Value>,
    pub code: i64,
    pub details: String,
}

pub fn success(id: Value, result: impl serde::Serialize) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

pub fn error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message, "data": data },
    })
}

pub async fn run_stdio<F, Fut>(handle: F) -> std::io::Result<()>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Value>> + Send + 'static,
{
    let reader = BufReader::new(tokio::io::stdin());
    run_stream(reader, tokio::io::stdout(), handle).await
}

/// Serves one newline-delimited JSON-RPC 2.0 stream pair until the client closes
/// input, the output stream fails, or a fatal read error occurs.
pub async fn run_stream<R, W, F, Fut>(mut reader: R, writer: W, handle: F) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Value>> + Send + 'static,
{
    let handle = Arc::new(handle);
    let (out_tx, out_rx) = mpsc::channel::<String>(MAX_QUEUED_REQUESTS);
    // The writer owns the only sender: when it returns, intake stops, so a dead
    // output pipe cannot leave the server reading requests it will never answer.
    let (shutdown_tx, mut shutdown_rx) = watch::channel(());
    let writer_task = tokio::spawn(write_responses(BufWriter::new(writer), out_rx, shutdown_tx));
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let queued = Arc::new(AtomicUsize::new(0));
    let mut tasks = JoinSet::new();
    let mut read_failure: Option<std::io::Error> = None;

    loop {
        // Reap completed tasks throughout a long-lived connection.
        while tasks.try_join_next().is_some() {}
        let frame = tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                let _ = changed;
                break;
            }
            result = read_frame(&mut reader) => match result {
                Ok(frame) => frame,
                Err(error) => {
                    read_failure = Some(error);
                    break;
                }
            },
        };
        match frame {
            Frame::End => break,
            Frame::Oversize => control_reply(
                &out_tx,
                error(
                    Value::Null,
                    -32600,
                    "Frame exceeds the transport size limit",
                    Some(serde_json::json!({ "max_bytes": MAX_FRAME_BYTES })),
                ),
            )
            .inspect_err(|_| {
                tasks.abort_all();
                writer_task.abort();
            })?,
            Frame::Text(text) => match Request::parse(&text) {
                Ok(None) => {}
                Ok(Some(request)) if request.is_notification() => {
                    // A notification is answered by nothing, so it runs inline and
                    // stays ahead of the requests already queued for a permit.
                    let response = handle(request).await;
                    debug_assert!(response.is_none(), "notifications must not answer");
                }
                Ok(Some(request)) => {
                    spawn_request(request, &handle, &out_tx, &permits, &queued, &mut tasks)
                        .inspect_err(|_| {
                            tasks.abort_all();
                            writer_task.abort();
                        })?;
                }
                Err(failure) => control_reply(
                    &out_tx,
                    error(
                        failure.id.unwrap_or(Value::Null),
                        failure.code,
                        &failure.details,
                        None,
                    ),
                )
                .inspect_err(|_| {
                    tasks.abort_all();
                    writer_task.abort();
                })?,
            },
        }
    }

    // Intake is closed, but responses already produced must still reach the
    // client, so the writer stays alive until every sender is dropped.
    drop(out_tx);
    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() || tokio::time::timeout(left, tasks.join_next()).await.is_err() {
            break;
        }
        if tasks.is_empty() {
            break;
        }
    }
    // Dropping the set aborts whatever is still running; each tool call holds its
    // own drop guards, so an aborted call releases the workspace lock it took.
    drop(tasks);

    let write_failure = match tokio::time::timeout(SHUTDOWN_GRACE, writer_task).await {
        Ok(Ok(failure)) => failure,
        Ok(Err(join)) => Some(std::io::Error::other(format!(
            "response writer stopped: {join}"
        ))),
        Err(_elapsed) => Some(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "response writer did not finish within the shutdown grace",
        )),
    };
    if let Some(error) = read_failure {
        return Err(error);
    }
    match write_failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Frame {
    End,
    Oversize,
    Text(String),
}

/// Reads one newline-delimited frame without buffering an unbounded line.
async fn read_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Frame> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut oversize = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if bytes.is_empty() && !oversize {
                return Ok(Frame::End);
            }
            break;
        }
        match chunk.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                if !oversize {
                    bytes.extend_from_slice(&chunk[..index]);
                }
                reader.consume(index + 1);
                break;
            }
            None => {
                let length = chunk.len();
                if !oversize {
                    bytes.extend_from_slice(chunk);
                    if bytes.len() > MAX_FRAME_BYTES {
                        oversize = true;
                        bytes.clear();
                    }
                }
                reader.consume(length);
            }
        }
    }
    if oversize {
        return Ok(Frame::Oversize);
    }
    Ok(Frame::Text(String::from_utf8_lossy(&bytes).into_owned()))
}

struct Queued(Arc<AtomicUsize>);

impl Drop for Queued {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn spawn_request<F, Fut>(
    request: Request,
    handle: &Arc<F>,
    out_tx: &mpsc::Sender<String>,
    permits: &Arc<Semaphore>,
    queued: &Arc<AtomicUsize>,
    tasks: &mut JoinSet<()>,
) -> std::io::Result<()>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Value>> + Send + 'static,
{
    let id = request.id.clone().unwrap_or(Value::Null);
    if queued.load(Ordering::Acquire) >= MAX_QUEUED_REQUESTS {
        // Bounded intake: an overflowing client is told to back off instead of
        // growing the queue until the process runs out of memory.
        return control_reply(
            out_tx,
            error(
                id,
                -32000,
                "Server busy",
                Some(serde_json::json!({ "max_queued": MAX_QUEUED_REQUESTS })),
            ),
        );
    }
    queued.fetch_add(1, Ordering::Release);
    let handle = Arc::clone(handle);
    let permits = Arc::clone(permits);
    let counter = Arc::clone(queued);
    let out = out_tx.clone();
    let future = handle(request);
    tasks.spawn(async move {
        let _queued = Queued(counter);
        let Ok(_permit) = permits.acquire_owned().await else {
            return;
        };
        if let Some(response) = future.await {
            enqueue(&out, response).await;
        }
    });
    Ok(())
}

// The reader must never await a blocked writer while processing a busy or
// parse error. Bound control traffic too. If the peer cannot take another
// reply, close the connection and cancel all in-flight tasks.
fn control_reply(out: &mpsc::Sender<String>, response: Value) -> std::io::Result<()> {
    out.try_send(response.to_string()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "MCP response queue saturated or closed",
        )
    })
}

async fn enqueue(out: &mpsc::Sender<String>, response: Value) {
    let line = serde_json::to_string(&response).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"Unserializable response","data":null}}"#
            .to_owned()
    });
    let _ = out.send(line).await;
}

async fn write_responses<W: AsyncWrite + Unpin>(
    mut writer: BufWriter<W>,
    mut out: mpsc::Receiver<String>,
    _shutdown: watch::Sender<()>,
) -> Option<std::io::Error> {
    let mut failure: Option<std::io::Error> = None;
    while let Some(line) = out.recv().await {
        if let Err(error) = write_all_line(&mut writer, line.as_bytes()).await {
            failure = Some(error);
            break;
        }
    }
    if let Err(error) = writer.flush().await {
        failure.get_or_insert(error);
    }
    failure
}

async fn write_all_line<W: AsyncWrite + Unpin>(
    writer: &mut BufWriter<W>,
    bytes: &[u8],
) -> std::io::Result<()> {
    writer.write_all(bytes).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::duplex;

    #[test]
    fn parses_newline_delimited_request() {
        let request =
            Request::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
                .expect("parse")
                .expect("request");
        assert_eq!(request.method, "tools/list");
        assert_eq!(request.id, Some(json!(1)));
        assert_eq!(request.params, Some(json!({})));
        assert!(!request.is_notification());
    }

    #[test]
    fn blank_lines_are_skipped() {
        for line in ["", "   ", "\n"] {
            assert!(Request::parse(line).expect("parse").is_none());
        }
    }

    #[test]
    fn missing_method_preserves_request_id() {
        let failure = Request::parse(r#"{"id":7}"#).expect_err("parse failure");
        assert_eq!(failure.id, Some(json!(7)));
        assert_eq!(failure.code, -32600);
        assert!(!failure.details.is_empty());
    }

    #[test]
    fn malformed_json_reports_null_id() {
        let failure = Request::parse("{").expect_err("parse failure");
        assert!(failure.id.is_none());
        assert_eq!(failure.code, -32700);
    }

    #[test]
    fn non_object_request_is_rejected() {
        let failure = Request::parse("[1,2,3]").expect_err("parse failure");
        assert!(failure.id.is_none());
        assert_eq!(failure.code, -32600);
    }

    #[test]
    fn a_wrong_protocol_version_is_an_invalid_request() {
        let failure = Request::parse(r#"{"jsonrpc":"1.0","id":3,"method":"ping"}"#)
            .expect_err("parse failure");
        assert_eq!(failure.id, Some(json!(3)));
        assert_eq!(failure.code, -32600);
    }

    #[test]
    fn a_null_id_is_read_as_a_notification() {
        let request = Request::parse(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#)
            .expect("parse")
            .expect("request");
        assert_eq!(request.id, None);
        assert!(request.is_notification());
    }

    async fn scripted(request: Request) -> Option<Value> {
        let id = request.id.clone().unwrap_or(Value::Null);
        match request.method.as_str() {
            "slow" => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                Some(success(id, json!({ "ran": "slow" })))
            }
            "quick" => Some(success(id, json!({ "ran": "quick" }))),
            _ => None,
        }
    }

    /// One in-process stream pair plus the server task serving it.
    struct Harness {
        reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        service: tokio::task::JoinHandle<std::io::Result<()>>,
    }

    impl Harness {
        fn start() -> Self {
            let (client, server) = duplex(64 * 1024);
            let (server_read, server_write) = tokio::io::split(server);
            let (client_read, client_write) = tokio::io::split(client);
            Self {
                reader: BufReader::new(client_read),
                writer: client_write,
                service: tokio::spawn(run_stream(
                    BufReader::new(server_read),
                    server_write,
                    scripted,
                )),
            }
        }

        /// Writes one newline-delimited frame. The terminator belongs here: a
        /// frame without it is correctly buffered by the server forever.
        async fn send(&mut self, line: &str) {
            let mut payload = line.to_owned();
            payload.push('\n');
            self.writer
                .write_all(payload.as_bytes())
                .await
                .expect("write request");
        }

        /// Reads one response frame. The budget keeps a broken transport a test
        /// failure instead of a hung suite.
        async fn read(&mut self) -> Value {
            let frame = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_frame(&mut self.reader),
            )
            .await
            .expect("the server answers within the budget")
            .expect("read frame");
            let text = match frame {
                Frame::Text(text) => text,
                Frame::End => panic!("the server closed the stream"),
                Frame::Oversize => panic!("unexpected oversize frame"),
            };
            serde_json::from_str(&text).expect("each response is one intact JSON line")
        }

        /// A duplex pair only reports end-of-input once both halves are gone, so
        /// closing means dropping the reader and the writer before joining.
        async fn close(self) {
            drop(self.reader);
            drop(self.writer);
            self.service
                .await
                .expect("join")
                .expect("transport ends cleanly");
        }
    }

    #[tokio::test]
    async fn a_long_request_does_not_block_later_requests() {
        let mut harness = Harness::start();
        harness
            .send(r#"{"jsonrpc":"2.0","id":1,"method":"slow"}"#)
            .await;
        harness
            .send(r#"{"jsonrpc":"2.0","id":2,"method":"quick"}"#)
            .await;

        let first = harness.read().await;
        assert_eq!(
            first["id"],
            json!(2),
            "the quick request must be answered while the slow one still runs"
        );
        let second = harness.read().await;
        assert_eq!(second["id"], json!(1));
        assert_eq!(second["result"]["ran"], json!("slow"));

        harness
            .send(r#"{"jsonrpc":"2.0","id":3,"method":"quick"}"#)
            .await;
        let third = harness.read().await;
        assert_eq!(third["id"], json!(3));
        assert_eq!(third["result"]["ran"], json!("quick"));

        harness.close().await;
    }

    #[tokio::test]
    async fn a_notification_is_never_answered() {
        let mut harness = Harness::start();
        harness
            .send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await;
        harness
            .send(r#"{"jsonrpc":"2.0","id":9,"method":"quick"}"#)
            .await;

        let response = harness.read().await;
        assert_eq!(
            response["id"],
            json!(9),
            "the only line may be the answer to the request, never to the notification"
        );
        assert_eq!(response["result"]["ran"], json!("quick"));

        harness.close().await;
    }

    #[tokio::test]
    async fn an_oversized_frame_is_refused_without_ending_the_stream() {
        let mut harness = Harness::start();
        let mut flood = vec![b'x'; MAX_FRAME_BYTES + 64 * 1024];
        flood.push(b'\n');
        harness.writer.write_all(&flood).await.expect("write flood");
        harness
            .send(r#"{"jsonrpc":"2.0","id":11,"method":"quick"}"#)
            .await;

        let refused = harness.read().await;
        assert_eq!(refused["error"]["code"], json!(-32600));
        assert_eq!(refused["id"], Value::Null);
        let served = harness.read().await;
        assert_eq!(served["id"], json!(11));

        harness.close().await;
    }

    #[tokio::test]
    async fn a_malformed_frame_answers_a_parse_error() {
        let mut harness = Harness::start();
        harness
            .send("{not json}\n{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"quick\"}")
            .await;

        let refused = harness.read().await;
        assert_eq!(refused["error"]["code"], json!(-32700));
        assert_eq!(refused["id"], Value::Null);
        let served = harness.read().await;
        assert_eq!(served["id"], json!(12));

        harness.close().await;
    }

    #[tokio::test]
    async fn stalled_output_does_not_block_the_notification_reader() {
        let (client, server) = tokio::io::duplex(32 * 1024);
        let (mut rx, tx) = tokio::io::split(server);
        let (_from_server, mut to_server) = tokio::io::split(client);
        let task =
            tokio::spawn(async move { run_stream(BufReader::new(&mut rx), tx, scripted).await });
        // Deliberately withhold reading and fill the control queue.
        to_server.write_all(&b"bad\n".repeat(1800)).await.unwrap();
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn intake_is_bounded_and_reports_busy() {
        let mut harness = Harness::start();
        let total = MAX_QUEUED_REQUESTS + MAX_CONCURRENT_REQUESTS + 4;
        let flood = (0..total)
            .map(|index| format!("{{\"jsonrpc\":\"2.0\",\"id\":{index},\"method\":\"slow\"}}\n"))
            .collect::<String>();
        harness
            .writer
            .write_all(flood.as_bytes())
            .await
            .expect("write");

        let mut answered = 0usize;
        let mut busy = 0usize;
        while answered + busy < total {
            let response = harness.read().await;
            if response["error"]["code"] == json!(-32000) {
                busy += 1;
            } else {
                assert_eq!(response["result"]["ran"], json!("slow"));
                answered += 1;
            }
        }
        assert!(
            busy > 0,
            "requests past the queue bound must be refused, not queued forever"
        );
        assert!(
            answered >= MAX_CONCURRENT_REQUESTS,
            "at least the concurrent bound must still complete, got {answered}"
        );

        harness.close().await;
    }
}
