//! Public, Serde-based JSON contract for the one-shot diagnostics adapter handshake.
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
//! diagnostics support. There are no workspace inputs or diagnostics requests.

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
}
