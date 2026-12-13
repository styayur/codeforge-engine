//! CodeForge MCP: a newline-delimited JSON-RPC 2.0 stdio server exposing the
//! CodeForge tool surface to external AI agents.

mod envelope;
pub mod jsonrpc;
mod policy;
mod registry;
pub mod tools;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use codeforge_protocol::CancellationToken;
use serde_json::{Value, json};

use crate::jsonrpc::{Request, error, success};
use crate::tools::McpServer;

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "codeforge-mcp";

pub use jsonrpc::run_stdio;

pub struct Server {
    tools: McpServer,
    inflight: Arc<Mutex<HashMap<Value, CancellationToken>>>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    pub fn new() -> Self {
        Self {
            tools: McpServer::new(),
            inflight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn handle(&self, request: Request) -> Option<Value> {
        match request.method.as_str() {
            "initialize" => Some(self.initialize(request)),
            "ping" => Some(success(
                request.id.clone().unwrap_or(Value::Null),
                json!({}),
            )),
            "tools/list" => Some(self.tools_list(request)),
            "tools/call" => Some(self.tools_call(request).await),
            "notifications/cancelled" => {
                self.cancel_notification(&request);
                None
            }
            "notifications/initialized" => None,
            _ => Some(error(
                request.id.unwrap_or(Value::Null),
                -32601,
                "Method not found",
                None,
            )),
        }
    }

    fn cancel_notification(&self, request: &Request) {
        // CN-01 transport hook: `notifications/cancelled` carries the request id
        // we must abort. Tools that observe the token will see `is_cancelled`
        // flip; those that do not are unaffected. We always drop the entry so a
        // duplicate notification cannot resurrect a stale token.
        let Some(id) = request
            .params
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|params| params.get("requestId").cloned())
        else {
            return;
        };
        if let Ok(mut guard) = self.inflight.lock()
            && let Some(token) = guard.remove(&id)
        {
            token.cancel();
        }
    }

    fn initialize(&self, request: Request) -> Value {
        let id = request.id.unwrap_or(Value::Null);
        let params = request
            .params
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let client_info = params.get("clientInfo").cloned().unwrap_or(Value::Null);
        success(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "title": "CodeForge MCP",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "_meta": { "client_info": client_info },
            }),
        )
    }

    fn tools_list(&self, request: Request) -> Value {
        let id = request.id.unwrap_or(Value::Null);
        let tools = registry::tool_definitions()
            .iter()
            .map(|definition| definition.to_json())
            .collect::<Vec<_>>();
        success(
            id,
            json!({
                "resultType": "complete",
                "ttlMs": 60_000,
                "cacheScope": "session",
                "tools": tools,
            }),
        )
    }

    async fn tools_call(&self, request: Request) -> Value {
        let id = request.id.clone().unwrap_or(Value::Null);
        let Some(params) = request.params.as_ref().and_then(Value::as_object) else {
            return error(
                id,
                -32602,
                "Invalid params",
                Some(json!({"expected": ["name", "arguments"]})),
            );
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error(
                id,
                -32602,
                "Invalid params",
                Some(json!({"expected": "name"})),
            );
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let request_id = params
            .get("_meta")
            .and_then(|meta| meta.get("request_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let token = CancellationToken::new();
        if let Ok(mut guard) = self.inflight.lock() {
            guard.insert(id.clone(), token.clone());
        }
        let started = std::time::Instant::now();
        let outcome = self
            .tools
            .handle_tool_with_cancellation(name, &arguments, Some(token.clone()))
            .await;
        let duration_ms = started.elapsed().as_millis() as u64;
        if let Ok(mut guard) = self.inflight.lock() {
            guard.remove(&id);
        }

        let (text, is_error) = match outcome {
            Ok((data, capability, warnings, truncated, evidence)) => (
                envelope::success(
                    &request_id,
                    name,
                    data,
                    capability,
                    warnings,
                    truncated,
                    evidence,
                ),
                false,
            ),
            Err(tool_error) => (envelope::failure(&request_id, name, tool_error), true),
        };

        success(
            id,
            json!({
                "resultType": "complete",
                "_meta": {
                    "request_id": request_id,
                    "duration_ms": duration_ms,
                },
                "content": [ { "type": "text", "text": serde_json::to_string(&text).unwrap_or_else(|_| "{}".to_owned()) } ],
                "isError": is_error,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_notification_fires_registered_token() {
        // CN-01 transport: an inflight request registered under `id` must be
        // cancelled when a `notifications/cancelled` for the same id arrives.
        let server = Server::new();
        let token = CancellationToken::new();
        let id = json!(42);
        server
            .inflight
            .lock()
            .expect("inflight lock")
            .insert(id.clone(), token.clone());
        assert!(!token.is_cancelled());
        server
            .handle(Request {
                id: None,
                method: "notifications/cancelled".to_owned(),
                params: Some(json!({ "requestId": id, "reason": "user aborted" })),
            })
            .await;
        assert!(token.is_cancelled(), "notification must cancel the token");
        assert!(
            server
                .inflight
                .lock()
                .expect("inflight lock")
                .get(&id)
                .is_none(),
            "notification must drop the entry"
        );
    }
}
