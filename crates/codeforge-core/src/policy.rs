//! Re-export of the unified permission policy shared by every CodeForge
//! entry point. The policy engine itself lives in `codeforge-protocol` so that
//! the CLI, fleet, MCP, desktop and verification surfaces resolve authority from
//! the same trusted sources and apply the same repository restrictions.

pub use codeforge_protocol::policy::{
    ANY_PROGRAM, Authorization, DecisionReason, Grant, GrantSource, PermissionLevel,
    PolicyDecision, PolicyEngine, PolicyError, ProgramScope,
};
