//! CodeForge MCP: a newline-delimited JSON-RPC 2.0 stdio server exposing the
//! CodeForge tool surface to external AI agents.

mod envelope;
mod evidence;
pub mod jsonrpc;
mod ledger;
mod policy;
mod protocol;
mod registry;
pub mod tools;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use codeforge_protocol::CancellationToken;
use serde_json::{Value, json};

use crate::jsonrpc::{Request, error, success};
use crate::tools::McpServer;

/// Legacy handshake response. Modern requests negotiate independently.
pub const MODERN_VERSION: &str = "2026-07-28";
pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "ergondesu-mcp";

/// Cancellations remembered for a request that has not registered its token yet.
const MAX_CANCEL_TOMBSTONES: usize = 128;

pub use jsonrpc::{run_stdio, run_stream};

// Related-task metadata is a correlation hint within one stdio session, never
// authorization. Conflicting or malformed hints get a fresh, unlinked ID.
fn correlation_key(meta: &Value) -> String {
    let fresh = || uuid::Uuid::new_v4().to_string();
    let valid = |v: &Value| {
        v.as_str()
            .filter(|s| {
                !s.trim().is_empty()
                    && s.len() <= 256
                    && !s.chars().any(char::is_control)
                    && codeforge_protocol::redaction::CredentialRedactor::default().text(s) == *s
            })
            .map(str::to_owned)
    };
    let legacy = meta.get("request_id");
    if let Some(task) = meta.get("io.modelcontextprotocol/related-task") {
        let Some(id) = valid(&task["taskId"]) else {
            return fresh();
        };
        if legacy.is_some_and(|raw| valid(raw).as_ref() != Some(&id)) {
            return fresh();
        }
        return format!(
            "mcp-task-{}",
            codeforge_workspace::hash_bytes(id.as_bytes())
        );
    }
    legacy
        .and_then(valid)
        .filter(|id| !id.starts_with("mcp-task-") && !id.starts_with("operation:"))
        .unwrap_or_else(fresh)
}

#[test]
fn correlation_is_session_local_and_ambiguous_hints_do_not_join() {
    let task = json!({"io.modelcontextprotocol/related-task":{"taskId":"a"}});
    let key = correlation_key(&task);
    assert_eq!(key, correlation_key(&task));
    assert_ne!(key, correlation_key(&json!({"request_id":key})));
    assert_ne!(key, correlation_key(&json!({"request_id":"a"})));
    let mixed = json!({"io.modelcontextprotocol/related-task":{"taskId":"a"},"request_id":"b"});
    assert_ne!(correlation_key(&mixed), correlation_key(&mixed));
    assert_ne!(correlation_key(&json!({})), correlation_key(&json!({})));
}

pub struct Server {
    tools: McpServer,
    inflight: Arc<Mutex<HashMap<Value, CancellationToken>>>,
    cancelled: Arc<Mutex<(HashSet<Value>, VecDeque<Value>)>>,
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
            cancelled: Arc::new(Mutex::new((HashSet::new(), VecDeque::new()))),
        }
    }

    pub async fn handle(&self, request: Request) -> Option<Value> {
        let Some(id) = request.id.clone() else {
            if request.method == "notifications/cancelled" {
                self.cancel_notification(&request);
            }
            return None;
        };
        let modern = match protocol::modern(&request, &id) {
            Ok(modern) => modern,
            Err(response) => return Some(response),
        };
        let mut response = match request.method.as_str() {
            "initialize" if !modern => self.initialize(request),
            "server/discover" => protocol::discover(id),
            "ping" => success(id, json!({})),
            "tools/list" => self.tools_list(request),
            "tools/call" => self.tools_call(request, modern).await,
            _ => error(id, -32601, "Method not found", None),
        };
        if modern && let Some(result) = response.get_mut("result") {
            result["_meta"]["io.modelcontextprotocol/serverInfo"] = protocol::identity();
        }
        Some(response)
    }

    fn cancel_notification(&self, request: &Request) {
        // CN-01 transport hook: `notifications/cancelled` carries the request id
        // we must abort. Tools that observe the token will see `is_cancelled`
        // flip; those that do not are unaffected.
        let Some(id) = request
            .params
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|params| params.get("requestId"))
            .filter(|id| !id.is_null())
            .cloned()
        else {
            return;
        };
        let token = self
            .inflight
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&id));
        match token {
            Some(token) => token.cancel(),
            // Either the request has not started, in which case the tombstone
            // aborts it at registration, or it already finished, in which case
            // the tombstone is inert until it ages out.
            None => self.remember_cancellation(&id),
        }
    }

    fn remember_cancellation(&self, id: &Value) {
        let Ok(mut guard) = self.cancelled.lock() else {
            return;
        };
        if !guard.0.insert(id.clone()) {
            return;
        }
        guard.1.push_back(id.clone());
        while guard.1.len() > MAX_CANCEL_TOMBSTONES {
            if let Some(stale) = guard.1.pop_front() {
                guard.0.remove(&stale);
            }
        }
    }

    fn take_cancellation(&self, id: &Value) -> bool {
        let Ok(mut guard) = self.cancelled.lock() else {
            return false;
        };
        if !guard.0.remove(id) {
            return false;
        }
        if let Some(position) = guard.1.iter().position(|entry| entry == id) {
            guard.1.remove(position);
        }
        true
    }

    /// Publishes a token under `id` before honouring any pending cancellation so
    /// neither message order can strand a running request.
    fn register(&self, id: &Value) -> CancellationToken {
        let token = CancellationToken::new();
        if let Ok(mut guard) = self.inflight.lock() {
            guard.insert(id.clone(), token.clone());
        }
        if self.take_cancellation(id) {
            token.cancel();
        }
        token
    }

    fn unregister(&self, id: &Value) {
        if let Ok(mut guard) = self.inflight.lock() {
            guard.remove(id);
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
        let mut client_info = params.get("clientInfo").cloned().unwrap_or(Value::Null);
        codeforge_protocol::redaction::CredentialRedactor::from_arguments(&client_info)
            .value(&mut client_info);
        success(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": protocol::identity(),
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
                // The list is static and caller-independent, so it carries no
                // per-caller data; `public` is the only accurate scope value.
                "cacheScope": "public",
                "tools": tools,
            }),
        )
    }

    async fn tools_call(&self, request: Request, modern: bool) -> Value {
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
        let invalid = if modern {
            let Some(tool) = registry::tool_definitions()
                .into_iter()
                .find(|t| t.name == name)
            else {
                return error(id, -32602, "Unknown tool", None);
            };
            if !arguments.is_object() {
                return error(id, -32602, "Expected an arguments object", None);
            }
            !registry::accepts(&tool.input_schema, &arguments)
        } else {
            false
        };
        let request_id = correlation_key(params.get("_meta").unwrap_or(&Value::Null));

        let token = self.register(&id);
        let started = std::time::Instant::now();
        let explicit =
            arguments.get("operation_id").is_some() || arguments["start_operation"] == true;
        let mixed = explicit
            && params.get("_meta").is_some_and(|meta| {
                meta.get("request_id").is_some()
                    || meta.get("io.modelcontextprotocol/related-task").is_some()
            });
        let outcome = if mixed {
            Err(envelope::ToolError::invalid_input(
                "CF_EVIDENCE_CORRELATION",
                "choose either operation_id or host task metadata",
            ))
        } else if invalid {
            Err(envelope::ToolError::invalid_input(
                "CF_INVALID_ARGUMENTS",
                "Arguments do not match this tool's inputSchema. Check tools/list.",
            ))
        } else {
            self.tools
                .handle_tool_with_context(name, &arguments, Some(token.clone()), Some(&request_id))
                .await
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        self.unregister(&id);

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

        let mut result = json!({
            "resultType": "complete",
            "_meta": { "request_id": request_id, "duration_ms": duration_ms },
            "content": [ { "type": "text", "text": text.to_string() } ],
            "isError": is_error,
        });
        if modern {
            result["structuredContent"] = text;
        }
        success(id, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cancel(id: Value) -> Request {
        Request {
            id: None,
            method: "notifications/cancelled".to_owned(),
            params: Some(json!({ "requestId": id, "reason": "user aborted" })),
        }
    }

    fn initialize_declaring(version: Option<&str>) -> Request {
        let mut params = json!({
            "clientInfo": { "name": "compat-probe", "version": "0" }
        });
        if let Some(version) = version {
            params["protocolVersion"] = json!(version);
        }
        Request {
            id: Some(json!(1)),
            method: "initialize".to_owned(),
            params: Some(params),
        }
    }

    #[tokio::test]
    async fn cancelled_notification_fires_registered_token() {
        // CN-01 transport: an inflight request registered under `id` must be
        // cancelled when a `notifications/cancelled` for the same id arrives.
        let server = Server::new();
        let id = json!(42);
        let token = server.register(&id);
        assert!(!token.is_cancelled());
        server.handle(cancel(id.clone())).await;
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

    #[tokio::test]
    async fn a_cancellation_earlier_than_registration_is_not_lost() {
        // The transport queues a request on a permit, so a client that aborts
        // immediately can cancel an id that has not registered a token yet. The
        // tombstone must hand that request an already-fired token.
        let server = Server::new();
        let id = json!("queued-1");
        assert!(server.handle(cancel(id.clone())).await.is_none());
        let token = server.register(&id);
        assert!(
            token.is_cancelled(),
            "a cancellation that arrived first must still abort the request"
        );
    }

    #[tokio::test]
    async fn a_cancellation_without_an_id_cancels_nothing() {
        let server = Server::new();
        let id = json!(7);
        let token = server.register(&id);
        server
            .handle(Request {
                id: None,
                method: "notifications/cancelled".to_owned(),
                params: Some(json!({ "requestId": Value::Null })),
            })
            .await;
        assert!(
            !token.is_cancelled(),
            "a null requestId must not address a real request"
        );
        server.handle(cancel(json!(null))).await;
        assert!(!server.register(&json!(99)).is_cancelled());
    }

    #[tokio::test]
    async fn request_only_methods_arriving_as_notifications_are_ignored() {
        // No id means no answer is possible, so nothing that writes or spends a
        // budget may run; only the notification methods are served that way.
        let server = Server::new();
        for method in [
            "initialize",
            "ping",
            "tools/list",
            "tools/call",
            "unknown/method",
        ] {
            let request = Request {
                id: None,
                method: method.to_owned(),
                params: Some(json!({ "name": "change_apply", "arguments": {} })),
            };
            assert!(
                server.handle(request).await.is_none(),
                "{method} as a notification must not produce a response"
            );
        }
        assert!(
            server
                .handle(Request {
                    id: None,
                    method: "notifications/initialized".to_owned(),
                    params: None,
                })
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn legacy_calls_without_metadata_are_answered_with_distinct_ids() {
        let server = Server::new();
        let root = tempfile::tempdir().unwrap();
        let mut keys = std::collections::HashSet::new();
        for id in 1..=2 {
            let result = server.tools_call(Request {
                id: Some(json!(id)),
                method: "tools/call".to_owned(),
                params: Some(json!({"name":"project_inspect","arguments":{"root":root.path(),"include":["languages"]}})),
            }, false).await;
            assert_eq!(result["result"]["isError"], false);
            let key = result["result"]["_meta"]["request_id"].as_str().unwrap();
            assert!(keys.insert(key.to_owned()));
        }
    }

    /// The legacy handshake still offers the rc.5 revision.
    #[tokio::test]
    async fn initialize_names_the_single_supported_revision_for_every_client_version() {
        let server = Server::new();
        for declared in [
            Some(PROTOCOL_VERSION),
            Some("2025-06-18"),
            Some("2025-11-25"),
            Some("2026-07-28"),
            Some("1900-01-01"),
            None,
        ] {
            let response = server
                .handle(initialize_declaring(declared))
                .await
                .expect("initialize must be answered");
            assert!(
                response.get("error").is_none(),
                "a client-declared version must not produce a protocol error, got {response}"
            );
            assert_eq!(
                response["result"]["protocolVersion"],
                json!(PROTOCOL_VERSION),
                "the supported revision is the only one this server names"
            );
        }
    }

    #[tokio::test]
    async fn discovery_requires_capabilities_even_with_a_supported_version() {
        let response = Server::new()
            .handle(Request {
                id: Some(json!(7)),
                method: "server/discover".to_owned(),
                params: Some(
                    json!({"_meta":{"io.modelcontextprotocol/protocolVersion":MODERN_VERSION}}),
                ),
            })
            .await
            .unwrap();
        assert_eq!(response["error"]["code"], -32602);
    }

    /// A strict client deserialises `cacheScope` as an enum, so an out-of-set
    /// value fails the whole `tools/list` response rather than one field. This
    /// pins conformance to PROTOCOL_DESIGN §2.2 (`public`/`private` only); the
    /// server previously emitted `"session"`, which no client accepts.
    #[tokio::test]
    async fn tools_list_carries_a_spec_valid_cache_scope() {
        let server = Server::new();
        let response = server
            .handle(Request {
                id: Some(json!(2)),
                method: "tools/list".to_owned(),
                params: Some(json!({})),
            })
            .await
            .expect("tools/list must be answered");
        let result = &response["result"];
        assert_eq!(result["resultType"], json!("complete"));
        assert!(
            matches!(
                result["cacheScope"].as_str(),
                Some("public") | Some("private")
            ),
            "cacheScope must be one of the two spec values, got {}",
            result["cacheScope"]
        );
        assert!(
            result["ttlMs"].as_u64().is_some(),
            "ttlMs must be an unsigned integer, got {}",
            result["ttlMs"]
        );
        assert!(
            result["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty()),
            "the advertised tool list must not be empty"
        );
    }
}
