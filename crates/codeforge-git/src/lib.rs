//! Structured Git integration without shell interpolation.
//!
//! Every spawn carries the arguments that keep a repository from running the
//! programs it names in its own configuration, and starts from a cleared
//! environment (ADR-0018). Callers cannot opt out: the only way to reach git is
//! through [`GitInvocation`].

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use codeforge_protocol::policy::{Authorization, PermissionLevel, PolicyEngine};
use codeforge_protocol::spawn::inherited_environment_allowlist;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Global git options that remove every repository-supplied program we measured
/// (ADR-0018): the filesystem-monitor command, hook scripts, transport and
/// credential helpers, submodule recursion, and the extra attribute file.
/// `core.hooksPath=` with an empty value blocks hooks without failing the
/// command, unlike `--no-verify` which only covers pre-commit/commit-msg.
const GUARD_ARGS: &[&str] = &[
    "--no-pager",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=",
    "-c",
    "core.sshCommand=",
    "-c",
    "credential.helper=",
    "-c",
    "credential.interactive=false",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "submodule.recurse=false",
    "-c",
    "fetch.recurseSubmodules=false",
    "-c",
    "core.attributesFile=",
];

/// Read-only commands must not have git rewrite the index as a side effect.
const READ_ONLY_ARGS: &[&str] = &["--no-optional-locks"];

/// Configuration properties whose value is a program git will run. Only
/// repository-defined drivers are blanked; a host-defined driver (git-lfs, for
/// example) stays intact so staged content keeps its normal conversion.
const DRIVER_PROPERTIES: &[(&str, &[&str])] = &[
    ("filter", &["clean", "smudge", "process", "required"]),
    ("diff", &["textconv", "command", "gui"]),
];

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("not a Git repository: {0}")]
    NotRepository(PathBuf),
    #[error("git command failed: {0}")]
    CommandFailed(String),
    #[error("git output was not valid UTF-8")]
    OutputEncoding,
    #[error("invalid Git branch name: {0}")]
    InvalidBranch(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
/// Additional refusal details carried through the existing I/O variant so
/// downstream exhaustive matches on the public error remain valid.
#[derive(Debug, thiserror::Error)]
pub enum GitFailure {
    #[error("git write action refused by policy ({code}): {message}")]
    PolicyDenied { code: String, message: String },
    #[error(
        "could not enumerate the filter drivers defined by {0}; refusing to run a git command \
         that would execute them"
    )]
    RepositoryProgramsUnenumerable(PathBuf),
}
impl From<GitFailure> for GitError {
    fn from(detail: GitFailure) -> Self {
        Self::Io(std::io::Error::other(detail))
    }
}
impl GitError {
    pub fn failure(&self) -> Option<&GitFailure> {
        if let Self::Io(error) = self {
            error.get_ref()?.downcast_ref()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub index_status: char,
    pub worktree_status: char,
    pub untracked: bool,
}

impl ChangedFile {
    pub fn is_staged(&self) -> bool {
        self.index_status != ' ' && self.index_status != '?'
    }

    pub fn is_unstaged(&self) -> bool {
        self.worktree_status != ' ' || self.untracked
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffScope<'a> {
    Worktree,
    Staged,
    Range { from: &'a str, to: &'a str },
}

/// The repository-defined driver keys that were found in the repository's own
/// configuration chain, plus whether that lookup succeeded. An unsuccessful
/// lookup is not treated as an empty set: the commands that convert file
/// content refuse to run instead.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepositoryPrograms {
    keys: Vec<String>,
    enumerated: bool,
}

impl RepositoryPrograms {
    const UNNEEDED: Self = Self {
        keys: Vec::new(),
        enumerated: true,
    };

    fn collect(root: &Path, timeout: Duration) -> Self {
        let unenumerable = Self {
            keys: Vec::new(),
            enumerated: false,
        };
        let command = ["config", "--list", "--show-scope"];
        let output = match spawn_sync(root, &Self::UNNEEDED, true, &command, timeout) {
            Ok(output) if output.status.success() => output,
            _ => return unenumerable,
        };
        let Ok(text) = std::str::from_utf8(&output.stdout) else {
            return unenumerable;
        };
        let mut keys = BTreeSet::new();
        for line in text.lines() {
            // `<scope>\t<key>=<value>`; `--list --show-scope` follows
            // `include.path`, so the included files git really reads are
            // covered too.
            let Some((scope, assignment)) = line.split_once('\t') else {
                continue;
            };
            if !scope.eq_ignore_ascii_case("local") {
                continue;
            }
            let Some((key, _)) = assignment.split_once('=') else {
                continue;
            };
            if let Some(driver) = normalize_driver_key(key) {
                keys.insert(driver);
            }
        }
        Self {
            keys: keys.into_iter().collect(),
            enumerated: true,
        }
    }
}

/// Normalize a `git config` key to the spelling `-c` needs: section and
/// property are case-insensitive, the subsection is not.
fn normalize_driver_key(key: &str) -> Option<String> {
    let parts: Vec<&str> = key.split('.').collect();
    if parts.len() < 3 {
        return None;
    }
    let section = parts[0].to_ascii_lowercase();
    let property = parts[parts.len() - 1].to_ascii_lowercase();
    let designation = parts[1..parts.len() - 1].join(".");
    if designation.is_empty() {
        return None;
    }
    DRIVER_PROPERTIES
        .iter()
        .find(|(name, _)| *name == section)
        .filter(|(_, properties)| properties.contains(&property.as_str()))
        .map(|_| format!("{section}.{designation}.{property}"))
}

struct GitInvocation {
    args: Vec<OsString>,
}

impl GitInvocation {
    fn new(root: &Path, programs: &RepositoryPrograms, read_only: bool, command: &[&str]) -> Self {
        let mut args: Vec<OsString> = GUARD_ARGS.iter().map(OsString::from).collect();
        if read_only {
            args.extend(READ_ONLY_ARGS.iter().map(OsString::from));
        }
        for key in &programs.keys {
            args.push(OsString::from("-c"));
            let mut entry = OsString::from(key);
            entry.push("=");
            args.push(entry);
        }
        args.push(OsString::from("-C"));
        args.push(root.as_os_str().to_owned());
        args.extend(command.iter().map(OsString::from));
        Self { args }
    }
}

trait ConfigureGit {
    fn configure_git(&mut self, args: &[OsString]);
}

impl ConfigureGit for std::process::Command {
    fn configure_git(&mut self, args: &[OsString]) {
        self.args(args)
            .env_clear()
            .envs(inherited_environment_allowlist())
            .stdin(Stdio::null());
    }
}

impl ConfigureGit for tokio::process::Command {
    fn configure_git(&mut self, args: &[OsString]) {
        self.args(args)
            .env_clear()
            .envs(inherited_environment_allowlist())
            .stdin(Stdio::null());
    }
}

fn spawn_sync(
    root: &Path,
    programs: &RepositoryPrograms,
    read_only: bool,
    command: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, GitError> {
    let invocation = GitInvocation::new(root, programs, read_only, command);
    let mut child = {
        let mut process = std::process::Command::new("git");
        process.configure_git(&invocation.args);
        process
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
    };
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let collector = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = stderr.read_to_end(&mut err);
        (out, err)
    });
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            let (stdout, stderr) = collector
                .join()
                .map_err(|_| GitError::CommandFailed("git output collector panicked".to_owned()))?;
            return Ok(std::process::Output {
                status,
                stdout,
                stderr,
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = collector.join();
            return Err(GitError::CommandFailed("git command timed out".to_owned()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn single_line(root: &Path, command: &[&str]) -> Option<String> {
    let output = spawn_sync(
        root,
        &RepositoryPrograms::UNNEEDED,
        true,
        command,
        DEFAULT_TIMEOUT,
    )
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Branch name for a repository the caller has already located.
pub fn branch_sync(root: &Path) -> Option<String> {
    single_line(root, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// Head commit for a repository the caller has already located.
pub fn head_sync(root: &Path) -> Option<String> {
    single_line(root, &["rev-parse", "HEAD"])
}

/// Whether the worktree differs from the index. `None` means CodeForge refused
/// to answer: git could not run, or the repository's driver set could not be
/// enumerated. `status` converts file content, so an unknown driver set means a
/// repository program might run; callers must not report "clean" from `None`.
pub fn worktree_dirty(root: &Path) -> Option<bool> {
    let programs = RepositoryPrograms::collect(root, DEFAULT_TIMEOUT);
    if !programs.enumerated {
        return None;
    }
    let command = ["status", "--porcelain=v1", "--untracked-files=all"];
    let output = spawn_sync(root, &programs, true, &command, DEFAULT_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    Some(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

#[derive(Debug, Clone)]
pub struct GitRepository {
    root: PathBuf,
    timeout: Duration,
    programs: RepositoryPrograms,
    authorization: Option<Authorization>,
    policy_root: Option<PathBuf>,
}

impl GitRepository {
    pub fn discover(path: impl AsRef<Path>) -> Result<Self, GitError> {
        let path = path.as_ref();
        let output = spawn_sync(
            path,
            &RepositoryPrograms::UNNEEDED,
            true,
            &["rev-parse", "--show-toplevel"],
            DEFAULT_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(GitError::NotRepository(path.to_path_buf()));
        }
        let root = PathBuf::from(
            String::from_utf8(output.stdout)
                .map_err(|_| GitError::OutputEncoding)?
                .trim(),
        );
        Ok(Self {
            programs: RepositoryPrograms::collect(&root, DEFAULT_TIMEOUT),
            root,
            timeout: DEFAULT_TIMEOUT,
            authorization: None,
            policy_root: None,
        })
    }

    /// Pins the trusted grant set consulted by every write action on this
    /// handle. Without it, write actions are refused rather than spawned
    /// unchecked (ADR-0019 decision 2): `discover` leaves this `None`, matching
    /// the "unbound means deny" semantics of [`codeforge_verification`]'s
    /// `CommandSpec`.
    pub fn with_authorization(mut self, authorization: Authorization) -> Self {
        self.authorization = Some(authorization);
        self
    }

    /// Pins the workspace the write actions are policy-bound to. The grant and
    /// the path boundary both resolve against this root, because that is where
    /// the git process runs.
    pub fn with_policy_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.policy_root = Some(root.into());
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub async fn branch(&self) -> Result<String, GitError> {
        let output = self
            .run(&["rev-parse", "--abbrev-ref", "HEAD"], true)
            .await?;
        Ok(output.trim().to_owned())
    }

    pub async fn head_commit(&self) -> Result<String, GitError> {
        let output = self.run(&["rev-parse", "HEAD"], true).await?;
        Ok(output.trim().to_owned())
    }

    pub async fn is_clean(&self) -> Result<bool, GitError> {
        self.require_enumerated_programs()?;
        Ok(self
            .run(&["status", "--porcelain=v1", "--untracked-files=all"], true)
            .await?
            .trim()
            .is_empty())
    }

    pub async fn create_branch(&self, branch: &str) -> Result<(), GitError> {
        validate_branch(branch)?;
        self.require_enumerated_programs()?;
        self.enforce_policy(PermissionLevel::Write)?;
        self.run(&["switch", "-c", branch], false).await?;
        Ok(())
    }

    pub async fn stage_paths<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(), GitError> {
        self.require_enumerated_programs()?;
        self.enforce_policy(PermissionLevel::Write)?;
        let mut args = vec!["add".to_owned(), "--".to_owned()];
        args.extend(
            paths
                .into_iter()
                .map(|path| path.to_string_lossy().replace('\\', "/")),
        );
        if args.len() == 2 {
            return Ok(());
        }
        let references: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&references, false).await?;
        Ok(())
    }

    pub async fn commit(&self, message: &str) -> Result<(), GitError> {
        if message.trim().is_empty() {
            return Err(GitError::CommandFailed(
                "commit message must not be empty".to_owned(),
            ));
        }
        self.require_enumerated_programs()?;
        self.enforce_policy(PermissionLevel::Write)?;
        self.run(&["commit", "-m", message], false).await?;
        Ok(())
    }

    pub async fn push_branch(&self, branch: &str) -> Result<(), GitError> {
        validate_branch(branch)?;
        self.require_enumerated_programs()?;
        self.enforce_policy(PermissionLevel::Publish)?;
        self.run(&["push", "-u", "origin", branch], false).await?;
        Ok(())
    }

    pub async fn changed_files(&self) -> Result<Vec<ChangedFile>, GitError> {
        self.require_enumerated_programs()?;
        let output = self
            .run(
                &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
                true,
            )
            .await?;
        let mut files = Vec::new();
        let mut parts = output.split('\0');
        while let Some(entry) = parts.next() {
            if entry.is_empty() {
                continue;
            }
            let bytes = entry.as_bytes();
            if bytes.len() < 4 {
                continue;
            }
            let index_status = bytes[0] as char;
            let worktree_status = bytes[1] as char;
            let path = PathBuf::from(&entry[3..]);
            if index_status == 'R' && worktree_status == 'R' {
                // Porcelain v1 -z emits original path as the next NUL field.
                let _ = parts.next();
            }
            files.push(ChangedFile {
                path,
                index_status,
                worktree_status,
                untracked: index_status == '?' && worktree_status == '?',
            });
        }
        Ok(files)
    }

    pub async fn diff(&self, scope: DiffScope<'_>) -> Result<String, GitError> {
        self.require_enumerated_programs()?;
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--unified=3",
        ];
        match scope {
            DiffScope::Worktree => {}
            DiffScope::Staged => args.push("--cached"),
            DiffScope::Range { from, to } => {
                args.push(from);
                args.push(to);
            }
        }
        self.run(&args, true).await
    }

    /// Every command that converts file content needs the repository's driver
    /// set: `status` runs `filter.<n>.clean` on content-dirty paths (measured),
    /// so an unenumerable set means "may execute a repository program" and the
    /// command refuses instead of running. `rev-parse` does not convert content
    /// and therefore stays available through [`RepositoryPrograms::UNNEEDED`].
    fn require_enumerated_programs(&self) -> Result<(), GitError> {
        if self.programs.enumerated {
            Ok(())
        } else {
            Err(GitError::from(
                crate::GitFailure::RepositoryProgramsUnenumerable(self.root.clone()),
            ))
        }
    }

    /// Grading gate for write actions (ADR-0019). A write that is not bound to
    /// both a policy root and a trusted grant is refused rather than spawned;
    /// a bound write is checked against the policy engine, whose `Write`/`Publish`
    /// levels are grant-required and default-deny. Read-only methods never call
    /// this, so `Analyze`-level enrichment keeps working under any grant.
    fn enforce_policy(&self, level: PermissionLevel) -> Result<(), GitError> {
        let root = self.policy_root.as_deref().ok_or_else(|| {
            GitError::from(crate::GitFailure::PolicyDenied {
                code: "CF_POLICY_ROOT_MISSING".to_owned(),
                message: "a git write action requires a policy root; refusing to spawn".to_owned(),
            })
        })?;
        let authorization = self.authorization.as_ref().ok_or_else(|| {
            GitError::from(crate::GitFailure::PolicyDenied {
                code: "CF_POLICY_DENIED".to_owned(),
                message: format!(
                    "a {}-level git write action requires a trusted grant",
                    level.label()
                ),
            })
        })?;
        PolicyEngine::with_authorization(authorization.clone())
            .require(root, level, None)
            .map_err(|error| {
                GitError::from(crate::GitFailure::PolicyDenied {
                    code: error.code.to_owned(),
                    message: error.message,
                })
            })
    }

    async fn run(&self, args: &[&str], read_only: bool) -> Result<String, GitError> {
        let invocation = GitInvocation::new(&self.root, &self.programs, read_only, args);
        let mut command = Command::new("git");
        command.configure_git(&invocation.args);
        let command = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(self.timeout, command.output())
            .await
            .map_err(|_| GitError::CommandFailed("git command timed out".to_owned()))??;
        if !output.status.success() {
            return Err(GitError::CommandFailed(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        String::from_utf8(output.stdout).map_err(|_| GitError::OutputEncoding)
    }
}

fn validate_branch(branch: &str) -> Result<(), GitError> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch
            .chars()
            .any(|character| character.is_whitespace() || "~^:?*[\\".contains(character))
    {
        return Err(GitError::InvalidBranch(branch.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn discovers_repository_and_lists_changes() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(temp.path())
            .status()
            .expect("git init");
        std::fs::write(temp.path().join("changed.txt"), "content").expect("write");
        let repository = GitRepository::discover(temp.path()).expect("repository");
        let changed = repository.changed_files().await.expect("status");
        assert!(
            changed
                .iter()
                .any(|file| file.path == Path::new("changed.txt"))
        );
    }

    #[test]
    fn guard_arguments_precede_the_subcommand() {
        let invocation = GitInvocation::new(
            Path::new("/repo"),
            &RepositoryPrograms {
                keys: vec!["filter.f.clean".to_owned()],
                enumerated: true,
            },
            true,
            &["status", "--porcelain"],
        );
        let args: Vec<String> = invocation
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let subcommand = args.iter().position(|arg| arg == "status").expect("status");
        let pager = args
            .iter()
            .position(|arg| arg == "--no-pager")
            .expect("--no-pager");
        assert!(
            pager < subcommand,
            "global options must come first: {args:?}"
        );
        let fsmonitor = args
            .iter()
            .position(|arg| arg == "core.fsmonitor=false")
            .expect("fsmonitor guard");
        assert!(fsmonitor < subcommand);
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-c", "filter.f.clean="])
        );
        assert!(args.iter().any(|arg| arg == "--no-optional-locks"));
        assert_eq!(
            args[args.len() - 4..],
            ["-C", "/repo", "status", "--porcelain"]
        );
    }

    #[test]
    fn read_only_commands_ask_git_not_to_lock_the_index() {
        let invocation = GitInvocation::new(
            Path::new("/repo"),
            &RepositoryPrograms::UNNEEDED,
            false,
            &["commit", "-m", "msg"],
        );
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg == "--no-optional-locks"),
            "write commands keep git's own index refresh"
        );
    }

    #[test]
    fn only_repository_driver_keys_are_normalized_for_blanking() {
        assert_eq!(
            normalize_driver_key("filter.Lfs.CLEAN").as_deref(),
            Some("filter.Lfs.clean")
        );
        assert_eq!(
            normalize_driver_key("diff.my.driver.textconv").as_deref(),
            Some("diff.my.driver.textconv")
        );
        assert_eq!(normalize_driver_key("filter.f.push"), None);
        assert_eq!(normalize_driver_key("user.email"), None);
        assert_eq!(normalize_driver_key("filter..clean"), None);
    }

    #[tokio::test]
    async fn commands_that_convert_content_refuse_when_drivers_are_unknown() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repository = GitRepository {
            root: temp.path().to_path_buf(),
            timeout: DEFAULT_TIMEOUT,
            programs: RepositoryPrograms {
                keys: Vec::new(),
                enumerated: false,
            },
            authorization: None,
            policy_root: None,
        };
        let error = repository
            .stage_paths([Path::new("file.txt")])
            .await
            .expect_err("unenumerable drivers must block staging");
        assert!(matches!(
            error.failure(),
            Some(crate::GitFailure::RepositoryProgramsUnenumerable(_))
        ));
        // `status` converts content too, so the read paths refuse rather than
        // answer from a repository that may run its own program.
        assert!(matches!(
            repository.is_clean().await,
            Err(ref err) if matches!(err.failure(), Some(GitFailure::RepositoryProgramsUnenumerable(_)))
        ));
        assert!(matches!(
            repository.changed_files().await,
            Err(ref err) if matches!(err.failure(), Some(GitFailure::RepositoryProgramsUnenumerable(_)))
        ));
        assert!(matches!(
            repository.diff(DiffScope::Worktree).await,
            Err(ref err) if matches!(err.failure(), Some(GitFailure::RepositoryProgramsUnenumerable(_)))
        ));
        assert!(matches!(
            repository.commit("chore: refused").await,
            Err(ref err) if matches!(err.failure(), Some(GitFailure::RepositoryProgramsUnenumerable(_)))
        ));
    }
}
