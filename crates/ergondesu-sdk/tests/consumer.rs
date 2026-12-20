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
