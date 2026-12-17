use codeforge_verification::{
    Authorization, PermissionLevel, ScopedCommandSpec, VerificationPipeline,
};
use sha2::Digest;
use std::path::{Path, PathBuf};

use codeforge_engines::find_executable;
use codeforge_git::GitRepository;
use serde::{Deserialize, Serialize};

use crate::FleetError;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrMode {
    #[default]
    Disabled,
    BranchOnly,
    Open {
        title: String,
        body: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrOutcome {
    Disabled,
    BranchCreated { branch: String },
    PullRequestCreated { branch: String, url: String },
    PullRequestReused { branch: String, url: String },
    Unavailable { branch: String, reason: String },
}

#[derive(Debug, Clone, Default)]
pub struct PrManager;

impl PrManager {
    pub fn branch_name(prefix: &str, task: &str) -> String {
        let digest = Self::task_id(&serde_json::json!(task));
        let label: String = sanitize(task).chars().take(48).collect();
        format!("{prefix}{label}-{}", &digest[..24])
    }

    /// Hash structured inputs, not concatenated strings or wall-clock time.
    pub fn task_id(inputs: &serde_json::Value) -> String {
        sha2::Sha256::digest(inputs.to_string().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub async fn create_branch(
        &self,
        repository_root: &Path,
        branch: &str,
        require_clean_tree: bool,
    ) -> Result<(), FleetError> {
        self.create_branch_authorized(
            repository_root,
            branch,
            require_clean_tree,
            &Authorization::empty(),
        )
        .await
    }

    pub async fn create_branch_authorized(
        &self,
        repository_root: &Path,
        branch: &str,
        require_clean_tree: bool,
        authorization: &Authorization,
    ) -> Result<(), FleetError> {
        let repository = GitRepository::discover(repository_root)?
            .with_policy_root(repository_root)
            .with_authorization(authorization.clone());
        if require_clean_tree && !repository.is_clean().await? {
            return Err(FleetError::SafetyRefusal {
                repository: repository_root.display().to_string(),
                reason: "working tree is dirty".to_owned(),
            });
        }
        if let Some(gh) = find_executable("gh")
            && let Some(url) = lookup_pr(&gh, repository_root, branch).await?
        {
            return Err(FleetError::SafetyRefusal {
                repository: repository_root.display().to_string(),
                reason: format!("task already has a PR: {url}"),
            });
        }
        repository.create_branch(branch).await?;
        Ok(())
    }

    pub async fn publish(
        &self,
        repository_root: &Path,
        branch: &str,
        paths: &[PathBuf],
        mode: &PrMode,
    ) -> Result<PrOutcome, FleetError> {
        self.publish_authorized(
            repository_root,
            branch,
            paths,
            mode,
            &Authorization::empty(),
        )
        .await
    }

    pub async fn publish_authorized(
        &self,
        repository_root: &Path,
        branch: &str,
        paths: &[PathBuf],
        mode: &PrMode,
        authorization: &Authorization,
    ) -> Result<PrOutcome, FleetError> {
        if matches!(mode, PrMode::Disabled) {
            return Ok(PrOutcome::Disabled);
        }
        let gh = if matches!(mode, PrMode::Open { .. }) {
            let Some(gh) = find_executable("gh") else {
                return Ok(PrOutcome::Unavailable {
                    branch: branch.into(),
                    reason: "gh CLI was not found".into(),
                });
            };
            if let Some(url) = lookup_pr(&gh, repository_root, branch).await? {
                return Ok(PrOutcome::PullRequestReused {
                    branch: branch.into(),
                    url,
                });
            }
            Some(gh)
        } else {
            None
        };
        let repository = GitRepository::discover(repository_root)?
            .with_policy_root(repository_root)
            .with_authorization(authorization.clone());
        if repository.branch().await? != branch {
            return Err(FleetError::SafetyRefusal {
                repository: repository_root.display().to_string(),
                reason: "publication branch differs from checked-out branch".into(),
            });
        }
        repository
            .stage_paths(paths.iter().map(PathBuf::as_path))
            .await?;
        // Retry after a successful commit/push must not create an empty commit.
        if !repository
            .diff(codeforge_git::DiffScope::Staged)
            .await?
            .is_empty()
        {
            repository
                .commit("chore(codeforge): safe refactoring pass")
                .await?;
        }
        repository.push_branch(branch).await?;
        let PrMode::Open { title, body } = mode else {
            return Ok(PrOutcome::BranchCreated {
                branch: branch.to_owned(),
            });
        };
        let gh = gh.expect("open mode resolves gh before any mutation");
        let output = VerificationPipeline
            .run_scoped_command(create_pr_command(&gh, title, body, branch, repository_root))
            .await?;
        if !output.success() || output.output_truncated {
            return Ok(PrOutcome::Unavailable {
                branch: branch.to_owned(),
                reason: format!("PR creation unavailable: {}", output.stderr.trim()),
            });
        }
        Ok(PrOutcome::PullRequestCreated {
            branch: branch.to_owned(),
            url: output.stdout.trim().to_owned(),
        })
    }
}

/// Publishing a pull request is a `Publish`-level action, not `Execute` (ADR-0022).
/// The lookup carries the same level on purpose: it runs at the top of `publish()`
/// and inside `create_branch()`, both before any mutation, so grading it is what
/// makes the refusal land before `stage`/`commit`/`push`.
fn create_pr_command(
    gh: &Path,
    title: &str,
    body: &str,
    branch: &str,
    repository_root: &Path,
) -> ScopedCommandSpec {
    ScopedCommandSpec::new(
        gh,
        [
            "pr", "create", "--title", title, "--body", body, "--head", branch,
        ],
        repository_root,
    )
    .with_policy_root(repository_root)
    .with_policy_level(PermissionLevel::Publish)
    .timeout(std::time::Duration::from_secs(60))
}

fn lookup_pr_command(gh: &Path, root: &Path, branch: &str) -> ScopedCommandSpec {
    ScopedCommandSpec::new(
        gh,
        [
            "pr", "list", "--state", "all", "--head", branch, "--json", "url", "--limit", "2",
        ],
        root,
    )
    .with_policy_root(root)
    .with_policy_level(PermissionLevel::Publish)
    .timeout(std::time::Duration::from_secs(30))
}

async fn lookup_pr(gh: &Path, root: &Path, branch: &str) -> Result<Option<String>, FleetError> {
    let lookup = VerificationPipeline
        .run_scoped_command(lookup_pr_command(gh, root, branch))
        .await?;
    if !lookup.success() || lookup.output_truncated {
        return Err(FleetError::SafetyRefusal {
            repository: root.display().to_string(),
            reason: "PR lookup failed; refusing duplicate creation".into(),
        });
    }
    existing_pr_url(&lookup.stdout)
}

fn existing_pr_url(json: &str) -> Result<Option<String>, FleetError> {
    #[derive(Deserialize)]
    struct ExistingPr {
        url: String,
    }
    let prs: Vec<ExistingPr> = serde_json::from_str(json)?;
    if prs.len() > 1 || prs.iter().any(|pr| !pr.url.starts_with("https://")) {
        return Err(FleetError::InvalidConfig("ambiguous PR lookup".into()));
    }
    Ok(prs.into_iter().next().map(|pr| pr.url))
}

fn sanitize(value: &str) -> String {
    let mut output = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    while output.contains("--") {
        output = output.replace("--", "-");
    }
    output.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_keys_and_pr_lookup_are_deterministic() {
        let a = serde_json::json!({"repository":"a", "revision":"1", "policy":"safe"});
        assert_eq!(PrManager::task_id(&a), PrManager::task_id(&a));
        assert_ne!(
            PrManager::task_id(&a),
            PrManager::task_id(
                &serde_json::json!({"repository":"a", "revision":"2", "policy":"safe"})
            )
        );
        assert_eq!(existing_pr_url("[]").unwrap(), None);
        assert_eq!(
            existing_pr_url(r#"[{"url":"https://github.com/o/r/pull/1"}]"#)
                .unwrap()
                .as_deref(),
            Some("https://github.com/o/r/pull/1")
        );
        assert!(existing_pr_url("{}").is_err());
        assert!(existing_pr_url(r#"[{"url":"https://a"},{"url":"https://b"}]"#).is_err());
    }

    #[test]
    fn branch_names_are_stable_safe_and_unique() {
        let left = PrManager::branch_name("codeforge/", "Fleet Mode v0.2");
        let right = PrManager::branch_name("codeforge/", "Fleet Mode v0.2");
        assert!(left.starts_with("codeforge/fleet-mode-v0-2-"));
        assert_eq!(left, right);
        assert_ne!(
            left,
            PrManager::branch_name("codeforge/", "fleet-mode-v0-2")
        );
    }

    /// The builders take the program path, so the stub is substituted into the
    /// spec `pr.rs` really builds: the assertion is about that spec's level, not
    /// about a hand-written equivalent. ADR-0022 decision 5.
    fn grant(root: &Path, program: &str, publish: bool) -> codeforge_verification::Authorization {
        let mut levels = vec![PermissionLevel::Execute];
        if publish {
            levels.push(PermissionLevel::Publish);
        }
        codeforge_verification::Authorization::for_workspace(
            codeforge_verification::GrantSource::HostSession,
            root,
            levels,
            [program],
        )
    }

    fn assert_publish_denial(error: codeforge_verification::VerificationError) {
        assert!(
            matches!(
                error.failure(),
                Some(codeforge_verification::VerificationFailure::Denied { code, .. })
                    if code == "CF_POLICY_PUBLISH_DENIED"
            ),
            "unexpected refusal: {error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn publication_is_refused_before_any_mutation_under_an_execution_grant() {
        use std::os::unix::fs::PermissionsExt;

        let repo = tempfile::tempdir().expect("tempdir");
        let root = repo.path();
        let stub_dir = tempfile::tempdir().expect("tempdir");
        let marker = stub_dir.path().join("stub-ran");
        let stub = stub_dir.path().join("gh-stub");
        std::fs::write(&stub, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let program = stub.to_str().expect("utf-8 stub path").to_owned();

        let denied = VerificationPipeline
            .run_scoped_command(
                lookup_pr_command(Path::new(&program), root, "codeforge/x")
                    .with_authorization(grant(root, &program, false)),
            )
            .await
            .expect_err("an execution grant must not open publication");
        assert_publish_denial(denied);
        assert!(
            !marker.exists(),
            "the stub must not run once publication is refused"
        );

        let admitted = VerificationPipeline
            .run_scoped_command(
                lookup_pr_command(Path::new(&program), root, "codeforge/x")
                    .with_authorization(grant(root, &program, true)),
            )
            .await
            .expect("a publish grant admits the spawn");
        assert!(admitted.exit_code.is_some(), "the process really ran");
        assert!(marker.exists(), "the stub ran under a publish grant");
    }

    /// `CreateProcess` cannot execute a `.cmd`/`.bat` stub directly, so the Windows
    /// side asserts the refusal code and that the admitted spawn really starts, and
    /// does **not** claim the marker-file evidence the unix test has. ADR-0022
    /// 未验证 4.
    #[cfg(windows)]
    #[tokio::test]
    async fn publication_is_refused_before_any_mutation_under_an_execution_grant() {
        let repo = tempfile::tempdir().expect("tempdir");
        let root = repo.path();
        let program = Path::new("cmd");

        let denied = VerificationPipeline
            .run_scoped_command(
                create_pr_command(program, "t", "b", "codeforge/x", root)
                    .with_authorization(grant(root, "cmd", false)),
            )
            .await
            .expect_err("an execution grant must not open publication");
        assert_publish_denial(denied);

        let admitted = VerificationPipeline
            .run_scoped_command(
                create_pr_command(program, "t", "b", "codeforge/x", root)
                    .with_authorization(grant(root, "cmd", true)),
            )
            .await
            .expect("a publish grant admits the spawn");
        assert!(
            admitted.exit_code.is_some(),
            "the process really started under a publish grant"
        );
    }
}
