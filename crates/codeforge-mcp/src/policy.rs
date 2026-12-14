//! Re-export of the unified permission policy shared by every CodeForge
//! entry point. The policy engine itself lives in `codeforge-protocol` so that
//! the CLI, fleet, MCP and desktop surfaces resolve authority from the same
//! trusted sources; repository policy is a restriction layer, never a grant.

pub use codeforge_core::policy::{
    Authorization, Grant, GrantSource, PermissionLevel, PolicyEngine,
};
