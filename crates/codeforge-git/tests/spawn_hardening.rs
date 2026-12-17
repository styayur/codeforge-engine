//! Proof that CodeForge's own git spawns cannot execute repository programs.
//!
//! Each fixture repository names a program for every conversion channel measured
//! in ADR-0018; the program writes a marker outside the repository. A control run
//! with a plain `git` invocation proves the fixture is live, so the hardened
//! assertions cannot pass vacuously.

use std::path::{Path, PathBuf};
use std::process::Command;

use codeforge_git::{DiffScope, GitRepository, head_sync, worktree_dirty};
use codeforge_protocol::policy::{Authorization, GrantSource, PermissionLevel};

const CHANNELS: [&str; 4] = ["fsmonitor", "clean", "smudge", "textconv"];

/// Conversion commands run through the shell git picks for filters and hooks.
fn marker_command(marker: &Path) -> String {
    format!("sh -c 'touch {}'", shell_path(marker))
}

fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        // MSYS addresses `D:\x` as `/d/x`; the drive letter keeps its case.
        match text.split_once(':') {
            Some((drive, rest))
                if drive.len() == 1
                    && drive
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                    && rest.starts_with('/') =>
            {
                format!("/{drive}{rest}")
            }
            _ => text,
        }
    } else {
        text
    }
}

fn git(root: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Repository configuration that executes a program for each channel, plus a
/// tracked filter-assigned file, a tracked textconv-assigned file, and a
/// failing pre-commit hook.
fn armed_repository(workspace: &Path, markers: &Path) -> PathBuf {
    let repository = workspace.join("repo");
    std::fs::create_dir_all(&repository).expect("create repository");
    assert!(
        Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(&repository)
            .status()
            .is_ok_and(|status| status.success()),
        "git is required for the hardening fixtures"
    );
    assert!(git(
        &repository,
        &["config", "user.email", "cf@example.invalid"]
    ));
    assert!(git(&repository, &["config", "user.name", "CodeForge"]));
    std::fs::write(
        repository.join(".gitattributes"),
        "*.flt filter=f\n*.txt diff=drv\n",
    )
    .expect("write attributes");
    std::fs::write(repository.join("w.flt"), "one\n").expect("write filter file");
    std::fs::write(repository.join("k.txt"), "one\n").expect("write text file");
    // Commit the fixture with the drivers inert so the index holds raw content;
    // every later comparison then has to consult the repository's programs.
    let inert = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=",
        "-c",
        "filter.f.clean=",
        "-c",
        "filter.f.smudge=",
    ];
    let mut arguments: Vec<&str> = inert.to_vec();
    arguments.extend(["add", "--", "."]);
    assert!(git(&repository, &arguments), "stage fixture");
    let mut arguments: Vec<&str> = inert.to_vec();
    arguments.extend(["commit", "-qm", "base"]);
    assert!(git(&repository, &arguments), "commit fixture");

    for (key, channel) in [
        ("core.fsmonitor", "fsmonitor"),
        ("filter.f.clean", "clean"),
        ("filter.f.smudge", "smudge"),
        ("diff.drv.textconv", "textconv"),
    ] {
        assert!(
            git(
                &repository,
                &["config", key, &marker_command(&markers.join(channel))],
            ),
            "configure {key}"
        );
    }
    std::fs::write(
        repository.join(".git").join("hooks").join("pre-commit"),
        format!(
            "#!/bin/sh\ntouch {}\nexit 1\n",
            shell_path(&markers.join("hook"))
        ),
    )
    .expect("write hook");
    dirty_worktree(&repository, "two");
    repository
}

/// Content-dirty both tracked files so git cannot answer from stat data alone.
fn dirty_worktree(repository: &Path, content: &str) {
    std::fs::write(repository.join("w.flt"), format!("{content}\n")).expect("dirty filter file");
    std::fs::write(repository.join("k.txt"), format!("{content}\n")).expect("dirty text file");
}

fn present(markers: &Path) -> Vec<&'static str> {
    CHANNELS
        .iter()
        .copied()
        .filter(|channel| markers.join(channel).exists())
        .collect()
}

#[tokio::test]
async fn analyzing_a_repository_does_not_run_its_monitor_or_filters() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let markers = workspace.path().join("markers");
    std::fs::create_dir_all(&markers).expect("markers directory");
    let repository = armed_repository(workspace.path(), &markers);
    let head = head_sync(&repository).expect("fixture head");

    // Control 1: an unguarded `git status` runs the repository's fsmonitor.
    git(
        &repository,
        &["-c", "core.hooksPath=", "status", "--porcelain=v1"],
    );
    let unguarded_status = present(&markers);
    std::fs::remove_dir_all(&markers).expect("clear markers");
    std::fs::create_dir_all(&markers).expect("recreate markers");
    dirty_worktree(&repository, "three");

    // Control 2: an unguarded `git diff` runs the repository's clean filter.
    git(
        &repository,
        &[
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=",
            "diff",
            "--no-ext-diff",
            "--no-color",
        ],
    );
    let unguarded_diff = present(&markers);
    assert!(
        unguarded_status.contains(&"fsmonitor") || unguarded_diff.contains(&"clean"),
        "the fixture must execute a repository program when git runs unguarded \
         (status: {unguarded_status:?}, diff: {unguarded_diff:?})"
    );

    std::fs::remove_dir_all(&markers).expect("clear markers");
    std::fs::create_dir_all(&markers).expect("recreate markers");
    dirty_worktree(&repository, "four");

    let handle = GitRepository::discover(&repository).expect("discover");
    // `discover` reports the root the way git does, and git's spelling of a
    // Windows path is not the one `tempdir` handed in (8.3 short name versus the
    // long form). "It found *this* repository" means the same directory, so both
    // spellings are compared through the filesystem.
    assert_eq!(
        std::fs::canonicalize(handle.root()).expect("canonicalize the discovered root"),
        std::fs::canonicalize(&repository).expect("canonicalize the fixture root"),
        "discover must resolve to the repository it was given, not a parent"
    );
    assert!(
        !handle.is_clean().await.expect("is_clean"),
        "a content-dirty worktree must still be reported dirty"
    );
    let changed = handle.changed_files().await.expect("changed_files");
    assert!(
        changed.iter().any(|file| file.path == Path::new("w.flt")),
        "impact analysis loses its input when changed files are hidden: {changed:?}"
    );
    assert_eq!(handle.head_commit().await.expect("head"), head);
    handle.branch().await.expect("branch");
    let diff = handle.diff(DiffScope::Worktree).await.expect("diff");
    assert!(
        diff.contains("w.flt"),
        "hardened diff must still report the change: {diff}"
    );
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "CodeForge ran a program the repository named"
    );
    // The worktree query is a module-level call outside `GitRepository`; it must
    // blank the drivers too, or `status` runs the clean filter (measured) and
    // the marker proves it.
    assert_eq!(worktree_dirty(&repository), Some(true));
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "the worktree query ran a program the repository named"
    );
}

#[tokio::test]
async fn a_pre_commit_hook_cannot_run_through_the_commit_path() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let markers = workspace.path().join("markers");
    std::fs::create_dir_all(&markers).expect("markers directory");
    let repository = armed_repository(workspace.path(), &markers);

    let before = head_sync(&repository).expect("head before commit");
    // ADR-0019: write actions are graded, so the handle must carry a trusted
    // grant and policy root. The assertions below are unchanged — only the
    // construction now supplies authorization, exactly as ADR-0014 decision 3
    // did for the verification-side migration.
    let handle = GitRepository::discover(&repository)
        .expect("discover")
        .with_policy_root(&repository)
        .with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            &repository,
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        ));
    handle
        .stage_paths([Path::new("w.flt"), Path::new("k.txt")])
        .await
        .expect("stage");
    handle
        .commit("chore: hardened commit")
        .await
        .expect("commit");
    assert!(
        !markers.join("hook").exists(),
        "the repository's own pre-commit hook must not run"
    );
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "staging and committing must not run repository-named programs"
    );
    // The hardened commit really happened, so HEAD moved and the worktree is clean.
    let after = head_sync(&repository).expect("head after commit");
    assert_ne!(after, before, "the hardened commit must create a commit");
    assert_eq!(worktree_dirty(&repository), Some(false));
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "the post-commit worktree query ran a program the repository named"
    );
}

/// ADR-0019 decision 2: an unbound handle refuses a write rather than spawning
/// it. The refusal is a level/root denial, distinct from "the host withheld the
/// grant" only by code — here nothing is bound, so the root-missing code lands.
#[tokio::test]
async fn an_unbound_handle_refuses_write_actions() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let markers = workspace.path().join("markers");
    std::fs::create_dir_all(&markers).expect("markers directory");
    let repository = armed_repository(workspace.path(), &markers);

    let handle = GitRepository::discover(&repository).expect("discover");
    let error = handle
        .stage_paths([Path::new("w.flt")])
        .await
        .expect_err("an unbound handle must refuse staging");
    assert!(
        matches!(error.failure(), Some(codeforge_git::GitFailure::PolicyDenied { code, .. }) if code == "CF_POLICY_ROOT_MISSING"),
        "missing policy root must be refused as a root denial: {error:?}"
    );
    let error = handle
        .commit("chore: refused")
        .await
        .expect_err("an unbound handle must refuse committing");
    assert!(
        matches!(error.failure(), Some(codeforge_git::GitFailure::PolicyDenied { code, .. }) if code == "CF_POLICY_ROOT_MISSING"),
        "missing policy root must be refused as a root denial: {error:?}"
    );
    // No mutation happened: the worktree is untouched and no program ran.
    assert_eq!(worktree_dirty(&repository), Some(true));
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "a refused write must not run any repository program"
    );
}

/// ADR-0019 decision 2: a bound handle whose grant does not open the write level
/// is refused as a level denial. `push` is graded `Publish`, so a `Write`-only
/// grant still refuses it — local execution must not be mistaken for publishing.
#[tokio::test]
async fn a_write_only_grant_refuses_a_publish_level_push() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let markers = workspace.path().join("markers");
    std::fs::create_dir_all(&markers).expect("markers directory");
    let repository = armed_repository(workspace.path(), &markers);

    let handle = GitRepository::discover(&repository)
        .expect("discover")
        .with_policy_root(&repository)
        .with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            &repository,
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        ));
    let error = handle
        .push_branch("codex/safe-pass")
        .await
        .expect_err("a Write-only grant must refuse a Publish-level push");
    assert!(
        matches!(error.failure(), Some(codeforge_git::GitFailure::PolicyDenied { code, .. }) if code == "CF_POLICY_PUBLISH_DENIED"),
        "an ungranted publish level must be refused as a publish denial: {error:?}"
    );
    assert_eq!(
        present(&markers),
        Vec::<&'static str>::new(),
        "a refused push must not run any repository program"
    );
}
