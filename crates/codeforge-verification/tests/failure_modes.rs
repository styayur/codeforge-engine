use std::time::Duration;

use codeforge_protocol::VerificationStatus;
use codeforge_verification::{CommandSpec, VerificationPipeline};

#[tokio::test]
async fn missing_executable_is_unavailable() {
    let spec = CommandSpec::new(
        "codeforge-command-does-not-exist",
        std::iter::empty::<&str>(),
        std::env::current_dir().expect("cwd"),
    );
    let result = VerificationPipeline.run_optional(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Unavailable);
    assert_eq!(result.reason.as_deref(), Some("unavailable"));
}

#[tokio::test]
async fn timeout_is_reported_and_process_is_stopped() {
    let cwd = std::env::current_dir().expect("cwd");
    #[cfg(windows)]
    let spec = CommandSpec::new(
        "powershell",
        ["-NoProfile", "-Command", "Start-Sleep -Seconds 5"],
        cwd,
    )
    .timeout(Duration::from_millis(100));
    #[cfg(unix)]
    let spec = CommandSpec::new("sh", ["-c", "sleep 5"], cwd).timeout(Duration::from_millis(100));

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
    let spec = CommandSpec::new(rustc, [source.to_string_lossy().to_string()], temp.path())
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
    let spec = CommandSpec::new(
        "cargo",
        std::iter::empty::<&str>(),
        std::env::current_dir().expect("cwd"),
    )
    .with_policy_root(temp.path())
    .with_authorization(codeforge_verification::Authorization::empty());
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
async fn timeout_binds_timeout_reason_and_executes_via_failed_status() {
    let cwd = std::env::current_dir().expect("cwd");
    #[cfg(windows)]
    let spec = CommandSpec::new(
        "powershell",
        ["-NoProfile", "-Command", "Start-Sleep -Seconds 5"],
        cwd,
    )
    .timeout(Duration::from_millis(100));
    #[cfg(unix)]
    let spec = CommandSpec::new("sh", ["-c", "sleep 5"], cwd).timeout(Duration::from_millis(100));

    let result = VerificationPipeline.run_optional(Some(spec)).await;
    assert_eq!(result.status, VerificationStatus::Failed);
    assert_eq!(result.reason.as_deref(), Some("timeout"));
}
