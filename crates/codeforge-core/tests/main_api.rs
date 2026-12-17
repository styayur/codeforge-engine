//! Consumer-side checks against the public API of main at 8e4cc1c.
use codeforge_core::{AiProvider, DisabledAiProvider};
use codeforge_engines::SyntaxFacts;
use codeforge_protocol::{
    Patch, ToolchainSnapshot, TransactionRecord, VerificationCheck, VerificationResult,
    VerificationStatus,
};
use codeforge_transform::{
    ApplyOptions, PreparedChange, PreparedFile, TransactionManager, TransformError,
};
use codeforge_verification::{CommandSpec, VerificationError, VerificationPipeline};
use std::time::Duration;

#[tokio::test]
async fn existing_consumers_can_still_build_records_and_use_optional_components() {
    let snapshot = ToolchainSnapshot::default();
    let record = TransactionRecord {
        id: "compat".into(),
        created_at: snapshot.captured_at,
        title: String::new(),
        patch: empty_patch(),
        verification: VerificationResult::default(),
        benchmarks: vec![],
        files: vec![],
    };
    assert_eq!(record.created_at, snapshot.captured_at);
    let _: SyntaxFacts = SyntaxFacts {
        symbols: vec![],
        truncated: false,
        syntax_errors: false,
    };
    let _ = codeforge_plugin::PluginManager::new();
    let _ = codeforge_scheduler::TaskScheduler::new(1);
    assert!(!DisabledAiProvider::default().policy().enabled);
    let _ = codeforge_benchmark::environment();
}
fn empty_patch() -> Patch {
    Patch {
        id: String::new(),
        transformation_ids: vec![],
        files: vec![],
        additions: 0,
        deletions: 0,
    }
}
#[tokio::test]
async fn legacy_commands_cannot_bypass_host_policy() {
    let temp = tempfile::tempdir().unwrap();
    let spec = CommandSpec {
        program: "rustc".into(),
        args: vec!["--version".into()],
        cwd: temp.path().to_owned(),
        timeout: Duration::from_secs(3),
        max_output_bytes: 1024,
        env: Default::default(),
        label: "probe".into(),
    };
    let err = VerificationPipeline
        .run_command(spec.clone())
        .await
        .unwrap_err();
    match err {
        VerificationError::Start { .. } => panic!("unbound command reached spawn"),
        VerificationError::Io(_) => assert!(err.failure().is_some()),
    }
    let check: VerificationCheck = VerificationPipeline.run_optional(Some(spec)).await;
    let VerificationCheck {
        status,
        message: _,
        duration_ms: _,
        command: _,
    } = check;
    assert_eq!(status, VerificationStatus::Unavailable);
}
#[test]
fn altered_preview_path_is_refused_even_with_force() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("in.txt"), "original").unwrap();
    let outside = temp.path().join("other.txt");
    std::fs::write(&outside, "original").unwrap();
    let preview = PreparedChange {
        patch: empty_patch(),
        files: vec![PreparedFile {
            path: outside.clone(),
            relative_path: "in.txt".into(),
            before: "original".into(),
            after: "changed".into(),
            before_hash: codeforge_workspace::hash_file(&outside).unwrap(),
            after_hash: String::new(),
        }],
    };
    let result = TransactionManager::new(&root).unwrap().apply(
        &preview,
        "test",
        VerificationResult::default(),
        vec![],
        ApplyOptions { force: true },
    );
    assert!(matches!(result, Err(TransformError::OutsideWorkspace(_))));
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "original");
}
