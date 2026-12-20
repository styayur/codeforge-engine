//! Exercise the actual command handlers with Tauri's managed state. No webview
//! or synthetic frontend response stands in for the command under test.
use super::*;
use codeforge_core::policy::{Authorization, GrantSource, PermissionLevel};
use std::fs;
use tauri::Manager;

#[test]
fn desktop_review_grants_verification_and_history() {
    let app = tauri::test::mock_app();
    app.manage(DesktopState::default());
    let state = app.state::<DesktopState>();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("lib.rs");
    let original = "pub fn empty(values: &[i32]) -> bool { values.len() == 0 }\n";
    fs::write(&source, original).unwrap();
    fs::write(
        root.join(".codeforge.toml"),
        "[commands.test]\nprogram='rustc'\nargs=['--version']\n",
    )
    .unwrap();

    tauri::async_runtime::block_on(async {
        open_workspace(root.to_owned(), state.clone())
            .await
            .unwrap();
        let engine = |auth| {
            Arc::new(
                CodeForgeEngine::open(root)
                    .unwrap()
                    .with_authorization(auth),
            )
        };
        *state.engine.write().await = Some(engine(Authorization::empty()));
        let review = run_review(false, false, state.clone()).await.unwrap();
        let diagnostic: Diagnostic = serde_json::from_value(
            review["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["rule_id"] == "RS-PERFORMANCE-001")
                .unwrap()
                .clone(),
        )
        .unwrap();
        let cached = run_review(false, false, state.clone()).await.unwrap();
        assert_eq!(cached["coverage"]["submitted_files"], 0);
        assert_eq!(cached["coverage"]["cache_hits"][0]["cached"], true);

        let preview = preview_fix(diagnostic.id.clone(), 0, state.clone())
            .await
            .unwrap();
        let id = preview["preview_id"].as_str().unwrap();
        let denied = apply_fix(id.to_owned(), true, state.clone())
            .await
            .unwrap_err();
        assert!(denied.contains("CF_POLICY"), "{denied}");
        assert!(
            save_finding_disposition(
                diagnostic.clone(),
                FindingDisposition::HumanReview,
                None,
                state.clone()
            )
            .await
            .unwrap_err()
            .contains("CF_POLICY")
        );
        let tests = run_verification(false, state.clone()).await.unwrap();
        assert_eq!(tests["tests"]["reason"], "denied");
        assert!(!root.join(".codeforge").exists());
        assert_eq!(fs::read_to_string(&source).unwrap(), original);

        let grant = |level| {
            Authorization::for_workspace(GrantSource::HostSession, root, [level], ["rustc"])
        };
        *state.engine.write().await = Some(engine(grant(PermissionLevel::Execute)));
        let checks = run_verification(false, state.clone()).await.unwrap();
        assert_eq!(checks["tests"]["exit_code"], 0, "{checks}");
        fs::write(
            root.join(".codeforge.toml"),
            r#"[commands.test]
program = "python"
args = ["-c", "from pathlib import Path; import time; Path('running').touch(); time.sleep(30)"]
"#,
        )
        .unwrap();
        *state.engine.write().await = Some(engine(Authorization::for_workspace(
            GrantSource::HostSession,
            root,
            [PermissionLevel::Execute],
            ["python"],
        )));
        let (cancelled, ()) = tokio::join!(run_verification(false, state.clone()), async {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while !root.join("running").exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("verification process must run before it is cancelled");
            cancel_verification(state.clone()).await.unwrap();
        });
        assert_eq!(cancelled.unwrap()["tests"]["reason"], "cancelled");
        assert!(state.verification.lock().await.is_none());
        *state.engine.write().await = Some(engine(grant(PermissionLevel::Write)));
        run_review(false, false, state.clone()).await.unwrap();
        let preview = preview_fix(diagnostic.id.clone(), 0, state.clone())
            .await
            .unwrap();
        let response = apply_fix(
            preview["preview_id"].as_str().unwrap().to_owned(),
            false,
            state.clone(),
        )
        .await
        .unwrap();
        let tx = response["id"].as_str().unwrap();
        assert_eq!(list_history(state.clone()).await.unwrap()[0]["id"], tx);
        assert!(
            fs::read_to_string(&source)
                .unwrap()
                .contains("values.is_empty()")
        );
        let stored = root.join(".codeforge/history").join(format!("{tx}.json"));
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(&stored).unwrap()).unwrap();
        assert_eq!(journal["evidence"]["preview_id"], preview["preview_id"]);
        undo_fix(tx.to_owned(), state.clone()).await.unwrap();
        assert!(stored.with_extension("revoked").is_file());
        assert!(stored.with_extension("revocation").is_file());
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        save_finding_disposition(
            diagnostic,
            FindingDisposition::HumanReview,
            None,
            state.clone(),
        )
        .await
        .unwrap();
        assert!(root.join(".codeforge/baseline.json").is_file());
        close_workspace(state.clone()).await.unwrap();
    });
}
