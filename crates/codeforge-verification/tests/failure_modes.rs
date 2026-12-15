use std::path::Path;
use std::time::Duration;

use codeforge_protocol::VerificationStatus;
use codeforge_verification::{
    Authorization, CommandSpec, GrantSource, PermissionLevel, VerificationPipeline,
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
    let spec = CommandSpec::new(program, std::iter::empty::<&str>(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program));
    let result = VerificationPipeline.run_optional(Some(spec)).await;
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
    let spec = CommandSpec::new(program, args.iter().copied(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program))
        .timeout(Duration::from_millis(100));

    let result = VerificationPipeline.run_command(spec).await.expect("run");
    assert!(result.timed_out);
    assert!(!result.success());
}

#[tokio::test]
async fn compile_failure_is_failed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("broken.rs");
    std::fs::write(&source, "fn main( {\n").expect("write");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let spec = CommandSpec::new(
        rustc.clone(),
        [source.to_string_lossy().to_string()],
        temp.path(),
    )
    .with_policy_root(temp.path())
    .with_authorization(host_session(temp.path(), &rustc))
    .timeout(Duration::from_secs(30));
    let result = VerificationPipeline.run_optional(Some(spec)).await;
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
    let spec = CommandSpec::new("cargo", std::iter::empty::<&str>(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(Authorization::empty());
    let result = VerificationPipeline.run_optional(Some(spec)).await;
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
    let spec = CommandSpec::new("cargo", std::iter::empty::<&str>(), temp.path());
    let result = VerificationPipeline.run_optional(Some(spec)).await;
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
    let spec = CommandSpec::new(program, args.iter().copied(), temp.path())
        .with_policy_root(temp.path())
        .with_authorization(host_session(temp.path(), program))
        .timeout(Duration::from_millis(100));

    let result = VerificationPipeline.run_optional(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Failed);
    assert_eq!(result.reason.as_deref(), Some("timeout"));
}
