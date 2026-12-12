//! JSON-RPC 2.0 message types and stdio transport (newline-delimited).

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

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
            details: error.to_string(),
        })?;
        let Some(object) = value.as_object() else {
            return Err(ParseFailure {
                id: None,
                details: "request must be a JSON object".to_owned(),
            });
        };
        let method = object.get("method").and_then(Value::as_str);
        let Some(method) = method else {
            return Err(ParseFailure {
                id: object.get("id").cloned(),
                details: "missing string method".to_owned(),
            });
        };
        let id = object.get("id").cloned();
        let params = object.get("params").cloned();
        Ok(Some(Self {
            id,
            method: method.to_owned(),
            params,
        }))
    }
}

#[derive(Debug)]
pub struct ParseFailure {
    pub id: Option<Value>,
    pub details: String,
}

pub fn success(id: Value, result: impl Serialize) -> Value {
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

pub async fn run_stdio<F, Fut>(mut handle: F) -> std::io::Result<()>
where
    F: FnMut(Request) -> Fut + Send,
    Fut: std::future::Future<Output = Option<Value>> + Send,
{
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::BufWriter::new(tokio::io::stdout());
    while let Some(line) = lines.next_line().await? {
        match Request::parse(&line) {
            Ok(None) => {}
            Ok(Some(request)) => {
                if let Some(response) = handle(request).await {
                    stdout
                        .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                        .await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
            Err(failure) => {
                let id = failure.id.unwrap_or(Value::Null);
                let response = error(id, -32700, "Parse error", None);
                stdout
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_newline_delimited_request() {
        let request =
            Request::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
                .expect("parse")
                .expect("request");
        assert_eq!(request.method, "tools/list");
        assert_eq!(request.id, Some(serde_json::json!(1)));
        assert_eq!(request.params, Some(serde_json::json!({})));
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
        assert_eq!(failure.id, Some(serde_json::json!(7)));
        assert!(!failure.details.is_empty());
    }

    #[test]
    fn malformed_json_reports_null_id() {
        let failure = Request::parse("{").expect_err("parse failure");
        assert!(failure.id.is_none());
    }

    #[test]
    fn non_object_request_is_rejected() {
        let failure = Request::parse("[1,2,3]").expect_err("parse failure");
        assert!(failure.id.is_none());
    }
}
