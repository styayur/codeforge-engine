//! Re-export of the unified permission policy shared by every CodeForge
//! entry point. The policy engine itself lives in `codeforge-protocol` so that
//! the CLI, fleet, MCP, desktop and verification surfaces all read the same
//! `.codeforge/policy.toml`.

pub use codeforge_protocol::policy::{PermissionLevel, PolicyEngine, PolicyError};
