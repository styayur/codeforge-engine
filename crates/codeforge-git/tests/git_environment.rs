//! Repository redirection through the ambient environment must not survive a
//! CodeForge spawn (ADR-0018 decision 4).

use std::path::Path;

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn init_repository(root: &Path, content: &str) {
    std::fs::create_dir_all(root).expect("create repository");
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(root)
            .status()
            .is_ok_and(|status| status.success()),
        "git is required for the environment fixtures"
    );
    assert!(git(root, &["config", "user.email", "cf@example.invalid"]).is_some());
    assert!(git(root, &["config", "user.name", "CodeForge"]).is_some());
    std::fs::write(root.join("file.txt"), content).expect("write file");
    assert!(git(root, &["add", "--", "file.txt"]).is_some());
    assert!(git(root, &["commit", "-qm", "base"]).is_some());
}

#[test]
fn ambient_git_directory_cannot_redirect_the_probed_repository() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let target = workspace.path().join("target");
    let imposter = workspace.path().join("imposter");
    init_repository(&target, "target\n");
    init_repository(&imposter, "imposter\n");
    let target_head = git(&target, &["rev-parse", "HEAD"]).expect("target head");
    let imposter_head = git(&imposter, &["rev-parse", "HEAD"]).expect("imposter head");
    assert_ne!(target_head, imposter_head, "fixtures must differ");

    // An unguarded git honours GIT_DIR over -C, which is exactly how a bound
    // commit could be made to describe the wrong repository.
    let redirected = std::process::Command::new("git")
        .arg("-C")
        .arg(&target)
        .args(["rev-parse", "HEAD"])
        .env("GIT_DIR", imposter.join(".git"))
        .output()
        .expect("redirected git");
    assert_eq!(
        String::from_utf8_lossy(&redirected.stdout).trim(),
        imposter_head,
        "the fixture must demonstrate that GIT_DIR overrides -C"
    );

    // SAFETY: this test binary contains no other test, so no other thread
    // reads the environment while the redirect variables are set.
    unsafe {
        std::env::set_var("GIT_DIR", imposter.join(".git"));
        std::env::set_var("GIT_WORK_TREE", &imposter);
    }
    let observed_head = codeforge_git::head_sync(&target);
    let observed_branch = codeforge_git::branch_sync(&target);
    let observed_dirty = codeforge_git::worktree_dirty(&target);
    unsafe {
        std::env::remove_var("GIT_DIR");
        std::env::remove_var("GIT_WORK_TREE");
    }

    assert_eq!(
        observed_head.as_deref(),
        Some(target_head.as_str()),
        "head_sync must describe the requested repository"
    );
    assert_eq!(
        observed_branch.as_deref(),
        git(&target, &["rev-parse", "--abbrev-ref", "HEAD"]).as_deref(),
        "branch_sync must describe the requested repository"
    );
    assert_eq!(
        observed_dirty,
        Some(false),
        "a clean worktree must not be reported dirty through an ambient GIT_DIR"
    );
}
