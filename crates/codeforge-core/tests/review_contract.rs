use codeforge_core::{
    CodeForgeEngine, ReviewOptions,
    policy::{Authorization, GrantSource, PermissionLevel},
};
use codeforge_protocol::{Language, VerificationStatus as Status};
use std::{fs, path::Path, process::Command};

/// Use a private PATH in a child test process. Never change the test runner's
/// environment, install anything, or run programs from the source workspace.
#[tokio::test]
async fn actual_external_runs_cache_and_plan_slots() {
    if std::env::var_os("ERGONDESU_TEST_REVIEW_TOOLS").is_some() {
        isolated_review_consumer().await;
        return;
    }
    let tools = tempfile::tempdir().unwrap();
    let fixture = tools
        .path()
        .join(format!("ruff{}", std::env::consts::EXE_SUFFIX));
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    assert!(
        Command::new(compiler)
            .args(["--edition=2024", "tests/fixtures/review_tools.rs", "-o"])
            .arg(&fixture)
            .status()
            .unwrap()
            .success()
    );
    for name in ["cargo", "go", "cmake", "ctest"] {
        fs::copy(
            &fixture,
            tools
                .path()
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "actual_external_runs_cache_and_plan_slots",
            "--nocapture",
        ])
        .env("PATH", tools.path())
        .env("ERGONDESU_TEST_REVIEW_TOOLS", tools.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("G5 review checks complete"));
}

fn granted(root: &Path) -> CodeForgeEngine {
    let dir = std::env::var_os("ERGONDESU_TEST_REVIEW_TOOLS").unwrap();
    let programs = ["cargo", "go", "cmake", "ctest", "ruff"].map(|name| {
        Path::new(&dir)
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
            .to_string_lossy()
            .into_owned()
    });
    CodeForgeEngine::open(root)
        .unwrap()
        .with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            root,
            [PermissionLevel::Execute],
            programs,
        ))
}

async fn isolated_review_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.py"), "if value == None:\n    pass\n").unwrap();
    fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
    fs::write(root.join("Cargo.toml"), "").unwrap();
    let external = ReviewOptions {
        include_external: true,
        ..Default::default()
    };
    let denied = CodeForgeEngine::open(root)
        .unwrap()
        .with_authorization(Authorization::empty())
        .review(external.clone())
        .await
        .unwrap();
    assert_eq!(denied.coverage.external_runs.len(), 2);
    assert!(denied.coverage.external_runs.iter().all(|run|run.status==Status::Unavailable && run.reason.as_deref()==Some("denied")));
    assert!(!root.join("ruff.count").exists());

    let engine = granted(root);
    let first = engine.review(external.clone()).await.unwrap();
    assert_eq!(first.coverage.submitted_files, 3);
    assert!(first.coverage.cache_hits.is_empty());
    assert_eq!(first.coverage.external_runs.len(), 2);
    assert!(
        first
            .coverage
            .external_runs
            .iter()
            .all(|run| run.status == Status::Passed)
    );
    assert_eq!(first.coverage.external_runs[0].submitted_files, Some(1));
    assert_eq!(fs::read_to_string(root.join("ruff.count")).unwrap(), "1");
    assert_eq!(first.coverage.external_runs[1].scope, "project");
    assert_eq!(first.coverage.external_runs[1].submitted_files, None);
    assert!(first.diagnostics.iter().any(|item| item.rule_id == "X999"));

    fs::remove_file(root.join("ruff.count")).unwrap();
    let cached = engine.review(ReviewOptions::default()).await.unwrap();
    assert!(
        cached
            .diagnostics
            .iter()
            .all(|d| !d.engine.contains("ruff") && d.rule_id != "X999")
    );
    assert!(!root.join("ruff.count").exists());
    assert_eq!(cached.coverage.selected_files, 3);
    assert_eq!(cached.coverage.submitted_files, 0);
    assert_eq!(cached.coverage.cache_hits.len(), 3);
    assert!(
        cached
            .coverage
            .languages
            .iter()
            .all(|lang| lang.submitted_files == 0)
    );
    for hit in cached.coverage.cache_hits {
        assert!(hit.cached && hit.producer.ends_with("-builtin"));
        assert_eq!(
            hit.content_hash,
            codeforge_workspace::hash_file(root.join(hit.file)).unwrap()
        );
    }
    fs::write(root.join("a.py"), "value = 3\n").unwrap();
    let changed = engine.review(external.clone()).await.unwrap();
    assert_eq!(changed.coverage.submitted_files, 1);
    assert_eq!(
        changed
            .coverage
            .languages
            .iter()
            .filter(|l| l.submitted_files > 0)
            .map(|l| l.language)
            .collect::<Vec<_>>(),
        vec![Language::Python]
    );
    for mode in ["fail", "broken"] {
        fs::write(root.join(mode), "").unwrap();
        let runs = engine
            .review(external.clone())
            .await
            .unwrap()
            .coverage
            .external_runs;
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|run| run.status == Status::Failed));
        if mode == "fail" {
            assert_eq!(runs[0].exit_code, Some(72));
            assert_eq!(runs[1].exit_code, Some(73));
        } else {
            assert!(
                runs.iter()
                    .all(|run| run.reason.as_deref() == Some("invalid_output"))
            );
        }
        fs::remove_file(root.join(mode)).unwrap();
    }

    for (name, source, build, test) in [
        ("a.go", "package a\n", "build", "test"),
        ("a.c", "int main(void){return 0;}", "--build", "--test-dir"),
    ] {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(name), source).unwrap();
        fs::write(project.path().join("CMakeLists.txt"), "").unwrap();
        let engine = granted(project.path());
        let plan = engine.build_verification_plan(true);
        assert_eq!(plan.build.unwrap().args[0], build);
        assert_eq!(plan.tests.unwrap().args[0], test);
        let result = engine.verify(true).await.unwrap();
        assert_eq!(result.build.status, Status::Passed, "{:?}", result.build);
        assert_eq!(result.tests.status, Status::Passed, "{:?}", result.tests);
    }
    println!("G5 review checks complete");
}

#[tokio::test]
async fn syntax_requires_an_actual_grammar_and_counts_only_parsed_sources() {
    for ext in ["md", "json", "yaml", "toml", "html", "css"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("file.{ext}"));
        fs::write(&path, "text").unwrap();
        let engine = CodeForgeEngine::open(dir.path()).unwrap();
        let result = engine.verify(false).await.unwrap();
        assert_eq!(result.syntax.status, Status::Unavailable, "{ext}");
        fs::write(dir.path().join("a.rs"), "fn a() {}").unwrap();
        let result = engine.verify(false).await.unwrap();
        assert_eq!(result.syntax.status, Status::Passed);
        assert!(
            result
                .syntax
                .message
                .unwrap()
                .contains("1 source files parsed successfully; syntax unavailable for 1 files")
        );
        fs::write(dir.path().join("a.rs"), "fn (").unwrap();
        assert_eq!(
            engine.verify(false).await.unwrap().syntax.status,
            Status::Failed
        );
    }
}

#[test]
fn report_writes_bind_to_permission_workspace_and_original_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let baseline = Path::new(".codeforge/baseline.json");
    let denied = CodeForgeEngine::open(root)
        .unwrap()
        .with_authorization(Authorization::empty());
    assert!(denied.report_target(baseline).is_err());
    assert!(!root.join(".codeforge").exists());

    let engine =
        CodeForgeEngine::open(root)
            .unwrap()
            .with_authorization(Authorization::for_workspace(
                GrantSource::HostSession,
                root,
                [PermissionLevel::Write],
                std::iter::empty::<String>(),
            ));
    for path in [
        "../escaped.json",
        ".git/other.json",
        ".codeforge/history/record.json",
        "src/lib.rs",
    ] {
        assert!(engine.report_target(Path::new(path)).is_err(), "{path}");
    }
    let stale = engine.report_target(baseline).unwrap();
    let current = engine.report_target(&root.join(baseline)).unwrap();
    assert!(current.original().is_none());
    current.publish(b"accepted").unwrap();
    assert!(stale.publish(b"stale").is_err());
    let changed = engine.report_target(baseline).unwrap();
    assert_eq!(changed.original(), Some(&b"accepted"[..]));
    fs::write(root.join(baseline), b"concurrent").unwrap();
    assert!(changed.publish(b"old").is_err());
    assert_eq!(fs::read(root.join(baseline)).unwrap(), b"concurrent");
    fs::write(
        root.join(".codeforge/policy.toml"),
        "[permissions]\nwrite = false\n",
    )
    .unwrap();
    assert!(engine.report_target(baseline).is_err());
}
