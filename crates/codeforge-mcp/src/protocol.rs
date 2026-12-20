//! Per-request stdio binding. Discovery and self-reported identity confer no authority.
use crate::{
    MODERN_VERSION, PROTOCOL_VERSION, SERVER_NAME,
    jsonrpc::{Request, error, success},
};
use serde_json::{Value, json};

const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const INFO: &str = "io.modelcontextprotocol/clientInfo";
const LOG: &str = "io.modelcontextprotocol/logLevel";
const SUPPORTED: [&str; 2] = [MODERN_VERSION, PROTOCOL_VERSION];

pub fn identity() -> Value {
    json!({"name":SERVER_NAME, "title":"Ergondesu MCP", "version":env!("CARGO_PKG_VERSION")})
}

pub fn discover(id: Value) -> Value {
    success(
        id,
        json!({
            "resultType":"complete", "supportedVersions":SUPPORTED,
            "capabilities":{"tools":{}}, "ttlMs":60000, "cacheScope":"public"
        }),
    )
}

pub fn modern(request: &Request, id: &Value) -> Result<bool, Value> {
    let invalid = || {
        error(
            id.clone(),
            -32602,
            "Invalid MCP parameters or metadata",
            None,
        )
    };
    let params = request.params.as_ref().unwrap_or(&Value::Null);
    if !params.is_null() && !params.is_object() {
        return Err(invalid());
    }
    let meta = &params["_meta"];
    if params.get("_meta").is_some() && !meta.is_object() {
        return Err(invalid());
    }
    // Plain legacy requests (including host correlation metadata) stay compatible.
    if request.method != "server/discover"
        && ![VERSION, CAPS, INFO, LOG]
            .iter()
            .any(|key| meta.get(*key).is_some())
    {
        return Ok(false);
    }
    let version = meta[VERSION].as_str().ok_or_else(invalid)?;
    if version != MODERN_VERSION {
        return Err(error(
            id.clone(),
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported":SUPPORTED,
                "requested":codeforge_protocol::redaction::display_text(version)})),
        ));
    }
    if !meta[CAPS].is_object()
        || meta
            .get(INFO)
            .is_some_and(|v| !v["name"].is_string() || !v["version"].is_string())
        || meta.get(LOG).is_some_and(|v| {
            !matches!(
                v.as_str(),
                Some(
                    "debug"
                        | "info"
                        | "notice"
                        | "warning"
                        | "error"
                        | "critical"
                        | "alert"
                        | "emergency"
                )
            )
        })
        || (request.method == "tools/list" && params.get("cursor").is_some())
    {
        return Err(invalid());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Server;

    async fn send(server: &Server, method: &str, mut params: Value) -> Value {
        if params.get("_meta").is_none() {
            params["_meta"] = json!({(VERSION):MODERN_VERSION,(CAPS):{}});
        }
        server
            .handle(Request {
                id: Some(json!(1)),
                method: method.into(),
                params: Some(params),
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn cancelled_inspection_is_not_reported_as_a_success_or_reused() {
        let server = Server::new();
        let dir = tempfile::tempdir().unwrap();
        server
            .handle(Request {
                id: None,
                method: "notifications/cancelled".into(),
                params: Some(json!({"requestId":1})),
            })
            .await;
        let args = json!({"name":"project_inspect","arguments":{"root":dir.path()}});
        let cancelled = send(&server, "tools/call", args.clone()).await;
        assert_eq!(
            cancelled["result"]["structuredContent"]["error"]["code"],
            "CF_CANCELLED"
        );
        assert_eq!(cancelled["result"]["isError"], true);
        let next = send(&server, "tools/call", args).await;
        assert_eq!(next["result"]["structuredContent"]["ok"], true);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn discovery_is_optional_and_never_grants_or_pins_a_version() {
        let server = Server::new();
        let list = send(&server, "tools/list", json!({})).await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 13);
        let discover = send(&server, "server/discover", json!({})).await;
        assert_eq!(discover["result"]["supportedVersions"], json!(SUPPORTED));
        assert_eq!(
            discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"],
            identity()
        );
        assert_eq!(discover["result"]["capabilities"], json!({"tools":{}}));
        let unsupported = send(
            &server,
            "tools/call",
            json!({"_meta":{(VERSION):"1900-01-01",(CAPS):{}}}),
        )
        .await;
        assert_eq!(unsupported["error"]["code"], -32022);
        assert_eq!(
            unsupported["error"]["data"],
            json!({"supported":SUPPORTED,"requested":"1900-01-01"})
        );
        for meta in [
            json!({(CAPS):{}}),
            json!({(VERSION):MODERN_VERSION,(CAPS):1}),
            json!({(VERSION):MODERN_VERSION,(CAPS):{},(INFO):{"name":"no version"}}),
        ] {
            assert_eq!(
                send(&server, "ping", json!({"_meta":meta})).await["error"]["code"],
                -32602
            );
        }
        assert_eq!(
            send(&server, "tools/call", json!({"name":"unknown"})).await["error"]["code"],
            -32602
        );
        let dir = tempfile::tempdir().unwrap();
        for args in [
            json!({"root":dir.path(),"max_files":0}),
            json!({"root":dir.path(),"extra":true}),
            json!({"root":dir.path(),"include":[false]}),
        ] {
            let bad = send(
                &server,
                "tools/call",
                json!({"name":"project_inspect","arguments":args}),
            )
            .await;
            assert_eq!(bad["result"]["isError"], true);
            assert_eq!(
                bad["result"]["structuredContent"]["error"]["code"],
                "CF_INVALID_ARGUMENTS"
            );
        }
        let denied = send(
            &server,
            "tools/call",
            json!({"name":"evidence_retention",
            "arguments":{"root":dir.path(),"action":"cleanup","authorize_cleanup":false}}),
        )
        .await;
        assert_eq!(denied["result"]["isError"], true);
        assert!(!dir.path().join(".codeforge").exists());
        let inspect = send(
            &server,
            "tools/call",
            json!({"name":"project_inspect","arguments":{"root":dir.path()}}),
        )
        .await;
        let result = &inspect["result"];
        assert_eq!(result["structuredContent"]["ok"], true);
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["structuredContent"]
        );
    }
}
