//! Benchmark execution and statistics. Results are only emitted from measured runs.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use codeforge_engines::find_executable;
use codeforge_git::{head_sync, worktree_dirty};
use codeforge_protocol::{BenchmarkResult, Timestamp, TimingSummary};
use codeforge_verification::{
    Authorization, PermissionLevel, ScopedCommandSpec, VerificationError, VerificationPipeline,
};

/// How long a version probe may take. A probe only asks a toolchain for its
/// version, so anything slower means the tool is broken rather than busy.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum BenchmarkError {
    #[error(transparent)]
    Verification(#[from] VerificationError),
    #[error("benchmark {0} exited unsuccessfully: exit={1:?}")]
    CommandFailed(String, Option<i32>),
    #[error("benchmark command timed out: {0}")]
    Timeout(String),
    #[error("benchmark requires at least one sample")]
    NoSamples,
    #[error("cannot calculate delta because the baseline median is zero")]
    ZeroBaseline,
}

#[derive(Debug, Clone)]
pub struct BenchmarkRunner {
    warmup: usize,
    samples: usize,
}

impl Default for BenchmarkRunner {
    fn default() -> Self {
        Self {
            warmup: 1,
            samples: 5,
        }
    }
}

impl BenchmarkRunner {
    pub fn new(warmup: usize, samples: usize) -> Result<Self, BenchmarkError> {
        if samples == 0 {
            return Err(BenchmarkError::NoSamples);
        }
        Ok(Self { warmup, samples })
    }

    pub async fn measure(
        &self,
        spec: codeforge_verification::CommandSpec,
    ) -> Result<TimingSummary, BenchmarkError> {
        self.measure_scoped(spec.into()).await
    }
    pub async fn measure_scoped(
        &self,
        spec: ScopedCommandSpec,
    ) -> Result<TimingSummary, BenchmarkError> {
        let pipeline = VerificationPipeline;
        for _ in 0..self.warmup {
            let result = pipeline.run_scoped_command(spec.clone()).await?;
            if result.timed_out {
                return Err(BenchmarkError::Timeout(spec.label));
            }
            if !result.success() {
                return Err(BenchmarkError::CommandFailed(spec.label, result.exit_code));
            }
        }

        let mut samples = Vec::with_capacity(self.samples);
        for _ in 0..self.samples {
            let result = pipeline.run_scoped_command(spec.clone()).await?;
            if result.timed_out {
                return Err(BenchmarkError::Timeout(spec.label));
            }
            if !result.success() {
                return Err(BenchmarkError::CommandFailed(spec.label, result.exit_code));
            }
            samples.push(result.elapsed.as_secs_f64() * 1000.0);
        }
        Ok(TimingSummary::from_samples("milliseconds", samples))
    }

    pub async fn compare(
        &self,
        metric: impl Into<String>,
        before_command: codeforge_verification::CommandSpec,
        after_command: codeforge_verification::CommandSpec,
    ) -> Result<BenchmarkResult, BenchmarkError> {
        self.compare_authorized(
            metric,
            before_command.into(),
            after_command.into(),
            &Authorization::empty(),
        )
        .await
    }

    pub async fn compare_authorized(
        &self,
        metric: impl Into<String>,
        before_command: ScopedCommandSpec,
        after_command: ScopedCommandSpec,
        authorization: &Authorization,
    ) -> Result<BenchmarkResult, BenchmarkError> {
        let root = before_command
            .policy_root()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| Path::new(".").to_path_buf());
        self.compare_at_authorized(&root, metric, before_command, after_command, authorization)
            .await
    }

    pub async fn compare_at(
        &self,
        root: &Path,
        metric: impl Into<String>,
        before_command: codeforge_verification::CommandSpec,
        after_command: codeforge_verification::CommandSpec,
    ) -> Result<BenchmarkResult, BenchmarkError> {
        self.compare_at_authorized(
            root,
            metric,
            before_command.into(),
            after_command.into(),
            &Authorization::empty(),
        )
        .await
    }

    pub async fn compare_at_authorized(
        &self,
        root: &Path,
        metric: impl Into<String>,
        before_command: ScopedCommandSpec,
        after_command: ScopedCommandSpec,
        authorization: &Authorization,
    ) -> Result<BenchmarkResult, BenchmarkError> {
        let command = Some(before_command.command_line());
        let before = self.measure_scoped(before_command).await?;
        let after = self.measure_scoped(after_command).await?;
        if before.median == 0.0 {
            return Err(BenchmarkError::ZeroBaseline);
        }
        let delta_percent = ((before.median - after.median) / before.median) * 100.0;
        Ok(BenchmarkResult {
            metric: metric.into(),
            before,
            after,
            delta_percent,
            warmup: self.warmup,
            samples: self.samples,
            command,
            environment: environment_at_authorized(root, authorization).await,
            timestamp: Timestamp::now(),
        })
    }
}

/// Synchronous metadata does not start toolchain processes.
pub fn environment() -> BTreeMap<String, String> {
    environment_at(Path::new("."))
}

pub fn environment_at(root: &Path) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    values.insert("os".to_owned(), std::env::consts::OS.to_owned());
    values.insert("arch".to_owned(), std::env::consts::ARCH.to_owned());
    values.insert("family".to_owned(), std::env::consts::FAMILY.to_owned());
    values.insert(
        "codeforge_version".to_owned(),
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    if let Ok(cpus) = std::thread::available_parallelism() {
        values.insert("logical_cpus".to_owned(), cpus.get().to_string());
    }
    if let Some(commit) = head_sync(root) {
        values.insert("git_commit".to_owned(), commit);
    }
    if let Some(dirty) = worktree_dirty(root) {
        values.insert(
            "git_worktree".to_owned(),
            if dirty { "dirty" } else { "clean" }.to_owned(),
        );
    }
    values
}

/// Records the toolchain the measurement ran under. The version probes go
/// through the same executor as every other spawn and against the caller's own
/// grant set, so recording them cannot silently widen what this process may run.
pub async fn environment_at_authorized(
    root: &Path,
    authorization: &Authorization,
) -> BTreeMap<String, String> {
    let mut values = environment_at(root);
    for program in ["rustc", "cargo"] {
        if let Some(version) = probe_version(authorization, program).await {
            values.insert(program.to_owned(), version);
        }
    }
    values
}

/// Toolchain version probe, through the same executor as every other spawn.
///
/// It used to call `std::process::Command` directly, which bypassed all of the
/// boundaries `run_scoped_command` enforces: no policy root, no timeout, and the whole
/// ambient environment inherited. ADR-0014 decision 3 already settled this shape
/// for probe sites, so the direct spawn was an omission rather than a different
/// rule.
///
/// The root is the directory the executable lives in, not the analyzed workspace:
/// a probe reads nothing from that workspace, and binding the workspace root would
/// make decision 2's containment check refuse the probe because its `cwd` lies
/// outside. This is the same root the `doctor` and fleet `version()` probes use.
///
/// `Analyze` needs no grant (`needs_grant()` is false), so toolchain detection
/// keeps working under any grant set; a host that states an explicit program list
/// *for the `Analyze` level* can still narrow it, and because the probe names the
/// resolved absolute path, a bare-name list does not cover it (ADR-0016 decision
/// 2 keeps the two as distinct authorities). The workspace's own `.codeforge`
/// policy is deliberately **not** injected here: the probe runs in the toolchain
/// directory and reads nothing from the repository, matching the other probe
/// sites.
///
/// `authorization` is the caller's own grant set, threaded down rather than read
/// from the ambient environment here, so a probe cannot consult a wider authority
/// than the engine gave the command it is describing.
///
/// `None` means "no version recorded", which covers both a tool that is not on
/// `PATH` and a probe the policy refused; the two are not distinguished here
/// because this only feeds descriptive snapshot metadata.
async fn probe_version(authorization: &Authorization, program: &str) -> Option<String> {
    let executable = find_executable(program)?;
    let probe_root = executable
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let spec = ScopedCommandSpec::new(&executable, ["--version"], probe_root)
        .timeout(PROBE_TIMEOUT)
        .with_policy_root(probe_root)
        .with_policy_level(PermissionLevel::Analyze)
        .with_authorization(authorization.clone());
    let result = VerificationPipeline.run_scoped_command(spec).await.ok()?;
    if !result.success() {
        return None;
    }
    if result.output_truncated {
        return None;
    }
    Some(codeforge_protocol::redaction::display_text(
        result.stdout.trim(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeforge_protocol::policy::Grant;
    use codeforge_verification::{Authorization, GrantSource, PermissionLevel};
    use std::time::Duration;

    #[tokio::test]
    async fn measures_real_process_samples() {
        // ADR-0014 decision 1 removed the "no policy root means no policy check"
        // path, so a sample that really spawns has to declare its root and a host
        // grant instead of relying on the omitted binding.
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ScopedCommandSpec::new("rustc", ["--version"], dir.path())
            .timeout(Duration::from_secs(10))
            .with_policy_root(dir.path())
            .with_authorization(Authorization::for_workspace(
                GrantSource::HostSession,
                dir.path(),
                [PermissionLevel::Execute],
                ["rustc"],
            ));
        let runner = BenchmarkRunner::new(0, 2).expect("runner");
        let summary = runner.measure_scoped(spec).await.expect("measure");
        assert_eq!(summary.samples.len(), 2);
        assert!(summary.median >= 0.0);
        assert!(summary.p95 >= summary.median);
    }

    /// ADR-0028 decision 1: a benchmark spec carrying a pre-cancelled token is
    /// stopped by `run_scoped_command`'s pre-spawn cancellation gate before anything
    /// spawns, so `measure` surfaces `Cancelled` without running `rustc`. This
    /// proves the token reaches the benchmark executor; the in-flight kill of an
    /// already-spawned child is proven at the `codeforge-verification` layer
    /// (`cancellation_kills_child_and_marks_reason`), not re-proven here.
    #[tokio::test]
    async fn a_pre_cancelled_token_stops_measure_before_spawning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let token = codeforge_protocol::CancellationToken::new();
        token.cancel();
        let spec = ScopedCommandSpec::new("rustc", ["--version"], dir.path())
            .timeout(Duration::from_secs(10))
            .with_policy_root(dir.path())
            .with_authorization(Authorization::for_workspace(
                GrantSource::HostSession,
                dir.path(),
                [PermissionLevel::Execute],
                ["rustc"],
            ))
            .with_cancellation(token);
        let runner = BenchmarkRunner::new(0, 2).expect("runner");
        let error = runner
            .measure_scoped(spec)
            .await
            .expect_err("a pre-cancelled token must stop measure before spawning");
        assert!(matches!(
            error,
            BenchmarkError::Verification(ref e) if matches!(e.failure(),Some(codeforge_verification::VerificationFailure::Cancelled {..}))
        ));
    }

    #[tokio::test]
    async fn environment_records_version_and_target_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let values = environment_at_authorized(temp.path(), &Authorization::empty()).await;
        assert_eq!(values["codeforge_version"], env!("CARGO_PKG_VERSION"));
        assert!(values.contains_key("os"));
        assert!(values.contains_key("arch"));
        assert!(!values.contains_key("git_commit"));
    }

    /// The probe that used to spawn unconditionally must still record a version
    /// under *no* grant, because `Analyze` is open by default. This is the
    /// behaviour the direct spawn had for free; going through the pipeline must
    /// not regress it. `rustc` on `PATH` is already a dependency of
    /// `measures_real_process_samples` above.
    #[tokio::test]
    async fn probe_records_a_version_under_no_grant() {
        let version = probe_version(&Authorization::empty(), "rustc")
            .await
            .expect("Analyze is open by default, so the probe must run");
        assert!(
            version.contains("rustc"),
            "unexpected probe output: {version}"
        );
    }

    /// A tool that is not installed degrades to "no version recorded" rather than
    /// failing the whole snapshot.
    #[tokio::test]
    async fn probe_returns_none_for_a_missing_program() {
        assert!(
            probe_version(&Authorization::empty(), "codeforge-no-such-tool")
                .await
                .is_none()
        );
    }

    /// The probe names the resolved absolute path, so an `Analyze` list stated
    /// under a bare name does not cover it (ADR-0016 decision 2). The refusal is
    /// a policy denial at the executor, which `probe_version` collapses to `None`;
    /// asserting it here at the `run_scoped_command` layer keeps the two causes
    /// distinguishable.
    #[tokio::test]
    async fn probe_is_refused_when_an_analyze_list_names_only_another_program() {
        let executable = find_executable("rustc").expect("rustc on PATH");
        let probe_root = executable.parent().expect("parent directory");
        // Any-workspace grant (empty list) stating programs for `Analyze` only.
        let authorization = Authorization::with_grants([Grant::new(
            GrantSource::HostSession,
            [],
            [PermissionLevel::Analyze],
            ["cargo"],
        )]);
        let spec = ScopedCommandSpec::new(&executable, ["--version"], probe_root)
            .timeout(PROBE_TIMEOUT)
            .with_policy_root(probe_root)
            .with_policy_level(PermissionLevel::Analyze)
            .with_authorization(authorization);
        let error = VerificationPipeline
            .run_scoped_command(spec)
            .await
            .expect_err("an absolute-path probe is not covered by a bare-name list");
        assert!(
            error.to_string().contains("allow-list"),
            "the refusal must be the command allow-list, not a start failure: {error}"
        );
    }
}
