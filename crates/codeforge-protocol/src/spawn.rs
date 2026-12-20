//! Execution-environment boundary shared by every CodeForge subprocess.
//!
//! A subprocess inherits the ambient environment by default, which silently
//! hands it any variable that can redirect it elsewhere (`GIT_DIR`,
//! `GIT_WORK_TREE`, `SSH_AUTH_SOCK`, proxy settings, compiler overrides).
//! Spawning therefore goes through one allowlist so the environment recorded
//! in evidence is the environment the process really saw.

use std::collections::BTreeMap;

/// The only host variables a CodeForge-spawned program may see.
///
/// Toolchain locators are kept because the admitted program needs them to run
/// at all (`PATH` resolves the bare designation, `RUSTUP_HOME` and
/// `CARGO_HOME` locate a rustup installation, `SystemRoot`/`HOME` are required
/// by the platform loader). Repository redirection channels are absent by
/// construction: no `GIT_*`, `SSH_AUTH_SOCK`, `LD_PRELOAD`, `DYLD_*`, or
/// compiler flag variables survive.
pub fn inherited_environment_allowlist() -> BTreeMap<String, String> {
    let keys: &[&str] = if cfg!(windows) {
        &[
            "PATH",
            "SystemRoot",
            "SystemDrive",
            "windir",
            "USERPROFILE",
            "LOCALAPPDATA", // Windows default toolchain cache (e.g. Go).
            "TEMP",
            "TMP",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "CARGO_HOME",
        ]
    } else {
        &[
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "TMPDIR",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "CARGO_HOME",
        ]
    };
    keys.iter()
        .filter_map(|key| {
            std::env::var_os(key)
                .and_then(|value| value.into_string().ok())
                .map(|value| ((*key).to_owned(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_never_carries_repository_redirection_variables() {
        for name in inherited_environment_allowlist().keys() {
            let upper = name.to_ascii_uppercase();
            assert!(
                !upper.starts_with("GIT_"),
                "git redirection must not be inherited: {name}"
            );
            assert!(
                !matches!(
                    upper.as_str(),
                    "SSH_AUTH_SOCK"
                        | "LD_PRELOAD"
                        | "DYLD_INSERT_LIBRARIES"
                        | "CFLAGS"
                        | "RUSTFLAGS"
                ),
                "process redirection must not be inherited: {name}"
            );
        }
    }

    #[test]
    fn allowlist_keeps_the_locators_a_program_needs_to_start() {
        let environment = inherited_environment_allowlist();
        assert!(
            environment.contains_key("PATH"),
            "a bare program designation cannot resolve without PATH"
        );
        if cfg!(windows) {
            assert!(
                environment.contains_key("SystemRoot"),
                "Windows processes cannot start without SystemRoot"
            );
        } else {
            assert!(
                environment.contains_key("HOME"),
                "toolchain configuration lookup needs HOME"
            );
        }
    }
}
