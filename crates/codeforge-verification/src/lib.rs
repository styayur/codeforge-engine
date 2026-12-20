//! Structured process execution and verification pipelines.
//!
//! Commands are always represented as executable plus argument arrays. The crate
//! never invokes a shell, and backends are isolated by process boundaries.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use codeforge_protocol::policy::PolicyEngine;
pub use codeforge_protocol::policy::{
    Authorization, GrantSource, PermissionLevel, RepositoryPolicy,
};
use codeforge_protocol::spawn::inherited_environment_allowlist;
use codeforge_protocol::{
    CancellationToken, DetailedVerificationCheck, DetailedVerificationResult, VerificationStatus,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum VerificationError {
    #[error("failed to start verification command {program}: {source}")]
    Start {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
/// Additional refusal details carried through the existing I/O variant so
/// downstream exhaustive matches on the public error remain valid.
#[derive(Debug, thiserror::Error)]
pub enum VerificationFailure {
    #[error("verification {label} was cancelled before completion")]
    Cancelled { label: String },
    #[error("{code}: {message}")]
    Denied { code: String, message: String },
}
impl From<VerificationFailure> for VerificationError {
    fn from(detail: VerificationFailure) -> Self {
        Self::Io(std::io::Error::other(detail))
    }
}
impl VerificationError {
    pub fn failure(&self) -> Option<&VerificationFailure> {
        if let Self::Io(error) = self {
            error.get_ref()?.downcast_ref()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub env: BTreeMap<String, String>,
    pub label: String,
}

impl CommandSpec {
    pub fn new(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<String>>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        let program = program.into().to_string_lossy().into_owned();
        Self {
            label: program.clone(),
            program,
            args: args.into_iter().map(Into::into).collect(),
            cwd: cwd.into(),
            timeout: Duration::from_secs(300),
            max_output_bytes: 2 * 1024 * 1024,
            env: inherited_environment_allowlist(),
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = limit.max(1);
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn command_line(&self) -> Vec<String> {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerificationPlan {
    pub syntax: Option<CommandSpec>,
    pub typecheck: Option<CommandSpec>,
    pub build: Option<CommandSpec>,
    pub tests: Option<CommandSpec>,
    pub fuzz: Option<CommandSpec>,
    pub differential: Option<CommandSpec>,
    pub equivalence: Option<CommandSpec>,
    pub benchmark: Option<CommandSpec>,
}
impl From<ScopedCommandSpec> for CommandSpec {
    fn from(value: ScopedCommandSpec) -> Self {
        Self {
            program: value.program,
            args: value.args,
            cwd: value.cwd,
            timeout: value.timeout,
            max_output_bytes: value.max_output_bytes,
            env: value.env,
            label: value.label,
        }
    }
}
impl From<CommandSpec> for ScopedCommandSpec {
    fn from(value: CommandSpec) -> Self {
        Self {
            program: value.program,
            args: value.args,
            cwd: value.cwd,
            timeout: value.timeout,
            max_output_bytes: value.max_output_bytes,
            env: value.env,
            label: value.label,
            policy_root: None,
            policy_level: PermissionLevel::Execute,
            authorization: None,
            repository_policy: None,
            cancellation: None,
        }
    }
}
impl From<VerificationPlan> for ScopedVerificationPlan {
    fn from(value: VerificationPlan) -> Self {
        Self {
            syntax: value.syntax.map(Into::into),
            typecheck: value.typecheck.map(Into::into),
            build: value.build.map(Into::into),
            tests: value.tests.map(Into::into),
            fuzz: value.fuzz.map(Into::into),
            differential: value.differential.map(Into::into),
            equivalence: value.equivalence.map(Into::into),
            benchmark: value.benchmark.map(Into::into),
        }
    }
}

impl CommandSpec {
    pub fn with_policy_root(self, root: impl Into<PathBuf>) -> ScopedCommandSpec {
        ScopedCommandSpec::from(self).with_policy_root(root)
    }
}
impl VerificationPipeline {
    pub async fn run(&self, plan: VerificationPlan) -> codeforge_protocol::VerificationResult {
        self.run_detailed(plan.into()).await.into()
    }
    pub async fn run_optional(
        &self,
        command: Option<CommandSpec>,
    ) -> codeforge_protocol::VerificationCheck {
        self.run_optional_detailed(command.map(Into::into))
            .await
            .into()
    }
    pub async fn run_command(&self, spec: CommandSpec) -> Result<ProcessResult, VerificationError> {
        self.run_scoped_command(spec.into()).await
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub env: BTreeMap<String, String>,
    pub label: String,
    policy_root: Option<PathBuf>,
    policy_level: PermissionLevel,
    authorization: Option<Authorization>,
    repository_policy: Option<RepositoryPolicy>,
    cancellation: Option<CancellationToken>,
}

impl ScopedCommandSpec {
    pub fn new(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<String>>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        let program = program.into().to_string_lossy().into_owned();
        Self {
            label: program.clone(),
            program,
            args: args.into_iter().map(Into::into).collect(),
            cwd: cwd.into(),
            timeout: Duration::from_secs(300),
            max_output_bytes: 2 * 1024 * 1024,
            env: inherited_environment_allowlist(),
            policy_root: None,
            policy_level: PermissionLevel::Execute,
            authorization: None,
            repository_policy: None,
            cancellation: None,
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = limit.max(1);
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Authorize this execution against the workspace rooted at `root`.
    ///
    /// **Required.** `run_scoped_command` refuses a spec without it (ADR-0014 decision 1)
    /// rather than spawning unchecked. With a root, a *trusted* grant (host session,
    /// trusted out-of-repository configuration, or an `Authorization` supplied by the
    /// embedding host) must open `policy_level` for that workspace and name this
    /// program, and the spec's `cwd` must lie inside the root (decision 2). The
    /// repository's own `.codeforge/policy.toml` is read only as a restriction, so a
    /// checked-in config cannot authorize itself.
    pub fn with_policy_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.policy_root = Some(root.into());
        self
    }

    /// Authorize this execution under a level other than `Execute`.
    ///
    /// Read-only enrichment tools (a linter or a static analyzer run to gather
    /// diagnostics) use `Analyze`, which is open by default: the engine still
    /// consults the trusted grant set and the repository's narrowing of the
    /// program allow-list, but a workspace does not need an execution grant to
    /// be searched. Anything that can mutate the workspace or run project build
    /// steps keeps the default `Execute`.
    pub fn with_policy_level(mut self, level: PermissionLevel) -> Self {
        self.policy_level = level;
        self
    }

    /// Pins the trusted grant set used for this command instead of the ambient
    /// host authorization.
    ///
    /// Only the embedding host calls this. Repository content reaches a
    /// `ScopedCommandSpec` through the project configuration, which never supplies an
    /// `Authorization`, and that is what keeps a cloned repository from widening
    /// its own execution scope. Tests use it to stay independent of the
    /// environment of whatever machine runs them.
    pub fn with_authorization(mut self, authorization: Authorization) -> Self {
        self.authorization = Some(authorization);
        self
    }

    /// Evaluates this execution against the policy of the workspace it stands in
    /// for, rather than the one found in `policy_root`.
    ///
    /// A sandbox or candidate copy of a workspace carries no `.codeforge`
    /// directory, so its own tree reports "no repository policy" and the source
    /// repository's ceiling would lapse precisely while the engine is mutating a
    /// tree on that repository's behalf (ADR-0017 background 2). Only the
    /// restriction is inherited: the trusted grant set and the `cwd`-inside-root
    /// boundary keep resolving against `policy_root`, because that is where the
    /// process actually runs. The value comes from
    /// [`RepositoryPolicy::load`], so repository content can supply restrictions
    /// and never authority.
    pub fn with_repository_policy(mut self, policy: RepositoryPolicy) -> Self {
        self.repository_policy = Some(policy);
        self
    }

    /// Wire a cooperative cancellation token to this execution.
    ///
    /// Once the token fires, `run_scoped_command` kills the process tree (same path as
    /// a timeout) and returns `VerificationFailure::Cancelled`. `run_optional_detailed`
    /// records `reason: "cancelled"` so the check never looks like a plain run.
    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    pub fn command_line(&self) -> Vec<String> {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }

    /// The workspace this execution is policy-bound to, if any.
    ///
    /// Exported so evidence and audit surfaces can record *which* boundary a
    /// command was checked against, rather than inferring it from the `cwd`.
    pub fn policy_root(&self) -> Option<&std::path::Path> {
        self.policy_root.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub timed_out: bool,
    pub output_truncated: bool,
}

impl ProcessResult {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && !self.output_truncated
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerificationPipeline;

#[derive(Debug, Clone, Default)]
pub struct ScopedVerificationPlan {
    pub syntax: Option<ScopedCommandSpec>,
    pub typecheck: Option<ScopedCommandSpec>,
    pub build: Option<ScopedCommandSpec>,
    pub tests: Option<ScopedCommandSpec>,
    pub fuzz: Option<ScopedCommandSpec>,
    pub differential: Option<ScopedCommandSpec>,
    pub equivalence: Option<ScopedCommandSpec>,
    pub benchmark: Option<ScopedCommandSpec>,
}

impl ScopedVerificationPlan {
    /// Attach a shared cancellation token to every command in the plan so an
    /// abort signal reaches each spawned child (CN-01).
    pub fn with_cancellation(self, token: CancellationToken) -> Self {
        let attach = |slot: Option<ScopedCommandSpec>| {
            slot.map(|spec| spec.with_cancellation(token.clone()))
        };
        Self {
            syntax: attach(self.syntax),
            typecheck: attach(self.typecheck),
            build: attach(self.build),
            tests: attach(self.tests),
            fuzz: attach(self.fuzz),
            differential: attach(self.differential),
            equivalence: attach(self.equivalence),
            benchmark: attach(self.benchmark),
        }
    }

    /// Pin the trusted grant set used by every command in the plan.
    ///
    /// The plan itself is assembled from repository configuration, which is
    /// untrusted and therefore never carries an `Authorization`. The caller that
    /// knows the host grant set (the CLI, the MCP surface, the fleet runner)
    /// stamps it here so the spawn-time check resolves against the same grants
    /// that admitted the operation, instead of silently falling back to a
    /// different ambient source.
    pub fn with_authorization(self, authorization: Authorization) -> Self {
        let attach = |slot: Option<ScopedCommandSpec>| {
            slot.map(|spec| spec.with_authorization(authorization.clone()))
        };
        Self {
            syntax: attach(self.syntax),
            typecheck: attach(self.typecheck),
            build: attach(self.build),
            tests: attach(self.tests),
            fuzz: attach(self.fuzz),
            differential: attach(self.differential),
            equivalence: attach(self.equivalence),
            benchmark: attach(self.benchmark),
        }
    }

    /// Bind every command that has no policy binding yet to the workspace rooted
    /// at `root`, so each spawn is checked against the trusted grant set and the
    /// repository's narrowing of the program allow-list.
    ///
    /// Commands that already carry a root keep theirs: a project configuration
    /// entry sets it explicitly, and a per-command root is narrower than the
    /// workspace default.
    pub fn with_policy_root(self, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let attach = |slot: Option<ScopedCommandSpec>| {
            slot.map(|spec| {
                if spec.policy_root.is_none() {
                    spec.with_policy_root(root.clone())
                } else {
                    spec
                }
            })
        };
        Self {
            syntax: attach(self.syntax),
            typecheck: attach(self.typecheck),
            build: attach(self.build),
            tests: attach(self.tests),
            fuzz: attach(self.fuzz),
            differential: attach(self.differential),
            equivalence: attach(self.equivalence),
            benchmark: attach(self.benchmark),
        }
    }

    /// Inherit one workspace's repository restriction across every command slot.
    ///
    /// Like [`Self::with_authorization`], this is stamped by the caller that knows
    /// which workspace the plan is being run for; the plan itself is assembled
    /// from repository configuration and never carries a policy of its own.
    pub fn with_repository_policy(self, policy: RepositoryPolicy) -> Self {
        let attach = |slot: Option<ScopedCommandSpec>| {
            slot.map(|spec| {
                if spec.repository_policy.is_none() {
                    spec.with_repository_policy(policy.clone())
                } else {
                    spec
                }
            })
        };
        Self {
            syntax: attach(self.syntax),
            typecheck: attach(self.typecheck),
            build: attach(self.build),
            tests: attach(self.tests),
            fuzz: attach(self.fuzz),
            differential: attach(self.differential),
            equivalence: attach(self.equivalence),
            benchmark: attach(self.benchmark),
        }
    }
}

impl VerificationPipeline {
    pub async fn run_detailed(&self, plan: ScopedVerificationPlan) -> DetailedVerificationResult {
        self.run_with_evidence(plan).await.0
    }

    /// Capture execution metadata alongside the exact results. Older APIs
    /// project the same checks and do not need a new public struct field.
    pub async fn run_with_evidence(
        &self,
        plan: ScopedVerificationPlan,
    ) -> (DetailedVerificationResult, Vec<serde_json::Value>) {
        let mut results = DetailedVerificationResult::default();
        let mut receipts = Vec::new();
        for (command, check) in [
            (plan.syntax, &mut results.syntax),
            (plan.typecheck, &mut results.typecheck),
            (plan.build, &mut results.build),
            (plan.tests, &mut results.tests),
            (plan.fuzz, &mut results.fuzz),
            (plan.differential, &mut results.differential),
            (plan.equivalence, &mut results.equivalence),
            (plan.benchmark, &mut results.benchmark),
        ] {
            let mut fields = serde_json::json!({"stdout_hash":null,"stderr_hash":null,"env_digest":null,"cwd":null,"redaction":null});
            *check = self.run_recorded(command, &mut fields).await;
            receipts.push(fields);
        }
        (results, receipts)
    }

    pub async fn run_optional_detailed(
        &self,
        command: Option<ScopedCommandSpec>,
    ) -> DetailedVerificationCheck {
        let mut receipt = serde_json::json!({});
        self.run_recorded(command, &mut receipt).await
    }

    async fn run_recorded(
        &self,
        command: Option<ScopedCommandSpec>,
        receipt: &mut serde_json::Value,
    ) -> DetailedVerificationCheck {
        match command {
            None => DetailedVerificationCheck::skipped("no verifier configured"),
            Some(command) => {
                let raw_command = command.command_line();
                let mut redactor = codeforge_protocol::redaction::CredentialRedactor::from_command(
                    &raw_command,
                    &command.env,
                );
                let command_line = redactor.command(&raw_command);
                receipt["env_digest"] = serde_json::json!(digest(
                    &serde_json::to_vec(&command.env).expect("string environment")
                ));
                receipt["cwd"] = serde_json::json!(command.cwd);
                let check = match self.run_captured(command, receipt).await {
                    Ok(result) if result.success() => {
                        let summary = summarize_process(&result, &mut redactor);
                        DetailedVerificationCheck {
                            status: VerificationStatus::Passed,
                            message: Some(summary),
                            duration_ms: Some(result.elapsed.as_millis()),
                            command: Some(command_line),
                            exit_code: result.exit_code.or(Some(0)),
                            reason: None,
                        }
                    }
                    Ok(result) => {
                        let summary = summarize_process(&result, &mut redactor);
                        DetailedVerificationCheck {
                            status: VerificationStatus::Failed,
                            message: Some(summary),
                            duration_ms: Some(result.elapsed.as_millis()),
                            command: Some(command_line),
                            exit_code: result.exit_code,
                            reason: if result.timed_out {
                                Some("timeout".into())
                            } else {
                                result.output_truncated.then(|| "output_truncated".into())
                            },
                        }
                    }
                    Err(error) => {
                        let cancelled = matches!(
                            error.failure(),
                            Some(crate::VerificationFailure::Cancelled { .. })
                        );
                        let reason = match error.failure() {
                            Some(VerificationFailure::Denied { .. }) => "denied",
                            Some(VerificationFailure::Cancelled { .. }) => "cancelled",
                            _ => "unavailable",
                        };
                        DetailedVerificationCheck {
                            status: if cancelled {
                                VerificationStatus::Failed
                            } else {
                                VerificationStatus::Unavailable
                            },
                            message: Some(redactor.text(&error.to_string())),
                            duration_ms: None,
                            command: Some(command_line),
                            exit_code: None,
                            reason: Some(reason.to_owned()),
                        }
                    }
                };
                receipt["redaction"] = redactor.metadata();
                check
            }
        }
    }

    pub async fn run_scoped_command(
        &self,
        spec: ScopedCommandSpec,
    ) -> Result<ProcessResult, VerificationError> {
        let mut receipt = serde_json::json!({});
        self.run_captured(spec, &mut receipt).await
    }

    async fn run_captured(
        &self,
        spec: ScopedCommandSpec,
        receipt: &mut serde_json::Value,
    ) -> Result<ProcessResult, VerificationError> {
        let started = Instant::now();
        let (mut child, tree) = spawn_scoped(&spec, false)?;
        let stdout = child.stdout.take().ok_or_else(|| {
            VerificationError::Io(std::io::Error::other("child stdout was not captured"))
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            VerificationError::Io(std::io::Error::other("child stderr was not captured"))
        })?;
        let output_limit = spec.max_output_bytes;
        // A descendant may retain the pipes after the direct child exits. Include
        // both pipe readers in the deadline, and keep them scoped (no detached tasks).
        let execution = async {
            tokio::try_join!(
                child.wait(),
                read_limited(stdout, output_limit),
                read_limited(stderr, output_limit)
            )
        };
        let cancellation = spec.cancellation.clone();
        let label = spec.label.clone();
        let outcome = tokio::select! {
            biased;
            r = tokio::time::timeout(spec.timeout, execution) => r,
            () = poll_cancellation(cancellation.as_ref()) => {
                // Also close descendants holding inherited pipes after parent exit.
                drop(tree);
                let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
                return Err(VerificationError::from(VerificationFailure::Cancelled { label }));
            }
        };
        let (status, stdout, stderr, timed_out, output_truncated) = match outcome {
            Ok(result) => {
                let (status, (stdout, out_cut), (stderr, err_cut)) = result?;
                receipt["stdout_hash"] = serde_json::json!(digest(&stdout));
                receipt["stderr_hash"] = serde_json::json!(digest(&stderr));
                receipt["capture_scope"] = serde_json::json!(if out_cut || err_cut {
                    "bounded_prefix"
                } else {
                    "complete"
                });
                (
                    Some(status),
                    String::from_utf8_lossy(&stdout).into_owned(),
                    String::from_utf8_lossy(&stderr).into_owned(),
                    false,
                    out_cut || err_cut,
                )
            }
            Err(_) => {
                // Also close descendants holding inherited pipes after parent exit.
                drop(tree);
                let status = tokio::time::timeout(Duration::from_secs(1), child.wait())
                    .await
                    .ok()
                    .transpose()?;
                (status, String::new(), String::new(), true, true)
            }
        };

        Ok(ProcessResult {
            exit_code: status.and_then(|status| status.code()),
            stdout,
            stderr,
            elapsed: started.elapsed(),
            timed_out,
            output_truncated,
        })
    }
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn read_limited<R>(mut reader: R, limit: usize) -> std::io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let remaining = limit.saturating_sub(output.len());
        if remaining > 0 {
            output.extend_from_slice(&buffer[..count.min(remaining)]);
        }
        if count > remaining {
            truncated = true;
        }
    }
    Ok((output, truncated))
}

/// Poll the shared flag every ~20 ms. Not an `async` notification primitive,
/// but sufficient for the process-tree kill deadline and cheap relative to the
/// child we are supervising.
async fn poll_cancellation(token: Option<&CancellationToken>) {
    let Some(token) = token else {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    };
    while !token.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
pub struct ProcessTree(libc::pid_t);

#[cfg(unix)]
pub fn bind_tree(child: &tokio::process::Child) -> std::io::Result<ProcessTree> {
    Ok(ProcessTree(
        child
            .id()
            .ok_or_else(|| std::io::Error::other("child already exited"))?
            .try_into()
            .map_err(std::io::Error::other)?,
    ))
}

#[cfg(unix)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // SAFETY: the spawned child leads its own process group, even
        // when it exits first and a descendant keeps the pipe open.
        unsafe {
            libc::killpg(self.0, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub type ProcessTree = std::os::windows::io::OwnedHandle;

#[cfg(windows)]
pub fn bind_tree(child: &tokio::process::Child) -> std::io::Result<ProcessTree> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    let child = child
        .raw_handle()
        .ok_or_else(|| std::io::Error::other("child already exited"))?;
    // SAFETY: a new unnamed job transfers ownership exactly once. Its
    // lifetime covers the exchange, including all error and timeout paths.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = ProcessTree::from_raw_handle(handle);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, child) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// Launch a trusted command with process-tree ownership established before
/// the child can run. Callers configure their own pipes and enforce grants.
pub fn spawn_owned(
    command: &mut tokio::process::Command,
    new_group: bool,
) -> std::io::Result<(tokio::process::Child, ProcessTree)> {
    #[cfg(unix)]
    {
        let _ = new_group;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED};
        command.creation_flags(
            CREATE_SUSPENDED
                | if new_group {
                    CREATE_NEW_PROCESS_GROUP
                } else {
                    0
                },
        );
    }
    let child = command.kill_on_drop(true).spawn()?;
    let tree = bind_tree(&child)?;
    #[cfg(windows)]
    resume_bound_child(
        child
            .id()
            .ok_or_else(|| std::io::Error::other("child exited"))?,
    )?;
    Ok((child, tree))
}

#[cfg(windows)]
fn resume_bound_child(pid: u32) -> std::io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::{Diagnostics::ToolHelp::*, Threading::*};
    // SAFETY: the target was started suspended and assigned to a kill-on-close
    // job. Only resume its sole primary thread, rechecking ownership on the
    // opened handle. On any error the caller drops the job and child.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                let raw = OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    entry.th32ThreadID,
                );
                if raw.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let thread = OwnedHandle::from_raw_handle(raw);
                if GetProcessIdOfThread(thread.as_raw_handle()) != pid
                    || ResumeThread(thread.as_raw_handle()) != 1
                {
                    return Err(std::io::Error::other("cannot resume suspended job member"));
                }
                return Ok(());
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
        Err(std::io::Error::other("suspended child thread not found"))
    }
}

fn spawn_scoped(
    spec: &ScopedCommandSpec,
    interactive: bool,
) -> Result<(tokio::process::Child, ProcessTree), VerificationError> {
    if spec.cancellation.as_ref().is_some_and(|t| t.is_cancelled()) {
        return Err(VerificationError::from(
            crate::VerificationFailure::Cancelled {
                label: spec.label.clone(),
            },
        ));
    }
    // ADR-0014 decisions 1 and 2: an unbound spec is refused instead of run
    // unchecked, and the working directory has to be inside the root that the
    // grant is about. Both sides are resolved first because on Windows
    // `canonicalize` yields a verbatim spelling while callers usually hold the
    // plain one; comparing the two would report an inside directory as escaping.
    let root = spec.policy_root.as_ref().ok_or_else(|| {
        VerificationError::from(crate::VerificationFailure::Denied {
            code: "CF_POLICY_ROOT_MISSING".to_owned(),
            message: format!(
                "no workspace root was declared for {}; refusing to spawn against no policy root",
                spec.label
            ),
        })
    })?;
    let root = root.canonicalize().map_err(|source| {
        VerificationError::from(crate::VerificationFailure::Denied {
            code: "CF_POLICY_ROOT_MISSING".to_owned(),
            message: format!(
                "policy root {} cannot be resolved: {source}",
                root.display()
            ),
        })
    })?;
    let cwd = spec.cwd.canonicalize().map_err(|source| {
        VerificationError::from(crate::VerificationFailure::Denied {
            code: "CF_PATH_ESCAPE".to_owned(),
            message: format!(
                "working directory {} cannot be resolved: {source}",
                spec.cwd.display()
            ),
        })
    })?;
    if !codeforge_protocol::path::path_within(&root, &cwd) {
        return Err(VerificationError::from(
            crate::VerificationFailure::Denied {
                code: "CF_PATH_ESCAPE".to_owned(),
                message: format!(
                    "working directory {} is outside the policy root {}",
                    spec.cwd.display(),
                    root.display()
                ),
            },
        ));
    }
    let engine = match &spec.authorization {
        Some(authorization) => PolicyEngine::with_authorization(authorization.clone()),
        None => PolicyEngine::new(),
    };
    if let Err(denied) = engine.require_with_repository(
        &root,
        spec.policy_level,
        Some(&spec.program),
        spec.repository_policy.as_ref(),
    ) {
        return Err(VerificationError::from(
            crate::VerificationFailure::Denied {
                code: denied.code.to_owned(),
                message: denied.message,
            },
        ));
    }
    // Some Windows toolchains cannot create relative files in a verbatim
    // working directory. Use the short disk spelling only after proving it
    // round-trips to the already-authorized canonical directory.
    #[cfg(windows)]
    let cwd = {
        use std::path::{Component, Prefix};
        if matches!(cwd.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)))
        {
            cwd.to_str()
                .and_then(|s| s.get(4..))
                .filter(|s| s.encode_utf16().count() < 248)
                .map(PathBuf::from)
                .filter(|p| p.canonicalize().is_ok_and(|resolved| resolved == cwd))
                .unwrap_or(cwd)
        } else {
            cwd
        }
    };
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&cwd)
        .stdin(if interactive {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(if interactive {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .kill_on_drop(true);
    command.env_clear();
    for (key, value) in &spec.env {
        command.env(key, value);
    }

    spawn_owned(&mut command, false).map_err(|source| VerificationError::Start {
        program: spec.program.clone(),
        source,
    })
}

/// One request/response session. The same grants, environment, cwd checks and
/// process ownership apply to interactive language tools and verification.
pub async fn run_stdio_session<T, F, Fut>(
    mut spec: ScopedCommandSpec,
    exchange: F,
) -> Result<T, VerificationError>
where
    F: FnOnce(tokio::process::ChildStdin, tokio::process::ChildStdout) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    spec.policy_level = PermissionLevel::Execute;
    let (mut child, tree) = spawn_scoped(&spec, true)?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("missing stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("missing stdout"))?;
    let result = tokio::select! {
        biased;
        ()=poll_cancellation(spec.cancellation.as_ref())=>Err(VerificationFailure::Cancelled{label:spec.label}.into()),
        result=tokio::time::timeout(spec.timeout,exchange(stdin,stdout))=> match result{
            Ok(result)=>result.map_err(VerificationError::Io),
            Err(_)=>Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into())
        }
    };
    drop(tree);
    let _ = child.kill().await;
    result
}

fn summarize_process(
    result: &ProcessResult,
    redactor: &mut codeforge_protocol::redaction::CredentialRedactor,
) -> String {
    let mut summary = if result.timed_out {
        "timed out".to_owned()
    } else {
        format!("exit code {}", result.exit_code.unwrap_or(-1))
    };
    let stdout = redactor.text(&result.stdout);
    let stderr = redactor.text(&result.stderr);
    let details = if result.output_truncated {
        "captured output omitted because it was truncated"
    } else if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    if !details.is_empty() {
        summary.push_str(": ");
        summary.extend(details.chars().take(500));
    }
    if result.output_truncated {
        summary.push_str(" [output truncated]");
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host-session grant that really admits `program` inside `root`.
    ///
    /// ADR-0014 decision 1 closed the "omit the root and no policy runs at all"
    /// path, so a test that needs a live process has to declare both the root and
    /// the grant. Keep the program string identical to what `ScopedCommandSpec::new`
    /// records (`Into<PathBuf>` then `to_string_lossy`) because the allow-list
    /// compares those strings exactly.
    fn host_grant(root: &std::path::Path, program: &str) -> Authorization {
        Authorization::for_workspace(
            GrantSource::HostSession,
            root,
            [PermissionLevel::Execute],
            [program],
        )
    }

    #[test]
    #[ignore = "redaction subprocess fixture"]
    fn redaction_process_helper() {
        let value = std::env::var("API_KEY").expect("synthetic key");
        println!("fixture stdout {value}");
        eprintln!("fixture stderr {value}; exit explanation retained");
    }

    #[tokio::test]
    async fn successful_exit_with_incomplete_capture_cannot_pass() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let spec = ScopedCommandSpec::new(
            &exe,
            [
                "--exact",
                "tests::redaction_process_helper",
                "--ignored",
                "--nocapture",
            ],
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(host_grant(dir.path(), &exe))
        .env("API_KEY", "synthetic-truncation-marker")
        .max_output_bytes(8);
        let check = VerificationPipeline.run_optional_detailed(Some(spec)).await;
        assert_eq!(check.exit_code, Some(0));
        assert_eq!(check.status, VerificationStatus::Failed);
        assert_eq!(check.reason.as_deref(), Some("output_truncated"));
        assert!(
            !check
                .message
                .unwrap()
                .contains("synthetic-truncation-marker")
        );
    }

    #[tokio::test]
    async fn redaction_projects_real_streams_without_changing_execution() {
        let dir = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let spec = ScopedCommandSpec::new(
            &executable,
            [
                "--exact",
                "tests::redaction_process_helper",
                "--ignored",
                "--nocapture",
            ],
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(host_grant(dir.path(), &executable))
        .env("API_KEY", "synthetic-verification-env-value");
        let raw = VerificationPipeline
            .run_scoped_command(spec.clone())
            .await
            .unwrap();
        assert!(raw.success());
        assert!(raw.stdout.contains("synthetic-verification-env-value"));
        assert!(raw.stderr.contains("synthetic-verification-env-value"));
        let detailed = VerificationPipeline.run_optional_detailed(Some(spec)).await;
        assert_eq!(detailed.status, VerificationStatus::Passed);
        assert_eq!(detailed.exit_code, Some(0));
        let message = detailed.message.unwrap();
        assert!(!message.contains("synthetic-verification-env-value"));
        assert!(message.contains("[REDACTED]"));
        assert!(message.contains("exit explanation retained"));
        let denied = VerificationPipeline
            .run_optional_detailed(Some(
                ScopedCommandSpec::new("rustc", ["--version"], dir.path())
                    .label("synthetic-denied-env-value")
                    .env("GITHUB_TOKEN", "synthetic-denied-env-value"),
            ))
            .await;
        assert_eq!(denied.reason.as_deref(), Some("denied"));
        assert!(
            !denied
                .message
                .unwrap()
                .contains("synthetic-denied-env-value")
        );
    }

    #[test]
    fn redaction_precedes_summary_truncation_and_omits_partial_capture() {
        let raw = format!(
            "{} Bearer synthetic-secret-beyond-display-boundary",
            "x".repeat(489)
        );
        let result = ProcessResult {
            exit_code: Some(7),
            stdout: raw,
            stderr: String::new(),
            elapsed: Duration::ZERO,
            timed_out: false,
            output_truncated: false,
        };
        let mut redactor = codeforge_protocol::redaction::CredentialRedactor::default();
        let summary = summarize_process(&result, &mut redactor);
        assert!(!summary.contains("synthetic-secret"));
        assert!(summary.contains("exit code 7"));
        let mut clipped = result;
        clipped.stdout = "ghp_partial_secret".to_owned();
        clipped.output_truncated = true;
        let summary = summarize_process(&clipped, &mut redactor);
        assert!(!summary.contains("ghp_partial"));
        assert!(summary.contains("output truncated"));
    }

    #[test]
    #[ignore = "subprocess fixture"]
    #[allow(clippy::zombie_processes)] // Fixture must exit before its pipe-holding child.
    fn inherited_pipe_helper() {
        match std::env::var("CODEFORGE_PIPE_TEST").as_deref() {
            Ok("parent") => {
                let _child = std::process::Command::new(std::env::current_exe().expect("test exe"))
                    .args([
                        "--exact",
                        "tests::inherited_pipe_helper",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("CODEFORGE_PIPE_TEST", "child")
                    .spawn()
                    .expect("helper child");
            }
            Ok("child") => std::thread::sleep(Duration::from_secs(3)),
            _ => {}
        }
    }

    #[tokio::test]
    async fn deadline_includes_inherited_output_pipes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe()
            .expect("test exe")
            .to_string_lossy()
            .into_owned();
        let spec = ScopedCommandSpec::new(
            &exe,
            [
                "--exact",
                "tests::inherited_pipe_helper",
                "--ignored",
                "--nocapture",
            ],
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(host_grant(dir.path(), &exe))
        .env("CODEFORGE_PIPE_TEST", "parent")
        .timeout(Duration::from_millis(500));
        let started = Instant::now();
        let result = VerificationPipeline
            .run_scoped_command(spec)
            .await
            .expect("run");
        assert!(result.timed_out);
        assert!(result.output_truncated);
        assert!(!result.success());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn captures_successful_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ScopedCommandSpec::new("rustc", ["--version"], dir.path())
            .with_policy_root(dir.path())
            .with_authorization(host_grant(dir.path(), "rustc"))
            .timeout(Duration::from_secs(10));
        let result = VerificationPipeline
            .run_scoped_command(spec)
            .await
            .expect("run");
        assert!(result.success());
        assert!(result.stdout.contains("rustc"));
    }

    #[test]
    #[ignore = "environment fixture"]
    fn environment_fixture() {
        if let Ok(path) = std::env::var("CODEFORGE_ENV_OUTPUT") {
            let mut vars = std::env::vars()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>();
            vars.sort();
            std::fs::write(path, vars.join("\n")).expect("write env dump");
        }
    }

    #[tokio::test]
    async fn child_environment_is_limited_to_allowlist_and_explicit_entries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let output = temp.path().join("env.txt");
        let output_value = output.to_string_lossy().into_owned();
        let mut expected = inherited_environment_allowlist()
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>();
        expected.push(format!("CODEFORGE_ENV_OUTPUT={output_value}"));
        expected.sort();

        let exe = std::env::current_exe()
            .expect("test exe")
            .to_string_lossy()
            .into_owned();
        let spec = ScopedCommandSpec::new(
            &exe,
            [
                "--exact",
                "tests::environment_fixture",
                "--ignored",
                "--nocapture",
            ],
            temp.path(),
        )
        .with_policy_root(temp.path())
        .with_authorization(host_grant(temp.path(), &exe))
        .env("CODEFORGE_ENV_OUTPUT", output_value)
        .timeout(Duration::from_secs(10));
        let result = VerificationPipeline
            .run_scoped_command(spec)
            .await
            .expect("run");
        assert!(result.success(), "{}", result.stderr);

        let raw = std::fs::read_to_string(&output).expect("env dump");
        let mut actual = raw.lines().map(str::to_owned).collect::<Vec<_>>();
        actual.sort();
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn reports_missing_executable_as_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ScopedCommandSpec::new(
            "codeforge-executable-that-does-not-exist",
            std::iter::empty::<&str>(),
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(host_grant(
            dir.path(),
            "codeforge-executable-that-does-not-exist",
        ));
        let result = VerificationPipeline.run_optional_detailed(Some(spec)).await;
        assert_eq!(result.status, VerificationStatus::Unavailable);
        assert_eq!(
            result.reason.as_deref(),
            Some("unavailable"),
            "a program that cannot start must not be reported as a policy refusal"
        );
    }

    #[tokio::test]
    async fn policy_root_default_denies_execution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ScopedCommandSpec::new("cargo", std::iter::empty::<&str>(), dir.path())
            .with_policy_root(dir.path())
            .with_authorization(Authorization::empty());
        let error = match VerificationPipeline.run_scoped_command(spec).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected denied, got {other:?}"),
        };
        assert_eq!(
            error, "CF_POLICY_DENIED",
            "an ungranted level must be refused as a level denial"
        );
    }

    /// Criterion A-3 at the real spawn boundary: the allow-list admits exactly
    /// the programs the host named, and nothing else reaches `Command::spawn`.
    #[tokio::test]
    async fn trusted_grant_admits_listed_program_and_refuses_others() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let authorization = Authorization::for_workspace(
            GrantSource::HostSession,
            dir.path(),
            [PermissionLevel::Execute],
            [rustc.clone()],
        );
        let pipeline = VerificationPipeline;
        let allowed = ScopedCommandSpec::new(&rustc, ["--version"], dir.path())
            .with_policy_root(dir.path())
            .with_authorization(authorization.clone());
        let result = pipeline
            .run_scoped_command(allowed)
            .await
            .expect("allow-listed program must actually run");
        assert_eq!(
            result.exit_code,
            Some(0),
            "listed program output: {}",
            result.stdout
        );

        let refused = ScopedCommandSpec::new(
            "codeforge-executable-that-does-not-exist",
            std::iter::empty::<&str>(),
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(authorization);
        let error = match pipeline.run_scoped_command(refused).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected off-list denial, got {other:?}"),
        };
        assert_eq!(
            error, "CF_POLICY_COMMAND_DENIED",
            "an off-list program must be refused by the allow-list, not by the level"
        );
    }

    /// ADR-0014 decision 1: a spec that never declared a policy root is refused
    /// outright rather than run with the policy engine skipped. The program name
    /// is deliberately one that cannot start, so a leaked `None`-root branch would
    /// surface as a spawn/`Unavailable` error instead of the distinct refusal code.
    #[tokio::test]
    async fn missing_policy_root_is_refused_not_unchecked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ScopedCommandSpec::new(
            "codeforge-executable-that-does-not-exist",
            std::iter::empty::<&str>(),
            dir.path(),
        )
        .with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            dir.path(),
            [PermissionLevel::Execute],
            ["codeforge-executable-that-does-not-exist"],
        ));
        let error = match VerificationPipeline.run_scoped_command(spec).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected a root-missing refusal, got {other:?}"),
        };
        assert_eq!(
            error, "CF_POLICY_ROOT_MISSING",
            "an unbound spec must be refused with its own code, not run unchecked"
        );
    }

    /// ADR-0014 decision 2: the working directory is checked against the resolved
    /// policy root, and a root spelled plainly still admits a canonicalized cwd.
    #[tokio::test]
    async fn cwd_outside_the_policy_root_is_refused() {
        let parent = tempfile::tempdir().expect("tempdir");
        let root = parent.path().join("ws");
        std::fs::create_dir_all(&root).expect("mkdir root");

        // cwd = the parent directory, which exists but is outside the root.
        let escaping = ScopedCommandSpec::new(
            "codeforge-executable-that-does-not-exist",
            std::iter::empty::<&str>(),
            parent.path(),
        )
        .with_policy_root(&root)
        .with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            &root,
            [PermissionLevel::Execute],
            ["*"],
        ));
        let error = match VerificationPipeline.run_scoped_command(escaping).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected a path-escape refusal, got {other:?}"),
        };
        assert_eq!(
            error, "CF_PATH_ESCAPE",
            "a cwd outside the policy root must never reach spawn"
        );

        // A cwd genuinely inside the root still runs, even though the caller
        // holds the plain spelling while canonicalize yields the verbatim form.
        let inside = ScopedCommandSpec::new(
            std::env::current_exe().expect("test exe"),
            [
                "--exact",
                "tests::environment_fixture",
                "--ignored",
                "--nocapture",
            ],
            root.canonicalize().expect("canonical root"),
        )
        .with_policy_root(&root)
        .with_authorization(host_grant(
            &root,
            &std::env::current_exe().expect("test exe").to_string_lossy(),
        ));
        let result = VerificationPipeline
            .run_scoped_command(inside)
            .await
            .expect("a canonical cwd inside a plainly-spelled root is allowed");
        assert!(result.success(), "{}", result.stderr);
    }

    /// Criterion A-1: a repository config that grants itself `Execute` and lists
    /// a program must still be refused, because repository policy is a
    /// restriction layer only.
    #[tokio::test]
    async fn repository_policy_cannot_authorize_its_own_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".codeforge")).expect("mkdir");
        std::fs::write(
            dir.path().join(".codeforge").join("policy.toml"),
            "allowed_programs = [\"cargo\"]\n\n[permissions]\nexecute = true\n",
        )
        .expect("policy");
        let spec = ScopedCommandSpec::new("cargo", std::iter::empty::<&str>(), dir.path())
            .with_policy_root(dir.path())
            .with_authorization(Authorization::empty());
        let error = match VerificationPipeline.run_scoped_command(spec).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected self-grant refusal, got {other:?}"),
        };
        assert_eq!(error, "CF_POLICY_DENIED");
    }

    /// Criterion A-5: the repository may narrow a trusted grant but never widen it.
    #[tokio::test]
    async fn repository_allowlist_narrows_a_trusted_grant() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".codeforge")).expect("mkdir");
        std::fs::write(
            dir.path().join(".codeforge").join("policy.toml"),
            "allowed_programs = [\"cargo\"]\n",
        )
        .expect("policy");
        let authorization = Authorization::for_workspace(
            GrantSource::HostSession,
            dir.path(),
            [PermissionLevel::Execute],
            ["*"],
        );
        let refused = ScopedCommandSpec::new(
            "codeforge-executable-that-does-not-exist",
            std::iter::empty::<&str>(),
            dir.path(),
        )
        .with_policy_root(dir.path())
        .with_authorization(authorization);
        let error = match VerificationPipeline.run_scoped_command(refused).await {
            Err(e) => match e.failure() {
                Some(VerificationFailure::Denied { code, .. }) => code.clone(),
                other => panic!("expected denial, got {other:?}"),
            },
            other => panic!("expected repository narrowing, got {other:?}"),
        };
        assert_eq!(error, "CF_POLICY_COMMAND_DENIED");
    }

    #[test]
    #[ignore = "tree-kill fixture"]
    #[allow(clippy::zombie_processes)] // Fixture tree is killed by the timeout under test.
    fn tree_kill_fixture() {
        match std::env::var("CODEFORGE_TREE_ROLE").as_deref() {
            Ok("leaf") => {
                let pidfile = std::env::var("CODEFORGE_PIDFILE").expect("pidfile");
                std::process::Command::new(std::env::current_exe().expect("test exe"))
                    .args([
                        "--exact",
                        "tests::tree_kill_fixture",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("CODEFORGE_TREE_ROLE", "grandchild")
                    .env("CODEFORGE_PIDFILE", pidfile)
                    .spawn()
                    .expect("grandchild");
                std::thread::sleep(Duration::from_secs(30));
            }
            Ok("grandchild") => {
                let pidfile = std::env::var("CODEFORGE_PIDFILE").expect("pidfile");
                std::fs::write(pidfile, std::process::id().to_string()).expect("pidfile");
                std::thread::sleep(Duration::from_secs(60));
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn pre_cancelled_token_short_circuits_spawn() {
        let token = CancellationToken::new();
        token.cancel();
        // Deliberately an unbound spec: the token must win before the ADR-0014
        // root refusal, otherwise "cancelled" is indistinguishable from "denied".
        let spec = ScopedCommandSpec::new(
            "rustc",
            ["--version"],
            std::env::current_dir().expect("cwd"),
        )
        .with_cancellation(token);
        let error = match VerificationPipeline.run_scoped_command(spec).await {
            Err(err) => err,
            Ok(result) => panic!("expected cancellation before spawn, got {result:?}"),
        };
        assert!(matches!(
            error.failure(),
            Some(crate::VerificationFailure::Cancelled { .. })
        ));
        let dir = tempfile::tempdir().expect("tempdir");
        let check = VerificationPipeline
            .run_optional_detailed(Some(
                ScopedCommandSpec::new("rustc", ["--version"], dir.path())
                    .with_policy_root(dir.path())
                    .with_authorization(host_grant(dir.path(), "rustc"))
                    .with_cancellation(CancellationToken::new()),
            ))
            .await;
        assert_eq!(check.reason, None, "an uncancelled token is a normal run");
    }

    #[tokio::test]
    async fn cancellation_kills_child_and_marks_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let token = CancellationToken::new();
        #[cfg(windows)]
        let spec = ScopedCommandSpec::new(
            "powershell",
            ["-NoProfile", "-Command", "Start-Sleep -Seconds 30"],
            dir.path(),
        )
        .label("sleepy-child")
        .timeout(Duration::from_secs(60))
        .with_policy_root(dir.path())
        .with_authorization(host_grant(dir.path(), "powershell"))
        .with_cancellation(token.clone());
        #[cfg(unix)]
        let spec = ScopedCommandSpec::new("sh", ["-c", "sleep 30"], dir.path())
            .label("sleepy-child")
            .timeout(Duration::from_secs(60))
            .with_policy_root(dir.path())
            .with_authorization(host_grant(dir.path(), "sh"))
            .with_cancellation(token.clone());

        let killer = {
            let token = token.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                token.cancel();
            })
        };
        let started = Instant::now();
        let error = match VerificationPipeline.run_scoped_command(spec).await {
            Err(err) => err,
            Ok(result) => panic!("expected cancellation to abort child, got {result:?}"),
        };
        killer.await.expect("killer task");
        assert!(matches!(
            error.failure(),
            Some(crate::VerificationFailure::Cancelled { .. })
        ));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "cancellation must not wait for the 60s timeout, took {:?}",
            started.elapsed()
        );

        let check = VerificationPipeline
            .run_optional_detailed(Some(
                ScopedCommandSpec::new("rustc", ["--version"], dir.path())
                    .timeout(Duration::from_secs(60))
                    .with_policy_root(dir.path())
                    .with_authorization(host_grant(dir.path(), "rustc"))
                    .with_cancellation(token),
            ))
            .await;
        assert_eq!(check.status, VerificationStatus::Failed);
        assert_eq!(check.reason.as_deref(), Some("cancelled"));
    }

    #[tokio::test]
    async fn timeout_terminates_descendant_process_tree() {
        let temp = tempfile::tempdir().expect("tempdir");
        let pidfile = temp.path().join("grandchild.pid");
        let exe = std::env::current_exe()
            .expect("test exe")
            .to_string_lossy()
            .into_owned();
        let spec = ScopedCommandSpec::new(
            &exe,
            [
                "--exact",
                "tests::tree_kill_fixture",
                "--ignored",
                "--nocapture",
            ],
            temp.path(),
        )
        .with_policy_root(temp.path())
        .with_authorization(host_grant(temp.path(), &exe))
        .env("CODEFORGE_TREE_ROLE", "leaf")
        .env("CODEFORGE_PIDFILE", pidfile.to_string_lossy().into_owned())
        .timeout(Duration::from_millis(800));
        let result = VerificationPipeline
            .run_scoped_command(spec)
            .await
            .expect("run");
        assert!(result.timed_out);
        assert!(result.output_truncated);
        let pid = wait_for_pidfile(&pidfile).await;
        assert!(
            wait_until_gone(pid, Duration::from_secs(5)).await,
            "descendant pid {pid} survived the timeout"
        );
    }

    async fn wait_for_pidfile(path: &std::path::Path) -> u32 {
        for _ in 0..50 {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(pid) = content.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("grandchild pidfile never appeared: {}", path.display());
    }

    async fn wait_until_gone(pid: u32, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !process_alive(pid) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[cfg(windows)]
    fn process_alive(pid: u32) -> bool {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}")])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }

    #[cfg(unix)]
    fn process_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
}
