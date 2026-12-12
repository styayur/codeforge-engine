//! Unified permission policy shared by every CodeForge entry point.
//!
//! The default policy denies `Write`, `Execute` and `Publish`. Authorization
//! comes from `<root>/.codeforge/policy.toml` (auditable, versionable) or from
//! explicit process-level grants in the environment. Permission is evaluated
//! before any write or process spawn.

use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    Read,
    Analyze,
    Prepare,
    Write,
    Execute,
    Publish,
}

impl PermissionLevel {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Analyze => "analyze",
            Self::Prepare => "prepare",
            Self::Write => "write",
            Self::Execute => "execute",
            Self::Publish => "publish",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PolicyError {}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct Permissions {
    #[serde(default = "default_true")]
    read: bool,
    #[serde(default = "default_true")]
    analyze: bool,
    #[serde(default = "default_true")]
    prepare: bool,
    #[serde(default = "default_false")]
    write: bool,
    #[serde(default = "default_false")]
    execute: bool,
    #[serde(default = "default_false")]
    publish: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            read: true,
            analyze: true,
            prepare: true,
            write: false,
            execute: false,
            publish: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct PolicyFile {
    permissions: Permissions,
    allowed_programs: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct EffectivePolicy {
    permissions: Permissions,
    allowed_programs: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PolicyEngine;

impl PolicyEngine {
    pub fn require(
        &self,
        root: &Path,
        level: PermissionLevel,
        program: Option<&str>,
    ) -> Result<(), PolicyError> {
        let policy = load_policy(root);
        let allowed = match level {
            PermissionLevel::Read => policy.permissions.read,
            PermissionLevel::Analyze => policy.permissions.analyze,
            PermissionLevel::Prepare => policy.permissions.prepare,
            PermissionLevel::Write => policy.permissions.write,
            PermissionLevel::Execute => policy.permissions.execute,
            PermissionLevel::Publish => policy.permissions.publish,
        };
        if !allowed {
            return Err(deny_error(level, program.unwrap_or_default()));
        }
        if level == PermissionLevel::Execute
            && !policy.allowed_programs.is_empty()
            && !policy
                .allowed_programs
                .iter()
                .any(|candidate| program.is_some_and(|program| candidate == program))
        {
            return Err(PolicyError {
                code: "CF_POLICY_COMMAND_DENIED",
                message: format!(
                    "program {:?} is not on the configured command allow-list",
                    program.unwrap_or_default()
                ),
            });
        }
        Ok(())
    }
}

fn deny_error(level: PermissionLevel, program: &str) -> PolicyError {
    let (code, message) = match level {
        PermissionLevel::Write => (
            "CF_POLICY_DENIED",
            format!(
                "write access is denied by policy (level: {})",
                level.label()
            ),
        ),
        PermissionLevel::Execute => (
            "CF_POLICY_COMMAND_DENIED",
            format!(
                "process execution is denied by policy{}",
                if program.is_empty() {
                    String::new()
                } else {
                    format!(" for program {program:?}")
                }
            ),
        ),
        PermissionLevel::Publish => (
            "CF_POLICY_PUBLISH_DENIED",
            "publish access is denied by policy".to_owned(),
        ),
        _ => (
            "CF_POLICY_DENIED",
            format!("access is denied by policy (level: {})", level.label()),
        ),
    };
    PolicyError { code, message }
}

fn load_policy(root: &Path) -> EffectivePolicy {
    let path = root.join(".codeforge").join("policy.toml");
    let mut policy = std::fs::read_to_string(&path)
        .ok()
        .and_then(|content| toml::from_str::<PolicyFile>(&content).ok())
        .map(|file| EffectivePolicy {
            permissions: file.permissions,
            allowed_programs: file.allowed_programs,
        })
        .unwrap_or_default();

    if env_flag("CODEFORGE_ALLOW_WRITE") {
        policy.permissions.write = true;
    }
    if env_flag("CODEFORGE_ALLOW_EXECUTE") {
        policy.permissions.execute = true;
    }
    if env_flag("CODEFORGE_ALLOW_PUBLISH") {
        policy.permissions.publish = true;
    }
    if let Ok(programs) = std::env::var("CODEFORGE_ALLOW_PROGRAMS") {
        let programs: Vec<String> = programs
            .split(',')
            .map(str::trim)
            .filter(|program| !program.is_empty())
            .map(str::to_owned)
            .collect();
        if !programs.is_empty() {
            policy.allowed_programs = programs;
        }
    }
    policy
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_denies_side_effects_and_allows_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = PolicyEngine;
        assert!(
            engine
                .require(dir.path(), PermissionLevel::Read, None)
                .is_ok()
        );
        assert!(
            engine
                .require(dir.path(), PermissionLevel::Analyze, None)
                .is_ok()
        );
        assert!(
            engine
                .require(dir.path(), PermissionLevel::Prepare, None)
                .is_ok()
        );
        assert_eq!(
            engine
                .require(dir.path(), PermissionLevel::Write, None)
                .expect_err("write denied")
                .code,
            "CF_POLICY_DENIED"
        );
        assert_eq!(
            engine
                .require(dir.path(), PermissionLevel::Execute, None)
                .expect_err("execute denied")
                .code,
            "CF_POLICY_COMMAND_DENIED"
        );
        assert_eq!(
            engine
                .require(dir.path(), PermissionLevel::Publish, None)
                .expect_err("publish denied")
                .code,
            "CF_POLICY_PUBLISH_DENIED"
        );
    }

    #[test]
    fn policy_file_grants_and_program_allowlist_filters() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".codeforge")).expect("mkdir");
        std::fs::write(
            dir.path().join(".codeforge").join("policy.toml"),
            "allowed_programs = [\"cargo\"]\n\n[permissions]\nexecute = true\n",
        )
        .expect("policy");
        let engine = PolicyEngine;
        assert!(
            engine
                .require(dir.path(), PermissionLevel::Execute, Some("cargo"))
                .is_ok()
        );
        let denied = engine
            .require(dir.path(), PermissionLevel::Execute, Some("curl"))
            .expect_err("curl denied");
        assert_eq!(denied.code, "CF_POLICY_COMMAND_DENIED");
    }
}
