use std::fs;

use codeforge_core::{CodeForgeEngine, ReviewOptions};

#[tokio::test]
async fn reviewed_standard_string_fix_is_idempotent_and_parseable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("example.rs");
    fs::write(
        &path,
        "fn check(value: &str) -> bool {\n    value.len() == 0\n}\n",
    )
    .expect("fixture");
    let engine = CodeForgeEngine::open(temp.path()).expect("engine");
    let first = engine
        .review(ReviewOptions::default())
        .await
        .expect("first review");
    let diagnostic = first
        .diagnostics
        .iter()
        .find(|diagnostic| !diagnostic.fixes.is_empty())
        .expect("reviewable suggestion");
    assert!(!diagnostic.safe_fix_available);
    let preview = engine
        .preview_fix(&diagnostic.id, 0)
        .expect("preview")
        .preview;
    use codeforge_core::policy::{Authorization, Grant, GrantSource, PermissionLevel};
    let denied = CodeForgeEngine::open(temp.path())
        .unwrap()
        .with_authorization(Authorization::with_grants([]));
    assert!(denied.apply_preview(&preview, "denied", true).is_err());
    assert!(denied.undo("denied").is_err());
    assert!(!temp.path().join(".codeforge").exists());
    let engine = engine.with_authorization(Authorization::with_grants([Grant::new(
        GrantSource::HostSession,
        [temp.path().to_path_buf()],
        [PermissionLevel::Write],
        Vec::<String>::new(),
    )]));
    let transaction = engine
        .apply_preview(&preview, "idempotency fixture", false)
        .expect("apply");
    let history = temp
        .path()
        .join(".codeforge/history")
        .join(format!("{}.json", transaction.id));
    let saved = fs::read(&history).unwrap();
    assert!(
        matches!(denied.undo(&transaction.id), Err(codeforge_core::CoreError::Io(e))
        if e.kind() == std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fs::read(&history).unwrap(), saved);
    assert!(!temp.path().join(".codeforge/workspace.lock").exists());
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "fn check(value: &str) -> bool {\n    value.is_empty()\n}\n"
    );

    let second = engine
        .review(ReviewOptions::default())
        .await
        .expect("second review");
    assert!(!second.diagnostics.iter().any(|diagnostic| {
        diagnostic.rule_id == "RS-PERFORMANCE-001" && !diagnostic.fixes.is_empty()
    }));
}
