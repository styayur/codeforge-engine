use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use codeforge_core::{CodeForgeEngine, ReviewOptions};
use codeforge_git::GitRepository;
use codeforge_protocol::policy::{PermissionLevel, PolicyEngine};
use codeforge_protocol::{
    CancellationToken, FileEdit, FleetRunSummary, Language, Patch, ProjectProfile, RepoRunStatus,
    RepoRunSummary, RiskLevel, SourceRange, TextEdit, Timestamp, ToolGap, ToolchainSnapshot,
    Transformation, TransformationClass, VerificationResult, VerificationStatus,
};
use codeforge_transform::{ApplyOptions, PreparedChange, TransactionManager};
use codeforge_verification::{Authorization, RepositoryPolicy};
use tokio::sync::{Mutex, Semaphore};
use tracing::Instrument;

use crate::FleetError;
use crate::cache::{CacheKey, FleetCache};
use crate::config::{FleetConfig, ResolvedRepository, is_generated};
use crate::detect::ProjectDetector;
use crate::doctor::Doctor;
use crate::evidence::{EvidenceInput, EvidenceSnapshot, EvidenceWriter};
use crate::pr::{PrManager, PrMode};
use crate::tools::{ToolContext, ToolOperation, ToolRegistry, ToolRunner};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FleetCommand {
    Audit,
    Format,
    Review,
    Refactor,
    Optimize,
    Verify,
    Report,
}

impl FleetCommand {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Audit => "audit",
            Self::Format => "format",
            Self::Review => "review",
            Self::Refactor => "refactor",
            Self::Optimize => "optimize",
            Self::Verify => "verify",
            Self::Report => "report",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FleetRunOptions {
    pub command: FleetCommand,
    pub risk: RiskLevel,
    pub dry_run: bool,
    pub apply: bool,
    pub open_pr: bool,
    pub require_benchmark: bool,
    pub allow_protected: bool,
    pub allow_dirty: bool,
    pub include_external: bool,
    pub benchmark_samples: usize,
    pub report_dir: Option<PathBuf>,
}

impl FleetRunOptions {
    pub fn new(command: FleetCommand) -> Self {
        Self {
            command,
            risk: RiskLevel::Medium,
            dry_run: true,
            apply: false,
            open_pr: false,
            require_benchmark: false,
            allow_protected: false,
            allow_dirty: false,
            include_external: false,
            benchmark_samples: 5,
            report_dir: None,
        }
    }

    pub fn should_apply(&self) -> bool {
        self.apply || self.open_pr
    }
}

#[derive(Debug, Clone)]
pub struct RepoExecutionContext {
    pub run_id: String,
    pub task_id: String,
    pub report_dir: PathBuf,
    pub repository: ResolvedRepository,
    pub config: FleetConfig,
    pub options: FleetRunOptions,
    pub tools: Arc<ToolRegistry>,
    pub toolchain: ToolchainSnapshot,
}

#[async_trait]
pub trait RepoOperationExecutor: Send + Sync {
    async fn execute(&self, context: RepoExecutionContext) -> Result<RepoRunSummary, FleetError>;
}

#[derive(Debug, Clone)]
pub struct FleetRunner {
    config: FleetConfig,
    authorization: Authorization,
    cancellation: CancellationToken,
}

impl FleetRunner {
    pub fn new(config: FleetConfig) -> Self {
        Self {
            config,
            authorization: Authorization::ambient(),
            cancellation: CancellationToken::new(),
        }
    }

    #[must_use]
    pub fn with_authorization(mut self, authorization: Authorization) -> Self {
        self.authorization = authorization;
        self
    }

    #[must_use]
    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = token;
        self
    }

    pub fn config(&self) -> &FleetConfig {
        &self.config
    }

    pub async fn run(&self, options: FleetRunOptions) -> Result<FleetRunSummary, FleetError> {
        let tools = Arc::new(ToolRegistry::with_all_builtins(
            &self.config.resolved_workspace_root,
        ));
        let executor = Arc::new(DefaultRepoExecutor {
            _tools: tools,
            authorization: self.authorization.clone(),
            cancellation: self.cancellation.clone(),
        });
        self.run_with_executor(options, executor).await
    }

    pub async fn run_with_executor(
        &self,
        options: FleetRunOptions,
        executor: Arc<dyn RepoOperationExecutor>,
    ) -> Result<FleetRunSummary, FleetError> {
        let workspace = &self.config.resolved_workspace_root;
        let policy = PolicyEngine::with_authorization(self.authorization.clone());
        let refuse = |reason: String| FleetError::SafetyRefusal {
            repository: self.config.fleet.name.clone(),
            reason,
        };
        if self.cancellation.is_cancelled() {
            return Err(refuse("cancelled".into()));
        }
        // Even a dry run publishes report files. Check before tool probes,
        // creation of directories and any access to cached reports.
        policy
            .require(workspace, PermissionLevel::Write, None)
            .map_err(|e| refuse(e.to_string()))?;
        let repositories = self.config.repositories()?;
        for repository in &repositories {
            authorize_repository(&policy, repository, &options)?;
        }
        let report_root = report_root(workspace, options.report_dir.as_deref())?;
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let report_dir = report_root.join(&run_id);
        std::fs::create_dir_all(&report_root)?;
        std::fs::create_dir(&report_dir)?;
        let tools = Arc::new(ToolRegistry::with_all_builtins(
            &self.config.resolved_workspace_root,
        ));
        let toolchain = Doctor::scan(&self.config.resolved_workspace_root)
            .await
            .snapshot;
        let concurrency = self
            .config
            .fleet
            .concurrency
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|cpus| (cpus.get() / 2).max(1))
                    .unwrap_or(1)
            })
            .clamp(1, 4);
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let cache_root = report_dir.parent().unwrap_or(&report_dir).to_path_buf();
        let cache = Arc::new(Mutex::new(FleetCache::load(&cache_root)?));
        let config_hash = crate::cache::sha256(toml::to_string(&self.config).unwrap_or_default());
        let started_at = Timestamp::now();
        let cache_hits = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
        let mut tasks = tokio::task::JoinSet::new();
        let mut task_ids = std::collections::BTreeMap::new();
        for repository in repositories {
            // External tools have their own configuration and version state.
            // Only reuse built-in audit results for an identified clean revision.
            let cache_key = if options.command == FleetCommand::Audit && !options.include_external {
                if let Ok(git) = GitRepository::discover(&repository.path)
                    && git.is_clean().await.unwrap_or(false)
                    && let Ok(commit) = git.head_commit().await
                {
                    Some(CacheKey::new(
                        repository.path.to_string_lossy().into_owned(),
                        Some(commit),
                        config_hash.clone(),
                        env!("CARGO_PKG_VERSION"),
                        "rules-v0.2.1",
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            let revision = match GitRepository::discover(&repository.path) {
                Ok(git) => git.head_commit().await.ok(),
                Err(_) => None,
            };
            let task_id = PrManager::task_id(&serde_json::json!({
                "schema": 1, "repository": repository.path.strip_prefix(&self.config.resolved_workspace_root).unwrap_or(&repository.path).to_string_lossy().replace('\\', "/"), "revision": revision,
                "fleet": self.config.fleet.name,
                "command": options.command.label(), "policy": self.config.policy,
                "risk": options.risk, "external": options.include_external,
                "protected": options.allow_protected, "dirty": options.allow_dirty,
                "benchmark": options.require_benchmark, "samples": options.benchmark_samples,
                "version": env!("CARGO_PKG_VERSION"),
            }));
            task_ids.insert(repository.name.clone(), task_id.clone());
            let span = tracing::info_span!("fleet.task", %task_id, %run_id, repository = %repository.name, operation = options.command.label());
            let context = RepoExecutionContext {
                task_id,
                run_id: run_id.clone(),
                report_dir: report_dir.clone(),
                repository,
                config: self.config.clone(),
                options: options.clone(),
                tools: tools.clone(),
                toolchain: toolchain.clone(),
            };
            let executor = executor.clone();
            let semaphore = semaphore.clone();
            let cache = cache.clone();
            let cache_hits = cache_hits.clone();
            tasks.spawn(
                async move {
                    let _permit = semaphore
                        .acquire_owned()
                        .await
                        .map_err(|error| FleetError::Join(error.to_string()))?;
                    if let Some(key) = &cache_key
                        && let Some((mut cached,hash)) = cache.lock().await.checked(key)
                        && cached.path==context.repository.path
                        && cached.repository==context.repository.name
                    {
                        cache_hits.lock().await.insert(context.repository.name.clone(),serde_json::json!({
                            "cached":true,"producer":"fleet.audit","content_hash":hash,"key":key.stable_id()
                        }));
                        cached.message = format!("cache hit ({hash}); {}", cached.message);
                        return Ok(cached);
                    }
                    let mut summary = executor.execute(context.clone()).await?;
                    summary.source_findings = summary.source_findings.max(summary.findings);
                    if summary.tool_gaps.is_empty() {
                        summary.tool_gaps = missing_tool_gaps(&context, &summary.languages);
                    }
                    if !summary.tool_gaps.is_empty()
                        && matches!(
                            summary.status,
                            RepoRunStatus::Success | RepoRunStatus::Findings
                        )
                    {
                        summary.status = RepoRunStatus::PartialSuccess;
                    }
                    summary.finding_status = if summary.source_findings == 0 {
                        codeforge_protocol::FindingStatus::Clean
                    } else {
                        codeforge_protocol::FindingStatus::Findings
                    };
                    if let Some(key) = cache_key {
                        let mut cache = cache.lock().await;
                        cache.insert(key, summary.clone());
                        cache.save()?;
                    }
                    tracing::info!(status = ?summary.status, "fleet task completed");
                    Ok(summary)
                }
                .instrument(span),
            );
        }

        let mut summaries = Vec::new();
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(summary)) => summaries.push(summary),
                Ok(Err(error)) => summaries.push(error_summary(error)),
                Err(error) => summaries.push(error_summary(FleetError::Join(error.to_string()))),
            }
        }
        summaries.sort_by(|left, right| left.repository.cmp(&right.repository));
        let summary = codeforge_protocol::FleetRunSummary::from_repositories(
            run_id,
            self.config.fleet.name.clone(),
            started_at,
            report_dir.clone(),
            summaries,
        );
        crate::evidence::atomic_write(
            &report_dir.join("cache_hits.json"),
            &serde_json::to_vec_pretty(&*cache_hits.lock().await)?,
        )?;
        crate::evidence::atomic_write(
            &report_dir.join("tasks.json"),
            &serde_json::to_vec_pretty(&task_ids)?,
        )?;
        write_run_summary(&report_dir, &summary)?;
        Ok(summary)
    }
}

fn report_root(workspace: &Path, requested: Option<&Path>) -> Result<PathBuf, FleetError> {
    use codeforge_protocol::path::{RelativePath, WorkspacePath};
    let path = requested.unwrap_or(Path::new(".codeforge/fleet"));
    let rejected = || FleetError::RepositoryOutsideWorkspace(path.into());
    let tail = if path.is_absolute() {
        let prefix: PathBuf = path
            .components()
            .take(workspace.components().count())
            .collect();
        if prefix.canonicalize()? != workspace {
            return Err(rejected());
        }
        path.strip_prefix(prefix).map_err(|_| rejected())?
    } else {
        path
    };
    let relative = RelativePath::parse(tail).map_err(|_| rejected())?;
    let output = WorkspacePath::bind_pending(workspace, &relative).map_err(|_| rejected())?;
    if crate::evidence::has_symlink_ancestor(output.absolute())
        || relative
            .components()
            .iter()
            .enumerate()
            .any(|(index, part)| {
                part.eq_ignore_ascii_case(".git")
                    || part.eq_ignore_ascii_case(".codeforge")
                        && (index != 0 || !relative.to_pathbuf().starts_with(".codeforge/fleet"))
                    || cfg!(windows) && part.to_string_lossy().ends_with(['.', ' '])
            })
    {
        return Err(rejected());
    }
    Ok(output.absolute().to_owned())
}

fn authorize_repository(
    policy: &PolicyEngine,
    repository: &ResolvedRepository,
    options: &FleetRunOptions,
) -> Result<(), FleetError> {
    let require = |level| {
        policy
            .require(&repository.path, level, None)
            .map_err(|error| FleetError::SafetyRefusal {
                repository: repository.name.clone(),
                reason: error.to_string(),
            })
    };
    require(PermissionLevel::Read)?;
    require(PermissionLevel::Analyze)?;
    if matches!(
        options.command,
        FleetCommand::Format | FleetCommand::Refactor
    ) {
        require(PermissionLevel::Prepare)?;
        if options.should_apply() {
            require(PermissionLevel::Write)?;
        }
    }
    if options.include_external
        || matches!(
            options.command,
            FleetCommand::Format
                | FleetCommand::Verify
                | FleetCommand::Optimize
                | FleetCommand::Review
        )
    {
        require(PermissionLevel::Execute)?;
    }
    if options.open_pr {
        require(PermissionLevel::Publish)?;
    }
    Ok(())
}

fn missing_tool_gaps(context: &RepoExecutionContext, languages: &[Language]) -> Vec<ToolGap> {
    let missing = context
        .toolchain
        .entries
        .iter()
        .filter(|entry| !entry.detected)
        .map(|entry| entry.tool.as_str())
        .collect::<BTreeSet<_>>();
    context
        .tools
        .descriptors()
        .into_iter()
        .filter(|descriptor| {
            !descriptor.available
                && missing.contains(descriptor.id.as_str())
                && descriptor
                    .languages
                    .iter()
                    .any(|language| languages.contains(language))
        })
        .map(|descriptor| ToolGap {
            tool: descriptor.id.clone(),
            required_for: descriptor
                .languages
                .iter()
                .map(|language| language.display_name())
                .collect::<Vec<_>>()
                .join(", "),
            status: "missing".to_owned(),
            reason: descriptor.reason.clone(),
            install_hint: Some(format!(
                "Install the local tool required by {}, then rerun `codeforge doctor`.",
                descriptor.name
            )),
            repository: Some(context.repository.name.clone()),
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct DefaultRepoExecutor {
    _tools: Arc<ToolRegistry>,
    authorization: Authorization,
    cancellation: CancellationToken,
}

impl DefaultRepoExecutor {
    pub fn new(tools: Arc<ToolRegistry>) -> Self {
        Self {
            _tools: tools,
            authorization: Authorization::ambient(),
            cancellation: CancellationToken::new(),
        }
    }

    fn engine(&self, root: &Path) -> Result<CodeForgeEngine, FleetError> {
        Ok(CodeForgeEngine::open(root)?.with_authorization(self.authorization.clone()))
    }

    fn check(&self, context: &RepoExecutionContext) -> Result<(), FleetError> {
        if self.cancellation.is_cancelled() {
            return Err(FleetError::SafetyRefusal {
                repository: context.repository.name.clone(),
                reason: "cancelled".into(),
            });
        }
        let policy = PolicyEngine::with_authorization(self.authorization.clone());
        let workspace = &context.config.resolved_workspace_root;
        policy
            .require(workspace, PermissionLevel::Write, None)
            .map_err(|error| FleetError::SafetyRefusal {
                repository: context.repository.name.clone(),
                reason: error.to_string(),
            })?;
        report_root(workspace, Some(&context.report_dir))?;
        authorize_repository(&policy, &context.repository, &context.options)
    }
}

#[async_trait]
impl RepoOperationExecutor for DefaultRepoExecutor {
    async fn execute(&self, context: RepoExecutionContext) -> Result<RepoRunSummary, FleetError> {
        self.check(&context)?;
        if context.options.open_pr {
            let git = GitRepository::discover(&context.repository.path)?;
            if git
                .branch()
                .await?
                .starts_with(&context.config.policy.branch_prefix)
            {
                return Err(FleetError::SafetyRefusal {
                    repository: context.repository.name.clone(),
                    reason: "switch to the intended base branch before starting another PR task"
                        .into(),
                });
            }
        }
        match context.options.command {
            FleetCommand::Audit | FleetCommand::Report => audit(context, false, self).await,
            FleetCommand::Review => audit(context, true, self).await,
            FleetCommand::Format => transform_format(context, self).await,
            FleetCommand::Refactor => transform_refactor(context, self).await,
            FleetCommand::Optimize => optimize(context, self).await,
            FleetCommand::Verify => verify(context, self).await,
        }
    }
}

async fn audit(
    context: RepoExecutionContext,
    include_external: bool,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let engine = executor.engine(&context.repository.path)?;
    let detected = ProjectDetector::detect(&context.repository.path)?;
    let review = engine
        .review_with_cancellation(
            ReviewOptions {
                languages: Vec::new(),
                changed_only: false,
                include_external: include_external || context.options.include_external,
            },
            executor.cancellation.clone(),
        )
        .await?;
    let failures = review
        .coverage
        .external_runs
        .iter()
        .filter(|run| run.status != VerificationStatus::Passed)
        .map(|run| format!("{} {:?} {:?}", run.tool, run.status, run.reason))
        .collect::<Vec<_>>();
    let diagnostics = filter_unavailable_heuristic_diagnostics(review.diagnostics, &context);
    let branch = codeforge_git::branch_sync(&context.repository.path);
    let commit = codeforge_git::head_sync(&context.repository.path);
    let verification = VerificationResult::default();
    let snapshot = EvidenceSnapshot {
        repository: context.repository.path.clone(),
        diagnostics: diagnostics.len(),
        verification: verification.clone(),
        files: Vec::new(),
        note: append_messages("read-only audit snapshot", failures.clone()),
    };
    let written = EvidenceWriter::new(context.report_dir.clone()).write(EvidenceInput {
        id: format!("{}-{}", context.run_id, context.repository.name),
        repository: context.repository.path.clone(),
        commit,
        branch,
        risk: RiskLevel::Low,
        transformation_classes: Vec::new(),
        baseline: verification.clone(),
        after: verification.clone(),
        benchmark: None,
        patch: None,
        diagnostics: diagnostics.clone(),
        before_snapshot: snapshot.clone(),
        after_snapshot: snapshot,
        toolchain: context.toolchain.clone(),
    })?;
    Ok(RepoRunSummary {
        repository: context.repository.name,
        path: context.repository.path,
        status: if !failures.is_empty() {
            RepoRunStatus::PartialSuccess
        } else if diagnostics.is_empty() {
            RepoRunStatus::Success
        } else {
            RepoRunStatus::Findings
        },
        languages: detected.profile.languages.clone(),
        project_profile: Some(detected.profile),
        findings: diagnostics.len(),
        source_findings: diagnostics.len(),
        tool_gaps: Vec::new(),
        verification_failures: 0,
        configuration_failures: 0,
        finding_status: if diagnostics.is_empty() {
            codeforge_protocol::FindingStatus::Clean
        } else {
            codeforge_protocol::FindingStatus::Findings
        },
        pending_transformations: 0,
        risk: RiskLevel::Low,
        verification: Some(verification),
        evidence: Some(written.bundle),
        report_path: Some(written.report_markdown),
        message: if !failures.is_empty() {
            append_messages("external audit incomplete", failures)
        } else if diagnostics.is_empty() {
            "audit completed without findings".to_owned()
        } else {
            format!("audit completed with {} findings", diagnostics.len())
        },
    })
}

fn filter_unavailable_heuristic_diagnostics(
    diagnostics: Vec<codeforge_protocol::Diagnostic>,
    context: &RepoExecutionContext,
) -> Vec<codeforge_protocol::Diagnostic> {
    let missing = context
        .toolchain
        .entries
        .iter()
        .filter(|entry| !entry.detected)
        .map(|entry| entry.tool.as_str())
        .collect::<BTreeSet<_>>();
    diagnostics
        .into_iter()
        .filter(|diagnostic| {
            let unavailable_heuristic = match diagnostic.language {
                Language::Dart => {
                    missing.contains("dart-analyze")
                        && (diagnostic.rule_id.starts_with("CF-DART-")
                            || diagnostic.rule_id == "PARSE-001")
                }
                Language::PowerShell => {
                    missing.contains("psscriptanalyzer")
                        && (diagnostic.rule_id.starts_with("CF-PS-")
                            || diagnostic.rule_id == "PARSE-001")
                }
                _ => false,
            };
            !unavailable_heuristic
        })
        .collect()
}

async fn verify(
    context: RepoExecutionContext,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let engine = executor.engine(&context.repository.path)?;
    let detected = ProjectDetector::detect(&context.repository.path)?;
    let verification = engine
        .verify_with_cancellation(true, executor.cancellation.clone())
        .await?
        .into();
    let status = verification_status(&context.config, &verification);
    let snapshot = EvidenceSnapshot {
        repository: context.repository.path.clone(),
        diagnostics: 0,
        verification: verification.clone(),
        files: Vec::new(),
        note: "verification snapshot".to_owned(),
    };
    let written = write_evidence(
        &context,
        verification.clone(),
        verification.clone(),
        None,
        None,
        Vec::new(),
        snapshot.clone(),
        snapshot,
        Vec::new(),
    )?;
    Ok(summary_with_evidence(
        context.clone(),
        status,
        detected.profile,
        0,
        0,
        RiskLevel::Low,
        verification,
        written,
        format!("verification completed with {status:?}"),
    ))
}

async fn optimize(
    context: RepoExecutionContext,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let engine = executor.engine(&context.repository.path)?;
    let detected = ProjectDetector::detect(&context.repository.path)?;
    let report = engine
        .optimize_with_cancellation(executor.cancellation.clone())
        .await?;
    let benchmark = report.benchmark.clone();
    let has_benchmark = benchmark
        .as_ref()
        .is_some_and(|value| value.has_real_measurements());
    let status = if context.options.require_benchmark && !has_benchmark {
        RepoRunStatus::MissingTool
    } else if report.verification.accepted() || report.candidates.is_empty() {
        RepoRunStatus::Success
    } else {
        RepoRunStatus::VerificationFailure
    };
    let patch = report.patch.clone();
    let snapshot = EvidenceSnapshot {
        repository: context.repository.path.clone(),
        diagnostics: report.candidates.len(),
        verification: report.verification.clone(),
        files: patch
            .as_ref()
            .map(|value| value.files.iter().map(|file| file.file.clone()).collect())
            .unwrap_or_default(),
        note: report.message.clone(),
    };
    let written = write_evidence(
        &context,
        report.verification.clone(),
        report.verification.clone(),
        benchmark.clone(),
        patch,
        Vec::new(),
        snapshot.clone(),
        snapshot,
        vec![TransformationClass::PerformanceCandidate],
    )?;
    Ok(summary_with_evidence(
        context.clone(),
        status,
        detected.profile,
        report.candidates.len(),
        0,
        RiskLevel::High,
        report.verification,
        written,
        if has_benchmark {
            report.message
        } else if context.options.require_benchmark {
            "benchmark required but no measured comparison was available; no performance claim is made".to_owned()
        } else {
            "optimization proposal completed without a performance claim".to_owned()
        },
    ))
}

async fn transform_format(
    context: RepoExecutionContext,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let engine = executor.engine(&context.repository.path)?;
    let detected = ProjectDetector::detect(&context.repository.path)?;
    let mut plans = Vec::new();
    for language in &detected.profile.languages {
        let files = workspace_files(engine.root(), *language);
        if files.is_empty() {
            continue;
        }
        plans.extend(context.tools.plans_for_language(
            *language,
            ToolOperation::FormatApply,
            &ToolContext {
                root: context.repository.path.clone(),
                files,
                check_only: !context.options.should_apply(),
            },
        ));
    }
    if plans.is_empty() {
        return Ok(RepoRunSummary {
            repository: context.repository.name,
            path: context.repository.path,
            status: RepoRunStatus::MissingTool,
            languages: detected.profile.languages.clone(),
            project_profile: Some(detected.profile),
            findings: 0,
            source_findings: 0,
            tool_gaps: Vec::new(),
            verification_failures: 0,
            configuration_failures: 0,
            finding_status: codeforge_protocol::FindingStatus::Clean,
            pending_transformations: 0,
            risk: RiskLevel::Low,
            verification: None,
            evidence: None,
            report_path: None,
            message: "no formatter adapter is available for this repository".to_owned(),
        });
    }
    let result = run_formatter_pipeline(context, detected.profile, plans, executor).await?;
    Ok(result)
}

fn formatter_failure_message(execution: &crate::tools::ToolExecution) -> String {
    let mut redactor = codeforge_protocol::redaction::CredentialRedactor::from_command(
        &execution.plan.command,
        &Default::default(),
    );
    format!(
        "{} exited {:?}: {}",
        execution.plan.adapter_id,
        execution.process.exit_code,
        redactor.text(execution.process.stderr.trim())
    )
}

async fn run_formatter_pipeline(
    context: RepoExecutionContext,
    profile: ProjectProfile,
    plans: Vec<crate::tools::ToolPlan>,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let sandbox = codeforge_core::Sandbox::create(&context.repository.path)?;
    let sandbox_root = sandbox.root().to_path_buf();
    // The sandbox copy carries no `.codeforge`, so the repository's own ceiling has
    // to be named explicitly or it silently stops applying to the run that decides
    // what gets written back (ADR-0017 decision 1).
    let repository_policy = RepositoryPolicy::load(&context.repository.path);
    let runner = ToolRunner::default()
        .with_session(
            executor.authorization.clone(),
            executor.cancellation.clone(),
        )
        .with_policy_root(sandbox_root.clone())
        .with_repository_policy(repository_policy.clone());
    let mut tool_messages = Vec::new();
    for plan in plans {
        let mut sandbox_plan = plan;
        sandbox_plan.cwd = sandbox_root.clone();
        sandbox_plan.command = replace_paths(
            &sandbox_plan.command,
            &context.repository.path,
            &sandbox_root,
        );
        let execution = runner.execute(sandbox_plan).await?;
        if !execution.process.success() {
            tool_messages.push(formatter_failure_message(&execution));
        }
    }
    if !tool_messages.is_empty() {
        return Err(FleetError::TransformationFailed {
            repository: context.repository.name,
            reason: append_messages("formatter failed", tool_messages),
        });
    }
    let changed = changed_files(&context.repository.path, &sandbox_root)?;
    let transformations = transformations_for_changed_files(
        &context.repository.path,
        &sandbox_root,
        &changed,
        TransformationClass::StyleOnly,
    )?;
    let source_manager = TransactionManager::new(&context.repository.path)?;
    let source_preview = source_manager.preview(&transformations)?;
    if source_preview.files.is_empty() {
        return Ok(RepoRunSummary {
            repository: context.repository.name,
            path: context.repository.path,
            status: RepoRunStatus::Success,
            languages: profile.languages.clone(),
            project_profile: Some(profile),
            findings: 0,
            source_findings: 0,
            tool_gaps: Vec::new(),
            verification_failures: 0,
            configuration_failures: 0,
            finding_status: codeforge_protocol::FindingStatus::Clean,
            pending_transformations: 0,
            risk: RiskLevel::Low,
            verification: None,
            evidence: None,
            report_path: None,
            message: append_messages("formatter completed without changes", tool_messages),
        });
    }
    if !context.options.allow_protected
        && let Some(path) = source_preview
            .patch
            .files
            .iter()
            .map(|file| file.file.clone())
            .find(|path| context.config.policy.protected_paths.is_protected(path))
    {
        return Ok(policy_refusal(context, profile, path, "protected path"));
    }
    if source_preview.patch.files.len() > context.config.policy.max_changed_files
        || source_preview.patch.additions + source_preview.patch.deletions
            > context.config.policy.max_changed_lines
    {
        return Ok(policy_refusal(
            context,
            profile,
            PathBuf::from("diff-budget"),
            "SPLIT_REQUIRED",
        ));
    }
    if context.options.should_apply()
        && let Some((path, reason)) = apply_safety_violation(&context, &source_preview).await?
    {
        return Ok(policy_refusal(context, profile, path, &reason));
    }

    let baseline = engine_verification(&context.repository.path, executor).await?;
    let sandbox_verification = verify_sandbox_result(
        &context.repository.name,
        &sandbox_root,
        &source_preview,
        repository_policy,
        executor,
    )
    .await?;
    let status = if verification_passes(&context.config, &sandbox_verification) {
        RepoRunStatus::Findings
    } else {
        RepoRunStatus::VerificationFailure
    };
    let diagnostics = engine_diagnostics(
        &context.repository.path,
        context.options.include_external,
        executor,
    )
    .await?;
    let snapshot = EvidenceSnapshot {
        repository: context.repository.path.clone(),
        diagnostics: diagnostics.len(),
        verification: baseline.clone(),
        files: source_preview
            .patch
            .files
            .iter()
            .map(|file| file.file.clone())
            .collect(),
        note: "formatter preview".to_owned(),
    };
    let written = write_evidence(
        &context,
        baseline.clone(),
        sandbox_verification.clone(),
        None,
        Some(source_preview.patch.clone()),
        diagnostics.clone(),
        snapshot.clone(),
        EvidenceSnapshot {
            verification: sandbox_verification.clone(),
            ..snapshot
        },
        vec![TransformationClass::StyleOnly],
    )?;
    let mut message = "formatter completed in an isolated workspace".to_owned();
    if context.options.should_apply() && verification_passes(&context.config, &sandbox_verification)
    {
        let branch = if context.options.open_pr {
            Some(PrManager::branch_name(
                &context.config.policy.branch_prefix,
                &format!("format-{}", context.task_id),
            ))
        } else {
            None
        };
        if let Some(branch) = &branch {
            PrManager
                .create_branch_authorized(
                    &context.repository.path,
                    branch,
                    context.config.policy.require_clean_tree,
                    &executor.authorization,
                )
                .await?;
        }
        executor.check(&context)?;
        source_manager.apply_with_cancellation(
            &source_preview,
            "Verified fleet formatter pass",
            sandbox_verification.clone(),
            Vec::new(),
            ApplyOptions {
                force: !context.config.policy.rollback_on_failure,
            },
            Some(executor.cancellation.clone()),
        )?;
        if let Some(branch) = branch {
            let outcome = PrManager
                .publish_authorized(
                    &context.repository.path,
                    &branch,
                    &source_preview
                        .patch
                        .files
                        .iter()
                        .map(|file| file.file.clone())
                        .collect::<Vec<_>>(),
                    &PrMode::Open {
                        title: "chore(codeforge): safe refactoring pass".to_owned(),
                        body: format!(
                            "Ergondesu fleet formatter report: {}\n\nTransformation class: STYLE_ONLY\nVerification: {:?}\n",
                            written.report_markdown.display(),
                            sandbox_verification.categories()
                        ),
                    },
                    &executor.authorization,
                )
                .await?;
            message.push_str(&format!("; PR outcome: {outcome:?}"));
        }
        message.push_str("; changes applied transactionally");
    } else if status == RepoRunStatus::Findings {
        message.push_str("; source was not modified");
    }
    Ok(RepoRunSummary {
        repository: context.repository.name,
        path: context.repository.path,
        status,
        languages: profile.languages.clone(),
        project_profile: Some(profile),
        findings: diagnostics.len(),
        source_findings: diagnostics.len(),
        tool_gaps: Vec::new(),
        verification_failures: 0,
        configuration_failures: 0,
        finding_status: codeforge_protocol::FindingStatus::Findings,
        pending_transformations: source_preview.patch.files.len(),
        risk: RiskLevel::Low,
        verification: Some(sandbox_verification),
        evidence: Some(written.bundle),
        report_path: Some(written.report_markdown),
        message: append_messages(&message, tool_messages),
    })
}

async fn transform_refactor(
    context: RepoExecutionContext,
    executor: &DefaultRepoExecutor,
) -> Result<RepoRunSummary, FleetError> {
    let detected = ProjectDetector::detect(&context.repository.path)?;
    let diagnostics = engine_diagnostics(
        &context.repository.path,
        context.options.include_external,
        executor,
    )
    .await?;
    let transformations = transformations_from_diagnostics(&diagnostics, context.options.risk);
    if transformations.is_empty() {
        return Ok(RepoRunSummary {
            repository: context.repository.name,
            path: context.repository.path,
            status: RepoRunStatus::Success,
            languages: detected.profile.languages.clone(),
            project_profile: Some(detected.profile),
            findings: diagnostics.len(),
            source_findings: diagnostics.len(),
            tool_gaps: Vec::new(),
            verification_failures: 0,
            configuration_failures: 0,
            finding_status: if diagnostics.is_empty() {
                codeforge_protocol::FindingStatus::Clean
            } else {
                codeforge_protocol::FindingStatus::Findings
            },
            pending_transformations: 0,
            risk: context.options.risk,
            verification: None,
            evidence: None,
            report_path: None,
            message: "no eligible transformations for the requested risk".to_owned(),
        });
    }
    let source_manager = TransactionManager::new(&context.repository.path)?;
    let source_preview = source_manager.preview(&transformations)?;
    if !context.options.allow_protected
        && let Some(path) = source_preview
            .patch
            .files
            .iter()
            .map(|file| file.file.clone())
            .find(|path| context.config.policy.protected_paths.is_protected(path))
    {
        return Ok(policy_refusal(
            context,
            detected.profile,
            path,
            "protected path",
        ));
    }
    if source_preview.patch.files.len() > context.config.policy.max_changed_files
        || source_preview.patch.additions + source_preview.patch.deletions
            > context.config.policy.max_changed_lines
    {
        return Ok(policy_refusal(
            context,
            detected.profile,
            PathBuf::from("diff-budget"),
            "SPLIT_REQUIRED",
        ));
    }
    if context.options.should_apply()
        && let Some((path, reason)) = apply_safety_violation(&context, &source_preview).await?
    {
        return Ok(policy_refusal(context, detected.profile, path, &reason));
    }
    let classes = transformations
        .iter()
        .map(|transformation| transformation.transformation_class)
        .collect::<Vec<_>>();
    let baseline = engine_verification(&context.repository.path, executor).await?;
    let sandbox = codeforge_core::Sandbox::create(&context.repository.path)?;
    let sandbox_manager = TransactionManager::new(sandbox.root())?;
    let sandbox_preview = sandbox_manager.preview(&transformations)?;
    sandbox_manager.apply(
        &sandbox_preview,
        "fleet refactor sandbox",
        VerificationResult::default(),
        Vec::new(),
        ApplyOptions { force: true },
    )?;
    let sandbox_verification = verify_sandbox_result(
        &context.repository.name,
        sandbox.root(),
        &source_preview,
        RepositoryPolicy::load(&context.repository.path),
        executor,
    )
    .await?;
    let status = if verification_passes(&context.config, &sandbox_verification) {
        RepoRunStatus::Findings
    } else {
        RepoRunStatus::VerificationFailure
    };
    let snapshot = EvidenceSnapshot {
        repository: context.repository.path.clone(),
        diagnostics: diagnostics.len(),
        verification: baseline.clone(),
        files: source_preview
            .patch
            .files
            .iter()
            .map(|file| file.file.clone())
            .collect(),
        note: "refactor preview".to_owned(),
    };
    let written = write_evidence(
        &context,
        baseline.clone(),
        sandbox_verification.clone(),
        None,
        Some(source_preview.patch.clone()),
        diagnostics.clone(),
        snapshot.clone(),
        EvidenceSnapshot {
            verification: sandbox_verification.clone(),
            ..snapshot
        },
        classes.clone(),
    )?;
    let mut message = "refactor transformations were previewed in isolation".to_owned();
    if context.options.should_apply() && verification_passes(&context.config, &sandbox_verification)
    {
        let branch = context.options.open_pr.then(|| {
            PrManager::branch_name(
                &context.config.policy.branch_prefix,
                &format!("refactor-{}", context.task_id),
            )
        });
        if let Some(branch) = &branch {
            PrManager
                .create_branch_authorized(
                    &context.repository.path,
                    branch,
                    context.config.policy.require_clean_tree,
                    &executor.authorization,
                )
                .await?;
        }
        executor.check(&context)?;
        source_manager.apply_with_cancellation(
            &source_preview,
            "Verified fleet refactoring pass",
            sandbox_verification.clone(),
            Vec::new(),
            ApplyOptions {
                force: !context.config.policy.rollback_on_failure,
            },
            Some(executor.cancellation.clone()),
        )?;
        if let Some(branch) = branch {
            let outcome = PrManager
                .publish_authorized(
                    &context.repository.path,
                    &branch,
                    &source_preview
                        .patch
                        .files
                        .iter()
                        .map(|file| file.file.clone())
                        .collect::<Vec<_>>(),
                    &PrMode::Open {
                        title: "refactor: verified structural cleanup".to_owned(),
                        body: format!(
                            "Ergondesu fleet refactor report: {}\n\nClasses: {}\nVerification: {:?}\n",
                            written.report_markdown.display(),
                            classes
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", "),
                            sandbox_verification.categories()
                        ),
                    },
                    &executor.authorization,
                )
                .await?;
            message.push_str(&format!("; PR outcome: {outcome:?}"));
        }
        message.push_str("; changes applied transactionally");
    } else {
        message.push_str("; source was not modified");
    }
    Ok(RepoRunSummary {
        repository: context.repository.name,
        path: context.repository.path,
        status,
        languages: detected.profile.languages.clone(),
        project_profile: Some(detected.profile),
        findings: diagnostics.len(),
        source_findings: diagnostics.len(),
        tool_gaps: Vec::new(),
        verification_failures: usize::from(status == RepoRunStatus::VerificationFailure),
        configuration_failures: 0,
        finding_status: codeforge_protocol::FindingStatus::Findings,
        pending_transformations: source_preview.patch.files.len(),
        risk: classes
            .iter()
            .map(|class| class.default_risk())
            .max()
            .unwrap_or(context.options.risk),
        verification: Some(sandbox_verification),
        evidence: Some(written.bundle),
        report_path: Some(written.report_markdown),
        message,
    })
}

#[allow(clippy::too_many_arguments)]
fn summary_with_evidence(
    context: RepoExecutionContext,
    status: RepoRunStatus,
    profile: ProjectProfile,
    findings: usize,
    pending: usize,
    risk: RiskLevel,
    verification: VerificationResult,
    written: crate::evidence::WrittenEvidence,
    message: String,
) -> RepoRunSummary {
    RepoRunSummary {
        repository: context.repository.name,
        path: context.repository.path,
        status,
        languages: profile.languages.clone(),
        project_profile: Some(profile),
        findings,
        source_findings: findings,
        tool_gaps: Vec::new(),
        verification_failures: usize::from(status == RepoRunStatus::VerificationFailure),
        configuration_failures: usize::from(status == RepoRunStatus::ConfigurationFailure),
        finding_status: if findings == 0 {
            codeforge_protocol::FindingStatus::Clean
        } else {
            codeforge_protocol::FindingStatus::Findings
        },
        pending_transformations: pending,
        risk,
        verification: Some(verification),
        evidence: Some(written.bundle),
        report_path: Some(written.report_markdown),
        message,
    }
}

fn policy_refusal(
    context: RepoExecutionContext,
    profile: ProjectProfile,
    path: PathBuf,
    reason: &str,
) -> RepoRunSummary {
    RepoRunSummary {
        repository: context.repository.name,
        path: context.repository.path,
        status: RepoRunStatus::SafetyRefusal,
        languages: profile.languages.clone(),
        project_profile: Some(profile),
        findings: 0,
        source_findings: 0,
        tool_gaps: Vec::new(),
        verification_failures: 0,
        configuration_failures: 0,
        finding_status: codeforge_protocol::FindingStatus::Clean,
        pending_transformations: 0,
        risk: RiskLevel::Low,
        verification: None,
        evidence: None,
        report_path: None,
        message: format!("{reason}: {}", path.display()),
    }
}

async fn engine_verification(
    root: &Path,
    executor: &DefaultRepoExecutor,
) -> Result<VerificationResult, FleetError> {
    Ok(executor
        .engine(root)?
        .verify_with_cancellation(false, executor.cancellation.clone())
        .await?
        .into())
}

async fn engine_diagnostics(
    root: &Path,
    include_external: bool,
    executor: &DefaultRepoExecutor,
) -> Result<Vec<codeforge_protocol::Diagnostic>, FleetError> {
    let report = executor
        .engine(root)?
        .review_with_cancellation(
            ReviewOptions {
                languages: Vec::new(),
                changed_only: false,
                include_external,
            },
            executor.cancellation.clone(),
        )
        .await?;
    if let Some(failed) = report
        .coverage
        .external_runs
        .iter()
        .find(|run| run.status != VerificationStatus::Passed)
    {
        return Err(FleetError::ToolUnavailable {
            repository: root.display().to_string(),
            reason: format!("{} {:?} {:?}", failed.tool, failed.status, failed.reason),
        });
    }
    Ok(report.diagnostics)
}

/// The sandbox already holds the formatter output, so the previewed edits must not be
/// replayed onto it; verify as-is once its bytes are proven to match the source apply.
async fn verify_sandbox_result(
    repository: &str,
    sandbox_root: &Path,
    preview: &PreparedChange,
    repository_policy: RepositoryPolicy,
    executor: &DefaultRepoExecutor,
) -> Result<VerificationResult, FleetError> {
    ensure_sandbox_matches_preview(repository, sandbox_root, preview)?;
    let result = executor
        .engine(sandbox_root)?
        .with_repository_policy(repository_policy)
        .verify_with_cancellation(true, executor.cancellation.clone())
        .await?;
    ensure_sandbox_matches_preview(repository, sandbox_root, preview)?;
    Ok(result.into())
}

fn ensure_sandbox_matches_preview(
    repository: &str,
    sandbox_root: &Path,
    preview: &PreparedChange,
) -> Result<(), FleetError> {
    for file in &preview.files {
        let refusal = |reason: String| FleetError::TransformationFailed {
            repository: repository.to_owned(),
            reason,
        };
        let target =
            codeforge_protocol::path::WorkspacePath::bind(sandbox_root, &file.relative_path)
                .map_err(|error| {
                    refusal(format!(
                        "sandbox edit target {} is unusable: {error}",
                        file.relative_path.display()
                    ))
                })?;
        let actual = std::fs::read_to_string(target.absolute()).map_err(|error| {
            refusal(format!(
                "sandbox edit target {} cannot be read: {error}",
                file.relative_path.display()
            ))
        })?;
        if actual != file.after {
            return Err(refusal(format!(
                "sandbox file {} drifted from the previewed formatter output",
                file.relative_path.display()
            )));
        }
    }
    Ok(())
}

fn verification_passes(config: &FleetConfig, result: &VerificationResult) -> bool {
    verification_status(config, result) == RepoRunStatus::Success
}

fn verification_status(config: &FleetConfig, result: &VerificationResult) -> RepoRunStatus {
    if [
        &result.syntax,
        &result.typecheck,
        &result.build,
        &result.tests,
        &result.fuzz,
        &result.differential,
        &result.equivalence,
        &result.benchmark,
    ]
    .iter()
    .any(|c| c.status == VerificationStatus::Failed)
    {
        RepoRunStatus::VerificationFailure
    } else if result.syntax.status != VerificationStatus::Passed
        || config.policy.require_tests && result.tests.status != VerificationStatus::Passed
        || config.policy.require_build && result.build.status != VerificationStatus::Passed
    {
        RepoRunStatus::MissingTool
    } else {
        RepoRunStatus::Success
    }
}

fn transformations_from_diagnostics(
    diagnostics: &[codeforge_protocol::Diagnostic],
    risk: RiskLevel,
) -> Vec<Transformation> {
    diagnostics
        .iter()
        .flat_map(|diagnostic| {
            diagnostic
                .fixes
                .iter()
                .filter(|fix| fix.safe)
                .map(move |fix| {
                    let class = diagnostic
                        .transformation_class
                        .unwrap_or_else(|| infer_class(diagnostic.category));
                    (diagnostic, fix, class)
                })
        })
        .filter(|(_, _, class)| {
            class.is_permitted_by(risk) && class.default_risk() != RiskLevel::VeryHigh
        })
        .map(|(diagnostic, fix, class)| {
            Transformation::new(
                diagnostic.engine.clone(),
                diagnostic.language,
                fix.title.clone(),
                diagnostic.message.clone(),
                vec![FileEdit {
                    file: diagnostic.file.clone(),
                    edits: fix.edits.clone(),
                }],
            )
            .with_class(class)
        })
        .collect()
}

fn infer_class(category: codeforge_protocol::DiagnosticCategory) -> TransformationClass {
    match category {
        codeforge_protocol::DiagnosticCategory::Style => TransformationClass::StyleOnly,
        codeforge_protocol::DiagnosticCategory::DeadCode => TransformationClass::DeadCode,
        codeforge_protocol::DiagnosticCategory::Complexity => {
            TransformationClass::ComplexityReduction
        }
        codeforge_protocol::DiagnosticCategory::Performance => {
            TransformationClass::PerformanceCandidate
        }
        codeforge_protocol::DiagnosticCategory::ApiMisuse => TransformationClass::ApiRefactor,
        _ => TransformationClass::SafeAstFix,
    }
}

fn changed_files(source_root: &Path, sandbox_root: &Path) -> Result<Vec<PathBuf>, FleetError> {
    let mut changed = Vec::new();
    for entry in walkdir::WalkDir::new(sandbox_root)
        .follow_links(false)
        .into_iter()
    {
        let entry = entry.map_err(|error| FleetError::Io(std::io::Error::other(error)))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(sandbox_root)
            .unwrap_or(entry.path());
        let source = source_root.join(relative);
        if !source.is_file() {
            continue;
        }
        let sandbox_content = std::fs::read(entry.path())?;
        let source_content = std::fs::read(&source)?;
        let source_text = String::from_utf8_lossy(&source_content);
        if sandbox_content != source_content && !is_generated(relative, &source_text) {
            changed.push(relative.to_path_buf());
        }
    }
    Ok(changed)
}

async fn apply_safety_violation(
    context: &RepoExecutionContext,
    preview: &PreparedChange,
) -> Result<Option<(PathBuf, String)>, FleetError> {
    if context.config.policy.require_clean_tree {
        let repository = GitRepository::discover(&context.repository.path)?;
        if !repository.is_clean().await? {
            return Ok(Some((
                PathBuf::from("working-tree"),
                "clean working tree is required before apply; --allow-dirty is review/report only"
                    .to_owned(),
            )));
        }
    }
    for file in &preview.patch.files {
        if !context.options.allow_protected
            && context
                .config
                .policy
                .protected_paths
                .is_protected(&file.file)
        {
            return Ok(Some((
                file.file.clone(),
                "protected path requires --allow-protected".to_owned(),
            )));
        }
        let path = context.repository.path.join(&file.file);
        let content = std::fs::read_to_string(path)?;
        if is_generated(&file.file, &content) {
            return Ok(Some((
                file.file.clone(),
                "generated code is excluded by default".to_owned(),
            )));
        }
    }
    Ok(None)
}

fn transformations_for_changed_files(
    source_root: &Path,
    sandbox_root: &Path,
    files: &[PathBuf],
    class: TransformationClass,
) -> Result<Vec<Transformation>, FleetError> {
    let mut transformations = Vec::new();
    for relative in files {
        let source = source_root.join(relative);
        let after = sandbox_root.join(relative);
        let before_text = std::fs::read_to_string(&source)?;
        let after_text = std::fs::read_to_string(&after)?;
        let language = relative
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(Language::from_extension)
            .unwrap_or(Language::Markdown);
        let end_line = before_text.lines().count().max(1);
        transformations.push(
            Transformation::new(
                "fleet-format",
                language,
                "Formatter output",
                "Apply verified formatter output from an isolated workspace",
                vec![FileEdit {
                    file: relative.clone(),
                    edits: vec![TextEdit {
                        range: SourceRange::new(0, before_text.len(), 1, 1, end_line, 1)?,
                        replacement: after_text,
                        description: Some("formatter output".to_owned()),
                    }],
                }],
            )
            .with_class(class),
        );
    }
    Ok(transformations)
}

fn workspace_files(root: &Path, language: Language) -> Vec<PathBuf> {
    CodeForgeEngine::open(root).map_or_else(
        |_| Vec::new(),
        |engine| {
            if !engine.summary().languages.contains_key(&language) {
                return Vec::new();
            }
            walkdir::WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_file())
                .filter(|entry| {
                    entry
                        .path()
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .and_then(Language::from_extension)
                        == Some(language)
                })
                .map(|entry| {
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(entry.path())
                        .to_path_buf()
                })
                .collect()
        },
    )
}

/// Rewrites arguments naming a file in the repository under test so the tool
/// reaches the sandbox copy instead.
///
/// The containment test and the stripped tail come from one predicate, which the
/// previous `Path::starts_with` + `strip_prefix(..).unwrap_or(path)` pair did not
/// guarantee: its byte-exact comparison left a differently-cased Windows spelling
/// aimed at the live tree, and an argument carrying `..` was rewritten onto a
/// sandbox path that resolved straight back out of the sandbox.
fn replace_paths(command: &[String], source_root: &Path, sandbox_root: &Path) -> Vec<String> {
    command
        .iter()
        .map(|argument| {
            let path = Path::new(argument);
            let relative = if path.is_absolute() {
                codeforge_protocol::path::relative_within(source_root, path)
            } else {
                None
            };
            match relative {
                Some(relative) => sandbox_root
                    .join(relative.to_pathbuf())
                    .to_string_lossy()
                    .into_owned(),
                None => argument.clone(),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn write_evidence(
    context: &RepoExecutionContext,
    baseline: VerificationResult,
    after: VerificationResult,
    benchmark: Option<codeforge_protocol::BenchmarkResult>,
    patch: Option<Patch>,
    diagnostics: Vec<codeforge_protocol::Diagnostic>,
    before_snapshot: EvidenceSnapshot,
    after_snapshot: EvidenceSnapshot,
    classes: Vec<TransformationClass>,
) -> Result<crate::evidence::WrittenEvidence, FleetError> {
    EvidenceWriter::new(context.report_dir.clone()).write(EvidenceInput {
        id: format!("{}-{}", context.run_id, context.repository.name),
        repository: context.repository.path.clone(),
        commit: codeforge_git::head_sync(&context.repository.path),
        branch: codeforge_git::branch_sync(&context.repository.path),
        risk: classes
            .iter()
            .map(|class| class.default_risk())
            .max()
            .unwrap_or(RiskLevel::Low),
        transformation_classes: classes,
        baseline,
        after,
        benchmark,
        patch,
        diagnostics,
        before_snapshot,
        after_snapshot,
        toolchain: context.toolchain.clone(),
    })
}

fn append_messages(base: &str, messages: Vec<String>) -> String {
    if messages.is_empty() {
        base.to_owned()
    } else {
        format!("{base}; tools: {}", messages.join(" | "))
    }
}

fn write_run_summary(
    root: &Path,
    summary: &codeforge_protocol::FleetRunSummary,
) -> Result<(), FleetError> {
    std::fs::create_dir_all(root)?;
    let json_path = root.join("run.json");
    let markdown_path = root.join("summary.md");
    crate::evidence::atomic_write(
        &json_path,
        &serde_json::to_vec_pretty(&codeforge_protocol::redaction::display_value(summary)?)?,
    )?;
    let mut markdown = format!(
        "# CodeForge Fleet Run\n\nFleet: {}\n\nRun: {}\n\nStatus: {:?}\n\n",
        summary.fleet_name, summary.run_id, summary.status
    );
    for repository in &summary.repositories {
        markdown.push_str(&format!(
            "## {}\n\nStatus: {:?}\n\nLanguages: {}\n\nFindings: {}\n\nPending transformations: {}\n\nRisk: {:?}\n\n{}\n\n",
            repository.repository,
            repository.status,
            repository
                .languages
                .iter()
                .map(|language| language.display_name())
                .collect::<Vec<_>>()
                .join(", "),
            repository.findings,
            repository.pending_transformations,
            repository.risk,
            repository.message,
        ));
    }
    crate::evidence::atomic_write(
        &markdown_path,
        codeforge_protocol::redaction::display_text(&markdown).as_bytes(),
    )?;
    Ok(())
}

fn error_summary(error: FleetError) -> RepoRunSummary {
    let message = error.to_string();
    RepoRunSummary {
        repository: "unknown".to_owned(),
        path: PathBuf::from("."),
        status: RepoRunStatus::TransformationFailure,
        languages: Vec::new(),
        project_profile: None,
        findings: 0,
        source_findings: 0,
        tool_gaps: Vec::new(),
        verification_failures: 0,
        configuration_failures: 0,
        finding_status: codeforge_protocol::FindingStatus::Clean,
        pending_transformations: 0,
        risk: RiskLevel::High,
        verification: None,
        evidence: None,
        report_path: None,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeforge_protocol::{FleetRunStatus, RepoRunStatus};

    #[test]
    fn redaction_formatter_failure_message_projects_stderr_only() {
        let execution = crate::tools::ToolExecution {
            plan: crate::tools::ToolPlan {
                adapter_id: "fmt".to_owned(),
                language: codeforge_protocol::Language::Rust,
                operation: crate::tools::ToolOperation::FormatApply,
                command: vec!["fmt".into(), "--token".into(), "q7z-argv".into()],
                cwd: PathBuf::from("."),
                timeout: std::time::Duration::from_secs(1),
                description: String::new(),
            },
            process: codeforge_verification::ProcessResult {
                exit_code: Some(2),
                stdout: String::new(),
                stderr: "src/a.rs: password=\"q7z-file\" near q7z-argv\n".to_owned(),
                elapsed: std::time::Duration::ZERO,
                timed_out: false,
                output_truncated: false,
            },
            diagnostics: Vec::new(),
        };
        let message = formatter_failure_message(&execution);
        assert!(!message.contains("q7z"), "{message}");
        assert!(message.starts_with("fmt exited Some(2): src/a.rs: "));
        assert_eq!(execution.plan.command[2], "q7z-argv");
        assert!(execution.process.stderr.contains("q7z-file"));
    }
    #[test]
    fn replace_paths_only_rewrites_arguments_inside_the_repository() {
        // Windows reports a bare `/repo` as drive-relative rather than absolute, so
        // the fixture is spelled the way each platform writes an absolute path.
        let absolute = |parts: &[&str]| -> String {
            let root = if cfg!(windows) {
                PathBuf::from(r"C:\")
            } else {
                PathBuf::from("/")
            };
            parts
                .iter()
                .fold(root, |mut path, part| {
                    path.push(part);
                    path
                })
                .to_string_lossy()
                .into_owned()
        };
        let source = PathBuf::from(absolute(&["repo"]));
        let sandbox = PathBuf::from(absolute(&["sandbox"]));
        let rewrite = |args: &[String]| replace_paths(args, &source, &sandbox);
        let plain =
            |args: &[&str]| -> Vec<String> { args.iter().map(|arg| (*arg).to_owned()).collect() };
        assert_eq!(
            rewrite(&plain(&["--stdin", "src/main.rs"])),
            ["--stdin", "src/main.rs"]
        );
        assert_eq!(
            rewrite(&plain(&[&absolute(&["repo", "src", "main.rs"])])),
            [sandbox
                .join("src")
                .join("main.rs")
                .to_string_lossy()
                .into_owned()]
        );
        assert_eq!(
            rewrite(&plain(&[&absolute(&["repo"]), &absolute(&["repo"])])),
            [absolute(&["repo"]).as_str(), absolute(&["repo"]).as_str()]
        );
        // A sibling that merely shares the leading characters is not inside.
        assert_eq!(
            rewrite(&plain(&[&absolute(&["repo-evil", "x"])])),
            [absolute(&["repo-evil", "x"]).as_str()]
        );
        // `..` is left untouched rather than rewritten onto an escaping path.
        let sep = std::path::MAIN_SEPARATOR;
        let escaped = format!("{}{}..{}outside", absolute(&["repo"]), sep, sep);
        assert_eq!(rewrite(&plain(&[&escaped])), [escaped.as_str()]);
    }

    #[cfg(windows)]
    #[test]
    fn replace_paths_matches_a_differently_cased_windows_spelling() {
        let rewritten = replace_paths(
            &[r"e:\github\repo\src\main.rs".to_owned()],
            Path::new(r"E:\GitHub\repo"),
            Path::new(r"E:\tmp\sandbox"),
        );
        assert_eq!(
            rewritten,
            [Path::new(r"E:\tmp\sandbox")
                .join(r"src\main.rs")
                .to_string_lossy()
                .into_owned()]
        );
    }

    #[test]
    fn application_gate_requires_positive_evidence() {
        let config = FleetConfig::default();
        let mut result = VerificationResult::default();
        assert!(!verification_passes(&config, &result));
        result.syntax.status = VerificationStatus::Passed;
        result.build.status = VerificationStatus::Passed;
        result.tests.status = VerificationStatus::Passed;
        assert!(verification_passes(&config, &result));
        for status in [
            VerificationStatus::NotRun,
            VerificationStatus::Skipped,
            VerificationStatus::Unavailable,
            VerificationStatus::Failed,
        ] {
            result.tests.status = status;
            assert!(!verification_passes(&config, &result), "{status:?}");
            result.tests.status = VerificationStatus::Passed;
            result.build.status = status;
            assert!(!verification_passes(&config, &result), "{status:?}");
            result.build.status = VerificationStatus::Passed;
        }
        let mut relaxed = config;
        relaxed.policy.require_tests = false;
        result.tests.status = VerificationStatus::Skipped;
        assert!(verification_passes(&relaxed, &result));
        result.tests.status = VerificationStatus::Failed;
        assert!(!verification_passes(&relaxed, &result));
    }

    #[test]
    fn sandbox_verification_refuses_a_replayed_formatter_edit() {
        let repo = tempfile::tempdir().expect("repo");
        let sandbox = tempfile::tempdir().expect("sandbox");
        // The formatter grows the file, which is what makes a replay silently in-range.
        let original = "pub fn messy(a:i32,b:i32)->i32{a+b}\n";
        let formatted = "pub fn messy(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
        let relative = PathBuf::from("src").join("lib.rs");
        std::fs::create_dir_all(repo.path().join("src")).expect("repo src");
        std::fs::create_dir_all(sandbox.path().join("src")).expect("sandbox src");
        std::fs::write(repo.path().join(&relative), original).expect("write repo");
        std::fs::write(sandbox.path().join(&relative), formatted).expect("write sandbox");

        let transformations = transformations_for_changed_files(
            repo.path(),
            sandbox.path(),
            std::slice::from_ref(&relative),
            TransformationClass::StyleOnly,
        )
        .expect("formatter transformations");
        let preview = TransactionManager::new(repo.path())
            .expect("repo manager")
            .preview(&transformations)
            .expect("repo preview");
        assert_eq!(preview.files[0].after, formatted);
        ensure_sandbox_matches_preview("fixture", sandbox.path(), &preview)
            .expect("a sandbox holding the formatter output is the post-apply state");

        let replay = TransactionManager::new(sandbox.path())
            .expect("sandbox manager")
            .preview(&transformations)
            .expect("replaying a whole-file edit onto the sandbox stays in range");
        assert_ne!(
            replay.files[0].after, formatted,
            "the replay must visibly corrupt the sandbox"
        );
        std::fs::write(sandbox.path().join(&relative), &replay.files[0].after)
            .expect("write replay");
        let refusal = ensure_sandbox_matches_preview("fixture", sandbox.path(), &preview)
            .expect_err("a replayed sandbox must not be verified as the applied state");
        assert!(
            matches!(&refusal, FleetError::TransformationFailed { repository, .. } if repository == "fixture"),
            "{refusal}"
        );
        assert!(refusal.to_string().contains("drifted"), "{refusal}");

        std::fs::remove_file(sandbox.path().join(&relative)).expect("remove sandbox file");
        let refusal = ensure_sandbox_matches_preview("fixture", sandbox.path(), &preview)
            .expect_err("a sandbox target that no longer resolves must be refused");
        assert!(refusal.to_string().contains("unusable"), "{refusal}");
    }

    #[tokio::test]
    async fn three_repo_fixture_returns_partial_success() {
        let temp = tempfile::tempdir().expect("tempdir");
        for name in ["success", "verification-failure", "missing-tool"] {
            std::fs::create_dir_all(temp.path().join(name)).expect("repo");
        }
        let config_path = temp.path().join("fleet.toml");
        std::fs::write(
            &config_path,
            r#"
[fleet]
name = "fixture"
workspace_root = "."
repositories = ["success", "verification-failure", "missing-tool"]
"#,
        )
        .expect("config");
        let config = FleetConfig::load(&config_path).expect("fleet config");
        let executor = Arc::new(FixtureExecutor);
        let runner = FleetRunner::new(config).with_authorization(Authorization::for_workspace(
            codeforge_protocol::policy::GrantSource::HostSession,
            temp.path(),
            [PermissionLevel::Write, PermissionLevel::Execute],
            ["fixture"],
        ));
        let summary = runner
            .run_with_executor(FleetRunOptions::new(FleetCommand::Verify), executor)
            .await
            .expect("fleet run");
        assert_eq!(summary.status, FleetRunStatus::PartialSuccess);
        assert!(
            summary
                .repositories
                .iter()
                .any(|repo| repo.status == RepoRunStatus::Success)
        );
        assert!(
            summary
                .repositories
                .iter()
                .any(|repo| repo.status == RepoRunStatus::VerificationFailure)
        );
        assert!(
            summary
                .repositories
                .iter()
                .any(|repo| repo.status == RepoRunStatus::MissingTool)
        );
    }

    #[derive(Debug)]
    struct FixtureExecutor;

    #[async_trait]
    impl RepoOperationExecutor for FixtureExecutor {
        async fn execute(
            &self,
            context: RepoExecutionContext,
        ) -> Result<RepoRunSummary, FleetError> {
            let status = match context.repository.name.as_str() {
                "success" => RepoRunStatus::Success,
                "verification-failure" => RepoRunStatus::VerificationFailure,
                _ => RepoRunStatus::MissingTool,
            };
            Ok(RepoRunSummary {
                repository: context.repository.name,
                path: context.repository.path,
                status,
                languages: vec![Language::Rust],
                project_profile: None,
                findings: 0,
                source_findings: 0,
                tool_gaps: Vec::new(),
                verification_failures: usize::from(status == RepoRunStatus::VerificationFailure),
                configuration_failures: 0,
                finding_status: codeforge_protocol::FindingStatus::Clean,
                pending_transformations: 0,
                risk: RiskLevel::Low,
                verification: None,
                evidence: None,
                report_path: None,
                message: "fixture".to_owned(),
            })
        }
    }
}
