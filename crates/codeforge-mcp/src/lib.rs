//! CodeForge MCP: a newline-delimited JSON-RPC 2.0 stdio server exposing the
//! CodeForge tool surface to external AI agents.

mod envelope;
pub mod jsonrpc;
mod policy;
mod registry;
pub mod tools;

use serde_json::{Value, json};

use crate::jsonrpc::{Request, error, success};
use crate::tools::McpServer;

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "codeforge-mcp";

pub use jsonrpc::run_stdio;

pub struct Server {
    tools: McpServer,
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
            "notifications/cancelled" | "notifications/initialized" => None,
            _ => Some(error(
                request.id.unwrap_or(Value::Null),
                -32601,
                "Method not found",
                None,
            )),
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

        let started = std::time::Instant::now();
        let outcome = self.tools.handle_tool(name, &arguments).await;
        let duration_ms = started.elapsed().as_millis() as u64;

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
