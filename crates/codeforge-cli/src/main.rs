use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use codeforge_baseline::{BaselineStore, PrecisionRow, ScanEvidence};
use codeforge_core::{CodeForgeEngine, ReviewOptions, ReviewSelection};
use codeforge_fleet::{
    Doctor, FleetCommand as FleetOperation, FleetConfig, FleetRunOptions, FleetRunner,
};
use codeforge_protocol::redaction::{display_text, display_value};
use codeforge_protocol::{
    CancellationToken, Capability, FindingDisposition, Language, Severity, diagnostics_to_sarif,
};
use serde::Serialize;

mod adapter;

// tracing-subscriber formats an entire event into one buffer before writing.
// Keep ordinary command output separate so JSON is always projected structurally.
struct DiagnosticWriter;

impl std::io::Write for DiagnosticWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let projected = display_text(&String::from_utf8_lossy(buf));
        std::io::stderr().write_all(projected.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

macro_rules! display_line {
    ($($arg:tt)*) => {
        println!("{}", display_text(&format!($($arg)*)))
    };
}

#[derive(Debug, Parser)]
#[command(
    name = env!("CARGO_BIN_NAME"),
    version,
    about = "Ergondesu — Agent Engineering Infrastructure"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Detect project structure, local engines, and quick diagnostics.
    Scan(CommonArgs),
    /// Run the review pipeline and print diagnostics.
    Lint(CommonArgs),
    /// Run the full review pipeline.
    Review(CommonArgs),
    /// Format safe style-only changes through the local formatter adapters.
    Beautify(CommonArgs),
    /// Show safe and unsafe transformations proposed by built-in adapters.
    Refactor(CommonArgs),
    /// Preview or apply one uniquely matched fix, then record a reversible transaction.
    Apply(ApplyArgs),
    /// Undo a recorded transaction when the workspace still matches its after-state.
    Undo(UndoArgs),
    /// Resume an interrupted undo or restore an interrupted apply by transaction ID.
    Recover(UndoArgs),
    /// List persisted transactions that can be reviewed or undone.
    History(HistoryArgs),
    /// Generate a performance candidate, verify it in a sandbox, and benchmark it.
    Optimize(CommonArgs),
    /// Run syntax checks plus configured/local build and test verification.
    Verify(CommonArgs),
    /// Run a configured or auto-detected benchmark command.
    Benchmark(BenchmarkArgs),
    /// Inspect local tool availability without installing anything.
    Doctor(DoctorArgs),
    /// Review and maintain the accepted-findings baseline.
    Baseline(BaselineArgs),
    /// Report reviewed-baseline precision metrics.
    Stats(StatsArgs),
    /// Run read-only review and verification for CI.
    Ci(CiArgs),
    /// Orchestrate independent repository transactions across a fleet.
    Fleet(FleetArgs),
    /// Extract exact source fragments on demand (literal symbol-name search).
    Context(ContextArgs),
    /// Suggest impacted symbols and tests for current Git changes (heuristic).
    Impact(ImpactArgs),
    /// Import local SARIF and source-path evidence without running tools.
    ImportSarif(ImportSarifArgs),
    /// Explicitly run an installed CodeQL CLI on an existing local database.
    Codeql(CodeqlArgs),
    /// Inspect local SDK adapter declarations or explicitly probe a trusted adapter.
    #[command(subcommand)]
    Adapter(adapter::AdapterCommand),
}

#[derive(Debug, Args)]
struct ImportSarifArgs {
    file: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, default_value = "rust")]
    language: String,
}

#[derive(Debug, Args)]
struct CodeqlArgs {
    #[arg(long)]
    program: PathBuf,
    #[arg(long)]
    database: PathBuf,
    #[arg(long)]
    queries: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, default_value = "rust")]
    language: String,
    #[arg(long, default_value_t = 300)]
    timeout_secs: u64,
}

#[derive(Debug, Args)]
struct ContextArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long, default_value = "")]
    query: String,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long, default_value_t = 65536)]
    max_bytes: usize,
    #[arg(long, default_value_t = 512)]
    max_files: usize,
}

#[derive(Debug, Args)]
struct ImpactArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long, default_value_t = 512)]
    max_files: usize,
    #[arg(long, default_value_t = 4)]
    depth: usize,
    /// Include the candidate relation graph in JSON output.
    #[arg(long)]
    graph: bool,
}

#[derive(Debug, Args, Clone)]
struct CommonArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
    /// Emit SARIF 2.1.0. Valid for review-oriented commands.
    #[arg(long)]
    sarif: bool,
    /// Analyze only files reported by Git.
    #[arg(long)]
    changed: bool,
    /// Restrict analysis to a language. May be repeated.
    #[arg(long = "language")]
    languages: Vec<String>,
    /// Restrict output to diagnostics from an engine whose id contains this value.
    #[arg(long = "engine")]
    engines: Vec<String>,
    /// Include available external lint engines.
    #[arg(long)]
    external: bool,
    /// Include fixture findings in review output.
    #[arg(long)]
    include_fixtures: bool,
    /// Show only findings in the human-review queue.
    #[arg(long)]
    queue: bool,
    /// Optional reviewed baseline for queue and classification output.
    #[arg(long, default_value = ".codeforge/baseline.json")]
    baseline: PathBuf,
}

#[derive(Debug, Args)]
struct ApplyArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Exact rule id to apply.
    #[arg(long)]
    rule: String,
    /// Repository-relative or absolute file path used to disambiguate matches.
    #[arg(long)]
    file: Option<PathBuf>,
    /// 1-based start line used to disambiguate matches.
    #[arg(long)]
    line: Option<usize>,
    /// Zero-based fix index within the matched diagnostic.
    #[arg(long, default_value_t = 0)]
    fix_index: usize,
    /// Actually apply the reviewed fix. Without this flag the command is preview-only.
    #[arg(long)]
    apply: bool,
    /// Permit a fix marked review-required after inspecting the preview.
    #[arg(long)]
    allow_unsafe: bool,
    /// Apply even when the syntax verification rejects the preview.
    #[arg(long)]
    force: bool,
    /// Include available external lint engines while matching the rule.
    #[arg(long)]
    external: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct UndoArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    transaction: String,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct HistoryArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BenchmarkArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Measured samples. Warm-up runs are always one.
    #[arg(long, default_value_t = 5)]
    samples: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CiArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Analyze only files reported by Git.
    #[arg(long)]
    changed: bool,
    /// Restrict output to diagnostics at or above this risk threshold.
    #[arg(long, default_value = "low")]
    risk: String,
    #[arg(long)]
    sarif: Option<PathBuf>,
    #[arg(long)]
    json: bool,
    /// Reviewed baseline; when supplied, CI fails on new regressions by default.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Failure policy: `new`, `any`, or `none`.
    #[arg(long, default_value = "new")]
    fail_on: String,
    /// Emit only new findings in SARIF.
    #[arg(long)]
    new_only: bool,
}

#[derive(Debug, Args)]
struct DoctorArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct StatsArgs {
    #[arg(long, default_value = ".codeforge/baseline.json")]
    baseline: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BaselineArgs {
    #[command(subcommand)]
    command: BaselineCommand,
}

#[derive(Debug, Subcommand)]
enum BaselineCommand {
    Show(BaselineShowArgs),
    Review(BaselineShowArgs),
    Accept(BaselineActionArgs),
    FalsePositive(BaselineActionArgs),
    Unreview(BaselineActionArgs),
    Prune(BaselinePruneArgs),
    Migrate(BaselineMigrateArgs),
}

#[derive(Debug, Args)]
struct BaselineShowArgs {
    #[arg(long, default_value = ".codeforge/baseline.json")]
    file: PathBuf,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    path: Option<PathBuf>,
    #[arg(long)]
    include_fixtures: bool,
}

#[derive(Debug, Args)]
struct BaselineActionArgs {
    #[arg(long, default_value = ".codeforge/baseline.json")]
    file: PathBuf,
    #[arg(long, default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    finding: String,
    #[arg(long)]
    reason: String,
}

#[derive(Debug, Args)]
struct BaselinePruneArgs {
    #[arg(long, default_value = ".codeforge/baseline.json")]
    file: PathBuf,
    #[arg(long, default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    include_fixtures: bool,
    /// Remove resolved entries. Without this flag pruning is a dry run.
    #[arg(long)]
    apply: bool,
    /// Confirm that the current full scan is complete and suitable for destructive cleanup.
    #[arg(long)]
    complete_scan: bool,
}

#[derive(Debug, Args)]
struct BaselineMigrateArgs {
    #[arg(long)]
    from: PathBuf,
    #[arg(long, default_value = ".codeforge/baseline.json")]
    to: PathBuf,
}

#[derive(Debug, Args, Clone)]
struct FleetArgs {
    #[command(subcommand)]
    command: FleetSubcommand,
}

#[derive(Debug, Subcommand, Clone)]
enum FleetSubcommand {
    Audit(FleetRunArgs),
    Format(FleetRunArgs),
    Review(FleetRunArgs),
    Refactor(FleetRunArgs),
    Optimize(FleetRunArgs),
    Verify(FleetRunArgs),
    Report(FleetRunArgs),
    Doctor(FleetDoctorArgs),
    Baseline(FleetBaselineArgs),
}

#[derive(Debug, Args, Clone)]
struct FleetDoctorArgs {
    #[arg(long, default_value = "fleet.toml")]
    config: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args, Clone)]
struct FleetBaselineArgs {
    #[command(subcommand)]
    command: FleetBaselineSubcommand,
}

#[derive(Debug, Subcommand, Clone)]
enum FleetBaselineSubcommand {
    Report(FleetBaselineReportArgs),
}

#[derive(Debug, Args, Clone)]
struct FleetBaselineReportArgs {
    #[arg(long, default_value = "fleet.toml")]
    config: PathBuf,
    #[arg(long, default_value = ".codeforge/baseline.json")]
    baseline: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args, Clone)]
struct FleetRunArgs {
    #[arg(long, default_value = "fleet.toml")]
    config: PathBuf,
    #[arg(long, default_value = "medium")]
    risk: String,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    open_pr: bool,
    #[arg(long)]
    require_benchmark: bool,
    #[arg(long)]
    allow_protected: bool,
    #[arg(long)]
    allow_dirty: bool,
    #[arg(long)]
    external: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    sarif: bool,
    #[arg(long)]
    report_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 5)]
    samples: usize,
}

// A Tokio main future otherwise contains the largest subcommand's complete
// state even for commands that never use it. Construct just the chosen future
// off the main frame, including in unoptimized Windows builds.
#[inline(never)]
fn command_future<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_ansi(false)
        .with_writer(|| DiagnosticWriter)
        .init();

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => {
            eprint!("{}", display_text(&error.to_string()));
            return ExitCode::from(2);
        }
        Err(help) => help.exit(),
    };
    let cancellation = spawn_ctrl_c_cancellation();
    let result = match cli.command {
        Command::Scan(args) => command_future(|| scan(args)).await,
        Command::Lint(args) | Command::Review(args) => {
            command_future(|| review(args, cancellation.clone())).await
        }
        Command::Beautify(args) => command_future(|| beautify(args)).await,
        Command::Refactor(args) => command_future(|| refactor(args, cancellation.clone())).await,
        Command::Apply(args) => command_future(|| apply(args, cancellation.clone())).await,
        Command::Undo(args) => command_future(|| undo(args)).await,
        Command::Recover(args) => recover(args),
        Command::History(args) => command_future(|| history(args)).await,
        Command::Optimize(args) => command_future(|| optimize(args, cancellation.clone())).await,
        Command::Verify(args) => command_future(|| verify(args, cancellation.clone())).await,
        Command::Benchmark(args) => command_future(|| benchmark(args, cancellation.clone())).await,
        Command::Doctor(args) => command_future(|| doctor(args)).await,
        Command::Baseline(args) => command_future(|| baseline(args)).await,
        Command::Stats(args) => command_future(|| stats(args)).await,
        Command::Ci(args) => command_future(|| ci(args)).await,
        Command::Fleet(args) => command_future(|| fleet(args, cancellation.clone())).await,
        Command::Context(args) => {
            let graph = codeforge_core::context::SourceGraph::build(&args.path, args.max_files);
            graph
                .and_then(|graph| {
                    graph.extract(&args.path, &args.query, args.limit, args.max_bytes)
                })
                .map_err(anyhow::Error::from)
                .and_then(|report| print_json(&report))
        }
        Command::Impact(args) => command_future(|| impact(args)).await,
        Command::ImportSarif(args) => import_sarif(args),
        Command::Codeql(args) => command_future(|| codeql(args)).await,
        Command::Adapter(args) => command_future(|| adapter::run(args)).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", display_text(&format!("error: {error:#}")));
            ExitCode::from(exit_code_for(&error))
        }
    }
}

fn import_sarif(args: ImportSarifArgs) -> Result<()> {
    let report = codeforge_core::external::import_sarif(
        &args.file,
        &args.root,
        Language::from_name(&args.language)?,
    )?;
    print_json(&report)
}

/// Cancel `token` once `signal` completes. The signal source is generic so a
/// unit test can inject a controlled future instead of a real Ctrl-C (ADR-0023
/// decision 3): the wiring that matters is "signal fires => token cancelled".
/// The signal's own value is irrelevant (`ctrl_c()` resolves to a `Result`).
async fn cancel_token_on<F, T>(token: CancellationToken, signal: F)
where
    F: std::future::Future<Output = T>,
{
    signal.await;
    token.cancel();
}

/// Spawn the real Ctrl-C source for a CLI run. Returns the token the command
/// handlers must observe; the spawned task cancels it on Ctrl-C (ADR-0023).
fn spawn_ctrl_c_cancellation() -> CancellationToken {
    let token = CancellationToken::new();
    let signal_token = token.clone();
    tokio::spawn(async move {
        cancel_token_on(signal_token, tokio::signal::ctrl_c()).await;
    });
    token
}

async fn codeql(args: CodeqlArgs) -> Result<()> {
    let report = codeforge_core::external::analyze_codeql(
        &args.program,
        &args.database,
        &args.queries,
        &args.root,
        Language::from_name(&args.language)?,
        args.timeout_secs,
    )
    .await?;
    print_json(&report)
}

async fn impact(args: ImpactArgs) -> Result<()> {
    let graph = codeforge_core::context::SourceGraph::build(&args.path, args.max_files)?;
    let report = graph.impact_changed(&args.path, args.depth).await?;
    if args.graph {
        print_json(&serde_json::json!({"impact": report, "graph": graph}))
    } else {
        print_json(&report)
    }
}

fn exit_code_for(error: &anyhow::Error) -> u8 {
    let message = error.to_string().to_ascii_lowercase();
    if message.contains("was cancelled") || message.contains("cancelled") {
        // A user interruption is distinct from a verification failure (2): the
        // operation was stopped on purpose, not because it failed (ADR-0023).
        7
    } else if message.contains("configuration") || message.contains("fleet.toml") {
        3
    } else if message.contains("verification") {
        2
    } else if message.contains("missing tool") || message.contains("not found") {
        5
    } else if message.contains("safety") || message.contains("protected") {
        6
    } else if message.contains("transform") {
        4
    } else {
        1
    }
}

async fn scan(args: CommonArgs) -> Result<()> {
    let engine = open(&args.path)?;
    if args.json {
        print_json(&serde_json::json!({
            "workspace": engine.summary(),
            "engines": engine.engine_statuses(),
        }))?;
        return Ok(());
    }
    let summary = engine.summary();
    display_line!("Workspace: {}", summary.root.display());
    display_line!("Project:   {}", summary.name);
    display_line!(
        "Branch:    {}",
        summary
            .git_branch
            .as_deref()
            .unwrap_or("not a Git worktree")
    );
    display_line!(
        "Markers:   {}",
        if summary.project_markers.is_empty() {
            "none".to_owned()
        } else {
            summary.project_markers.join(", ")
        }
    );
    display_line!("Languages:");
    for (language, stats) in &summary.languages {
        display_line!(
            "  {:<12} {:>5} files  {:>10} bytes",
            language.display_name(),
            stats.files,
            stats.bytes
        );
    }
    display_line!("Engines:");
    for status in engine.engine_statuses() {
        display_line!(
            "  {:<20} {}",
            status.metadata.name,
            if status.available {
                "available"
            } else {
                "missing"
            }
        );
        if let Some(reason) = status.reason {
            display_line!("    {reason}");
        }
    }
    Ok(())
}

async fn review(args: CommonArgs, cancellation: CancellationToken) -> Result<()> {
    let engine = open(&args.path)?;
    let report = if args.include_fixtures {
        engine
            .review_including_non_production_with_cancellation(
                review_options(&args),
                cancellation.clone(),
            )
            .await?
    } else {
        engine
            .review_with_cancellation(review_options(&args), cancellation.clone())
            .await?
    };
    let diagnostics = filter_diagnostics(report.diagnostics, &args.engines);
    if args.queue {
        return review_queue(&engine, &args, &diagnostics);
    }
    if args.sarif {
        print_json(&diagnostics_to_sarif(&diagnostics))?;
    } else if args.json {
        print_json(&serde_json::json!({
            "summary": engine.summary(),
            "files_analyzed": report.files_analyzed,
            "languages": report.languages,
            "engines_used": report.engines_used,
            "duration_ms": report.duration_ms,
            "coverage": report.coverage,
            "diagnostics": diagnostics,
        }))?;
    } else {
        display_line!(
            "Analyzed {} files in {} ms: {} diagnostics",
            report.files_analyzed,
            report.duration_ms,
            diagnostics.len()
        );
        for run in &report.coverage.external_runs {
            display_line!(
                "External {} {:?} (exit {:?}, reason {:?})",
                run.tool,
                run.status,
                run.exit_code,
                run.reason
            );
        }
        let missing_engines = report
            .coverage
            .engines
            .iter()
            .filter(|engine| !engine.available)
            .map(|engine| engine.metadata.id.as_str())
            .collect::<Vec<_>>();
        display_line!(
            "Coverage: {}/{} indexed files selected; external analysis {}; missing engines: {}",
            report.coverage.selected_files,
            report.coverage.discovered_files,
            if report.coverage.external_analysis_requested {
                "requested"
            } else {
                "not requested"
            },
            if missing_engines.is_empty() {
                "none among relevant adapters".to_owned()
            } else {
                missing_engines.join(", ")
            }
        );
        for diagnostic in diagnostics {
            display_line!(
                "{}:{}:{} [{}] {} ({}, {})",
                diagnostic.file.display(),
                diagnostic.range.start_line,
                diagnostic.range.start_column,
                diagnostic.severity_label(),
                diagnostic.message,
                diagnostic.rule_id,
                diagnostic.engine
            );
            if !diagnostic.fixes.is_empty() {
                display_line!(
                    "  fixes: {}",
                    diagnostic
                        .fixes
                        .iter()
                        .map(|fix| fix.title.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
    }
    Ok(())
}

fn review_queue(
    engine: &CodeForgeEngine,
    args: &CommonArgs,
    diagnostics: &[codeforge_protocol::Diagnostic],
) -> Result<()> {
    let store = BaselineStore::load(resolve_cli_path(engine.root(), &args.baseline))
        .with_context(|| format!("cannot load baseline {}", args.baseline.display()))?;
    let assessments = store.classify_diagnostics(diagnostics, engine.root());
    let mut rows = diagnostics
        .iter()
        .zip(assessments)
        .filter(|(_, assessment)| {
            assessment.disposition == FindingDisposition::HumanReview
                || assessment.lifecycle == codeforge_protocol::FindingLifecycle::Ambiguous
        })
        .map(|(diagnostic, assessment)| {
            serde_json::json!({
                "fingerprint": assessment.fingerprint,
                "rule_id": diagnostic.rule_id,
                "severity": diagnostic.severity,
                "confidence": diagnostic.confidence,
                "source_context": diagnostic.source_context,
                "producer": diagnostic.producer,
                "native_rule_id": diagnostic.native_rule_id,
                "file": diagnostic.file,
                "line": diagnostic.range.start_line,
                "message": diagnostic.message,
                "match_kind": assessment.match_kind,
            })
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        left["rule_id"]
            .to_string()
            .cmp(&right["rule_id"].to_string())
    });
    if args.json {
        print_json(&rows)?;
    } else if rows.is_empty() {
        display_line!("Human-review queue is empty.");
    } else {
        display_line!("Human-review queue: {}", rows.len());
        for row in rows {
            let source_context = row["source_context"].as_str().unwrap_or("unknown");
            let confidence = row["confidence"].as_str().unwrap_or("unknown");
            display_line!(
                "{} [{}] {}:{} {} ({}, {})",
                row["fingerprint"].as_str().unwrap_or_default(),
                row["rule_id"].as_str().unwrap_or_default(),
                row["file"].as_str().unwrap_or_default(),
                row["line"].as_u64().unwrap_or_default(),
                row["message"].as_str().unwrap_or_default(),
                source_context,
                confidence
            );
        }
    }
    Ok(())
}

async fn refactor(args: CommonArgs, cancellation: CancellationToken) -> Result<()> {
    let engine = open(&args.path)?;
    let report = engine
        .review_with_cancellation(review_options(&args), cancellation)
        .await?;
    let diagnostics = filter_diagnostics(report.diagnostics, &args.engines)
        .into_iter()
        .filter(|diagnostic| !diagnostic.fixes.is_empty())
        .collect::<Vec<_>>();
    if args.json {
        print_json(&diagnostics)?;
    } else {
        display_line!(
            "{} transformations with previewable edits",
            diagnostics.len()
        );
        for diagnostic in diagnostics {
            display_line!(
                "{}:{} [{}] {}",
                diagnostic.file.display(),
                diagnostic.range.start_line,
                diagnostic.rule_id,
                diagnostic.message
            );
            for fix in diagnostic.fixes {
                display_line!(
                    "  {} ({})",
                    fix.title,
                    if fix.safe { "safe" } else { "review required" }
                );
            }
        }
    }
    Ok(())
}

async fn apply(args: ApplyArgs, cancellation: CancellationToken) -> Result<()> {
    if args.force && !args.apply {
        anyhow::bail!("--force requires --apply");
    }
    let engine = open(&args.path)?;
    let report = engine
        .review_with_cancellation(
            ReviewOptions {
                languages: Vec::new(),
                changed_only: false,
                include_external: args.external,
            },
            cancellation.clone(),
        )
        .await?;
    let matches = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.rule_id == args.rule)
        .filter(|diagnostic| {
            args.file
                .as_deref()
                .is_none_or(|file| diagnostic_path_matches(&diagnostic.file, engine.root(), file))
        })
        .filter(|diagnostic| {
            args.line
                .is_none_or(|line| diagnostic.range.start_line == line)
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        anyhow::bail!(
            "no matching diagnostic found for rule {} with the supplied selector",
            args.rule
        );
    }
    if matches.len() > 1 {
        let locations = matches
            .iter()
            .map(|diagnostic| {
                format!(
                    "{}:{}",
                    diagnostic.file.display(),
                    diagnostic.range.start_line
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "ambiguous fix selector: {} diagnostics match; add --file or --line ({locations})",
            matches.len()
        );
    }
    let diagnostic_id = matches[0].id.clone();
    let fix = matches[0]
        .fixes
        .get(args.fix_index)
        .ok_or_else(|| anyhow::anyhow!("fix index {} not found", args.fix_index))?;
    if args.apply && !fix.safe && !args.allow_unsafe {
        anyhow::bail!(
            "fix is marked review-required; inspect the preview, then pass --allow-unsafe with --apply"
        );
    }

    let preview = engine.preview_fix(&diagnostic_id, args.fix_index)?;
    let diagnostic = preview.diagnostic.clone();
    let patch = preview.preview.patch.clone();
    if !args.apply {
        if args.json {
            print_json(&serde_json::json!({
                "diagnostic": diagnostic,
                "patch": patch,
                "applied": false,
            }))?;
        } else {
            display_line!(
                "Preview {}:{} [{}] {}",
                diagnostic.file.display(),
                diagnostic.range.start_line,
                diagnostic.rule_id,
                diagnostic.message
            );
            print_patch(&patch);
            display_line!("No files changed. Re-run with --apply after reviewing this patch.");
        }
        return Ok(());
    }

    let title = format!(
        "Apply {} to {}",
        diagnostic.rule_id,
        diagnostic.file.display()
    );
    let transaction = engine.apply_preview_with_cancellation(
        &preview.preview,
        title,
        args.force,
        cancellation,
    )?;
    if args.json {
        print_json(&serde_json::json!({
            "diagnostic": diagnostic,
            "patch": patch,
            "transaction": transaction,
            "applied": true,
        }))?;
    } else {
        display_line!(
            "Applied {}:{} [{}]",
            diagnostic.file.display(),
            diagnostic.range.start_line,
            diagnostic.rule_id
        );
        print_patch(&patch);
        display_line!(
            "Transaction: {} (undo with: codeforge undo {} --transaction {})",
            transaction.id,
            engine.root().display(),
            transaction.id
        );
    }
    Ok(())
}

fn recover(args: UndoArgs) -> Result<()> {
    open(&args.path)?.recover_transaction(&args.transaction)?;
    if args.json {
        print_json(&serde_json::json!({"transaction_id":args.transaction,"recovered":true}))?;
    } else {
        display_line!("Recovered transaction {}.", args.transaction);
    }
    Ok(())
}

async fn undo(args: UndoArgs) -> Result<()> {
    let engine = open(&args.path)?;
    engine.undo(&args.transaction)?;
    if args.json {
        print_json(&serde_json::json!({
            "transaction_id": args.transaction,
            "undone": true,
        }))?;
    } else {
        display_line!("Undid transaction {}.", args.transaction);
    }
    Ok(())
}

async fn history(args: HistoryArgs) -> Result<()> {
    let engine = open(&args.path)?;
    let records = engine.history()?;
    if args.json {
        print_json(&records)?;
    } else if records.is_empty() {
        display_line!("No transactions.");
    } else {
        for record in records {
            display_line!(
                "{}  {}  {}  +{} -{}  {} file(s)",
                record.id,
                record.created_at.to_rfc3339(),
                record.title,
                record.patch.additions,
                record.patch.deletions,
                record.files.len()
            );
        }
    }
    Ok(())
}

fn diagnostic_path_matches(
    diagnostic: &std::path::Path,
    root: &std::path::Path,
    filter: &std::path::Path,
) -> bool {
    if filter.is_absolute() {
        diagnostic == filter
    } else {
        diagnostic == root.join(filter) || diagnostic.ends_with(filter)
    }
}

fn print_patch(patch: &codeforge_protocol::Patch) {
    for file in &patch.files {
        print!("{}", display_text(&file.unified_diff));
        if !file.unified_diff.ends_with('\n') {
            println!();
        }
    }
}

async fn optimize(args: CommonArgs, cancellation: CancellationToken) -> Result<()> {
    let engine = open(&args.path)?;
    let report = engine.optimize_with_cancellation(cancellation).await?;
    if args.json {
        print_json(&report)?;
    } else {
        display_line!("{}", report.message);
        for candidate in &report.candidates {
            display_line!(
                "  {}:{} {} [{}]",
                candidate.file.display(),
                candidate.line,
                candidate.title,
                candidate.rule_id
            );
        }
        print_evidence(&report.verification.categories());
        if let Some(benchmark) = report.benchmark {
            if benchmark.has_real_measurements() {
                display_line!(
                    "Benchmark {}: {:.3} ms -> {:.3} ms ({:+.2}%)",
                    benchmark.metric,
                    benchmark.before.median,
                    benchmark.after.median,
                    benchmark.delta_percent
                );
            }
        } else {
            display_line!("Benchmark: no measured comparison available");
        }
    }
    Ok(())
}

fn print_evidence(entries: &[codeforge_protocol::CategoryEvidence]) {
    for entry in entries {
        display_line!(
            "Evidence {:?} ({}): {:?}",
            entry.category,
            entry.slot.as_deref().unwrap_or("no producer"),
            entry.status
        );
    }
}

async fn verify(args: CommonArgs, cancellation: CancellationToken) -> Result<()> {
    let engine = open(&args.path)?;
    let result = engine
        .verify_with_cancellation(true, cancellation.clone())
        .await?;
    if args.json {
        print_json(&result)?;
    } else {
        display_line!("Syntax:      {:?}", result.syntax.status);
        display_line!("Typecheck:   {:?}", result.typecheck.status);
        display_line!("Build:       {:?}", result.build.status);
        display_line!("Tests:       {:?}", result.tests.status);
        print_evidence(&result.categories());
    }
    if cancellation.is_cancelled() {
        anyhow::bail!("verification cancelled");
    }
    Ok(())
}

async fn benchmark(args: BenchmarkArgs, cancellation: CancellationToken) -> Result<()> {
    let engine = open(&args.path)?;
    let snapshot = engine
        .benchmark_with_cancellation(args.samples, cancellation)
        .await?;
    if args.json {
        print_json(&snapshot)?;
    } else {
        display_line!(
            "Command: {}",
            codeforge_protocol::redaction::CredentialRedactor::default()
                .command(&snapshot.command)
                .join(" ")
        );
        display_line!(
            "Samples: {}  median: {:.3} {}  p95: {:.3} {}  variance: {:.6}",
            snapshot.summary.samples.len(),
            snapshot.summary.median,
            snapshot.summary.unit,
            snapshot.summary.p95,
            snapshot.summary.unit,
            snapshot.summary.variance
        );
    }
    Ok(())
}

async fn doctor(args: DoctorArgs) -> Result<()> {
    let report = Doctor::scan(&args.path).await;
    if args.json {
        print_json(&serde_json::json!({
            "root": report.root,
            "entries": report.entries,
            "gaps": report.gaps,
        }))?;
    } else {
        display_line!("Toolchain doctor: {}", report.root.display());
        for entry in &report.entries {
            display_line!(
                "{:<24} {:<8} {:<20} {}",
                entry.tool,
                entry.status,
                entry.version.as_deref().unwrap_or("unknown version"),
                entry
                    .path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "not found".to_owned())
            );
            display_line!("  required for: {}", entry.required_for);
            if let Some(hint) = &entry.install_hint {
                display_line!("  hint: {hint}");
            }
        }
        display_line!("{} tool gap(s)", report.gaps.len());
    }
    Ok(())
}

async fn baseline(args: BaselineArgs) -> Result<()> {
    match args.command {
        BaselineCommand::Show(args) => show_baseline(args, false).await?,
        BaselineCommand::Review(args) => show_baseline(args, true).await?,
        BaselineCommand::Accept(args) => {
            update_baseline(
                &args.file,
                &args.path,
                &args.finding,
                FindingDisposition::Accepted,
                Some(args.reason),
            )
            .await?;
        }
        BaselineCommand::FalsePositive(args) => {
            update_baseline(
                &args.file,
                &args.path,
                &args.finding,
                FindingDisposition::FalsePositive,
                Some(args.reason),
            )
            .await?;
        }
        BaselineCommand::Unreview(args) => {
            update_baseline(
                &args.file,
                &args.path,
                &args.finding,
                FindingDisposition::Unreviewed,
                None,
            )
            .await?;
        }
        BaselineCommand::Prune(args) => {
            let engine = open(&args.path)?;
            let output = args
                .apply
                .then(|| engine.report_target(&args.file))
                .transpose()?;
            let options = ReviewOptions {
                languages: Vec::new(),
                changed_only: false,
                include_external: true,
            };
            let report = if args.include_fixtures {
                engine.review_including_non_production(options).await?
            } else {
                engine.review(options).await?
            };
            let mut scan_reasons = Vec::new();
            let coverage = &report.coverage;
            if coverage.selection != ReviewSelection::AllIndexedFiles {
                scan_reasons.push("scan selected only changed files".to_owned());
            }
            if !coverage.requested_languages.is_empty() {
                scan_reasons.push("scan applied a language filter".to_owned());
            }
            if coverage.selected_files != coverage.discovered_files {
                scan_reasons.push(format!(
                    "selected {} of {} indexed files",
                    coverage.selected_files, coverage.discovered_files
                ));
            }
            if coverage.submitted_files != coverage.selected_files {
                scan_reasons.push(format!(
                    "submitted {} of {} selected files",
                    coverage.submitted_files, coverage.selected_files
                ));
            }
            for run in &coverage.external_runs {
                if run.status != codeforge_protocol::VerificationStatus::Passed {
                    scan_reasons.push(format!("{} review incomplete ({:?})", run.tool, run.status));
                }
            }
            let missing_lint_engines = coverage
                .engines
                .iter()
                .filter(|engine| {
                    !engine.available && engine.metadata.capabilities.contains(&Capability::Lint)
                })
                .map(|engine| engine.metadata.id.clone())
                .collect::<Vec<_>>();
            if !missing_lint_engines.is_empty() {
                scan_reasons.push(format!(
                    "relevant lint engines unavailable: {}",
                    missing_lint_engines.join(", ")
                ));
            }
            if !args.complete_scan {
                scan_reasons.push("operator did not pass --complete-scan".to_owned());
            }
            let scan = ScanEvidence {
                complete: scan_reasons.is_empty(),
                reasons: scan_reasons,
            };
            let mut store = match &output {
                Some(target) => BaselineStore::from_file(serde_json::from_slice(
                    target.original().context("baseline is missing")?,
                )?)?,
                None => BaselineStore::load(resolve_cli_path(engine.root(), &args.file))?,
            };
            let report =
                store.prune_against(&report.diagnostics, engine.root(), scan, args.apply)?;
            if let Some(target) = output {
                target.publish(&serde_json::to_vec_pretty(store.file())?)?;
            }
            if args.json {
                print_json(&report)?;
            } else {
                if report.blocked_by_ambiguity {
                    eprintln!(
                        "warning: {} ambiguous match(es) block --apply; resolve them first",
                        report.ambiguous
                    );
                }
                if report.blocked_by_incomplete_scan {
                    eprintln!(
                        "warning: incomplete scan evidence blocks --apply: {}",
                        report.scan.reasons.join("; ")
                    );
                }
                display_line!(
                    "{} {} resolved entries; {} stale entries retained; {} entries retained.",
                    if report.applied {
                        "Removed"
                    } else {
                        "Would remove"
                    },
                    report.removable,
                    report.stale,
                    report.retained
                );
                for entry in &report.resolved_entries {
                    display_line!(
                        "  resolved [{}] {} {} ({:?})",
                        entry.rule_id,
                        entry.path.display(),
                        entry.fingerprint,
                        entry.lifecycle
                    );
                }
                for entry in &report.stale_entries {
                    display_line!(
                        "  stale-retained [{}] {} {} ({:?})",
                        entry.rule_id,
                        entry.path.display(),
                        entry.fingerprint,
                        entry.lifecycle
                    );
                }
            }
        }
        BaselineCommand::Migrate(args) => {
            let engine = CodeForgeEngine::open(".")?;
            let target = engine.report_target(&args.to)?;
            let (store, report) = BaselineStore::migrate_legacy(&args.from)?;
            target.publish(&serde_json::to_vec_pretty(store.file())?)?;
            print_json(&report)?;
        }
    }
    Ok(())
}

async fn show_baseline(args: BaselineShowArgs, review: bool) -> Result<()> {
    let store = BaselineStore::load(&args.file)
        .with_context(|| format!("cannot load baseline {}", args.file.display()))?;
    if !review {
        if args.json {
            print_json(&store.entries())?;
        } else if store.entries().is_empty() {
            display_line!("No baseline entries.");
        } else {
            for entry in store.entries() {
                display_line!(
                    "{} [{}] {}:{} {:?}",
                    entry.fingerprint,
                    entry.rule_id,
                    entry.path.display(),
                    entry.symbol.as_deref().unwrap_or("-"),
                    entry.disposition
                );
                if let Some(reason) = &entry.reason {
                    display_line!("  reason: {reason}");
                }
            }
        }
        return Ok(());
    }

    let repository = args.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let engine = open(&repository)?;
    let options = ReviewOptions {
        languages: Vec::new(),
        changed_only: false,
        include_external: true,
    };
    let report = if args.include_fixtures {
        engine.review_including_non_production(options).await?
    } else {
        engine.review(options).await?
    };
    let assessments = store.classify_diagnostics(&report.diagnostics, engine.root());
    let mut rows = report
        .diagnostics
        .iter()
        .zip(assessments)
        .filter(|(_, assessment)| {
            assessment.match_kind == codeforge_protocol::BaselineMatchKind::New
                || assessment.disposition == FindingDisposition::HumanReview
                || assessment.lifecycle == codeforge_protocol::FindingLifecycle::Ambiguous
        })
        .map(|(diagnostic, assessment)| {
            serde_json::json!({
                "fingerprint": assessment.fingerprint,
                "rule_id": diagnostic.rule_id,
                "severity": diagnostic.severity,
                "confidence": diagnostic.confidence,
                "source_context": diagnostic.source_context,
                "file": diagnostic.file,
                "line": diagnostic.range.start_line,
                "message": diagnostic.message,
                "match_kind": assessment.match_kind,
            })
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        left["rule_id"]
            .to_string()
            .cmp(&right["rule_id"].to_string())
    });
    if args.json {
        print_json(&rows)?;
    } else if rows.is_empty() {
        display_line!("No unreviewed or human-review findings.");
    } else {
        for row in rows {
            display_line!(
                "{} [{}] {}:{} {} ({}, {})",
                row["fingerprint"].as_str().unwrap_or_default(),
                row["rule_id"].as_str().unwrap_or_default(),
                row["file"].as_str().unwrap_or_default(),
                row["line"].as_u64().unwrap_or_default(),
                row["message"].as_str().unwrap_or_default(),
                row["source_context"].as_str().unwrap_or("unknown"),
                row["confidence"].as_str().unwrap_or("unknown")
            );
        }
    }
    Ok(())
}

async fn update_baseline(
    path: &Path,
    repository: &Path,
    finding: &str,
    disposition: FindingDisposition,
    reason: Option<String>,
) -> Result<()> {
    let engine = open(repository)?;
    let output = engine.report_target(path)?;
    let mut store = if let Some(bytes) = output.original() {
        BaselineStore::from_file(serde_json::from_slice(bytes)?)?
    } else {
        BaselineStore::new()
    };
    if !store.set_disposition(finding, disposition, reason.clone())? {
        let report = engine
            .review_including_non_production(review_options(&CommonArgs {
                path: repository.to_path_buf(),
                json: false,
                sarif: false,
                changed: false,
                languages: Vec::new(),
                engines: Vec::new(),
                external: true,
                include_fixtures: true,
                queue: false,
                baseline: path.to_path_buf(),
            }))
            .await?;
        let diagnostic = report
            .diagnostics
            .iter()
            .find(|diagnostic| {
                let fingerprint =
                    codeforge_baseline::fingerprint_diagnostic(diagnostic, engine.root());
                fingerprint.exact == finding
            })
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("finding fingerprint not found: {finding}"))?;
        store.review(&diagnostic, engine.root(), disposition, reason)?;
    }
    output.publish(&serde_json::to_vec_pretty(store.file())?)?;
    display_line!("Updated {finding} to {disposition}.");
    Ok(())
}

async fn stats(args: StatsArgs) -> Result<()> {
    let store = BaselineStore::load(&args.baseline)?;
    let rows = store.precision_stats();
    if args.json {
        print_json(&rows)?;
    } else {
        print_precision_rows(&rows);
    }
    Ok(())
}

fn print_precision_rows(rows: &[PrecisionRow]) {
    display_line!(
        "{:<28} {:>9} {:>9} {:>9} {:>9}",
        "rule",
        "reviewed",
        "accepted",
        "false+",
        "human"
    );
    for row in rows {
        display_line!(
            "{:<28} {:>9} {:>9} {:>9} {:>9}",
            row.rule_id,
            row.reviewed,
            row.accepted,
            row.false_positive,
            row.human_review
        );
    }
}

async fn beautify(args: CommonArgs) -> Result<()> {
    let root = args
        .path
        .canonicalize()
        .with_context(|| format!("cannot open {}", args.path.display()))?;
    let repository = root
        .file_name()
        .and_then(|name| name.to_str())
        .context("workspace path has no repository name")?
        .to_owned();
    let workspace = root.parent().context("workspace path has no parent")?;
    let config_path = std::env::temp_dir().join(format!(
        "codeforge-beautify-{}.toml",
        uuid::Uuid::new_v4().simple()
    ));
    let config_text = format!(
        "[fleet]\nname = \"single-repository\"\nworkspace_root = {:?}\nrepositories = [{:?}]\n",
        workspace.to_string_lossy().replace('\\', "/"),
        repository,
    );
    let config = FleetConfig::from_toml_str(&config_text, &config_path)?;
    let mut options = FleetRunOptions::new(FleetOperation::Format);
    options.dry_run = true;
    options.include_external = args.external;
    let summary = FleetRunner::new(config).run(options).await?;
    print_fleet_summary(&summary, false, false)?;
    fleet_exit(&summary)
}

async fn ci(args: CiArgs) -> Result<()> {
    let _risk = parse_risk(&args.risk)?;
    let engine = open(&args.path)?;
    let output = args
        .sarif
        .as_deref()
        .map(|file| engine.report_target(file))
        .transpose()?;
    let report = engine
        .review(ReviewOptions {
            languages: Vec::new(),
            changed_only: args.changed,
            include_external: true,
        })
        .await?;
    let verification = engine.verify(true).await?;
    let baseline_path = args
        .baseline
        .as_ref()
        .map(|path| resolve_cli_path(engine.root(), path));
    let comparison = if let Some(path) = &baseline_path {
        let store = BaselineStore::load(path)
            .with_context(|| format!("cannot load baseline {}", path.display()))?;
        Some(store.compare(&report.diagnostics, engine.root()))
    } else {
        None
    };
    let assessments = if let Some(path) = &baseline_path {
        let store = BaselineStore::load(path)?;
        store.classify_diagnostics(&report.diagnostics, engine.root())
    } else {
        Vec::new()
    };
    if let Some(target) = output {
        let diagnostics = if args.new_only {
            let new_fingerprints = comparison
                .as_ref()
                .map(|comparison| {
                    comparison
                        .new
                        .iter()
                        .map(|entry| entry.fingerprint.as_str())
                        .collect::<std::collections::BTreeSet<_>>()
                })
                .unwrap_or_default();
            report
                .diagnostics
                .iter()
                .zip(&assessments)
                .filter(|(_, assessment)| {
                    new_fingerprints.contains(assessment.fingerprint.as_str())
                })
                .map(|(diagnostic, _)| diagnostic.clone())
                .collect::<Vec<_>>()
        } else {
            report.diagnostics.clone()
        };
        let sarif = diagnostics_to_sarif(&diagnostics);
        target.publish(&serde_json::to_vec_pretty(&display_value(&sarif)?)?)?;
    }
    if args.json {
        print_json(&serde_json::json!({
            "diagnostics": report.diagnostics,
            "assessments": assessments,
            "coverage": report.coverage,
            "baseline": comparison,
            "verification": verification,
        }))?;
    } else {
        display_line!("CI diagnostics: {}", report.diagnostics.len());
        display_line!("Syntax:        {:?}", verification.syntax.status);
        display_line!("Build:         {:?}", verification.build.status);
        display_line!("Tests:         {:?}", verification.tests.status);
    }
    if matches!(
        verification.syntax.status,
        codeforge_protocol::VerificationStatus::Failed
    ) || matches!(
        verification.build.status,
        codeforge_protocol::VerificationStatus::Failed
    ) || matches!(
        verification.tests.status,
        codeforge_protocol::VerificationStatus::Failed
    ) {
        anyhow::bail!("verification failure");
    }
    match (comparison.as_ref(), args.fail_on.as_str()) {
        (Some(comparison), "new") if !comparison.new.is_empty() => {
            anyhow::bail!("new regressions");
        }
        (Some(_), "none") => {}
        (Some(_), "any") if !report.diagnostics.is_empty() => {
            anyhow::bail!("findings");
        }
        (Some(_), "new" | "any") => {}
        (None, _) if !report.diagnostics.is_empty() => {
            anyhow::bail!("findings");
        }
        (None, "new" | "any" | "none") => {}
        (_, policy) => {
            anyhow::bail!("invalid --fail-on policy: {policy}");
        }
    }
    Ok(())
}

async fn fleet(args: FleetArgs, cancellation: CancellationToken) -> Result<()> {
    if let FleetSubcommand::Doctor(args) = &args.command {
        return fleet_doctor(args).await;
    }
    if let FleetSubcommand::Baseline(args) = &args.command {
        return fleet_baseline_report(args).await;
    }
    let (operation, run_args) = match &args.command {
        FleetSubcommand::Audit(args) => (FleetOperation::Audit, args),
        FleetSubcommand::Format(args) => (FleetOperation::Format, args),
        FleetSubcommand::Review(args) => (FleetOperation::Review, args),
        FleetSubcommand::Refactor(args) => (FleetOperation::Refactor, args),
        FleetSubcommand::Optimize(args) => (FleetOperation::Optimize, args),
        FleetSubcommand::Verify(args) => (FleetOperation::Verify, args),
        FleetSubcommand::Report(args) => (FleetOperation::Report, args),
        FleetSubcommand::Doctor(_) | FleetSubcommand::Baseline(_) => unreachable!(),
    };
    if run_args.dry_run && run_args.apply {
        anyhow::bail!("conflicting flags: --dry-run and --apply");
    }
    let config = FleetConfig::load(&run_args.config)
        .with_context(|| format!("configuration failure: {}", run_args.config.display()))?;
    let mut options = FleetRunOptions::new(operation);
    options.risk = parse_risk(&run_args.risk)?;
    options.dry_run = run_args.dry_run || !(run_args.apply || run_args.open_pr);
    options.apply = run_args.apply || run_args.open_pr;
    options.open_pr = run_args.open_pr;
    options.require_benchmark = run_args.require_benchmark;
    options.allow_protected = run_args.allow_protected;
    options.allow_dirty = run_args.allow_dirty;
    options.include_external = run_args.external;
    options.benchmark_samples = run_args.samples;
    options.report_dir = run_args.report_dir.clone();
    let summary = FleetRunner::new(config)
        .with_cancellation(cancellation)
        .run(options)
        .await?;
    print_fleet_summary(&summary, run_args.json, run_args.sarif)?;
    fleet_exit(&summary)
}

async fn fleet_doctor(args: &FleetDoctorArgs) -> Result<()> {
    let config = FleetConfig::load(&args.config)?;
    let mut reports = Vec::new();
    for repository in config.repositories()? {
        let report = Doctor::scan(&repository.path).await;
        reports.push(serde_json::json!({
            "repository": repository.name,
            "path": repository.path,
            "entries": report.entries,
            "gaps": report.gaps,
        }));
    }
    if args.json {
        print_json(&reports)?;
    } else {
        for report in reports {
            let repository = report["repository"].as_str().unwrap_or_default();
            display_line!("## {repository}");
            let entries = report["entries"].as_array().cloned().unwrap_or_default();
            for entry in entries {
                display_line!(
                    "  {:<24} {}",
                    entry["tool"].as_str().unwrap_or_default(),
                    entry["status"].as_str().unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}

async fn fleet_baseline_report(args: &FleetBaselineArgs) -> Result<()> {
    let FleetBaselineSubcommand::Report(report_args) = &args.command;
    let _config = FleetConfig::load(&report_args.config)?;
    let store = BaselineStore::load(&report_args.baseline)?;
    let rows = store.precision_stats();
    let summary = serde_json::json!({
        "entries": store.entries().len(),
        "precision": rows,
    });
    if report_args.json {
        print_json(&summary)?;
    } else {
        display_line!("Baseline entries: {}", store.entries().len());
        print_precision_rows(&rows);
    }
    Ok(())
}

fn print_fleet_summary(
    summary: &codeforge_protocol::FleetRunSummary,
    json: bool,
    sarif: bool,
) -> Result<()> {
    if sarif {
        let diagnostics = fleet_diagnostics(summary)?;
        print_json(&diagnostics_to_sarif(&diagnostics))?;
    } else if json {
        print_json(summary)?;
    } else {
        display_line!("Fleet:  {}", summary.fleet_name);
        display_line!("Run:    {}", summary.run_id);
        display_line!("Status: {:?}", summary.status);
        display_line!("Execution: {:?}", summary.execution_status);
        display_line!("Findings:  {:?}", summary.finding_status);
        display_line!("Source findings: {}", summary.source_findings);
        display_line!("Tool gaps: {}", summary.tool_gaps.len());
        display_line!("Verification failures: {}", summary.verification_failures);
        display_line!("Configuration failures: {}", summary.configuration_failures);
        display_line!("Report: {}", summary.report_dir.display());
        for repository in &summary.repositories {
            display_line!(
                "  {:<24} {:<20} source={:<4} gaps={:<3} pending={}",
                repository.repository,
                format!("{:?}", repository.status),
                repository.source_findings.max(repository.findings),
                repository.tool_gaps.len(),
                repository.pending_transformations
            );
            if let Some(report) = &repository.report_path {
                display_line!("    report: {}", report.display());
            }
            if !repository.message.is_empty() {
                display_line!("    {}", repository.message);
            }
        }
    }
    Ok(())
}

fn fleet_diagnostics(
    summary: &codeforge_protocol::FleetRunSummary,
) -> Result<Vec<codeforge_protocol::Diagnostic>> {
    let mut diagnostics = Vec::new();
    for repository in &summary.repositories {
        let Some(evidence) = &repository.evidence else {
            continue;
        };
        let report = evidence.report_dir.join("report.json");
        if !report.is_file() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(report)?)?;
        if let Some(items) = value.get("diagnostics") {
            diagnostics.extend(
                serde_json::from_value::<Vec<codeforge_protocol::Diagnostic>>(items.clone())?,
            );
        }
    }
    Ok(diagnostics)
}

fn fleet_exit(summary: &codeforge_protocol::FleetRunSummary) -> Result<()> {
    use codeforge_protocol::RepoRunStatus;
    if summary.repositories.is_empty() {
        anyhow::bail!("configuration failure: no repositories were scheduled");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::VerificationFailure)
    {
        anyhow::bail!("verification failure in fleet run");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::MissingTool)
    {
        anyhow::bail!("missing tool in fleet run");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::SafetyRefusal)
    {
        anyhow::bail!("safety policy refusal in fleet run");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::TransformationFailure)
    {
        anyhow::bail!("transformation failure in fleet run");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::ConfigurationFailure)
    {
        anyhow::bail!("configuration failure in fleet run");
    }
    if summary
        .repositories
        .iter()
        .any(|repo| repo.status == RepoRunStatus::Findings)
    {
        anyhow::bail!("findings in fleet run");
    }
    Ok(())
}

fn parse_risk(value: &str) -> Result<codeforge_protocol::RiskLevel> {
    match value.to_ascii_lowercase().as_str() {
        "low" => Ok(codeforge_protocol::RiskLevel::Low),
        "medium" => Ok(codeforge_protocol::RiskLevel::Medium),
        "high" => Ok(codeforge_protocol::RiskLevel::High),
        "very-high" | "very_high" => Ok(codeforge_protocol::RiskLevel::VeryHigh),
        other => anyhow::bail!("invalid risk level: {other}"),
    }
}

fn open(path: &Path) -> Result<CodeForgeEngine> {
    CodeForgeEngine::open(path).with_context(|| format!("cannot open {}", path.display()))
}

fn resolve_cli_path(root: &std::path::Path, path: &std::path::Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if root.join(path).exists() {
        root.join(path)
    } else if let Ok(current_dir) = std::env::current_dir() {
        current_dir.join(path)
    } else {
        root.join(path)
    }
}

fn review_options(args: &CommonArgs) -> ReviewOptions {
    ReviewOptions {
        languages: args
            .languages
            .iter()
            .filter_map(|language| Language::from_name(language).ok())
            .collect(),
        changed_only: args.changed,
        include_external: args.external,
    }
}

fn filter_diagnostics(
    diagnostics: Vec<codeforge_protocol::Diagnostic>,
    engines: &[String],
) -> Vec<codeforge_protocol::Diagnostic> {
    if engines.is_empty() {
        return diagnostics;
    }
    diagnostics
        .into_iter()
        .filter(|diagnostic| {
            engines.iter().any(|engine| {
                diagnostic
                    .engine
                    .to_ascii_lowercase()
                    .contains(&engine.to_ascii_lowercase())
            })
        })
        .collect()
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&display_value(value)?)?);
    Ok(())
}

trait SeverityLabel {
    fn severity_label(&self) -> &'static str;
}

impl SeverityLabel for codeforge_protocol::Diagnostic {
    fn severity_label(&self) -> &'static str {
        match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ADR-0023 decision 3: the signal source is injectable, so the wiring
    // "signal fires => token cancelled" is pinned without a real Ctrl-C.
    #[tokio::test]
    async fn a_fired_signal_cancels_the_token() {
        let token = CancellationToken::new();
        // A signal that resolves right away stands in for a fired Ctrl-C.
        cancel_token_on(token.clone(), async { Ok::<(), ()>(()) }).await;
        assert!(
            token.is_cancelled(),
            "a completed signal must cancel the token"
        );
    }

    #[tokio::test]
    async fn an_unfired_signal_leaves_the_token_running() {
        let token = CancellationToken::new();
        let pending = std::future::pending::<()>();
        // A signal that never fires must not cancel; bound it so the test ends.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(20), {
            cancel_token_on(token.clone(), pending)
        })
        .await;
        assert!(!token.is_cancelled(), "no signal means no cancellation");
    }

    // ADR-0023 decision 2: a user interruption is distinct from a verification
    // failure, so the cancelled branch must precede the "verification" branch.
    #[test]
    fn a_cancelled_operation_maps_to_its_own_exit_code() {
        let cancelled = anyhow::anyhow!("verification build was cancelled before completion");
        assert_eq!(
            exit_code_for(&cancelled),
            7,
            "a cancellation must not be reported as a verification failure (2)"
        );
        let verification_failure = anyhow::anyhow!("verification failed: tests did not pass");
        assert_eq!(exit_code_for(&verification_failure), 2);
    }

    #[tokio::test]
    async fn verify_observes_a_signal_while_the_command_runs() {
        // Keep explicit grants inside a test subprocess so concurrent CLI
        // tests retain their own host permissions.
        let Some(root) = std::env::var_os("ERGONDESU_TEST_VERIFY_SIGNAL") else {
            let temp = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .envs(codeforge_protocol::spawn::inherited_environment_allowlist())
                .env("ERGONDESU_TEST_VERIFY_SIGNAL", temp.path())
                .env("ERGONDESU_ALLOW_EXECUTE", "1")
                .env("ERGONDESU_ALLOW_PROGRAMS", "python")
                .env("ERGONDESU_GRANT_WORKSPACES", temp.path())
                .args([
                    "--exact",
                    "tests::verify_observes_a_signal_while_the_command_runs",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("\"cancelled\""), "{stdout}");
            return;
        };
        let root = PathBuf::from(root);
        std::fs::write(
            root.join(".codeforge.toml"),
            r#"[commands.test]
program = "python"
args = ["-c", "from pathlib import Path; import time; Path('running').touch(); time.sleep(30)"]
"#,
        )
        .unwrap();
        let Command::Verify(args) =
            Cli::parse_from(["ergondesu", "verify", root.to_str().unwrap(), "--json"]).command
        else {
            unreachable!()
        };
        let token = CancellationToken::new();
        let (result, ()) = tokio::join!(verify(args, token.clone()), async {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while !root.join("running").exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("a live verification process");
            cancel_token_on(token, async { Ok::<(), ()>(()) }).await;
        });
        assert_eq!(exit_code_for(&result.unwrap_err()), 7);
    }
}
