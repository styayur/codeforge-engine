//! Re-export of the unified permission policy shared by every CodeForge
//! entry point. The policy engine itself lives in `codeforge-core` so that the
//! CLI, fleet, MCP and desktop surfaces all read the same `.codeforge/policy.toml`.

pub use codeforge_core::policy::{PermissionLevel, PolicyEngine};
