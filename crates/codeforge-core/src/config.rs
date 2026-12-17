use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use codeforge_verification::ScopedCommandSpec;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodeForgeConfig {
    #[serde(default)]
    pub commands: BTreeMap<String, CommandConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandConfig {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_cwd")]
    pub cwd: PathBuf,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_cwd() -> PathBuf {
    PathBuf::from(".")
}

const fn default_timeout() -> u64 {
    300
}

impl CodeForgeConfig {
    pub fn load(root: &Path) -> Result<Self, ConfigError> {
        let path = root.join(".codeforge.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(&path)?;
        toml::from_str(&content).map_err(|source| ConfigError::Parse { path, source })
    }

    pub fn command(&self, root: &Path, id: &str) -> Option<codeforge_verification::CommandSpec> {
        self.scoped_command(root, id).map(Into::into)
    }
    pub fn scoped_command(&self, root: &Path, id: &str) -> Option<ScopedCommandSpec> {
        self.commands.get(id).and_then(|command| {
            // `.codeforge.toml` ships with the repository being analyzed and is
            // untrusted: an absolute or parent-relative cwd could direct a run
            // outside the workspace, so such entries are ignored. A path-shaped
            // program is ignored for the same reason in reverse — it would point
            // the run at repository content (or at a tree above the workspace)
            // instead of a host-installed tool. Bare names stay allowed because
            // the spawn resolves them from `PATH` and the policy gate then matches
            // them against the trusted allow-list, which only the host controls.
            // Commands that get through are still bound to the repository policy
            // layer so the spawn path re-checks Execute authorization and the
            // program allow-list.
            if command.cwd.is_absolute()
                || command
                    .cwd
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                return None;
            }
            if command.program.contains('/') || command.program.contains('\\') {
                return None;
            }
            let cwd = root.join(&command.cwd);
            Some(
                ScopedCommandSpec::new(&command.program, command.args.iter().cloned(), cwd)
                    .label(id)
                    .with_policy_root(root.to_path_buf())
                    .timeout(Duration::from_secs(command.timeout_secs.max(1))),
            )
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read project configuration {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot parse project configuration {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

impl From<std::io::Error> for ConfigError {
    fn from(source: std::io::Error) -> Self {
        Self::Read {
            path: PathBuf::from(".codeforge.toml"),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(cwd: &str) -> CommandConfig {
        CommandConfig {
            program: "example".to_owned(),
            args: Vec::new(),
            cwd: PathBuf::from(cwd),
            timeout_secs: 10,
        }
    }

    #[test]
    fn ignores_absolute_and_parent_relative_cwd() {
        let absolute = if cfg!(windows) { "C:\\tmp" } else { "/tmp" };
        let config = CodeForgeConfig {
            commands: BTreeMap::from([
                ("absolute".to_owned(), entry(absolute)),
                ("parent".to_owned(), entry("../..")),
                ("inside".to_owned(), entry("src")),
            ]),
        };
        let root = Path::new("/workspace");
        assert!(config.scoped_command(root, "absolute").is_none());
        assert!(config.scoped_command(root, "parent").is_none());

        let spec = config.scoped_command(root, "inside").expect("inside cwd");
        assert_eq!(spec.cwd, root.join("src"));
    }

    #[test]
    fn ignores_repository_designated_program_paths() {
        let with_program = |program: &str| CommandConfig {
            program: program.to_owned(),
            args: Vec::new(),
            cwd: PathBuf::from("."),
            timeout_secs: 10,
        };
        let config = CodeForgeConfig {
            commands: BTreeMap::from([
                ("relative".to_owned(), with_program("./planted-tool")),
                ("windows".to_owned(), with_program(".\\planted-tool.exe")),
                ("escaped".to_owned(), with_program("../outside-tool")),
                ("absolute".to_owned(), with_program("/usr/local/bin/tool")),
                ("bare".to_owned(), with_program("cargo")),
            ]),
        };
        let root = Path::new("/workspace");
        for id in ["relative", "windows", "escaped", "absolute"] {
            assert!(
                config.scoped_command(root, id).is_none(),
                "{id}: a path-shaped program must not reach a ScopedCommandSpec"
            );
        }

        let spec = config.scoped_command(root, "bare").expect("bare program");
        assert_eq!(
            spec.policy_root(),
            Some(root),
            "even a bare name is bound to the workspace policy root"
        );
    }
}
