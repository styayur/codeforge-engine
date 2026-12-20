use ergondesu_sdk::{
    Engine, dependencies,
    policy::{Authorization, PermissionLevel, PolicyEngine},
};

#[test]
fn external_consumer_uses_shared_graph_and_policy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.ts"), "import {x} from './b';").unwrap();
    std::fs::write(root.join("b.ts"), "export const x = 1;").unwrap();
    let auth = Authorization::with_grants([]);
    let _engine = Engine::open(root).unwrap().with_authorization(auth.clone());
    let policy = PolicyEngine::with_authorization(auth);
    policy
        .require(root, PermissionLevel::Analyze, None)
        .unwrap();
    assert!(policy.require(root, PermissionLevel::Write, None).is_err());
    assert!(
        dependencies::build(root, 100)
            .unwrap()
            .edges
            .iter()
            .any(|e| e.from == "a.ts" && e.to == "b.ts")
    );
    assert!(!root.join(".codeforge").exists());
}

#[tokio::test]
async fn sdk_consumer_enforces_each_grant_and_records_only_authorized_effects() {
    use ergondesu_sdk::{
        ReviewOptions,
        policy::GrantSource,
        protocol::{CancellationToken, VerificationStatus},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let src = root.join("lib.rs");
    let original = "pub fn empty(values: &[i32]) -> bool { values.len() == 0 }\n";
    std::fs::write(&src, original).unwrap();
    std::fs::write(
        root.join(".codeforge.toml"),
        "[commands.test]\nprogram='rustc'\nargs=['--version']\n",
    )
    .unwrap();
    let engine = |levels: Vec<_>, program: &str| {
        Engine::open(root)
            .unwrap()
            .with_authorization(Authorization::for_workspace(
                GrantSource::HostSession,
                root,
                levels,
                [program],
            ))
    };
    let read = Engine::open(root)
        .unwrap()
        .with_authorization(Authorization::empty());
    let report = read.review(ReviewOptions::default()).await.unwrap();
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "RS-PERFORMANCE-001")
        .unwrap();
    let preview = read.preview_fix(&diagnostic.id, 0).unwrap().preview;
    assert!(read.apply_preview(&preview, "without grant", true).is_err());
    assert_eq!(
        read.verify(false).await.unwrap().tests.status,
        VerificationStatus::Unavailable
    );
    let execute = engine(vec![PermissionLevel::Execute], "rustc");
    assert!(
        execute
            .apply_preview(&preview, "wrong grant", false)
            .is_err()
    );
    let token = CancellationToken::new();
    token.cancel();
    let check = execute
        .verify_with_cancellation(false, token)
        .await
        .unwrap()
        .tests;
    assert_eq!(check.reason.as_deref(), Some("cancelled"));
    assert_eq!(
        execute.verify(false).await.unwrap().tests.status,
        VerificationStatus::Passed
    );
    assert_eq!(
        engine(vec![PermissionLevel::Execute], "not-rustc")
            .verify(false)
            .await
            .unwrap()
            .tests
            .status,
        VerificationStatus::Unavailable
    );
    assert_eq!(std::fs::read_to_string(&src).unwrap(), original);
    assert!(!root.join(".codeforge").exists());
    let write = engine(vec![PermissionLevel::Write], "rustc");
    assert_eq!(
        write.verify(false).await.unwrap().tests.status,
        VerificationStatus::Unavailable
    );
    let tx = write
        .apply_preview(&preview, "SDK consumer", false)
        .unwrap();
    assert!(
        std::fs::read_to_string(&src)
            .unwrap()
            .contains("values.is_empty()")
    );
    assert_eq!(read.history().unwrap()[0].id, tx.id);
    assert!(read.undo(&tx.id).is_err());
    let path = root
        .join(".codeforge/history")
        .join(format!("{}.json", tx.id));
    let journal = std::fs::read(&path).unwrap();
    write.undo(&tx.id).unwrap();
    assert_eq!(
        std::fs::read(path.with_extension("revoked")).unwrap(),
        journal
    );
    assert!(path.with_extension("revocation").is_file());
    assert_eq!(std::fs::read_to_string(src).unwrap(), original);
}
