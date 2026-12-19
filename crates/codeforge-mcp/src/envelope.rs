//! Unified tool result envelope shared by every MCP tool.
//!
//! Successes carry `ok: true`, `capability`, `warnings`, `truncated` and
//! `evidence`; failures carry a structured `error` with a stable code and
//! retry/denied semantics instead of a free-form string.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    InvalidInput,
    Denied,
    Unavailable,
    Timeout,
    Cancelled,
    Conflict,
    NotFound,
    Internal,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Conflict => "conflict",
            Self::NotFound => "not_found",
            Self::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolError {
    pub code: String,
    pub kind: ErrorKind,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl ToolError {
    pub fn new(code: impl Into<String>, kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind,
            message: message.into(),
            retryable: matches!(kind, ErrorKind::Timeout | ErrorKind::Conflict),
            details: None,
        }
    }

    pub fn with_details(mut self, details: impl Serialize) -> Self {
        self.details = serde_json::to_value(details).ok();
        self
    }

    pub fn invalid_input(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, ErrorKind::InvalidInput, message)
    }

    pub fn denied(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, ErrorKind::Denied, message)
    }

    pub fn unavailable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, ErrorKind::Unavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("CF_INTERNAL", ErrorKind::Internal, message)
    }
}

impl From<codeforge_core::policy::PolicyError> for ToolError {
    fn from(error: codeforge_core::policy::PolicyError) -> Self {
        Self {
            code: error.code.to_owned(),
            kind: ErrorKind::Denied,
            message: error.message,
            retryable: false,
            details: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Capability {
    pub level: String,
    #[serde(default)]
    pub limits: Vec<String>,
}

impl Capability {
    pub fn new<I, S>(level: S, limits: I) -> Self
    where
        S: Into<String>,
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        Self {
            level: level.into(),
            limits: limits
                .into_iter()
                .map(|limit| limit.as_ref().to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvidenceItem {
    pub evidence_id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

impl EvidenceItem {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            evidence_id: uuid::Uuid::new_v4().to_string(),
            kind: kind.into(),
            hash: None,
        }
    }

    pub fn hashed(kind: impl Into<String>, hash: impl Into<String>) -> Self {
        Self {
            evidence_id: uuid::Uuid::new_v4().to_string(),
            kind: kind.into(),
            hash: Some(hash.into()),
        }
    }
}

pub fn success(
    request_id: &str,
    tool: &str,
    data: impl Serialize,
    capability: Capability,
    warnings: Vec<Warning>,
    truncated: bool,
    evidence: Vec<EvidenceItem>,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "1",
        "request_id": request_id,
        "tool": tool,
        "ok": true,
        "data": data,
        "capability": capability,
        "warnings": warnings,
        "truncated": truncated,
        "evidence": evidence,
    })
}

pub fn failure(request_id: &str, tool: &str, mut error: ToolError) -> serde_json::Value {
    let mut redactor = codeforge_protocol::redaction::CredentialRedactor::default();
    error.message = redactor.text(&error.message);
    if let Some(details) = &mut error.details {
        redactor.value(details);
    }
    serde_json::json!({
        "schema_version": "1",
        "request_id": request_id,
        "tool": redactor.text(tool),
        "ok": false,
        "error": error,
    })
}
