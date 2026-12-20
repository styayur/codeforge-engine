//! Shared orchestration used by both the CLI and Tauri desktop application.

mod ai;
pub use ai::{
    AiError, AiExplanation, AiPolicy, AiProvider, AiTransformProposal, DisabledAiProvider,
};
mod config;
pub mod context;
pub mod dependencies;
pub mod external;
pub mod policy;
mod sandbox;
pub mod semantic;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::Instant;

use codeforge_benchmark::BenchmarkRunner;
use codeforge_diagnostics::{DiagnosticsAggregator, normalize_severity};
use codeforge_engines::{EngineRegistry, EngineRequest, find_executable};
use codeforge_git::GitRepository;
use codeforge_protocol::policy::RepositoryPolicy;
use codeforge_protocol::{
    BenchmarkResult, Confidence, Diagnostic, DiagnosticCategory, EngineStatus, FileEdit, Language,
    Patch, SourceContext, SourceRange, TextEdit, TimingSummary, Transformation, VerificationCheck,
    VerificationResult, VerificationStatus, WorkspaceSummary,
};
use codeforge_transform::{ApplyOptions, PreparedChange, TransactionManager, TransformError};
use codeforge_verification::{
    Authorization, PermissionLevel, ScopedCommandSpec, ScopedVerificationPlan, VerificationError,
    VerificationPipeline,
};
use codeforge_workspace::{WorkspaceError, WorkspaceManager};
use serde::{Deserialize, Serialize};

pub use config::{CodeForgeConfig, CommandConfig};
pub use sandbox::{Sandbox, SandboxError};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Transform(#[from] TransformError),
    #[error(transparent)]
    Verification(#[from] VerificationError),
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxError),
    #[error("diagnostic not found: {0}")]
    DiagnosticNotFound(String),
    #[error("fix index {index} not found for diagnostic {diagnostic_id}")]
    FixNotFound { diagnostic_id: String, index: usize },
    #[error("Git operation failed: {0}")]
    Git(#[from] codeforge_git::GitError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("benchmark failed: {0}")]
    Benchmark(#[from] codeforge_benchmark::BenchmarkError),
    #[error("invalid project metadata: {0}")]
    InvalidProject(String),
}

#[derive(Debug, Clone, Default)]
pub struct ReviewOptions {
    pub languages: Vec<Language>,
    pub changed_only: bool,
    pub include_external: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewReport {
    pub diagnostics: Vec<Diagnostic>,
    pub files_analyzed: usize,
    pub languages: Vec<Language>,
    pub engines_used: Vec<String>,
    pub duration_ms: u128,
    #[serde(default)]
    pub coverage: ReviewCoverage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSelection {
    #[default]
    AllIndexedFiles,
    ChangedFiles,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewCoverage {
    pub selection: ReviewSelection,
    pub requested_languages: Vec<Language>,
    pub discovered_files: usize,
    pub selected_files: usize,
    pub submitted_files: usize,
    pub languages: Vec<LanguageCoverage>,
    pub engines: Vec<EngineStatus>,
    pub external_analysis_requested: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageCoverage {
    pub language: Language,
    pub discovered_files: usize,
    pub discovered_bytes: u64,
    pub selected_files: usize,
    pub submitted_files: usize,
}

#[derive(Debug, Clone)]
pub struct FixPreview {
    pub diagnostic: Diagnostic,
    pub preview: PreparedChange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSnapshot {
    pub metric: String,
    pub command: Vec<String>,
    pub summary: TimingSummary,
    #[serde(default = "default_benchmark_warmup")]
    pub warmup: usize,
    #[serde(default)]
    pub samples: usize,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

const fn default_benchmark_warmup() -> usize {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizationCandidate {
    pub diagnostic_id: String,
    pub rule_id: String,
    pub title: String,
    pub file: PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizationReport {
    pub candidates: Vec<OptimizationCandidate>,
    pub applied: bool,
    pub patch: Option<Patch>,
    pub verification: VerificationResult,
    pub benchmark: Option<BenchmarkResult>,
    pub message: String,
}

pub struct CodeForgeEngine {
    root: PathBuf,
    workspace: WorkspaceManager,
    registry: EngineRegistry,
    config: CodeForgeConfig,
    authorization: Authorization,
    /// Snapshot of `<root>/.codeforge/policy.toml`, taken with `config` and the
    /// workspace. Sandboxed verification inherits it because the copy of the tree
    /// carries no `.codeforge` directory (ADR-0017 decision 1, 4).
    repository_policy: RepositoryPolicy,
    diagnostics: RwLock<Vec<Diagnostic>>,
    analysis_cache: RwLock<HashMap<PathBuf, CachedFileAnalysis>>,
}

#[derive(Debug, Clone)]
struct CachedFileAnalysis {
    content_hash: String,
    diagnostics: Vec<Diagnostic>,
}

impl CodeForgeEngine {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, CoreError> {
        let root = root.as_ref();
        let workspace = WorkspaceManager::open(root)?;
        let root = workspace.root().to_path_buf();
        let config = CodeForgeConfig::load(&root)?;
        let repository_policy = RepositoryPolicy::load(&root);
        let mut registry = EngineRegistry::with_builtin_adapters();
        registry.extend(EngineRegistry::with_external_tools(&root));
        Ok(Self {
            root,
            workspace,
            registry,
            config,
            authorization: Authorization::ambient(),
            repository_policy,
            diagnostics: RwLock::new(Vec::new()),
            analysis_cache: RwLock::new(HashMap::new()),
        })
    }

    /// Replace the trusted grant set this engine resolves execution against.
    ///
    /// Only the embedding host calls this: a surface that already resolved an
    /// `Authorization` (an injected session grant, a trusted configuration file
    /// parsed once) hands it down so the spawn-time check and the tool-surface
    /// check agree. Repository content never reaches this setter.
    #[must_use]
    pub fn with_authorization(mut self, authorization: Authorization) -> Self {
        self.authorization = authorization;
        self
    }

    /// Replace the repository restriction this engine's commands are narrowed by.
    ///
    /// `open` reads the policy of the tree it opens, which is the right answer
    /// whenever the tree is where the processes run. An embedding host that copies
    /// a workspace into a sandbox and verifies the copy names the *source*
    /// workspace's policy here, so the repository's ceiling keeps holding over the
    /// run that decides what gets applied back (ADR-0017 decision 4). Like
    /// [`Self::with_authorization`], only the embedding host calls this, and the
    /// value it passes can only refuse.
    #[must_use]
    pub fn with_repository_policy(mut self, policy: RepositoryPolicy) -> Self {
        self.repository_policy = policy;
        self
    }

    /// The repository restriction currently in force for this engine.
    pub fn repository_policy(&self) -> &RepositoryPolicy {
        &self.repository_policy
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn summary(&self) -> WorkspaceSummary {
        let mut summary = self.workspace.summary();
        if summary.git_repository {
            summary.git_branch = codeforge_git::branch_sync(&self.root);
        }
        summary
    }

    pub fn engine_statuses(&self) -> Vec<EngineStatus> {
        self.registry.statuses()
    }

    pub async fn review(&self, options: ReviewOptions) -> Result<ReviewReport, CoreError> {
        self.review_with_policy(options, false, None).await
    }

    pub async fn review_including_non_production(
        &self,
        options: ReviewOptions,
    ) -> Result<ReviewReport, CoreError> {
        self.review_with_policy(options, true, None).await
    }

    /// Cancellable review. The token reaches only the external analyzers
    /// (`run_external_review`); the in-process `registry.analyze` loop has no
    /// spawn and is not interrupted mid-analysis (ADR-0028 decision 3).
    pub async fn review_with_cancellation(
        &self,
        options: ReviewOptions,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<ReviewReport, CoreError> {
        self.review_with_policy(options, false, Some(cancellation))
            .await
    }

    pub async fn review_including_non_production_with_cancellation(
        &self,
        options: ReviewOptions,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<ReviewReport, CoreError> {
        self.review_with_policy(options, true, Some(cancellation))
            .await
    }

    async fn review_with_policy(
        &self,
        options: ReviewOptions,
        include_non_production: bool,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<ReviewReport, CoreError> {
        let started = Instant::now();
        let selected_languages = if options.languages.is_empty() {
            self.workspace
                .language_stats()
                .keys()
                .copied()
                .collect::<Vec<_>>()
        } else {
            options.languages.clone()
        };
        let files = self
            .selected_files(&selected_languages, options.changed_only)
            .await?;
        let (fresh_files, mut reused_diagnostics, content_hashes) =
            self.partition_cached_files(&files);
        let request = EngineRequest::new(&self.root, fresh_files);
        let mut output = self.registry.analyze(&request).await;
        if options.include_external {
            let external = self
                .run_external_review(&files, &selected_languages, cancellation)
                .await?;
            output.extend(external);
        }
        output.diagnostics.append(&mut reused_diagnostics);

        let mut diagnostics = DiagnosticsAggregator::new()
            .tap(|aggregator| aggregator.extend(output.diagnostics))
            .aggregate();
        if !include_non_production {
            diagnostics.retain(|diagnostic| {
                !matches!(
                    diagnostic.source_context,
                    SourceContext::Fixture | SourceContext::Generated | SourceContext::Vendor
                )
            });
        }
        self.update_analysis_cache(&files, &content_hashes, &diagnostics);
        let engines_used = diagnostics
            .iter()
            .flat_map(|diagnostic| {
                diagnostic
                    .engine
                    .split(',')
                    .map(str::trim)
                    .map(str::to_owned)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if let Ok(mut cache) = self.diagnostics.write() {
            *cache = diagnostics.clone();
        }
        let language_stats = self.workspace.language_stats();
        let language_coverage = selected_languages
            .iter()
            .map(|language| {
                let stats = language_stats.get(language).cloned().unwrap_or_default();
                let selected = files
                    .iter()
                    .filter(|file| {
                        file.extension()
                            .and_then(|extension| extension.to_str())
                            .and_then(Language::from_extension)
                            == Some(*language)
                    })
                    .count();
                LanguageCoverage {
                    language: *language,
                    discovered_files: stats.files,
                    discovered_bytes: stats.bytes,
                    selected_files: selected,
                    submitted_files: selected,
                }
            })
            .collect::<Vec<_>>();
        let discovered_files = language_stats.values().map(|stats| stats.files).sum();
        let engines = self
            .registry
            .statuses()
            .into_iter()
            .filter(|status| {
                status
                    .metadata
                    .languages
                    .iter()
                    .any(|language| selected_languages.contains(language))
            })
            .collect();
        let mut notes = vec![
            "Only indexed supported source, config and document types are counted; unsupported files and ignore-rule exclusions are not analyzed.".to_owned(),
            "Submitted-file counts are not line or branch coverage.".to_owned(),
            "Engine status describes availability; each diagnostic producer identifies the tool or heuristic that reported a finding.".to_owned(),
            "Absence of a diagnostic is not evidence that the repository has no defects.".to_owned(),
        ];
        if options.changed_only {
            notes.push("Changed-file mode limits selection to files reported by Git.".to_owned());
        }
        if options.include_external {
            notes.push("External analyzers were requested when available; inspect engine status and diagnostic producers for actual execution.".to_owned());
        } else {
            notes.push("External analyzers were not requested for this review.".to_owned());
        }
        let coverage = ReviewCoverage {
            selection: if options.changed_only {
                ReviewSelection::ChangedFiles
            } else {
                ReviewSelection::AllIndexedFiles
            },
            requested_languages: options.languages.clone(),
            discovered_files,
            selected_files: files.len(),
            submitted_files: files.len(),
            languages: language_coverage,
            engines,
            external_analysis_requested: options.include_external,
            notes,
        };
        Ok(ReviewReport {
            diagnostics,
            files_analyzed: files.len(),
            languages: selected_languages,
            engines_used,
            duration_ms: started.elapsed().as_millis(),
            coverage,
        })
    }

    pub fn preview_fix(
        &self,
        diagnostic_id: &str,
        fix_index: usize,
    ) -> Result<FixPreview, CoreError> {
        let diagnostic = self
            .diagnostics
            .read()
            .ok()
            .and_then(|diagnostics| {
                diagnostics
                    .iter()
                    .find(|candidate| candidate.id == diagnostic_id)
                    .cloned()
            })
            .ok_or_else(|| CoreError::DiagnosticNotFound(diagnostic_id.to_owned()))?;
        let fix =
            diagnostic
                .fixes
                .get(fix_index)
                .cloned()
                .ok_or_else(|| CoreError::FixNotFound {
                    diagnostic_id: diagnostic_id.to_owned(),
                    index: fix_index,
                })?;
        let transformation = Transformation::new(
            diagnostic.engine.clone(),
            diagnostic.language,
            fix.title.clone(),
            diagnostic.message.clone(),
            vec![FileEdit {
                file: diagnostic.file.clone(),
                edits: fix.edits,
            }],
        );
        let preview = TransactionManager::new(&self.root)?.preview(&[transformation])?;
        Ok(FixPreview {
            diagnostic,
            preview,
        })
    }

    pub fn apply_preview(
        &self,
        preview: &PreparedChange,
        title: impl Into<String>,
        force: bool,
    ) -> Result<codeforge_protocol::TransactionRecord, CoreError> {
        self.apply_preview_inner(preview, title, force, None)
    }

    pub fn apply_preview_with_cancellation(
        &self,
        preview: &PreparedChange,
        title: impl Into<String>,
        force: bool,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<codeforge_protocol::TransactionRecord, CoreError> {
        self.apply_preview_inner(preview, title, force, Some(cancellation))
    }

    fn apply_preview_inner(
        &self,
        preview: &PreparedChange,
        title: impl Into<String>,
        force: bool,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<codeforge_protocol::TransactionRecord, CoreError> {
        self.require_write()?;
        let verification = verify_prepared_syntax(preview)?;
        Ok(TransactionManager::new(&self.root)?
            .apply_with_cancellation(
                preview,
                title,
                verification,
                Vec::new(),
                ApplyOptions { force },
                cancellation,
            )?
            .into())
    }

    fn require_write(&self) -> Result<(), CoreError> {
        policy::PolicyEngine::with_authorization(self.authorization.clone())
            .require(&self.root, PermissionLevel::Write, None)
            .map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, error.to_string())
            })?;
        Ok(())
    }

    pub fn recover_transaction(&self, id: &str) -> Result<(), CoreError> {
        self.require_write()?;
        TransactionManager::new(&self.root)?.recover(id)?;
        Ok(())
    }

    pub fn undo(&self, transaction_id: &str) -> Result<(), CoreError> {
        self.require_write()?;
        TransactionManager::new(&self.root)?.undo(transaction_id)?;
        Ok(())
    }

    pub fn history(&self) -> Result<Vec<codeforge_protocol::TransactionRecord>, CoreError> {
        Ok(TransactionManager::new(&self.root)?.history()?)
    }

    pub async fn verify(&self, full: bool) -> Result<VerificationResult, CoreError> {
        self.verify_root(&self.root, full).await
    }

    pub async fn verify_with_cancellation(
        &self,
        full: bool,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<codeforge_protocol::DetailedVerificationResult, CoreError> {
        self.verify_root_with_cancellation(&self.root, full, cancellation)
            .await
    }

    pub async fn benchmark(&self, samples: usize) -> Result<BenchmarkSnapshot, CoreError> {
        self.benchmark_with_cancellation(samples, codeforge_protocol::CancellationToken::new())
            .await
    }

    /// Cancellable benchmark. The token is attached to the benchmark command
    /// spec, so `run_scoped_command` stops it before spawn (and kills it in flight)
    /// instead of leaving Ctrl-C as an OS kill (ADR-0028 decision 1).
    pub async fn benchmark_with_cancellation(
        &self,
        samples: usize,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<BenchmarkSnapshot, CoreError> {
        let samples = samples.max(1);
        let command = self
            .benchmark_command(&self.root)
            .ok_or_else(|| {
                CoreError::InvalidProject(
                    "no benchmark command is configured or detectable".to_owned(),
                )
            })?
            .with_cancellation(cancellation);
        let runner = BenchmarkRunner::new(1, samples)?;
        let summary = runner.measure_scoped(command.clone()).await?;
        Ok(BenchmarkSnapshot {
            metric: command.label.clone(),
            command: command.command_line(),
            summary,
            warmup: 1,
            samples,
            environment: codeforge_benchmark::environment_at_authorized(
                self.root(),
                &self.authorization,
            )
            .await,
        })
    }

    pub async fn optimize(&self) -> Result<OptimizationReport, CoreError> {
        self.optimize_with_cancellation(codeforge_protocol::CancellationToken::new())
            .await
    }

    /// Cancellable optimize. The token reaches the external review analyzers,
    /// the sandbox verification and the before/after benchmark spawns — the
    /// long async points. The synchronous sandbox `apply` and the bounded
    /// `environment_at` probes are deliberately not given a token (ADR-0028
    /// decision 4).
    pub async fn optimize_with_cancellation(
        &self,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<OptimizationReport, CoreError> {
        let review = self
            .review_with_policy(
                ReviewOptions {
                    include_external: true,
                    ..ReviewOptions::default()
                },
                false,
                Some(cancellation.clone()),
            )
            .await?;
        let performance = review
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.category == DiagnosticCategory::Performance
                    && diagnostic.fixes.iter().any(|fix| fix.safe)
            })
            .cloned()
            .collect::<Vec<_>>();
        if performance.is_empty() {
            return Ok(OptimizationReport {
                candidates: Vec::new(),
                applied: false,
                patch: None,
                verification: VerificationResult::default(),
                benchmark: None,
                message:
                    "No safe performance transformation was found. No performance claim is made."
                        .to_owned(),
            });
        }

        let candidates = performance
            .iter()
            .map(|diagnostic| OptimizationCandidate {
                diagnostic_id: diagnostic.id.clone(),
                rule_id: diagnostic.rule_id.clone(),
                title: diagnostic.message.clone(),
                file: diagnostic.file.clone(),
                line: diagnostic.range.start_line,
            })
            .collect::<Vec<_>>();
        let transformations = performance
            .into_iter()
            .flat_map(|diagnostic| {
                diagnostic
                    .fixes
                    .into_iter()
                    .filter(|fix| fix.safe)
                    .map(move |fix| {
                        Transformation::new(
                            diagnostic.engine.clone(),
                            diagnostic.language,
                            fix.title,
                            diagnostic.message.clone(),
                            vec![FileEdit {
                                file: diagnostic.file.clone(),
                                edits: fix.edits,
                            }],
                        )
                    })
            })
            .collect::<Vec<_>>();

        let sandbox = sandbox::Sandbox::create(&self.root)?;
        let manager = TransactionManager::new(sandbox.root())?;
        let prepared = manager.preview(&transformations)?;
        let syntax = verify_prepared_syntax(&prepared)?;
        manager.apply(
            &prepared,
            "Verified optimization candidate",
            syntax,
            Vec::new(),
            ApplyOptions::default(),
        )?;

        let verification = self
            .verify_root_with_cancellation(sandbox.root(), true, cancellation.clone())
            .await?;
        let benchmark = match (
            self.benchmark_command(&self.root),
            self.benchmark_command(sandbox.root()),
        ) {
            (Some(before), Some(after)) => {
                let before = before.with_cancellation(cancellation.clone());
                let after = after.with_cancellation(cancellation.clone());
                let runner = BenchmarkRunner::new(1, 3)?;
                Some(
                    runner
                        .compare_at_authorized(
                            self.root(),
                            "optimization",
                            before,
                            after,
                            &self.authorization,
                        )
                        .await?,
                )
            }
            _ => None,
        };
        Ok(OptimizationReport {
            candidates,
            applied: true,
            patch: Some(prepared.patch.clone()),
            verification:verification.into(),
            benchmark,
            message: "Candidate was applied only to a temporary workspace and verified there. It was not applied to the source workspace."
                .to_owned(),
        })
    }

    pub async fn verify_root(
        &self,
        root: &Path,
        full: bool,
    ) -> Result<VerificationResult, CoreError> {
        self.verify_root_inner(root, full, None)
            .await
            .map(Into::into)
    }

    /// Verify with a cooperative cancellation token threaded to every
    /// `ScopedCommandSpec` in the plan so an abort reaches each spawned child (CN-01).
    pub async fn verify_root_with_cancellation(
        &self,
        root: &Path,
        full: bool,
        cancellation: codeforge_protocol::CancellationToken,
    ) -> Result<codeforge_protocol::DetailedVerificationResult, CoreError> {
        self.verify_root_inner(root, full, Some(cancellation)).await
    }

    async fn verify_root_inner(
        &self,
        root: &Path,
        full: bool,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<codeforge_protocol::DetailedVerificationResult, CoreError> {
        let workspace = WorkspaceManager::open(root)?;
        let languages = workspace
            .language_stats()
            .keys()
            .copied()
            .collect::<Vec<_>>();
        let files = workspace
            .records()
            .into_iter()
            .filter(|record| record.language.is_some())
            .map(|record| record.path)
            .collect::<Vec<_>>();
        let plan = self.verification_plan(root, &languages, full);
        let plan = plan
            .with_policy_root(root)
            .with_authorization(self.authorization.clone())
            .with_repository_policy(self.repository_policy.clone());
        let plan = match cancellation {
            Some(token) => plan.with_cancellation(token),
            None => plan,
        };
        let configured_syntax = plan.syntax.is_some();
        let mut result = VerificationPipeline.run_detailed(plan).await;
        if !configured_syntax {
            result.syntax = verify_syntax_files(&files);
        }
        Ok(result)
    }

    pub fn build_verification_plan(&self, full: bool) -> ScopedVerificationPlan {
        let languages = self
            .workspace
            .language_stats()
            .keys()
            .copied()
            .collect::<Vec<_>>();
        self.verification_plan(&self.root, &languages, full)
    }

    fn partition_cached_files(
        &self,
        files: &[PathBuf],
    ) -> (Vec<PathBuf>, Vec<Diagnostic>, HashMap<PathBuf, String>) {
        let mut fresh = Vec::new();
        let mut cached = Vec::new();
        let mut hashes = HashMap::new();
        let cache = self
            .analysis_cache
            .read()
            .ok()
            .map(|cache| cache.clone())
            .unwrap_or_default();
        for file in files {
            let Ok(record) = self.workspace.refresh_file(file) else {
                fresh.push(file.clone());
                continue;
            };
            hashes.insert(file.clone(), record.hash.clone());
            if let Some(entry) = cache.get(file)
                && entry.content_hash == record.hash
            {
                cached.extend(entry.diagnostics.clone());
            } else {
                fresh.push(file.clone());
            }
        }
        (fresh, cached, hashes)
    }

    fn update_analysis_cache(
        &self,
        files: &[PathBuf],
        hashes: &HashMap<PathBuf, String>,
        diagnostics: &[Diagnostic],
    ) {
        if let Ok(mut cache) = self.analysis_cache.write() {
            for file in files {
                let Some(hash) = hashes.get(file) else {
                    continue;
                };
                let file_diagnostics = diagnostics
                    .iter()
                    .filter(|diagnostic| &diagnostic.file == file)
                    .cloned()
                    .collect::<Vec<_>>();
                cache.insert(
                    file.clone(),
                    CachedFileAnalysis {
                        content_hash: hash.clone(),
                        diagnostics: file_diagnostics,
                    },
                );
            }
        }
    }

    async fn selected_files(
        &self,
        languages: &[Language],
        changed_only: bool,
    ) -> Result<Vec<PathBuf>, CoreError> {
        let language_set = languages.iter().copied().collect::<HashSet<_>>();
        let mut files = self
            .workspace
            .records()
            .into_iter()
            .filter(|record| {
                record
                    .language
                    .is_some_and(|language| language_set.contains(&language))
            })
            .map(|record| record.path)
            .collect::<Vec<_>>();
        if changed_only {
            let repository = GitRepository::discover(&self.root)?;
            let changed = repository
                .changed_files()
                .await?
                .into_iter()
                .map(|file| self.root.join(file.path))
                .collect::<HashSet<_>>();
            files.retain(|file| changed.contains(file));
        }
        files.sort();
        Ok(files)
    }

    async fn run_external_review(
        &self,
        files: &[PathBuf],
        languages: &[Language],
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<codeforge_engines::EngineOutput, CoreError> {
        let mut output = codeforge_engines::EngineOutput::default();
        let pipeline = VerificationPipeline;
        if languages.contains(&Language::Python)
            && let Some(ruff) = find_executable("ruff")
        {
            for chunk in files.chunks(100) {
                let python_files = chunk
                    .iter()
                    .filter(|file| {
                        file.extension()
                            .and_then(|extension| extension.to_str())
                            .and_then(Language::from_extension)
                            == Some(Language::Python)
                    })
                    .map(|file| file.to_string_lossy().into_owned())
                    .collect::<Vec<_>>();
                if python_files.is_empty() {
                    continue;
                }
                let mut args = vec![
                    "check".to_owned(),
                    "--output-format=json".to_owned(),
                    "--no-fix".to_owned(),
                ];
                args.extend(python_files);
                let mut spec = ScopedCommandSpec::new(ruff.clone(), args, &self.root)
                    .label("ruff")
                    .with_policy_root(&self.root)
                    .with_policy_level(PermissionLevel::Analyze)
                    .with_authorization(self.authorization.clone())
                    .with_repository_policy(self.repository_policy.clone())
                    .timeout(std::time::Duration::from_secs(120))
                    .max_output_bytes(32 * 1024 * 1024);
                if let Some(token) = cancellation.as_ref() {
                    spec = spec.with_cancellation(token.clone());
                }
                if let Ok(result) = pipeline.run_scoped_command(spec).await
                    && matches!(result.exit_code, Some(0 | 1))
                {
                    output
                        .diagnostics
                        .extend(parse_ruff_json(&result.stdout, &self.root));
                }
            }
        }

        if languages.contains(&Language::Rust)
            && self.root.join("Cargo.toml").exists()
            && let Some(cargo) = find_executable("cargo")
        {
            let mut spec = ScopedCommandSpec::new(
                cargo,
                [
                    "clippy",
                    "--message-format=json",
                    "--all-targets",
                    "--all-features",
                    "--",
                    "-D",
                    "warnings",
                ],
                &self.root,
            )
            .label("clippy")
            .with_policy_root(&self.root)
            .with_policy_level(PermissionLevel::Analyze)
            .with_authorization(self.authorization.clone())
            .with_repository_policy(self.repository_policy.clone())
            .timeout(std::time::Duration::from_secs(300))
            .max_output_bytes(64 * 1024 * 1024);
            if let Some(token) = cancellation.as_ref() {
                spec = spec.with_cancellation(token.clone());
            }
            let allowed = files.iter().cloned().collect::<HashSet<_>>();
            if let Ok(result) = pipeline.run_scoped_command(spec).await {
                output
                    .diagnostics
                    .extend(parse_clippy_json(&result.stdout, &self.root, &allowed));
            }
        }
        Ok(output)
    }

    fn verification_plan(
        &self,
        root: &Path,
        languages: &[Language],
        full: bool,
    ) -> ScopedVerificationPlan {
        let mut plan = ScopedVerificationPlan::default();
        for (id, field) in [
            ("syntax", 0usize),
            ("typecheck", 1),
            ("build", 2),
            ("test", 3),
            ("fuzz", 4),
            ("differential", 5),
            ("equivalence", 6),
            ("benchmark", 7),
        ] {
            if let Some(command) = self.config.scoped_command(root, id) {
                match field {
                    0 => plan.syntax = Some(command),
                    1 => plan.typecheck = Some(command),
                    2 => plan.build = Some(command),
                    3 => plan.tests = Some(command),
                    4 => plan.fuzz = Some(command),
                    5 => plan.differential = Some(command),
                    6 => plan.equivalence = Some(command),
                    _ => plan.benchmark = Some(command),
                }
            }
        }

        if !full {
            return plan;
        }
        for language in languages {
            match language {
                Language::Python => {
                    if let Some(python) = find_executable("python")
                        && (root.join("tests").exists() || root.join("pyproject.toml").exists())
                        && plan.tests.is_none()
                    {
                        plan.tests = Some(ScopedCommandSpec::new(python, ["-m", "pytest"], root));
                    }
                }
                Language::Rust => {
                    if let Some(cargo) = find_executable("cargo") {
                        if plan.build.is_none() {
                            plan.build = Some(ScopedCommandSpec::new(
                                cargo.clone(),
                                ["check", "--all-targets"],
                                root,
                            ));
                        }
                        if plan.tests.is_none() {
                            plan.tests = Some(ScopedCommandSpec::new(
                                cargo,
                                ["test", "--all-targets"],
                                root,
                            ));
                        }
                    }
                }
                Language::JavaScript | Language::TypeScript => {
                    if let Some((program, args)) = self.package_manager_command(root) {
                        let package = read_package_json(root).ok();
                        if plan.typecheck.is_none()
                            && package
                                .as_ref()
                                .is_some_and(|value| has_script(value, "typecheck"))
                        {
                            plan.typecheck = Some(ScopedCommandSpec::new(
                                program.clone(),
                                [args.clone(), vec!["run".to_owned(), "typecheck".to_owned()]]
                                    .concat(),
                                root,
                            ));
                        }
                        if plan.build.is_none()
                            && package
                                .as_ref()
                                .is_some_and(|value| has_script(value, "build"))
                        {
                            plan.build = Some(ScopedCommandSpec::new(
                                program.clone(),
                                [args.clone(), vec!["run".to_owned(), "build".to_owned()]].concat(),
                                root,
                            ));
                        }
                        if plan.tests.is_none()
                            && package
                                .as_ref()
                                .is_some_and(|value| has_script(value, "test"))
                        {
                            plan.tests = Some(ScopedCommandSpec::new(
                                program,
                                [args, vec!["test".to_owned()]].concat(),
                                root,
                            ));
                        }
                    }
                }
                Language::Java => {
                    if plan.tests.is_some() {
                        // A repository-level test command is authoritative.
                    } else if root.join("pom.xml").exists() {
                        if let Some(mvn) = find_executable("mvn") {
                            plan.tests = Some(ScopedCommandSpec::new(mvn, ["test"], root));
                        }
                    } else if (root.join("build.gradle").exists()
                        || root.join("build.gradle.kts").exists())
                        && let Some(gradle) = find_executable("gradle")
                    {
                        plan.tests = Some(ScopedCommandSpec::new(gradle, ["test"], root));
                    }
                }
                Language::Go => {
                    if let Some(go) = find_executable("go") {
                        if plan.build.is_none() {
                            plan.build =
                                Some(ScopedCommandSpec::new(go.clone(), ["build", "./..."], root));
                        }
                        if plan.tests.is_none() {
                            plan.tests = Some(ScopedCommandSpec::new(go, ["test", "./..."], root));
                        }
                    }
                }
                Language::C => {
                    if root.join("CMakeLists.txt").exists()
                        && let Some(cmake) = find_executable("cmake")
                    {
                        let build_dir = root.join(".codeforge").join("build");
                        if plan.build.is_none() {
                            plan.build = Some(ScopedCommandSpec::new(
                                cmake,
                                [
                                    "-S",
                                    root.to_string_lossy().as_ref(),
                                    "-B",
                                    build_dir.to_string_lossy().as_ref(),
                                ],
                                root,
                            ));
                        }
                        if plan.tests.is_none()
                            && let Some(ctest) = find_executable("ctest")
                        {
                            plan.tests = Some(ScopedCommandSpec::new(
                                ctest,
                                ["--test-dir", build_dir.to_string_lossy().as_ref()],
                                root,
                            ));
                        }
                    }
                }
                Language::Dart => {
                    if plan.typecheck.is_none()
                        && let Some(dart) = find_executable("dart")
                    {
                        plan.typecheck = Some(ScopedCommandSpec::new(dart, ["analyze"], root));
                    }
                    if plan.tests.is_none()
                        && let Some(flutter) = find_executable("flutter")
                    {
                        plan.tests = Some(ScopedCommandSpec::new(flutter, ["test"], root));
                    }
                }
                Language::PowerShell => {
                    if let Some(pwsh) = find_executable("pwsh") {
                        let script = "[void][System.Management.Automation.Language.Parser]::ParseFile($args[0],[ref]$null,[ref]$errors); if($errors.Count){ exit 1 }";
                        if plan.syntax.is_none() {
                            plan.syntax = Some(ScopedCommandSpec::new(
                                pwsh.clone(),
                                ["-NoProfile", "-NonInteractive", "-Command", script],
                                root,
                            ));
                        }
                        if plan.tests.is_none() {
                            plan.tests = Some(ScopedCommandSpec::new(
                                pwsh,
                                ["-NoProfile", "-NonInteractive", "-Command", "Invoke-Pester"],
                                root,
                            ));
                        }
                    }
                }
                Language::Markdown
                | Language::Json
                | Language::Yaml
                | Language::Toml
                | Language::Html
                | Language::Css => {}
            }
        }
        plan
    }

    /// The benchmark command for `root`, always bound to that root.
    ///
    /// `run_scoped_command` refuses an unbound spec (ADR-0014 decision 1), and a
    /// benchmark runs project build tooling, so it needs the same workspace
    /// binding and trusted grant set that `verify` gives the plan slots. The
    /// binding is applied once here instead of at each detector branch.
    fn benchmark_command(&self, root: &Path) -> Option<ScopedCommandSpec> {
        self.detect_benchmark_command(root).map(|spec| {
            spec.with_policy_root(root.to_path_buf())
                .with_authorization(self.authorization.clone())
                .with_repository_policy(self.repository_policy.clone())
        })
    }

    fn detect_benchmark_command(&self, root: &Path) -> Option<ScopedCommandSpec> {
        if let Some(command) = self.config.scoped_command(root, "benchmark") {
            return Some(command);
        }
        if root.join("Cargo.toml").exists() {
            return find_executable("cargo").map(|cargo| {
                ScopedCommandSpec::new(cargo, ["bench", "--quiet"], root).label("cargo benchmark")
            });
        }
        if root.join("go.mod").exists() {
            return find_executable("go").map(|go| {
                ScopedCommandSpec::new(go, ["test", "-bench=.", "-run=^$", "./..."], root)
                    .label("go benchmark")
            });
        }
        if let Ok(package) = read_package_json(root)
            && (has_script(&package, "bench") || has_script(&package, "benchmark"))
        {
            let (program, mut args) = self.package_manager_command(root)?;
            let script = if has_script(&package, "bench") {
                "bench"
            } else {
                "benchmark"
            };
            args.extend(["run".to_owned(), script.to_owned()]);
            return Some(ScopedCommandSpec::new(program, args, root).label("package benchmark"));
        }
        None
    }

    fn package_manager_command(&self, root: &Path) -> Option<(PathBuf, Vec<String>)> {
        if root.join("pnpm-lock.yaml").exists() {
            find_executable("pnpm").map(|path| (path, Vec::new()))
        } else if root.join("yarn.lock").exists() {
            find_executable("yarn").map(|path| (path, Vec::new()))
        } else {
            find_executable("npm").map(|path| (path, Vec::new()))
        }
    }
}

fn parse_ruff_json(output: &str, root: &Path) -> Vec<Diagnostic> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let rule_id = item.get("code")?.as_str()?.to_owned();
            let filename = item.get("filename")?.as_str()?;
            let path = resolve_external_path(root, filename);
            let source = std::fs::read_to_string(&path).ok();
            let location = item.get("location")?;
            let end_location = item.get("end_location")?;
            let start_line = location.get("row")?.as_u64()? as usize;
            let start_column = location.get("column")?.as_u64()? as usize;
            let end_line = end_location.get("row")?.as_u64()? as usize;
            let end_column = end_location.get("column")?.as_u64()? as usize;
            let (start_byte, end_byte) = source
                .as_deref()
                .map(|source| {
                    (
                        line_column_to_offset(source, start_line, start_column),
                        line_column_to_offset(source, end_line, end_column),
                    )
                })
                .unwrap_or((0, 0));
            let range = SourceRange::new(
                start_byte,
                end_byte.max(start_byte),
                start_line,
                start_column,
                end_line,
                end_column,
            )
            .ok()?;
            let severity = normalize_severity(
                item.get("severity")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("warning"),
            );
            let category = if rule_id.starts_with('E') || rule_id.starts_with('F') {
                DiagnosticCategory::Correctness
            } else if rule_id.starts_with('S') {
                DiagnosticCategory::Security
            } else {
                DiagnosticCategory::Style
            };
            let mut diagnostic = Diagnostic::new(
                "ruff",
                Language::Python,
                rule_id.clone(),
                severity,
                category,
                Confidence::High,
                path.clone(),
                range,
                item.get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Ruff diagnostic"),
            )
            .with_native_rule(rule_id)
            .with_source_context(SourceContext::classify(
                &path,
                source.as_deref().unwrap_or_default(),
            ));
            if let Some(explanation) = item.get("url").and_then(serde_json::Value::as_str) {
                diagnostic = diagnostic.with_explanation(explanation);
            }
            if let Some(fix_value) = item.get("fix").filter(|value| !value.is_null()) {
                let edits = parse_ruff_fix(fix_value, source.as_deref());
                if !edits.is_empty() {
                    diagnostic = diagnostic.with_fix(codeforge_protocol::Fix::new(
                        fix_value
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Apply Ruff fix"),
                        edits,
                        false,
                    ));
                }
            }
            Some(diagnostic)
        })
        .collect()
}

fn parse_ruff_fix(value: &serde_json::Value, source: Option<&str>) -> Vec<TextEdit> {
    let Some(edits) = value.get("edits").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    edits
        .iter()
        .filter_map(|edit| {
            let content = edit.get("content")?.as_str()?.to_owned();
            let location = edit.get("location")?;
            let end_location = edit.get("end_location")?;
            let start_line = location.get("row")?.as_u64()? as usize;
            let start_column = location.get("column")?.as_u64()? as usize;
            let end_line = end_location.get("row")?.as_u64()? as usize;
            let end_column = end_location.get("column")?.as_u64()? as usize;
            let (start_byte, end_byte) = source
                .map(|source| {
                    (
                        line_column_to_offset(source, start_line, start_column),
                        line_column_to_offset(source, end_line, end_column),
                    )
                })
                .unwrap_or((0, 0));
            Some(TextEdit {
                range: SourceRange::new(
                    start_byte,
                    end_byte.max(start_byte),
                    start_line,
                    start_column,
                    end_line,
                    end_column,
                )
                .ok()?,
                replacement: content,
                description: None,
            })
        })
        .collect()
}

fn parse_clippy_json(output: &str, root: &Path, allowed: &HashSet<PathBuf>) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("reason").and_then(serde_json::Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        let Some(span) = message
            .get("spans")
            .and_then(serde_json::Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|span| {
                        span.get("is_primary").and_then(serde_json::Value::as_bool) == Some(true)
                    })
                    .or_else(|| spans.first())
            })
        else {
            continue;
        };
        let Some(filename) = span.get("file_name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let path = resolve_external_path(root, filename);
        if !allowed.is_empty() && !allowed.contains(&path) {
            continue;
        }
        let start_line = span
            .get("line_start")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as usize;
        let start_column = span
            .get("column_start")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as usize;
        let end_line = span
            .get("line_end")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(start_line as u64) as usize;
        let end_column = span
            .get("column_end")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(start_column as u64) as usize;
        let start_byte = span
            .get("byte_start")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        let end_byte = span
            .get("byte_end")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(start_byte as u64) as usize;
        let Ok(range) = SourceRange::new(
            start_byte,
            end_byte.max(start_byte),
            start_line,
            start_column,
            end_line,
            end_column,
        ) else {
            continue;
        };
        let rule_id = message
            .get("code")
            .and_then(|code| code.get("code"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("clippy")
            .to_owned();
        let source = std::fs::read_to_string(&path).unwrap_or_default();
        diagnostics.push(
            Diagnostic::new(
                "clippy",
                Language::Rust,
                rule_id.clone(),
                normalize_severity(
                    message
                        .get("level")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("warning"),
                ),
                DiagnosticCategory::Correctness,
                Confidence::High,
                path.clone(),
                range,
                message
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Clippy diagnostic"),
            )
            .with_native_rule(rule_id)
            .with_source_context(SourceContext::classify(&path, &source)),
        );
    }
    diagnostics
}

fn resolve_external_path(root: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn line_column_to_offset(source: &str, line: usize, column: usize) -> usize {
    let target_line = line.max(1) - 1;
    let target_column = column.max(1) - 1;
    let mut offset = 0usize;
    for (current_line, part) in source.split_inclusive('\n').enumerate() {
        if current_line == target_line {
            return offset
                + part
                    .chars()
                    .take(target_column)
                    .map(char::len_utf8)
                    .sum::<usize>();
        }
        offset += part.len();
    }
    source.len()
}

fn verify_prepared_syntax(preview: &PreparedChange) -> Result<VerificationResult, CoreError> {
    let started = Instant::now();
    for file in &preview.files {
        let language = file
            .relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(Language::from_extension)
            .ok_or_else(|| {
                CoreError::InvalidProject(format!(
                    "unsupported file type: {}",
                    file.relative_path.display()
                ))
            })?;
        let diagnostics = codeforge_engines::analyze_source(
            "preview-syntax",
            language,
            &file.relative_path,
            &file.after,
        );
        if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.rule_id == "PARSE-001")
        {
            return Ok(VerificationResult {
                syntax: VerificationCheck::failed(
                    "transformation produces invalid syntax",
                    started.elapsed().as_millis(),
                ),
                ..non_syntax_skipped()
            });
        }
    }
    Ok(VerificationResult {
        syntax: VerificationCheck::passed(
            "Tree-sitter syntax check passed",
            started.elapsed().as_millis(),
        ),
        ..non_syntax_skipped()
    })
}

fn non_syntax_skipped() -> VerificationResult {
    let skipped = || VerificationCheck::skipped("single-fix apply verifies syntax only");
    VerificationResult {
        typecheck: skipped(),
        build: skipped(),
        tests: skipped(),
        fuzz: skipped(),
        differential: skipped(),
        equivalence: skipped(),
        benchmark: skipped(),
        syntax: VerificationCheck::not_run(),
    }
}

fn verify_syntax_files(files: &[PathBuf]) -> codeforge_protocol::DetailedVerificationCheck {
    let started = Instant::now();
    for file in files {
        let Some(language) = file
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(Language::from_extension)
        else {
            continue;
        };
        let source = match std::fs::read_to_string(file) {
            Ok(source) => source,
            Err(error) => {
                return codeforge_protocol::DetailedVerificationCheck::failed(
                    format!("cannot read {}: {error}", file.display()),
                    started.elapsed().as_millis(),
                );
            }
        };
        let diagnostics =
            codeforge_engines::analyze_source("syntax-verifier", language, file, &source);
        if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.rule_id == "PARSE-001")
        {
            return codeforge_protocol::DetailedVerificationCheck::failed(
                format!("syntax errors in {}", file.display()),
                started.elapsed().as_millis(),
            );
        }
    }
    codeforge_protocol::DetailedVerificationCheck {
        status: VerificationStatus::Passed,
        message: Some(format!("{} source files parsed successfully", files.len())),
        duration_ms: Some(started.elapsed().as_millis()),
        command: None,
        exit_code: Some(0),
        reason: None,
    }
}

fn read_package_json(root: &Path) -> Result<serde_json::Value, CoreError> {
    let bytes = std::fs::read(root.join("package.json"))?;
    serde_json::from_slice(&bytes).map_err(|error| CoreError::InvalidProject(error.to_string()))
}

fn has_script(package: &serde_json::Value, name: &str) -> bool {
    package
        .get("scripts")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|scripts| scripts.contains_key(name))
}

trait Tap: Sized {
    fn tap<T>(self, operation: impl FnOnce(&mut Self) -> T) -> Self {
        let mut value = self;
        let _ = operation(&mut value);
        value
    }
}

impl<T> Tap for T {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn unchanged_review_reuses_cached_diagnostics() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("example.py"),
            "if value == None:\n    pass\n",
        )
        .expect("write");
        let engine = CodeForgeEngine::open(temp.path()).expect("engine");
        let first = engine
            .review(ReviewOptions::default())
            .await
            .expect("first");
        let second = engine
            .review(ReviewOptions::default())
            .await
            .expect("second");
        assert_eq!(first.diagnostics.len(), second.diagnostics.len());
        assert_eq!(
            first.diagnostics.first().map(|item| item.id.as_str()),
            second.diagnostics.first().map(|item| item.id.as_str())
        );
        assert_eq!(first.coverage.selection, ReviewSelection::AllIndexedFiles);
        assert_eq!(first.coverage.discovered_files, 1);
        assert_eq!(first.coverage.selected_files, 1);
        assert_eq!(first.coverage.submitted_files, 1);
        assert_eq!(first.coverage.languages[0].language, Language::Python);
        assert!(
            first
                .coverage
                .engines
                .iter()
                .any(|engine| engine.metadata.id == "python-builtin")
        );
        assert!(!first.coverage.notes.is_empty());
    }

    #[test]
    fn legacy_review_report_without_coverage_deserializes() {
        let report: ReviewReport = serde_json::from_value(serde_json::json!({
            "diagnostics": [],
            "files_analyzed": 0,
            "languages": [],
            "engines_used": [],
            "duration_ms": 0
        }))
        .expect("legacy report");
        assert_eq!(report.coverage.selection, ReviewSelection::AllIndexedFiles);
        assert_eq!(report.coverage.discovered_files, 0);
    }

    #[test]
    fn engine_opens_workspace_and_lists_tools() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("example.py"), "value = 1\n").expect("write");
        let engine = CodeForgeEngine::open(temp.path()).expect("engine");
        assert_eq!(
            engine.summary().name,
            temp.path().file_name().unwrap().to_string_lossy()
        );
        assert!(
            engine
                .engine_statuses()
                .iter()
                .any(|status| status.metadata.id == "python-builtin")
        );
    }

    #[test]
    fn repository_commands_override_auto_detection() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("Cargo.toml"), "[workspace]\n").expect("cargo");
        fs::write(
            temp.path().join(".codeforge.toml"),
            r#"
[commands.syntax]
program = "custom-syntax"

[commands.typecheck]
program = "custom-typecheck"

[commands.build]
program = "custom-build"

[commands.test]
program = "custom-test"
"#,
        )
        .expect("config");
        let engine = CodeForgeEngine::open(temp.path()).expect("engine");
        let plan = engine.verification_plan(temp.path(), &[Language::Rust], true);
        assert_eq!(plan.syntax.expect("syntax").program, "custom-syntax");
        assert_eq!(
            plan.typecheck.expect("typecheck").program,
            "custom-typecheck"
        );
        assert_eq!(plan.build.expect("build").program, "custom-build");
        assert_eq!(plan.tests.expect("test").program, "custom-test");
    }

    #[test]
    fn format_and_lint_config_do_not_impersonate_other_slots() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("Cargo.toml"), "[workspace]\n").expect("cargo");
        fs::write(
            temp.path().join(".codeforge.toml"),
            r#"
[commands.format]
program = "custom-format"

[commands.lint]
program = "custom-lint"
"#,
        )
        .expect("config");
        let engine = CodeForgeEngine::open(temp.path()).expect("engine");
        let plan = engine.verification_plan(temp.path(), &[Language::Rust], false);
        assert!(
            plan.syntax.is_none(),
            "format must not populate the syntax slot"
        );
        assert!(
            plan.typecheck.is_none(),
            "lint must not populate the typecheck slot"
        );
    }

    #[tokio::test]
    async fn benchmark_with_cancellation_stops_a_pre_cancelled_token_before_spawn() {
        // ADR-0028 decision 1: the token reaches the benchmark command spec, so
        // `run_scoped_command`'s pre-spawn cancellation gate — which fires before the
        // policy-root, cwd and authorization checks — stops it. A pre-cancelled
        // token therefore proves the wiring without a grant or a real `rustc`
        // run; mid-flight kill is proven at the `codeforge-verification` layer.
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("Cargo.toml"), "[workspace]\n").expect("cargo");
        fs::write(
            temp.path().join(".codeforge.toml"),
            r#"
[commands.benchmark]
program = "rustc"
args = ["--version"]
cwd = "."
timeout_secs = 10
"#,
        )
        .expect("config");
        let engine = CodeForgeEngine::open(temp.path()).expect("engine");
        let token = codeforge_protocol::CancellationToken::new();
        token.cancel();
        let error = engine
            .benchmark_with_cancellation(2, token)
            .await
            .expect_err("a pre-cancelled token must stop the benchmark before spawn");
        assert!(
            matches!(
                &error,
                CoreError::Benchmark(codeforge_benchmark::BenchmarkError::Verification(
                    e)) if matches!(e.failure(),Some(codeforge_verification::VerificationFailure::Cancelled {..}))
            ),
            "unexpected error: {error}"
        );
    }
}
