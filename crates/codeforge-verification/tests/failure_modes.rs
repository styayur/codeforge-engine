use std::path::Path;
use std::time::Duration;

use codeforge_protocol::VerificationStatus;
use codeforge_verification::{
    Authorization, GrantSource, PermissionLevel, RepositoryPolicy, ScopedCommandSpec,
    VerificationFailure, VerificationPipeline,
};

/// ADR-0014 decision 1 removed the "no policy root means no policy check" path, so
/// every sample that expects a process to really run has to declare a root and a
/// host grant. The assertions below stay on the pre-existing failure modes; only
/// the construction changes.
fn host_session(root: &Path, program: &str) -> Authorization {
    Authorization::for_workspace(
        GrantSource::HostSession,
        root,
        [PermissionLevel::Execute],
        [program],
    )
}

#[tokio::test]
async fn missing_executable_is_unavailable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let program = "codeforge-command-does-not-exist";
    let spec = ScopedCommandSpec::new(program, std::iter::empty::<&str>(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program));
    let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Unavailable);
    assert_eq!(result.reason.as_deref(), Some("unavailable"));
}

#[tokio::test]
async fn timeout_is_reported_and_process_is_stopped() {
    let temp = tempfile::tempdir().expect("tempdir");
    #[cfg(windows)]
    let (program, args) = (
        "powershell",
        ["-NoProfile", "-Command", "Start-Sleep -Seconds 5"].as_slice(),
    );
    #[cfg(unix)]
    let (program, args) = ("sh", ["-c", "sleep 5"].as_slice());
    let spec = ScopedCommandSpec::new(program, args.iter().copied(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program))
        .timeout(Duration::from_millis(100));

    let result = VerificationPipeline
        .run_scoped_command(spec)
        .await
        .expect("run");
    assert!(result.timed_out);
    assert!(!result.success());
}

#[tokio::test]
async fn compile_failure_is_failed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("broken.rs");
    std::fs::write(&source, "fn main( {\n").expect("write");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let spec = ScopedCommandSpec::new(
        rustc.clone(),
        [source.to_string_lossy().to_string()],
        temp.path(),
    )
    .with_policy_root(temp.path())
    .with_authorization(host_session(temp.path(), &rustc))
    .timeout(Duration::from_secs(30));
    let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Failed);
    assert!(
        result.exit_code.is_some(),
        "a failed execution must record its exit code, got {:?} ({:?})",
        result.exit_code,
        result.message
    );
}

#[tokio::test]
async fn policy_denial_binds_denied_reason() {
    let temp = tempfile::tempdir().expect("tempdir");
    let spec = ScopedCommandSpec::new("cargo", std::iter::empty::<&str>(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(Authorization::empty());
    let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Unavailable);
    assert_eq!(result.reason.as_deref(), Some("denied"));
    assert!(
        result
            .message
            .as_deref()
            .is_some_and(|message| message.contains("CF_POLICY_DENIED")),
        "an ungranted level must surface the level denial code, got {:?}",
        result.message
    );
}

#[tokio::test]
async fn unbound_policy_root_binds_root_missing_reason() {
    let temp = tempfile::tempdir().expect("tempdir");
    let spec = ScopedCommandSpec::new("cargo", std::iter::empty::<&str>(), temp.path());
    let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Unavailable);
    assert_eq!(result.reason.as_deref(), Some("denied"));
    assert!(
        result
            .message
            .as_deref()
            .is_some_and(|message| message.contains("CF_POLICY_ROOT_MISSING")),
        "a missing root must be distinguishable from a level denial, got {:?}",
        result.message
    );
}

#[tokio::test]
async fn timeout_binds_timeout_reason_and_executes_via_failed_status() {
    let temp = tempfile::tempdir().expect("tempdir");
    #[cfg(windows)]
    let (program, args) = (
        "powershell",
        ["-NoProfile", "-Command", "Start-Sleep -Seconds 5"].as_slice(),
    );
    #[cfg(unix)]
    let (program, args) = ("sh", ["-c", "sleep 5"].as_slice());
    let spec = ScopedCommandSpec::new(program, args.iter().copied(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program))
        .timeout(Duration::from_millis(100));

    let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Failed);
    assert_eq!(result.reason.as_deref(), Some("timeout"));
}

/// A sandbox copy of a workspace carries no `.codeforge`, so the repository's own
/// ceiling only reaches the spawn when the caller names the source policy on the
/// spec (ADR-0017 decision 1). The control case proves the gap is real: left to the
/// copy, the very same command is admitted and fails at `spawn` instead.
#[tokio::test]
async fn inherited_repository_policy_denies_before_the_spawn() {
    let source = tempfile::tempdir().expect("source tempdir");
    let sandbox = tempfile::tempdir().expect("sandbox tempdir");
    std::fs::create_dir_all(source.path().join(".codeforge")).expect("mkdir");
    std::fs::write(
        source.path().join(".codeforge").join("policy.toml"),
        "allowed_programs = [\"only-this-tool\"]\n",
    )
    .expect("policy");
    let program = sandbox
        .path()
        .join("formatter")
        .join("cargo")
        .to_string_lossy()
        .into_owned();
    let spec = ScopedCommandSpec::new(program.clone(), std::iter::empty::<&str>(), sandbox.path())
        .with_policy_root(sandbox.path())
        .with_authorization(host_session(sandbox.path(), &program));

    let control = VerificationPipeline
        .run_scoped_command(spec)
        .await
        .expect_err("no such program exists");
    assert!(
        matches!(
            control,
            codeforge_verification::VerificationError::Start { .. }
        ),
        "without the hand-down the copy reports no repository policy, so the run is \
         admitted and only the spawn fails: {control:?}"
    );

    let spec = ScopedCommandSpec::new(program.clone(), std::iter::empty::<&str>(), sandbox.path())
        .with_policy_root(sandbox.path())
        .with_authorization(host_session(sandbox.path(), &program))
        .with_repository_policy(RepositoryPolicy::load(source.path()));
    let denied = VerificationPipeline
        .run_scoped_command(spec)
        .await
        .expect_err("the source repository listed a different tool");
    match denied.failure() {
        Some(VerificationFailure::Denied { code, message }) => {
            assert_eq!(code, "CF_POLICY_COMMAND_DENIED");
            assert!(
                message.contains("excluded by the repository allow-list"),
                "the refusal must name the repository layer, got {message}"
            );
        }
        other => panic!("expected a repository refusal, got {other:?}"),
    }
}
