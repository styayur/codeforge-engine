use codeforge_core::CodeForgeEngine;
use codeforge_fleet::{
    CacheKey, FleetCache, FleetCommand, FleetConfig, FleetRunOptions, FleetRunner,
};
use codeforge_protocol::{
    CancellationToken, VerificationStatus,
    policy::{Authorization, Grant, GrantSource, PermissionLevel},
};
use std::{fs, path::Path, process::Command};

/// Isolate fixture commits from git configuration and the surrounding checkout.
fn fixture_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .env_clear()
        .envs(codeforge_protocol::spawn::inherited_environment_allowlist())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repo.join("empty-global-config"))
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[tokio::test]
async fn fleet_format_authorizes_before_writing_then_applies_the_verified_patch_and_undoes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let repo = root.join("repo");
    let file = repo.join("src/lib.rs");
    fs::create_dir_all(repo.join("src")).unwrap();
    let before = "pub fn sum(a:i32,b:i32)->i32{a+b}\n#[test] fn adds(){assert_eq!(sum(2,3),5);}\n";
    fs::write(&file, before).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname='example'\nversion='0.0.0'\nedition='2021'\n",
    )
    .unwrap();
    fixture_git(&repo, &["init", "-q", "--template="]);
    fixture_git(&repo, &["add", "Cargo.toml", "src/lib.rs"]);
    fixture_git(&repo, &["commit", "-qm", "temporary test fixture"]);
    let config = FleetConfig::from_toml_str(
        "[fleet]\nname='fixture'\nworkspace_root='.'\nrepositories=['repo']",
        root.join("fleet.toml"),
    )
    .unwrap();
    let mut options = FleetRunOptions::new(FleetCommand::Format);
    options.apply = true;
    options.dry_run = false;
    let runner = FleetRunner::new(config).with_authorization(Authorization::empty());
    assert!(runner.run(options.clone()).await.is_err());
    let programs = ["rustfmt", "cargo"].map(|name| {
        codeforge_engines::find_executable(name)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    });
    // The temp sandbox must independently be covered by Execute. Only the
    // fixture workspace has Write and only two concrete programs are admitted.
    let authorization = Authorization::with_grants([
        Grant::new(
            GrantSource::HostSession,
            [root.to_owned()],
            [PermissionLevel::Write],
            std::iter::empty::<String>(),
        ),
        Grant::new(
            GrantSource::HostSession,
            [std::env::temp_dir()],
            [PermissionLevel::Execute],
            programs,
        ),
    ]);
    let runner = runner.with_authorization(authorization.clone());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        runner
            .clone()
            .with_cancellation(cancelled)
            .run(options.clone())
            .await
            .is_err()
    );
    for path in ["../escape", ".codeforge/history", ".git/custom"] {
        let mut invalid = options.clone();
        invalid.report_dir = Some(path.into());
        assert!(runner.run(invalid).await.is_err());
    }
    fs::create_dir(repo.join(".codeforge")).unwrap();
    let policy = repo.join(".codeforge/policy.toml");
    fs::write(&policy, "[permissions]\nwrite=false\n").unwrap();
    assert!(runner.run(options.clone()).await.is_err());
    assert!(!root.join(".codeforge").exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    fs::remove_file(policy).unwrap();

    let summary = runner.run(options).await.unwrap();
    assert_eq!(summary.repositories.len(), 1);
    let result = &summary.repositories[0];
    let Some(evidence) = result.evidence.as_ref() else {
        panic!(
            "fleet format failed: {:?}: {}",
            result.status, result.message
        );
    };
    for check in [
        &evidence.after.syntax,
        &evidence.after.build,
        &evidence.after.tests,
    ] {
        assert_eq!(check.status, VerificationStatus::Passed, "{check:?}");
    }
    assert!(evidence.report_dir.join("report.json").is_file());
    assert!(fs::read_to_string(&file).unwrap().contains("a + b"));
    let engine = CodeForgeEngine::open(&repo)
        .unwrap()
        .with_authorization(authorization);
    let history = engine.history().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].patch.id, evidence.patch.as_ref().unwrap().id);
    engine.undo(&history[0].id).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    assert!(engine.history().unwrap().is_empty());

    // An audit cache entry is bound to its serialized summary and report.
    // A changed local cache must cause a miss, never a fresh result.
    let cache_root = summary.report_dir.parent().unwrap();
    let key = CacheKey::new("repo", Some("fixture".into()), "config", "tool", "rules");
    let mut cache = FleetCache::load(cache_root).unwrap();
    cache.insert(key.clone(), result.clone());
    cache.save().unwrap();
    assert!(FleetCache::load(cache_root).unwrap().get(&key).is_some());
    let cache_path = cache_root.join("cache.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    json["entries"][key.stable_id()]["message"] = "altered".into();
    fs::write(cache_path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(FleetCache::load(cache_root).unwrap().get(&key).is_none());
}
