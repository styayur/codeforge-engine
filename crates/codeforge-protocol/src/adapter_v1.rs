//! Public, Serde-based JSON contract for adapter discovery, probe, and diagnostics.
//!
//! Discovery reads `adapter.json` from an explicit directory or its immediate
//! subdirectories. Example manifest (the executable field is optional display
//! metadata, never a launch grant):
//! `{"manifest_version":1,"id":"example","name":"Example","capabilities":["diagnostics"]}`.
//!
//! On startup the host writes one UTF-8 JSON object followed by LF, then closes stdin:
//! `{"type":"hello","adapter_id":"example","supported_versions":[1]}`.
//! The adapter writes one UTF-8 JSON object followed by LF and exits zero:
//! `{"type":"hello_ack","adapter_id":"example","version":1,"capabilities":["diagnostics"]}`.
//! No other stdout bytes are allowed. CRLF is accepted. Stderr is not part of
//! the protocol. The version describes this wire contract, not the tool release.
//! The declaration of diagnostics capability is not a permission or proof of
//! diagnostics support.
//!
//! A diagnostic session sends `diagnostic_hello` (the same fields as `hello`),
//! keeping stdin open. The adapter flushes `hello_ack` before reading further.
//! Only after validation does the host send one `diagnose` line and close stdin.
//! The adapter emits exactly one `diagnostics` or `tool_error` line and exits zero.
//! Offsets are half-open UTF-8 byte ranges in the supplied text. The file ID is
//! opaque, not a path. Neither peer may send additional frames.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const JSON_SCHEMA: &str = include_str!("../adapter-v1.schema.json");
/// Maximum bytes per handshake message, including the line ending.
pub const MAX_FRAME_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Diagnostics,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub id: String,
    pub name: String,
    pub capabilities: Vec<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

impl Manifest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.manifest_version != VERSION {
            return Err("unsupported adapter manifest version");
        }
        validate_id(&self.id)?;
        if self.name.trim().is_empty() {
            return Err("adapter name is empty");
        }
        validate_capabilities(&self.capabilities)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Hello {
        adapter_id: String,
        supported_versions: Vec<u32>,
    },
}

impl Request {
    pub fn hello(adapter_id: &str) -> Result<Self, &'static str> {
        validate_id(adapter_id)?;
        Ok(Self::Hello {
            adapter_id: adapter_id.to_owned(),
            supported_versions: vec![VERSION],
        })
    }

    pub fn validate_ack(&self, ack: &Response) -> Result<(), &'static str> {
        let Self::Hello {
            adapter_id: expected_id,
            supported_versions,
        } = self;
        let Response::HelloAck {
            adapter_id,
            version,
            capabilities,
        } = ack;
        if adapter_id != expected_id {
            return Err("adapter ID mismatch");
        }
        if *version != VERSION || !supported_versions.contains(version) {
            return Err("adapter protocol version mismatch");
        }
        validate_capabilities(capabilities)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    HelloAck {
        adapter_id: String,
        version: u32,
        capabilities: Vec<Capability>,
    },
}

pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
// A control byte can expand to six bytes in JSON, plus the bounded envelope.
pub const MAX_DIAGNOSE_BYTES: usize = 6 * MAX_SOURCE_BYTES + 512;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_DIAGNOSTICS: usize = 32;
pub const MAX_MESSAGE_BYTES: usize = 512;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiagnosticRequest {
    DiagnosticHello {
        adapter_id: String,
        supported_versions: Vec<u32>,
    },
    Diagnose {
        request_id: String,
        file_id: String,
        text: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiagnosticResponse {
    Diagnostics {
        request_id: String,
        diagnostics: Vec<Diagnostic>,
    },
    ToolError {
        request_id: String,
        code: ToolErrorCode,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub id: String,
    pub severity: Severity,
    pub message: String,
    pub file_id: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Fixed, non-secret reason codes. The tool cannot attach raw logs or error text.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolErrorCode {
    UnsupportedSource,
    AnalysisFailed,
}

impl std::fmt::Display for ToolErrorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnsupportedSource => "unsupported_source",
            Self::AnalysisFailed => "analysis_failed",
        })
    }
}

impl std::error::Error for ToolErrorCode {}

impl DiagnosticResponse {
    /// Validate the whole response before exposing any finding to the caller.
    pub fn validate(
        &self,
        expected_request: &str,
        expected_file: &str,
        source: &str,
    ) -> Result<(), &'static str> {
        let request_id = match self {
            Self::Diagnostics { request_id, .. } | Self::ToolError { request_id, .. } => request_id,
        };
        if request_id.len() != 32
            || !request_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || request_id != expected_request
        {
            return Err("adapter request ID mismatch");
        }
        let Self::Diagnostics { diagnostics, .. } = self else {
            return Ok(());
        };
        if diagnostics.len() > MAX_DIAGNOSTICS {
            return Err("adapter diagnostic count exceeds limit");
        }
        let mut ids = std::collections::BTreeSet::new();
        for diagnostic in diagnostics {
            validate_id(&diagnostic.id).map_err(|_| "invalid adapter diagnostic ID")?;
            if !ids.insert(&diagnostic.id) {
                return Err("duplicate adapter diagnostic ID");
            }
            if diagnostic.file_id != expected_file {
                return Err("adapter diagnostic file ID mismatch");
            }
            if diagnostic.start_byte > diagnostic.end_byte
                || !source.is_char_boundary(diagnostic.start_byte)
                || !source.is_char_boundary(diagnostic.end_byte)
            {
                return Err("invalid adapter diagnostic UTF-8 byte range");
            }
            if diagnostic.message.trim().is_empty()
                || diagnostic.message.len() > MAX_MESSAGE_BYTES
                || diagnostic.message.chars().any(char::is_control)
            {
                return Err("invalid adapter diagnostic message");
            }
        }
        Ok(())
    }
}

fn validate_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("invalid adapter ID");
    }
    Ok(())
}

fn validate_capabilities(capabilities: &[Capability]) -> Result<(), &'static str> {
    if capabilities != [Capability::Diagnostics] {
        return Err("adapter must declare exactly the diagnostics capability");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_must_select_an_offered_version() {
        let ack = Response::HelloAck {
            adapter_id: "fixture".into(),
            version: VERSION,
            capabilities: vec![Capability::Diagnostics],
        };
        assert!(
            Request::hello("fixture")
                .unwrap()
                .validate_ack(&ack)
                .is_ok()
        );
        let incompatible = Request::Hello {
            adapter_id: "fixture".into(),
            supported_versions: vec![2],
        };
        assert!(incompatible.validate_ack(&ack).is_err());
        assert!(Request::hello("../fixture").is_err());
        assert!(Request::hello(&"x".repeat(65)).is_err());
    }

    #[test]
    fn diagnostic_response_enforces_count_and_utf8_message_byte_limit() {
        let response = |count, message: &str| DiagnosticResponse::Diagnostics {
            request_id: "0123456789abcdef0123456789abcdef".into(),
            diagnostics: (0..count)
                .map(|index| Diagnostic {
                    id: format!("note-{index}"),
                    severity: Severity::Info,
                    message: message.to_owned(),
                    file_id: "source".into(),
                    start_byte: 0,
                    end_byte: 2,
                })
                .collect(),
        };
        let valid = "é".repeat(MAX_MESSAGE_BYTES / 2);
        assert!(
            response(MAX_DIAGNOSTICS, &valid)
                .validate("0123456789abcdef0123456789abcdef", "source", "é")
                .is_ok()
        );
        assert_eq!(
            response(MAX_DIAGNOSTICS + 1, "ok").validate(
                "0123456789abcdef0123456789abcdef",
                "source",
                "é"
            ),
            Err("adapter diagnostic count exceeds limit")
        );
        assert_eq!(
            response(1, &(valid + "a")).validate("0123456789abcdef0123456789abcdef", "source", "é"),
            Err("invalid adapter diagnostic message")
        );
        assert_eq!(
            response(1, "raw\nlog").validate("0123456789abcdef0123456789abcdef", "source", "é"),
            Err("invalid adapter diagnostic message")
        );
    }

    #[test]
    fn diagnostic_wire_rejects_edits_and_free_form_tool_errors() {
        for invalid in [
            r#"{"type":"diagnostics","request_id":"0123456789abcdef0123456789abcdef","diagnostics":[],"edits":[]}"#,
            r#"{"type":"tool_error","request_id":"0123456789abcdef0123456789abcdef","code":"analysis_failed","message":"log"}"#,
            r#"{"type":"tool_error","request_id":"0123456789abcdef0123456789abcdef","code":"unknown"}"#,
        ] {
            assert!(serde_json::from_str::<DiagnosticResponse>(invalid).is_err());
        }
    }
}
