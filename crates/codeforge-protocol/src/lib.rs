//! Stable data contracts shared by the daemon, CLI, desktop app, and engine workers.
//!
//! The protocol deliberately does not unify language ASTs. It only standardizes
//! workspace metadata, diagnostics, transformations, verification, benchmarks,
//! tasks, engine capabilities, and plugin identity.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod adapter_v1;
pub mod redaction;

pub type Result<T, E = ProtocolError> = std::result::Result<T, E>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    pub priority: i32,
    pub status: TaskStatus,
    pub submitted_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
    TimedOut,
}

pub mod path;
pub mod policy;
pub mod spawn;

pub use cancellation::CancellationToken;

mod cancellation;
mod timestamp;

pub use timestamp::{Timestamp, TimestampParseError};

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("unsupported language: {0}")]
    UnsupportedLanguage(String),
    #[error("invalid source range: start {start} is after end {end}")]
    InvalidRange { start: usize, end: usize },
    #[error("invalid SARIF document: {0}")]
    InvalidSarif(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Semantic version of CodeForge's built-in rule behavior and fingerprints.
/// This is independent from the software package version.
pub const RULE_SEMANTICS_VERSION: &str = "1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Python,
    Rust,
    C,
    JavaScript,
    TypeScript,
    Java,
    Go,
    Dart,
    PowerShell,
    Markdown,
    Json,
    Yaml,
    Toml,
    Html,
    Css,
}

impl Language {
    pub const ALL: [Self; 15] = [
        Self::Python,
        Self::Rust,
        Self::C,
        Self::JavaScript,
        Self::TypeScript,
        Self::Java,
        Self::Go,
        Self::Dart,
        Self::PowerShell,
        Self::Markdown,
        Self::Json,
        Self::Yaml,
        Self::Toml,
        Self::Html,
        Self::Css,
    ];

    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "py" | "pyi" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            "c" | "h" => Some(Self::C),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "java" => Some(Self::Java),
            "go" => Some(Self::Go),
            "dart" => Some(Self::Dart),
            "ps1" | "psm1" | "psd1" => Some(Self::PowerShell),
            "md" | "markdown" => Some(Self::Markdown),
            "json" | "jsonc" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            "toml" => Some(Self::Toml),
            "html" | "htm" => Some(Self::Html),
            "css" | "scss" => Some(Self::Css),
            _ => None,
        }
    }

    pub fn from_name(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "python" | "py" => Ok(Self::Python),
            "rust" | "rs" => Ok(Self::Rust),
            "c" | "clang" => Ok(Self::C),
            "javascript" | "js" | "jsx" => Ok(Self::JavaScript),
            "typescript" | "ts" | "tsx" => Ok(Self::TypeScript),
            "java" => Ok(Self::Java),
            "go" | "golang" => Ok(Self::Go),
            "dart" | "flutter" => Ok(Self::Dart),
            "powershell" | "pwsh" | "ps" => Ok(Self::PowerShell),
            "markdown" | "md" => Ok(Self::Markdown),
            "json" | "jsonc" => Ok(Self::Json),
            "yaml" | "yml" => Ok(Self::Yaml),
            "toml" => Ok(Self::Toml),
            "html" => Ok(Self::Html),
            "css" => Ok(Self::Css),
            other => Err(ProtocolError::UnsupportedLanguage(other.to_owned())),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Rust => "rust",
            Self::C => "c",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Java => "java",
            Self::Go => "go",
            Self::Dart => "dart",
            Self::PowerShell => "powershell",
            Self::Markdown => "markdown",
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            Self::Html => "html",
            Self::Css => "css",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Python => "Python",
            Self::Rust => "Rust",
            Self::C => "C",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Java => "Java",
            Self::Go => "Go",
            Self::Dart => "Dart / Flutter",
            Self::PowerShell => "PowerShell",
            Self::Markdown => "Markdown",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Html => "HTML",
            Self::Css => "CSS",
        }
    }

    pub fn source_glob(self) -> &'static str {
        match self {
            Self::Python => "**/*.py",
            Self::Rust => "**/*.rs",
            Self::C => "**/*.{c,h}",
            Self::JavaScript => "**/*.{js,mjs,cjs,jsx}",
            Self::TypeScript => "**/*.{ts,tsx,mts,cts}",
            Self::Java => "**/*.java",
            Self::Go => "**/*.go",
            Self::Dart => "**/*.dart",
            Self::PowerShell => "**/*.{ps1,psm1,psd1}",
            Self::Markdown => "**/*.{md,markdown}",
            Self::Json => "**/*.{json,jsonc}",
            Self::Yaml => "**/*.{yaml,yml}",
            Self::Toml => "**/*.toml",
            Self::Html => "**/*.{html,htm}",
            Self::Css => "**/*.{css,scss}",
        }
    }

    pub const fn is_code(self) -> bool {
        matches!(
            self,
            Self::Python
                | Self::Rust
                | Self::C
                | Self::JavaScript
                | Self::TypeScript
                | Self::Java
                | Self::Go
                | Self::Dart
                | Self::PowerShell
        )
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Hint,
    Info,
    Warning,
    Error,
}

impl Severity {
    pub const fn rank(self) -> u8 {
        match self {
            Self::Hint => 0,
            Self::Info => 1,
            Self::Warning => 2,
            Self::Error => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Correctness,
    Performance,
    Security,
    Maintainability,
    Complexity,
    Style,
    DeadCode,
    ApiMisuse,
    Concurrency,
    Memory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum SourceContext {
    #[default]
    Production,
    Test,
    Benchmark,
    Fixture,
    Generated,
    BuildScript,
    Config,
    Vendor,
}

impl SourceContext {
    pub fn classify(path: &Path, source: &str) -> Self {
        Self::classify_at(path, source, source.len())
    }

    pub fn classify_at(path: &Path, source: &str, offset: usize) -> Self {
        let normalized = path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if normalized.contains("/vendor/") || normalized.contains("/third_party/") {
            return Self::Vendor;
        }
        if normalized.contains("/generated/") || normalized.ends_with(".g.dart") {
            return Self::Generated;
        }
        if normalized.contains("/windows/runner/")
            || normalized.contains("/linux/runner/")
            || normalized.contains("/macos/runner/")
            || normalized.contains("/flutter/")
            || normalized.contains("generated_plugin_registrant")
        {
            return Self::Generated;
        }
        if normalized.contains("/fixtures/") || normalized.contains("/fixture/") {
            return Self::Fixture;
        }
        if normalized.contains("/benches/")
            || normalized.contains("/benchmarks/")
            || normalized.contains("/bench/")
        {
            return Self::Benchmark;
        }
        if normalized.contains("/tests/")
            || normalized.contains("/test/")
            || normalized.ends_with("_test.rs")
            || normalized.ends_with("_tests.rs")
            || normalized.ends_with("tests.rs")
            || normalized.ends_with(".test.ts")
            || normalized.ends_with(".test.tsx")
            || normalized.ends_with(".test.js")
        {
            return Self::Test;
        }
        let prefix = &source[..offset.min(source.len())];
        if prefix.contains("#[cfg(test)]") || prefix.contains("mod tests") {
            return Self::Test;
        }
        if normalized.ends_with("build.rs") || normalized.ends_with("build.gradle") {
            return Self::BuildScript;
        }
        if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("toml" | "json" | "jsonc" | "yaml" | "yml")
        ) {
            return Self::Config;
        }
        Self::Production
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FindingDisposition {
    #[default]
    Unreviewed,
    Accepted,
    FalsePositive,
    HumanReview,
    Fixed,
}

impl FindingDisposition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreviewed => "unreviewed",
            Self::Accepted => "accepted",
            Self::FalsePositive => "false_positive",
            Self::HumanReview => "human_review",
            Self::Fixed => "fixed",
        }
    }

    pub const fn requires_reason(self) -> bool {
        matches!(self, Self::Accepted | Self::FalsePositive)
    }
}

impl fmt::Display for FindingDisposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FindingLifecycle {
    #[default]
    Active,
    Stale,
    Resolved,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BaselineMatchKind {
    New,
    Exact,
    Structural,
    ContextRelocated,
    Ambiguous,
    #[default]
    Known,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Complete,
    Partial,
    #[default]
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    #[default]
    Clean,
    Findings,
    NewRegressions,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    VeryHigh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransformationClass {
    #[default]
    StyleOnly,
    SafeAstFix,
    DeadCode,
    ComplexityReduction,
    ApiRefactor,
    PerformanceCandidate,
    ArchitectureChange,
    DependencyUpdate,
}

impl TransformationClass {
    pub const fn default_risk(self) -> RiskLevel {
        match self {
            Self::StyleOnly | Self::SafeAstFix => RiskLevel::Low,
            Self::DeadCode | Self::ComplexityReduction => RiskLevel::Medium,
            Self::ApiRefactor | Self::PerformanceCandidate => RiskLevel::High,
            Self::ArchitectureChange => RiskLevel::VeryHigh,
            Self::DependencyUpdate => RiskLevel::VeryHigh,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StyleOnly => "STYLE_ONLY",
            Self::SafeAstFix => "SAFE_AST_FIX",
            Self::DeadCode => "DEAD_CODE",
            Self::ComplexityReduction => "COMPLEXITY_REDUCTION",
            Self::ApiRefactor => "API_REFACTOR",
            Self::PerformanceCandidate => "PERFORMANCE_CANDIDATE",
            Self::ArchitectureChange => "ARCHITECTURE_CHANGE",
            Self::DependencyUpdate => "DEPENDENCY_UPDATE",
        }
    }

    pub const fn is_permitted_by(self, risk: RiskLevel) -> bool {
        matches!(
            (risk, self),
            (RiskLevel::Low, Self::StyleOnly | Self::SafeAstFix)
                | (
                    RiskLevel::Medium,
                    Self::StyleOnly | Self::SafeAstFix | Self::DeadCode | Self::ComplexityReduction
                )
                | (
                    RiskLevel::High,
                    Self::StyleOnly
                        | Self::SafeAstFix
                        | Self::DeadCode
                        | Self::ComplexityReduction
                        | Self::ApiRefactor
                        | Self::PerformanceCandidate
                )
                | (RiskLevel::VeryHigh, _)
        )
    }
}

impl fmt::Display for TransformationClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRange {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

impl SourceRange {
    pub fn new(
        start_byte: usize,
        end_byte: usize,
        start_line: usize,
        start_column: usize,
        end_line: usize,
        end_column: usize,
    ) -> Result<Self> {
        if start_byte > end_byte {
            return Err(ProtocolError::InvalidRange {
                start: start_byte,
                end: end_byte,
            });
        }
        Ok(Self {
            start_byte,
            end_byte,
            start_line,
            start_column,
            end_line,
            end_column,
        })
    }

    pub fn from_offsets(source: &str, start_byte: usize, end_byte: usize) -> Result<Self> {
        if start_byte > end_byte || end_byte > source.len() {
            return Err(ProtocolError::InvalidRange {
                start: start_byte,
                end: end_byte,
            });
        }
        let (start_line, start_column) = line_column(source, start_byte);
        let (end_line, end_column) = line_column(source, end_byte);
        Self::new(
            start_byte,
            end_byte,
            start_line,
            start_column,
            end_line,
            end_column,
        )
    }
}

fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let bounded = offset.min(source.len());
    let prefix = &source[..bounded];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map_or(0, |index| index + 1);
    let column = prefix[line_start..].chars().count() + 1;
    (line, column)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub range: SourceRange,
    pub replacement: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fix {
    pub id: String,
    pub title: String,
    pub edits: Vec<TextEdit>,
    #[serde(default)]
    pub safe: bool,
}

impl Fix {
    pub fn new(title: impl Into<String>, edits: Vec<TextEdit>, safe: bool) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            edits,
            safe,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub id: String,
    pub engine: String,
    pub language: Language,
    pub rule_id: String,
    pub severity: Severity,
    pub category: DiagnosticCategory,
    pub confidence: Confidence,
    pub file: PathBuf,
    pub range: SourceRange,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub fixes: Vec<Fix>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transformation_class: Option<TransformationClass>,
    #[serde(default)]
    pub safe_fix_available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codeforge_rule_id: Option<String>,
    #[serde(default)]
    pub source_context: SourceContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_version: Option<String>,
    #[serde(default)]
    pub disposition: FindingDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<Timestamp>,
}

impl Diagnostic {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: impl Into<String>,
        language: Language,
        rule_id: impl Into<String>,
        severity: Severity,
        category: DiagnosticCategory,
        confidence: Confidence,
        file: PathBuf,
        range: SourceRange,
        message: impl Into<String>,
    ) -> Self {
        let engine = engine.into();
        Self {
            id: Uuid::new_v4().to_string(),
            engine: engine.clone(),
            language,
            rule_id: rule_id.into(),
            severity,
            category,
            confidence,
            file,
            range,
            message: message.into(),
            explanation: None,
            source: None,
            fixes: Vec::new(),
            tags: Vec::new(),
            transformation_class: None,
            safe_fix_available: false,
            evidence: Vec::new(),
            producer: Some(engine),
            producer_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            native_rule_id: None,
            codeforge_rule_id: None,
            source_context: SourceContext::Production,
            symbol: None,
            rule_version: Some(RULE_SEMANTICS_VERSION.to_owned()),
            disposition: FindingDisposition::Unreviewed,
            disposition_reason: None,
            reviewed_at: None,
        }
    }

    pub fn with_fix(mut self, fix: Fix) -> Self {
        self.safe_fix_available |= fix.safe;
        self.fixes.push(fix);
        self
    }

    pub fn with_transformation_class(mut self, class: TransformationClass) -> Self {
        self.transformation_class = Some(class);
        self
    }

    pub fn with_evidence(mut self, evidence: impl Into<String>) -> Self {
        self.evidence.push(evidence.into());
        self
    }

    pub fn with_native_rule(mut self, rule_id: impl Into<String>) -> Self {
        self.native_rule_id = Some(rule_id.into());
        self
    }

    pub fn with_codeforge_rule(mut self, rule_id: impl Into<String>) -> Self {
        self.codeforge_rule_id = Some(rule_id.into());
        self
    }

    pub fn with_codeforge_rule_placeholder(mut self) -> Self {
        self.codeforge_rule_id = Some(self.rule_id.clone());
        self
    }

    pub fn with_source_context(mut self, context: SourceContext) -> Self {
        self.source_context = context;
        self
    }

    pub fn with_symbol(mut self, symbol: impl Into<String>) -> Self {
        self.symbol = Some(symbol.into());
        self
    }

    pub fn with_disposition(
        mut self,
        disposition: FindingDisposition,
        reason: Option<String>,
    ) -> Self {
        self.disposition = disposition;
        self.disposition_reason = reason;
        self.reviewed_at = Some(Timestamp::now());
        self
    }

    pub fn with_explanation(mut self, explanation: impl Into<String>) -> Self {
        self.explanation = Some(explanation.into());
        self
    }

    pub fn dedup_key(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.language,
            self.file.to_string_lossy(),
            self.range.start_byte,
            self.rule_id,
            self.message.to_ascii_lowercase()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEdit {
    pub file: PathBuf,
    pub edits: Vec<TextEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transformation {
    pub id: String,
    pub engine: String,
    pub language: Language,
    pub title: String,
    pub description: String,
    pub files: Vec<PathBuf>,
    pub edits: Vec<FileEdit>,
    #[serde(default)]
    pub preconditions: Vec<String>,
    pub risk_level: RiskLevel,
    #[serde(default)]
    pub transformation_class: TransformationClass,
    pub reversible: bool,
}

impl Transformation {
    pub fn new(
        engine: impl Into<String>,
        language: Language,
        title: impl Into<String>,
        description: impl Into<String>,
        edits: Vec<FileEdit>,
    ) -> Self {
        let files = edits.iter().map(|edit| edit.file.clone()).collect();
        Self {
            id: Uuid::new_v4().to_string(),
            engine: engine.into(),
            language,
            title: title.into(),
            description: description.into(),
            files,
            edits,
            preconditions: Vec::new(),
            risk_level: RiskLevel::Low,
            transformation_class: TransformationClass::StyleOnly,
            reversible: true,
        }
    }

    pub fn with_class(mut self, class: TransformationClass) -> Self {
        self.transformation_class = class;
        self.risk_level = class.default_risk();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatch {
    pub file: PathBuf,
    pub before_hash: String,
    pub after_hash: String,
    pub additions: usize,
    pub deletions: usize,
    pub unified_diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    pub id: String,
    pub transformation_ids: Vec<String>,
    pub files: Vec<FilePatch>,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    NotRun,
    Passed,
    Failed,
    Unavailable,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCheck {
    pub status: VerificationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u128>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
}

impl VerificationCheck {
    pub fn not_run() -> Self {
        Self {
            status: VerificationStatus::NotRun,
            message: None,
            duration_ms: None,
            command: None,
        }
    }

    pub fn passed(message: impl Into<String>, duration_ms: u128) -> Self {
        Self {
            status: VerificationStatus::Passed,
            message: Some(message.into()),
            duration_ms: Some(duration_ms),
            command: None,
        }
    }

    pub fn failed(message: impl Into<String>, duration_ms: u128) -> Self {
        Self {
            status: VerificationStatus::Failed,
            message: Some(message.into()),
            duration_ms: Some(duration_ms),
            command: None,
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: VerificationStatus::Unavailable,
            message: Some(message.into()),
            duration_ms: None,
            command: None,
        }
    }

    pub fn skipped(message: impl Into<String>) -> Self {
        Self {
            status: VerificationStatus::Skipped,
            message: Some(message.into()),
            duration_ms: None,
            command: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    pub syntax: VerificationCheck,
    pub typecheck: VerificationCheck,
    pub build: VerificationCheck,
    pub tests: VerificationCheck,
    pub fuzz: VerificationCheck,
    pub differential: VerificationCheck,
    pub equivalence: VerificationCheck,
    pub benchmark: VerificationCheck,
}

impl Default for VerificationResult {
    fn default() -> Self {
        Self {
            syntax: VerificationCheck::not_run(),
            typecheck: VerificationCheck::not_run(),
            build: VerificationCheck::not_run(),
            tests: VerificationCheck::not_run(),
            fuzz: VerificationCheck::not_run(),
            differential: VerificationCheck::not_run(),
            equivalence: VerificationCheck::not_run(),
            benchmark: VerificationCheck::not_run(),
        }
    }
}

impl VerificationResult {
    /// Whether this result satisfies the implicit apply gate.
    ///
    /// Syntax, build and tests are required: each must be `Passed`, or
    /// explicitly `Skipped` by an operator who consciously declined the check.
    /// `NotRun` and `Unavailable` never satisfy a required slot. The optional
    /// slots (typecheck, fuzz, differential, equivalence, benchmark) only veto
    /// on `Failed`.
    pub fn accepted(&self) -> bool {
        self.syntax.status == VerificationStatus::Passed
            && matches!(
                self.build.status,
                VerificationStatus::Passed | VerificationStatus::Skipped
            )
            && matches!(
                self.tests.status,
                VerificationStatus::Passed | VerificationStatus::Skipped
            )
            && self.typecheck.status != VerificationStatus::Failed
            && self.fuzz.status != VerificationStatus::Failed
            && self.differential.status != VerificationStatus::Failed
            && self.equivalence.status != VerificationStatus::Failed
            && self.benchmark.status != VerificationStatus::Failed
    }

    pub fn evidence_level(&self) -> EvidenceLevel {
        if self.equivalence.status == VerificationStatus::Passed {
            EvidenceLevel::Verified
        } else if self.tests.status == VerificationStatus::Passed {
            EvidenceLevel::Tested
        } else if self.benchmark.status == VerificationStatus::Passed {
            EvidenceLevel::Benchmarked
        } else if self.build.status == VerificationStatus::Passed {
            EvidenceLevel::Compiled
        } else if self.syntax.status == VerificationStatus::Passed {
            EvidenceLevel::Heuristic
        } else {
            EvidenceLevel::Unverified
        }
    }

    /// Every evidence category as its own entry, with the verification slot that
    /// produced it.
    ///
    /// [`Self::evidence_level`] folds all of these into one label by precedence,
    /// which ADR-0005 decision 1 forbids for any reported conclusion: it turns an
    /// unverified run into `Compiled`. This method never folds — a slot feeding a
    /// category gets its own entry, and categories no slot produces are listed
    /// with the reason they are absent, so a consumer can see what was *not*
    /// verified instead of inferring it.
    pub fn categories(&self) -> Vec<CategoryEvidence> {
        DetailedVerificationResult::from(self.clone()).categories()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailedVerificationCheck {
    pub status: VerificationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u128>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Exit code of the executed command. `None` when no process ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Stable outcome token binding the check to an execution: `timeout`,
    /// `unavailable`, `denied`, or `cancelled`. `None` for a plain run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl DetailedVerificationCheck {
    pub fn not_run() -> Self {
        Self {
            status: VerificationStatus::NotRun,
            message: None,
            duration_ms: None,
            command: None,
            exit_code: None,
            reason: None,
        }
    }

    pub fn passed(message: impl Into<String>, duration_ms: u128) -> Self {
        Self {
            status: VerificationStatus::Passed,
            message: Some(message.into()),
            duration_ms: Some(duration_ms),
            command: None,
            exit_code: Some(0),
            reason: None,
        }
    }

    pub fn failed(message: impl Into<String>, duration_ms: u128) -> Self {
        Self {
            status: VerificationStatus::Failed,
            message: Some(message.into()),
            duration_ms: Some(duration_ms),
            command: None,
            exit_code: None,
            reason: None,
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: VerificationStatus::Unavailable,
            message: Some(message.into()),
            duration_ms: None,
            command: None,
            exit_code: None,
            reason: Some("unavailable".to_owned()),
        }
    }

    pub fn skipped(message: impl Into<String>) -> Self {
        Self {
            status: VerificationStatus::Skipped,
            message: Some(message.into()),
            duration_ms: None,
            command: None,
            exit_code: None,
            reason: Some("skipped".to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailedVerificationResult {
    pub syntax: DetailedVerificationCheck,
    pub typecheck: DetailedVerificationCheck,
    pub build: DetailedVerificationCheck,
    pub tests: DetailedVerificationCheck,
    pub fuzz: DetailedVerificationCheck,
    pub differential: DetailedVerificationCheck,
    pub equivalence: DetailedVerificationCheck,
    pub benchmark: DetailedVerificationCheck,
}

impl Default for DetailedVerificationResult {
    fn default() -> Self {
        Self {
            syntax: DetailedVerificationCheck::not_run(),
            typecheck: DetailedVerificationCheck::not_run(),
            build: DetailedVerificationCheck::not_run(),
            tests: DetailedVerificationCheck::not_run(),
            fuzz: DetailedVerificationCheck::not_run(),
            differential: DetailedVerificationCheck::not_run(),
            equivalence: DetailedVerificationCheck::not_run(),
            benchmark: DetailedVerificationCheck::not_run(),
        }
    }
}

impl DetailedVerificationResult {
    pub fn accepted(&self) -> bool {
        VerificationResult::from(self.clone()).accepted()
    }
    pub fn evidence_level(&self) -> EvidenceLevel {
        VerificationResult::from(self.clone()).evidence_level()
    }
    pub fn categories(&self) -> Vec<CategoryEvidence> {
        let mut entries = Vec::with_capacity(EvidenceCategory::ALL.len() + 2);
        let mut from_slot =
            |category: EvidenceCategory, slot: &str, check: &DetailedVerificationCheck| {
                entries.push(CategoryEvidence {
                    category,
                    slot: Some(slot.to_owned()),
                    status: check.status,
                    reason: check.reason.clone(),
                });
            };
        from_slot(EvidenceCategory::StaticAnalysis, "syntax", &self.syntax);
        from_slot(
            EvidenceCategory::StaticAnalysis,
            "typecheck",
            &self.typecheck,
        );
        from_slot(EvidenceCategory::StaticAnalysis, "fuzz", &self.fuzz);
        from_slot(EvidenceCategory::CompilerVerified, "build", &self.build);
        from_slot(EvidenceCategory::TestVerified, "tests", &self.tests);
        from_slot(
            EvidenceCategory::DifferentialVerified,
            "differential",
            &self.differential,
        );
        from_slot(
            EvidenceCategory::EquivalenceVerified,
            "equivalence",
            &self.equivalence,
        );
        from_slot(
            EvidenceCategory::BenchmarkEvidence,
            "benchmark",
            &self.benchmark,
        );
        entries.push(CategoryEvidence::unproduced(
            EvidenceCategory::Heuristic,
            "no verification slot produces heuristic evidence; heuristic provenance \
             is reported by the analysis tools that produced it",
        ));
        if !entries
            .iter()
            .any(|entry| entry.status == VerificationStatus::Passed)
        {
            entries.push(CategoryEvidence::unproduced(
                EvidenceCategory::Unverified,
                "no verification slot reported a pass",
            ));
        }
        entries
    }
}

impl From<VerificationCheck> for DetailedVerificationCheck {
    fn from(value: VerificationCheck) -> Self {
        Self {
            status: value.status,
            message: value.message,
            duration_ms: value.duration_ms,
            command: value.command,
            reason: match value.status {
                VerificationStatus::Skipped => Some("skipped".into()),
                VerificationStatus::Unavailable => Some("unavailable".into()),
                _ => None,
            },
            exit_code: None,
        }
    }
}
impl From<VerificationResult> for DetailedVerificationResult {
    fn from(value: VerificationResult) -> Self {
        Self {
            syntax: value.syntax.into(),
            typecheck: value.typecheck.into(),
            build: value.build.into(),
            tests: value.tests.into(),
            fuzz: value.fuzz.into(),
            differential: value.differential.into(),
            equivalence: value.equivalence.into(),
            benchmark: value.benchmark.into(),
        }
    }
}

impl From<DetailedVerificationCheck> for VerificationCheck {
    fn from(value: DetailedVerificationCheck) -> Self {
        Self {
            status: value.status,
            message: value.message,
            duration_ms: value.duration_ms,
            command: value.command,
        }
    }
}
impl From<DetailedVerificationResult> for VerificationResult {
    fn from(value: DetailedVerificationResult) -> Self {
        Self {
            syntax: value.syntax.into(),
            typecheck: value.typecheck.into(),
            build: value.build.into(),
            tests: value.tests.into(),
            fuzz: value.fuzz.into(),
            differential: value.differential.into(),
            equivalence: value.equivalence.into(),
            benchmark: value.benchmark.into(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationEvidence {
    pub syntax: VerificationStatus,
    pub compiled: VerificationStatus,
    pub tested: VerificationStatus,
    pub benchmarked: VerificationStatus,
    pub equivalence: VerificationStatus,
}

impl VerificationEvidence {
    pub fn from_result(result: &VerificationResult) -> Self {
        Self {
            syntax: result.syntax.status,
            compiled: result.build.status,
            tested: result.tests.status,
            benchmarked: result.benchmark.status,
            equivalence: result.equivalence.status,
        }
    }

    pub fn levels(&self) -> Vec<EvidenceLevel> {
        let mut levels = Vec::new();
        if self.equivalence == VerificationStatus::Passed {
            levels.push(EvidenceLevel::Verified);
        }
        if self.tested == VerificationStatus::Passed {
            levels.push(EvidenceLevel::Tested);
        }
        if self.benchmarked == VerificationStatus::Passed {
            levels.push(EvidenceLevel::Benchmarked);
        }
        if self.compiled == VerificationStatus::Passed {
            levels.push(EvidenceLevel::Compiled);
        }
        if self.syntax == VerificationStatus::Passed {
            levels.push(EvidenceLevel::Heuristic);
        }
        if levels.is_empty() {
            levels.push(EvidenceLevel::Unverified);
        }
        levels
    }
}

/// A single folded label, kept only for existing consumers.
///
/// [`VerificationResult::evidence_level`] picks one of these by precedence, which
/// reports an unverified run as `Compiled`. ADR-0005 decision 1 forbids that as a
/// reported conclusion and ADR-0010 decision 1 keeps the type but removes it as
/// the export's measure: report [`VerificationResult::categories`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceLevel {
    Benchmarked,
    Verified,
    Tested,
    Compiled,
    Heuristic,
    Unverified,
}

/// The evidence categories of ADR-0005 decision 1. They are never folded into one
/// another, ranked against each other, or substituted for one another:
/// `BenchmarkEvidence` says nothing about correctness and correctness says nothing
/// about benchmarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCategory {
    Heuristic,
    StaticAnalysis,
    CompilerVerified,
    TestVerified,
    DifferentialVerified,
    EquivalenceVerified,
    BenchmarkEvidence,
    Unverified,
}

impl EvidenceCategory {
    /// Every category in a fixed order, so that a report can list the full set and
    /// name the categories that are missing instead of omitting them.
    pub const ALL: [EvidenceCategory; 8] = [
        EvidenceCategory::Heuristic,
        EvidenceCategory::StaticAnalysis,
        EvidenceCategory::CompilerVerified,
        EvidenceCategory::TestVerified,
        EvidenceCategory::DifferentialVerified,
        EvidenceCategory::EquivalenceVerified,
        EvidenceCategory::BenchmarkEvidence,
        EvidenceCategory::Unverified,
    ];
}

/// One evidence category as produced by one verification slot, or explicitly
/// marked as not produced by any slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryEvidence {
    pub category: EvidenceCategory,
    /// The slot that produced this entry. `None` when no slot produces the
    /// category, in which case `reason` says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    pub status: VerificationStatus,
    /// Why the entry carries this status: the execution reason token
    /// (`timeout`/`unavailable`/`denied`/`cancelled`) when a slot produced it, or
    /// the absence explanation when none did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CategoryEvidence {
    fn unproduced(category: EvidenceCategory, reason: impl Into<String>) -> Self {
        Self {
            category,
            slot: None,
            status: VerificationStatus::NotRun,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimingSummary {
    pub unit: String,
    pub samples: Vec<f64>,
    pub mean: f64,
    pub median: f64,
    pub variance: f64,
    #[serde(default)]
    pub stddev: f64,
    #[serde(default)]
    pub p95: f64,
    pub min: f64,
    pub max: f64,
}

impl TimingSummary {
    pub fn from_samples(unit: impl Into<String>, mut samples: Vec<f64>) -> Self {
        samples.sort_by(f64::total_cmp);
        let count = samples.len();
        let mean = if count == 0 {
            0.0
        } else {
            samples.iter().sum::<f64>() / count as f64
        };
        let median = if count == 0 {
            0.0
        } else if count % 2 == 1 {
            samples[count / 2]
        } else {
            (samples[count / 2 - 1] + samples[count / 2]) / 2.0
        };
        let variance = if count == 0 {
            0.0
        } else {
            samples
                .iter()
                .map(|sample| (sample - mean).powi(2))
                .sum::<f64>()
                / count as f64
        };
        let p95 = percentile(&samples, 95.0);
        Self {
            unit: unit.into(),
            min: samples.first().copied().unwrap_or_default(),
            max: samples.last().copied().unwrap_or_default(),
            samples,
            mean,
            median,
            variance,
            stddev: variance.sqrt(),
            p95,
        }
    }
}

fn percentile(sorted_samples: &[f64], percentile: f64) -> f64 {
    if sorted_samples.is_empty() {
        return 0.0;
    }
    let bounded = percentile.clamp(0.0, 100.0) / 100.0;
    let position = bounded * (sorted_samples.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    if lower == upper {
        sorted_samples[lower]
    } else {
        let weight = position - lower as f64;
        sorted_samples[lower] * (1.0 - weight) + sorted_samples[upper] * weight
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkResult {
    pub metric: String,
    pub before: TimingSummary,
    pub after: TimingSummary,
    pub delta_percent: f64,
    #[serde(default = "default_warmup")]
    pub warmup: usize,
    #[serde(default = "default_sample_count")]
    pub samples: usize,
    #[serde(default)]
    pub command: Option<Vec<String>>,
    pub environment: BTreeMap<String, String>,
    #[serde(default = "default_timestamp")]
    pub timestamp: Timestamp,
}

impl BenchmarkResult {
    pub fn has_real_measurements(&self) -> bool {
        !self.before.samples.is_empty() && !self.after.samples.is_empty()
    }
}

const fn default_warmup() -> usize {
    1
}

const fn default_sample_count() -> usize {
    5
}

fn default_timestamp() -> Timestamp {
    Timestamp::now()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub languages: Vec<Language>,
    pub capabilities: Vec<Capability>,
    pub executable: Option<PathBuf>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub permissions: Vec<PluginPermission>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Parse,
    Lint,
    Format,
    Fix,
    Refactor,
    Optimize,
    Verify,
    Benchmark,
    Profile,
}

impl Capability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Lint => "lint",
            Self::Format => "format",
            Self::Fix => "fix",
            Self::Refactor => "refactor",
            Self::Optimize => "optimize",
            Self::Verify => "verify",
            Self::Benchmark => "benchmark",
            Self::Profile => "profile",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginPermission {
    ReadWorkspace,
    WriteWorkspace,
    ExecuteProcess,
    Network,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStatus {
    pub metadata: EngineMetadata,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LanguageStats {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceSummary {
    pub root: PathBuf,
    pub name: String,
    pub languages: BTreeMap<Language, LanguageStats>,
    pub project_markers: Vec<String>,
    pub git_repository: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapability {
    pub parse: bool,
    pub format: bool,
    pub lint: bool,
    pub fix: bool,
    pub verify: bool,
    pub benchmark: bool,
    pub profile: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedProjectProfile {
    pub ecosystem: String,
    pub languages: Vec<Language>,
    pub markers: Vec<String>,
    pub confidence: Confidence,
    #[serde(default)]
    pub suggested_commands: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectProfile {
    pub root: PathBuf,
    pub name: String,
    pub ecosystems: Vec<DetectedProjectProfile>,
    pub languages: Vec<Language>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAdapterDescriptor {
    pub id: String,
    pub name: String,
    pub languages: Vec<Language>,
    pub capabilities: ToolCapability,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGap {
    pub tool: String,
    pub required_for: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainEntry {
    pub tool: String,
    pub required_for: String,
    pub detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub capabilities: ToolCapability,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainSnapshot {
    pub captured_at: Timestamp,
    pub entries: Vec<ToolchainEntry>,
}

impl Default for ToolchainSnapshot {
    fn default() -> Self {
        Self {
            captured_at: Timestamp::now(),
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineEntry {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fingerprint: Option<String>,
    pub rule_id: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_hash: Option<String>,
    #[serde(default)]
    pub source_context: SourceContext,
    pub disposition: FindingDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub first_seen: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_version: Option<String>,
    #[serde(default)]
    pub lifecycle: FindingLifecycle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineFile {
    pub schema_version: u32,
    pub codeforge_version: String,
    #[serde(default)]
    pub entries: Vec<BaselineEntry>,
}

impl Default for BaselineFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            codeforge_version: env!("CARGO_PKG_VERSION").to_owned(),
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineComparisonEntry {
    pub fingerprint: String,
    pub rule_id: String,
    pub path: PathBuf,
    pub disposition: FindingDisposition,
    pub lifecycle: FindingLifecycle,
    pub match_kind: BaselineMatchKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineComparison {
    pub new: Vec<BaselineComparisonEntry>,
    pub known_accepted: Vec<BaselineComparisonEntry>,
    pub known_false_positive: Vec<BaselineComparisonEntry>,
    pub human_review: Vec<BaselineComparisonEntry>,
    pub resolved: Vec<BaselineComparisonEntry>,
    pub stale: Vec<BaselineComparisonEntry>,
    pub ambiguous: Vec<BaselineComparisonEntry>,
}

impl BaselineComparison {
    pub fn is_clean(&self, fail_on_new: bool) -> bool {
        !fail_on_new || self.new.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceBundle {
    pub id: String,
    pub repository: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub risk: RiskLevel,
    #[serde(default)]
    pub transformation_classes: Vec<TransformationClass>,
    pub baseline: VerificationResult,
    pub after: VerificationResult,
    pub evidence: VerificationEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<BenchmarkResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Patch>,
    pub report_dir: PathBuf,
    #[serde(default, skip_serializing_if = "ToolchainSnapshot::is_empty")]
    pub toolchain: ToolchainSnapshot,
}

impl ToolchainSnapshot {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetRunStatus {
    Success,
    PartialSuccess,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoRunStatus {
    Success,
    PartialSuccess,
    Findings,
    VerificationFailure,
    MissingTool,
    ConfigurationFailure,
    TransformationFailure,
    SafetyRefusal,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRunSummary {
    pub repository: String,
    pub path: PathBuf,
    pub status: RepoRunStatus,
    pub languages: Vec<Language>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_profile: Option<ProjectProfile>,
    #[serde(default)]
    pub findings: usize,
    #[serde(default)]
    pub pending_transformations: usize,
    pub risk: RiskLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EvidenceBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_path: Option<PathBuf>,
    pub message: String,
    #[serde(default)]
    pub source_findings: usize,
    #[serde(default)]
    pub tool_gaps: Vec<ToolGap>,
    #[serde(default)]
    pub verification_failures: usize,
    #[serde(default)]
    pub configuration_failures: usize,
    #[serde(default)]
    pub finding_status: FindingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetRunSummary {
    pub run_id: String,
    pub fleet_name: String,
    pub status: FleetRunStatus,
    pub started_at: Timestamp,
    pub finished_at: Timestamp,
    pub repositories: Vec<RepoRunSummary>,
    pub report_dir: PathBuf,
    #[serde(default)]
    pub execution_status: ExecutionStatus,
    #[serde(default)]
    pub finding_status: FindingStatus,
    #[serde(default)]
    pub source_findings: usize,
    #[serde(default)]
    pub tool_gaps: Vec<ToolGap>,
    #[serde(default)]
    pub verification_failures: usize,
    #[serde(default)]
    pub configuration_failures: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_comparison: Option<BaselineComparison>,
}

impl FleetRunSummary {
    pub fn from_repositories(
        run_id: impl Into<String>,
        fleet_name: impl Into<String>,
        started_at: Timestamp,
        report_dir: PathBuf,
        repositories: Vec<RepoRunSummary>,
    ) -> Self {
        let source_findings = repositories
            .iter()
            .map(|repository| repository.source_findings.max(repository.findings))
            .sum();
        let tool_gaps = repositories
            .iter()
            .flat_map(|repository| repository.tool_gaps.clone())
            .collect::<Vec<_>>();
        let verification_failures = repositories
            .iter()
            .map(|repository| repository.verification_failures)
            .sum();
        let configuration_failures = repositories
            .iter()
            .map(|repository| repository.configuration_failures)
            .sum();
        let healthy = repositories
            .iter()
            .filter(|repository| {
                matches!(
                    repository.status,
                    RepoRunStatus::Success | RepoRunStatus::Findings
                )
            })
            .count();
        let failed = repositories
            .iter()
            .filter(|repository| {
                matches!(
                    repository.status,
                    RepoRunStatus::ConfigurationFailure
                        | RepoRunStatus::TransformationFailure
                        | RepoRunStatus::SafetyRefusal
                )
            })
            .count();
        let execution_status = if failed == repositories.len() {
            ExecutionStatus::Failed
        } else if healthy == repositories.len() {
            ExecutionStatus::Complete
        } else {
            ExecutionStatus::Partial
        };
        let finding_status = if source_findings > 0 {
            FindingStatus::Findings
        } else {
            FindingStatus::Clean
        };
        let status = if repositories
            .iter()
            .all(|repository| repository.status == RepoRunStatus::Success)
        {
            FleetRunStatus::Success
        } else if repositories.iter().any(|repository| {
            matches!(
                repository.status,
                RepoRunStatus::Success | RepoRunStatus::Findings | RepoRunStatus::PartialSuccess
            )
        }) {
            FleetRunStatus::PartialSuccess
        } else {
            FleetRunStatus::Failed
        };
        Self {
            run_id: run_id.into(),
            fleet_name: fleet_name.into(),
            status,
            started_at,
            finished_at: Timestamp::now(),
            repositories,
            report_dir,
            execution_status,
            finding_status,
            source_findings,
            tool_gaps,
            verification_failures,
            configuration_failures,
            baseline_comparison: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionRecord {
    pub id: String,
    pub created_at: Timestamp,
    pub title: String,
    pub patch: Patch,
    pub verification: VerificationResult,
    pub benchmarks: Vec<BenchmarkResult>,
    pub files: Vec<TransactionFile>,
}
/// Covered by the enclosing transaction's canonical integrity digest.
/// Never interpreted as a grant. Old records have no synthetic operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionEvidence {
    pub sequence: u64,
    pub prev_hash: String,
    pub sensitivity: String,
    pub schema_version: u32,
    pub evidence_id: uuid::Uuid,
    pub operation_id: uuid::Uuid,
    pub request_id: uuid::Uuid,
    pub workspace_hash: String,
    pub preview_id: String,
    pub codeforge_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTransactionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TransactionEvidence>,
    pub id: String,
    pub created_at: Timestamp,
    pub title: String,
    pub patch: Patch,
    pub verification: VerificationResult,
    pub benchmarks: Vec<BenchmarkResult>,
    pub files: Vec<TransactionFile>,
    /// SHA-256 over the canonical JSON of this record with `integrity` unset.
    /// Present on records written after the integrity gate landed; legacy
    /// records without it are accepted but not verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
}
impl From<StoredTransactionRecord> for TransactionRecord {
    fn from(value: StoredTransactionRecord) -> Self {
        Self {
            id: value.id,
            created_at: value.created_at,
            title: value.title,
            patch: value.patch,
            verification: value.verification,
            benchmarks: value.benchmarks,
            files: value.files,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionFile {
    pub path: PathBuf,
    pub before_hash: String,
    pub after_hash: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifLog {
    pub version: String,
    #[serde(rename = "$schema")]
    pub schema: String,
    pub runs: Vec<SarifRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifRun {
    pub tool: SarifTool,
    #[serde(default)]
    pub results: Vec<SarifResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifTool {
    pub driver: SarifDriver,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifDriver {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "semanticVersion", alias = "semantic_version")]
    pub semantic_version: Option<String>,
    #[serde(default)]
    pub rules: Vec<SarifRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifRule {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    #[serde(rename = "shortDescription", alias = "short_description")]
    pub short_description: SarifMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "fullDescription", alias = "full_description")]
    pub full_description: Option<SarifMessage>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifResult {
    #[serde(rename = "ruleId", alias = "rule_id")]
    pub rule_id: String,
    #[serde(default = "sarif_default_level")]
    pub level: String,
    pub message: SarifMessage,
    pub locations: Vec<SarifLocation>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixes: Vec<SarifFix>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifFix {
    pub description: SarifMessage,
    #[serde(rename = "artifactChanges", alias = "artifact_changes")]
    pub artifact_changes: Vec<SarifArtifactChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifArtifactChange {
    #[serde(rename = "artifactLocation", alias = "artifact_location")]
    pub artifact_location: SarifArtifactLocation,
    pub replacements: Vec<SarifReplacement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifReplacement {
    #[serde(rename = "deletedRegion", alias = "deleted_region")]
    pub deleted_region: SarifRegion,
    #[serde(rename = "insertedContent", alias = "inserted_content")]
    #[serde(with = "sarif_inserted_content")]
    pub inserted_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifLocation {
    #[serde(rename = "physicalLocation", alias = "physical_location")]
    pub physical_location: SarifPhysicalLocation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifPhysicalLocation {
    #[serde(rename = "artifactLocation", alias = "artifact_location")]
    pub artifact_location: SarifArtifactLocation,
    pub region: SarifRegion,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifArtifactLocation {
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SarifRegion {
    #[serde(rename = "startLine")]
    pub start_line: usize,
    #[serde(rename = "startColumn", default = "sarif_default_column")]
    pub start_column: usize,
    #[serde(rename = "endLine", default)]
    pub end_line: usize,
    #[serde(rename = "endColumn", default)]
    pub end_column: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SarifMessage {
    pub text: String,
}

fn sarif_default_level() -> String {
    "warning".into()
}
fn sarif_default_column() -> usize {
    1
}

mod sarif_inserted_content {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(text: &str, serializer: S) -> Result<S::Ok, S::Error> {
        super::SarifMessage { text: text.into() }.serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Content {
            Standard(super::SarifMessage),
            Legacy(String),
        }
        Ok(match Content::deserialize(deserializer)? {
            Content::Standard(message) => message.text,
            Content::Legacy(text) => text,
        })
    }
}

pub fn diagnostics_to_sarif(diagnostics: &[Diagnostic]) -> SarifLog {
    let mut rules = BTreeMap::<String, SarifRule>::new();
    let mut results = Vec::with_capacity(diagnostics.len());

    for diagnostic in diagnostics {
        rules.entry(diagnostic.rule_id.clone()).or_insert_with(|| {
            let mut properties = BTreeMap::new();
            properties.insert(
                "category".to_owned(),
                serde_json::Value::String(
                    format!("{:?}", diagnostic.category).to_ascii_lowercase(),
                ),
            );
            properties.insert(
                "confidence".to_owned(),
                serde_json::Value::String(
                    format!("{:?}", diagnostic.confidence).to_ascii_lowercase(),
                ),
            );
            properties.insert(
                "sourceEngine".to_owned(),
                serde_json::Value::String(diagnostic.engine.clone()),
            );
            SarifRule {
                id: diagnostic.rule_id.clone(),
                name: diagnostic.rule_id.clone(),
                short_description: SarifMessage {
                    text: diagnostic.message.clone(),
                },
                full_description: diagnostic
                    .explanation
                    .clone()
                    .map(|text| SarifMessage { text }),
                properties,
            }
        });

        let fixes = diagnostic
            .fixes
            .iter()
            .map(|fix| SarifFix {
                description: SarifMessage {
                    text: fix.title.clone(),
                },
                artifact_changes: vec![SarifArtifactChange {
                    artifact_location: SarifArtifactLocation {
                        uri: path_to_sarif_uri(&diagnostic.file),
                    },
                    replacements: fix
                        .edits
                        .iter()
                        .map(|edit| SarifReplacement {
                            deleted_region: SarifRegion {
                                start_line: edit.range.start_line,
                                start_column: edit.range.start_column,
                                end_line: edit.range.end_line,
                                end_column: edit.range.end_column,
                            },
                            inserted_content: edit.replacement.clone(),
                        })
                        .collect(),
                }],
            })
            .collect();

        let mut properties = BTreeMap::new();
        properties.insert(
            "engine".to_owned(),
            serde_json::Value::String(diagnostic.engine.clone()),
        );
        properties.insert(
            "language".to_owned(),
            serde_json::Value::String(diagnostic.language.to_string()),
        );
        properties.insert(
            "tags".to_owned(),
            serde_json::Value::Array(
                diagnostic
                    .tags
                    .iter()
                    .cloned()
                    .map(serde_json::Value::String)
                    .collect(),
            ),
        );
        properties.insert(
            "safeFixAvailable".to_owned(),
            serde_json::Value::Bool(diagnostic.safe_fix_available),
        );
        properties.insert(
            "sourceContext".to_owned(),
            serde_json::Value::String(
                format!("{:?}", diagnostic.source_context).to_ascii_lowercase(),
            ),
        );
        properties.insert(
            "disposition".to_owned(),
            serde_json::Value::String(diagnostic.disposition.to_string()),
        );
        if let Some(producer) = &diagnostic.producer {
            properties.insert(
                "producer".to_owned(),
                serde_json::Value::String(producer.clone()),
            );
        }
        if let Some(producer_version) = &diagnostic.producer_version {
            properties.insert(
                "producerVersion".to_owned(),
                serde_json::Value::String(producer_version.clone()),
            );
        }
        if let Some(native_rule_id) = &diagnostic.native_rule_id {
            properties.insert(
                "nativeRuleId".to_owned(),
                serde_json::Value::String(native_rule_id.clone()),
            );
        }
        if let Some(codeforge_rule_id) = &diagnostic.codeforge_rule_id {
            properties.insert(
                "codeforgeRuleId".to_owned(),
                serde_json::Value::String(codeforge_rule_id.clone()),
            );
        }
        if let Some(class) = diagnostic.transformation_class {
            properties.insert(
                "transformationClass".to_owned(),
                serde_json::Value::String(class.to_string()),
            );
        }
        if !diagnostic.evidence.is_empty() {
            properties.insert(
                "evidence".to_owned(),
                serde_json::Value::Array(
                    diagnostic
                        .evidence
                        .iter()
                        .cloned()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }

        results.push(SarifResult {
            rule_id: diagnostic.rule_id.clone(),
            level: match diagnostic.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info | Severity::Hint => "note",
            }
            .to_owned(),
            message: SarifMessage {
                text: diagnostic.message.clone(),
            },
            locations: vec![SarifLocation {
                physical_location: SarifPhysicalLocation {
                    artifact_location: SarifArtifactLocation {
                        uri: path_to_sarif_uri(&diagnostic.file),
                    },
                    region: SarifRegion {
                        start_line: diagnostic.range.start_line,
                        start_column: diagnostic.range.start_column,
                        end_line: diagnostic.range.end_line,
                        end_column: diagnostic.range.end_column,
                    },
                },
            }],
            properties,
            fixes,
        });
    }

    SarifLog {
        version: "2.1.0".to_owned(),
        schema: "https://json.schemastore.org/sarif-2.1.0.json".to_owned(),
        runs: vec![SarifRun {
            tool: SarifTool {
                driver: SarifDriver {
                    name: "Ergondesu".to_owned(),
                    semantic_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                    rules: rules.into_values().collect(),
                },
            },
            results,
        }],
    }
}

pub fn sarif_to_diagnostics(log: &SarifLog, default_language: Language) -> Result<Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    for run in &log.runs {
        let engine = run.tool.driver.name.clone();
        for result in &run.results {
            let location = result.locations.first().ok_or_else(|| {
                ProtocolError::InvalidSarif(format!("result {} has no location", result.rule_id))
            })?;
            let region = &location.physical_location.region;
            let file = PathBuf::from(sarif_uri_to_path(
                &location.physical_location.artifact_location.uri,
            ));
            let language = result
                .properties
                .get("language")
                .and_then(serde_json::Value::as_str)
                .and_then(|value| Language::from_name(value).ok())
                .unwrap_or(default_language);
            let severity = match result.level.as_str() {
                "error" => Severity::Error,
                "warning" => Severity::Warning,
                _ => Severity::Info,
            };
            let category = result
                .properties
                .get("category")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_category)
                .unwrap_or(DiagnosticCategory::Correctness);
            let confidence = result
                .properties
                .get("confidence")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_confidence)
                .unwrap_or(Confidence::Medium);
            let range = SourceRange::new(
                0,
                0,
                region.start_line,
                region.start_column,
                region.end_line.max(region.start_line),
                if region.end_column == 0 {
                    region.start_column
                } else {
                    region.end_column
                },
            )?;
            diagnostics.push(Diagnostic::new(
                engine.clone(),
                language,
                result.rule_id.clone(),
                severity,
                category,
                confidence,
                file,
                range,
                result.message.text.clone(),
            ));
        }
    }
    Ok(diagnostics)
}

fn parse_category(value: &str) -> Option<DiagnosticCategory> {
    Some(match value {
        "correctness" => DiagnosticCategory::Correctness,
        "performance" => DiagnosticCategory::Performance,
        "security" => DiagnosticCategory::Security,
        "maintainability" => DiagnosticCategory::Maintainability,
        "complexity" => DiagnosticCategory::Complexity,
        "style" => DiagnosticCategory::Style,
        "dead_code" => DiagnosticCategory::DeadCode,
        "api_misuse" => DiagnosticCategory::ApiMisuse,
        "concurrency" => DiagnosticCategory::Concurrency,
        "memory" => DiagnosticCategory::Memory,
        _ => return None,
    })
}

fn parse_confidence(value: &str) -> Option<Confidence> {
    Some(match value {
        "low" => Confidence::Low,
        "medium" => Confidence::Medium,
        "high" => Confidence::High,
        _ => return None,
    })
}

fn path_to_sarif_uri(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn sarif_uri_to_path(uri: &str) -> String {
    uri.replace('/', std::path::MAIN_SEPARATOR_STR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_json_keeps_utc_and_grouped_fractional_precision() {
        for (input, expected) in [
            ("2026-12-16T12:34:56Z", "2026-12-16T12:34:56Z"),
            ("2026-12-16T12:34:56.000000000Z", "2026-12-16T12:34:56Z"),
            ("2026-12-16T12:34:56.1Z", "2026-12-16T12:34:56.100Z"),
            ("2026-12-16T12:34:56.120000Z", "2026-12-16T12:34:56.120Z"),
            ("2026-12-16T12:34:56.1234Z", "2026-12-16T12:34:56.123400Z"),
            ("2026-12-16T12:34:56.123456Z", "2026-12-16T12:34:56.123456Z"),
            (
                "2026-12-16T12:34:56.1234567Z",
                "2026-12-16T12:34:56.123456700Z",
            ),
            (
                "2026-12-16T12:34:56.123456789Z",
                "2026-12-16T12:34:56.123456789Z",
            ),
            (
                "2026-12-16T12:34:56.000000001Z",
                "2026-12-16T12:34:56.000000001Z",
            ),
            ("2026-12-16T12:34:56+00:00", "2026-12-16T12:34:56Z"),
            ("2026-12-16T20:34:56+08:00", "2026-12-16T12:34:56Z"),
            ("2026-12-16T07:34:56-05:00", "2026-12-16T12:34:56Z"),
            ("2026-12-17T00:34:56+12:00", "2026-12-16T12:34:56Z"),
            ("2016-12-31T23:59:60Z", "2016-12-31T23:59:60Z"),
            ("2016-12-31T23:59:60.123000Z", "2016-12-31T23:59:60.123Z"),
            ("-0001-01-01T00:00:00Z", "-0001-01-01T00:00:00Z"),
            ("+10000-01-01T00:00:00Z", "+10000-01-01T00:00:00Z"),
        ] {
            let snapshot: ToolchainSnapshot = serde_json::from_value(serde_json::json!({
                "captured_at": input, "entries": [],
            }))
            .expect("timestamp");
            let value = serde_json::to_value(snapshot).expect("serialize");
            assert_eq!(value["captured_at"], expected, "input: {input}");
        }
        for input in [
            "not-a-date",
            "2026-13-16T12:34:56Z",
            "2026-12-16T12:34:56",
            "2026-12-16T12:34:56+25:00",
        ] {
            assert!(
                serde_json::from_value::<ToolchainSnapshot>(serde_json::json!({
                    "captured_at": input, "entries": [],
                }))
                .is_err(),
                "input: {input}"
            );
        }
        for value in [
            serde_json::json!({"entries": []}),
            serde_json::json!({"captured_at": null, "entries": []}),
        ] {
            assert!(serde_json::from_value::<ToolchainSnapshot>(value).is_err());
        }
    }

    #[test]
    fn baseline_timestamp_options_and_utc_normalization_are_stable() {
        let mut value = serde_json::json!({
            "fingerprint": "fixed", "rule_id": "TEST", "path": "src/main.rs",
            "disposition": "accepted", "first_seen": "2026-12-16T20:34:56.12+08:00",
        });
        for last_reviewed in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!("2026-12-16T07:34:56.1234-05:00")),
        ] {
            if let Some(timestamp) = last_reviewed {
                value["last_reviewed"] = timestamp;
            } else {
                value
                    .as_object_mut()
                    .expect("object")
                    .remove("last_reviewed");
            }
            let entry: BaselineEntry = serde_json::from_value(value.clone()).expect("entry");
            let baseline = BaselineFile {
                schema_version: 1,
                codeforge_version: "2.0.0-rc.4".to_owned(),
                entries: vec![entry.clone()],
            };
            let wire = serde_json::to_value(baseline).expect("serialize");
            assert_eq!(wire["entries"][0]["first_seen"], "2026-12-16T12:34:56.120Z");
            if entry.last_reviewed.is_some() {
                assert_eq!(
                    wire["entries"][0]["last_reviewed"],
                    "2026-12-16T12:34:56.123400Z"
                );
            } else {
                assert!(wire["entries"][0].get("last_reviewed").is_none());
            }
        }
        for field in ["first_seen", "last_reviewed"] {
            let mut invalid = value.clone();
            invalid[field] = serde_json::json!("invalid timestamp");
            assert!(serde_json::from_value::<BaselineEntry>(invalid).is_err());
        }
        value["first_seen"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<BaselineEntry>(value.clone()).is_err());
        value.as_object_mut().unwrap().remove("first_seen");
        assert!(serde_json::from_value::<BaselineEntry>(value).is_err());
    }

    #[test]
    fn benchmark_timestamp_default_is_for_absence_not_null() {
        let timing = TimingSummary::from_samples("ms", vec![1.0]);
        let mut value = serde_json::json!({
            "metric": "elapsed", "before": timing, "after": timing,
            "delta_percent": 0.0, "environment": {},
        });
        let before = Timestamp::now();
        let result: BenchmarkResult = serde_json::from_value(value.clone()).expect("default");
        let after = Timestamp::now();
        assert!((before..=after).contains(&result.timestamp));
        value["timestamp"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<BenchmarkResult>(value.clone()).is_err());
        value["timestamp"] = serde_json::json!("2026-12-16T20:34:56.1234567+08:00");
        let result: BenchmarkResult = serde_json::from_value(value.clone()).expect("timestamp");
        let normalized = serde_json::to_value(&result).expect("serialize");
        assert_eq!(normalized["timestamp"], "2026-12-16T12:34:56.123456700Z");
        assert_eq!(
            serde_json::from_value::<BenchmarkResult>(normalized).expect("reload"),
            result
        );
        for input in [serde_json::json!(42), serde_json::json!("invalid")] {
            value["timestamp"] = input;
            assert!(serde_json::from_value::<BenchmarkResult>(value.clone()).is_err());
        }
    }

    #[test]
    fn diagnostic_and_fleet_timestamps_share_json_but_not_cli_utc_spelling() {
        let timestamp = "2026-12-16T20:34:56.1234+08:00"
            .parse::<Timestamp>()
            .expect("timestamp");
        let diagnostic = Diagnostic::new(
            "test",
            Language::Rust,
            "TEST",
            Severity::Warning,
            DiagnosticCategory::Correctness,
            Confidence::High,
            PathBuf::from("src/main.rs"),
            SourceRange::new(0, 1, 1, 1, 1, 2).expect("range"),
            "fixture",
        );
        let mut value = serde_json::to_value(diagnostic).expect("serialize");
        assert!(value.get("reviewed_at").is_none());
        value["reviewed_at"] = serde_json::Value::Null;
        let diagnostic: Diagnostic = serde_json::from_value(value.clone()).expect("null review");
        assert!(diagnostic.reviewed_at.is_none());
        value["reviewed_at"] = serde_json::json!("2026-12-16T20:34:56.1234+08:00");
        let diagnostic: Diagnostic = serde_json::from_value(value).expect("reviewed");
        assert_eq!(
            serde_json::to_value(diagnostic).expect("serialize")["reviewed_at"],
            "2026-12-16T12:34:56.123400Z"
        );
        let mut fleet = FleetRunSummary::from_repositories(
            "fixed",
            "fixture",
            timestamp,
            PathBuf::from("report"),
            Vec::new(),
        );
        fleet.finished_at = timestamp;
        let value = serde_json::to_value(fleet).expect("serialize");
        assert_eq!(value["started_at"], "2026-12-16T12:34:56.123400Z");
        assert_eq!(value["finished_at"], "2026-12-16T12:34:56.123400Z");
        let loaded: FleetRunSummary = serde_json::from_value(value.clone()).expect("reload");
        assert_eq!(loaded.started_at, timestamp);
        assert_eq!(loaded.finished_at, timestamp);
        for field in ["started_at", "finished_at"] {
            let mut invalid = value.clone();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<FleetRunSummary>(invalid).is_err());
            for input in [serde_json::Value::Null, serde_json::json!("invalid")] {
                let mut invalid = value.clone();
                invalid[field] = input;
                assert!(serde_json::from_value::<FleetRunSummary>(invalid).is_err());
            }
        }
        assert_eq!(timestamp.to_rfc3339(), "2026-12-16T12:34:56.123400+00:00");
    }

    #[test]
    fn task_timestamps_preserve_legacy_json_and_optional_fields() {
        let mut value = serde_json::json!({
            "id": "task-fixed", "title": "timestamp fixture", "priority": 1,
            "status": "queued", "submitted_at": "2026-12-16T20:34:56.1234+08:00",
        });
        for optional in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!("2017-01-01T07:59:60.12+08:00")),
        ] {
            for field in ["started_at", "finished_at"] {
                if let Some(input) = &optional {
                    value[field] = input.clone();
                } else {
                    value.as_object_mut().unwrap().remove(field);
                }
            }
            let record: TaskRecord = serde_json::from_value(value.clone()).unwrap();
            let wire = serde_json::to_value(&record).unwrap();
            assert_eq!(wire["submitted_at"], "2026-12-16T12:34:56.123400Z");
            for field in ["started_at", "finished_at"] {
                if optional.as_ref().is_some_and(|input| !input.is_null()) {
                    assert_eq!(wire[field], "2016-12-31T23:59:60.120Z");
                } else {
                    assert!(wire.get(field).is_none());
                }
            }
            let reloaded: TaskRecord = serde_json::from_value(wire).unwrap();
            assert_eq!(reloaded.submitted_at, record.submitted_at);
            assert_eq!(reloaded.started_at, record.started_at);
            assert_eq!(reloaded.finished_at, record.finished_at);
        }
        for field in ["submitted_at", "started_at", "finished_at"] {
            for input in [
                serde_json::json!(42),
                serde_json::json!(false),
                serde_json::json!("invalid timestamp"),
            ] {
                let mut invalid = value.clone();
                invalid[field] = input;
                assert!(serde_json::from_value::<TaskRecord>(invalid).is_err());
            }
        }
        value["submitted_at"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<TaskRecord>(value.clone()).is_err());
        value.as_object_mut().unwrap().remove("submitted_at");
        assert!(serde_json::from_value::<TaskRecord>(value).is_err());
        let before = Timestamp::now();
        let snapshot = ToolchainSnapshot::default();
        let after = Timestamp::now();
        assert!((before..=after).contains(&snapshot.captured_at));
    }

    #[test]
    fn verification_categories_list_every_category_with_status() {
        let categories = VerificationResult::default().categories();
        for expected in EvidenceCategory::ALL {
            assert!(
                categories.iter().any(|entry| entry.category == expected),
                "category {expected:?} must be listed even when nothing produced it"
            );
        }
        let slot_entries = categories
            .iter()
            .filter(|entry| entry.slot.is_some())
            .count();
        assert_eq!(
            slot_entries, 8,
            "every verification slot contributes its own entry, unfolded"
        );
        let unproduced: Vec<&CategoryEvidence> = categories
            .iter()
            .filter(|entry| entry.slot.is_none())
            .collect();
        assert_eq!(
            unproduced
                .iter()
                .map(|entry| entry.category)
                .collect::<Vec<_>>(),
            vec![EvidenceCategory::Heuristic, EvidenceCategory::Unverified],
            "only Heuristic and Unverified have no verification slot"
        );
        for entry in unproduced {
            assert_eq!(entry.status, VerificationStatus::NotRun);
            assert!(
                entry.reason.is_some(),
                "an absent category must say why instead of being omitted"
            );
        }
    }

    #[test]
    fn categories_keep_slots_separate_where_evidence_level_folds_them() {
        let result = VerificationResult {
            build: VerificationCheck::passed("cargo check", 12),
            ..VerificationResult::default()
        };
        assert_eq!(
            result.evidence_level(),
            EvidenceLevel::Compiled,
            "the folded label still exists for existing consumers"
        );
        let categories = result.categories();
        let by_slot = |slot: &str| {
            categories
                .iter()
                .find(|entry| entry.slot.as_deref() == Some(slot))
                .unwrap_or_else(|| panic!("missing slot {slot}"))
        };
        assert_eq!(
            by_slot("build").category,
            EvidenceCategory::CompilerVerified
        );
        assert_eq!(by_slot("build").status, VerificationStatus::Passed);
        assert_eq!(
            by_slot("tests").category,
            EvidenceCategory::TestVerified,
            "the absent category is listed rather than omitted"
        );
        assert_eq!(
            by_slot("tests").status,
            VerificationStatus::NotRun,
            "a passed build must not be read as a passed test suite"
        );
        assert!(
            !categories
                .iter()
                .any(|entry| entry.category == EvidenceCategory::Unverified),
            "Unverified is listed only when no slot passed, never alongside a pass"
        );
    }

    #[test]
    fn category_evidence_serialises_with_stable_wire_names() {
        let result = VerificationResult {
            syntax: VerificationCheck::passed("tree-sitter", 3),
            ..VerificationResult::default()
        };
        let wire = serde_json::to_value(result.categories()).expect("serialize");
        let entries = wire.as_array().expect("array");
        let syntax = entries
            .iter()
            .find(|entry| entry["slot"] == serde_json::json!("syntax"))
            .expect("syntax entry");
        assert_eq!(syntax["category"], serde_json::json!("static_analysis"));
        assert_eq!(syntax["status"], serde_json::json!("passed"));
        assert!(
            syntax.get("reason").is_none(),
            "a plain run carries no execution reason"
        );
        let benchmark = entries
            .iter()
            .find(|entry| entry["category"] == serde_json::json!("benchmark_evidence"))
            .expect("benchmark entry");
        assert_eq!(benchmark["status"], serde_json::json!("not_run"));
        assert_eq!(
            benchmark["category"],
            serde_json::json!("benchmark_evidence")
        );
    }

    #[test]
    fn language_detection_handles_common_extensions() {
        assert_eq!(Language::from_extension("py"), Some(Language::Python));
        assert_eq!(Language::from_extension("tsx"), Some(Language::TypeScript));
        assert_eq!(Language::from_extension("h"), Some(Language::C));
        assert_eq!(Language::from_extension("unknown"), None);
    }

    #[test]
    fn source_ranges_are_one_based() {
        let range = SourceRange::from_offsets("a\nbc", 2, 4).expect("range");
        assert_eq!(range.start_line, 2);
        assert_eq!(range.start_column, 1);
        assert_eq!(range.end_column, 3);
    }

    #[test]
    fn sarif_roundtrip_preserves_core_fields() {
        let range = SourceRange::new(0, 3, 1, 1, 1, 4).expect("range");
        let mut diagnostic = Diagnostic::new(
            "test",
            Language::Python,
            "PY-001",
            Severity::Warning,
            DiagnosticCategory::Correctness,
            Confidence::High,
            PathBuf::from("src/example.py"),
            range,
            "example",
        );
        diagnostic.tags.push("fixture".to_owned());
        let sarif = diagnostics_to_sarif(&[diagnostic]);
        let restored = sarif_to_diagnostics(&sarif, Language::Python).expect("restore");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].rule_id, "PY-001");
        assert_eq!(restored[0].language, Language::Python);
    }

    #[test]
    fn sarif_wire_format_is_standard_and_reads_legacy_replacements() {
        let replacement = SarifReplacement {
            deleted_region: SarifRegion {
                start_line: 1,
                start_column: 1,
                end_line: 1,
                end_column: 2,
            },
            inserted_content: "new".into(),
        };
        let wire = serde_json::to_value(&replacement).expect("serialize");
        assert_eq!(wire["insertedContent"]["text"], "new");
        assert_eq!(wire["deletedRegion"]["startLine"], 1);
        assert!(wire.get("inserted_content").is_none());
        let legacy = serde_json::json!({
            "deleted_region": {"startLine": 1, "startColumn": 1, "endLine": 1, "endColumn": 2},
            "inserted_content": "old"
        });
        let restored: SarifReplacement = serde_json::from_value(legacy).expect("legacy");
        assert_eq!(restored.inserted_content, "old");
        let standard: SarifReplacement = serde_json::from_value(wire).expect("standard");
        assert_eq!(standard.inserted_content, "new");
        let log = diagnostics_to_sarif(&[]);
        let wire = serde_json::to_value(log).expect("wire");
        assert!(
            wire["runs"][0]["tool"]["driver"]
                .get("semanticVersion")
                .is_some()
        );
    }

    #[test]
    fn timing_summary_reports_p95_and_keeps_legacy_payload_readable() {
        let summary = TimingSummary::from_samples(
            "milliseconds",
            (1..=10).map(|value| value as f64).collect(),
        );
        assert_eq!(summary.median, 5.5);
        assert!((summary.p95 - 9.55).abs() < 1e-9);
        let legacy = serde_json::json!({
            "unit": "milliseconds",
            "samples": [1.0, 2.0],
            "mean": 1.5,
            "median": 1.5,
            "variance": 0.25,
            "stddev": 0.5,
            "min": 1.0,
            "max": 2.0
        });
        let restored: TimingSummary = serde_json::from_value(legacy).expect("legacy timing");
        assert_eq!(restored.p95, 0.0);
    }

    #[test]
    fn execution_and_finding_status_are_separate() {
        let repository = RepoRunSummary {
            repository: "repo".to_owned(),
            path: PathBuf::from("repo"),
            status: RepoRunStatus::PartialSuccess,
            languages: vec![Language::Rust],
            project_profile: None,
            findings: 3,
            source_findings: 3,
            tool_gaps: vec![ToolGap {
                tool: "dart-analyze".to_owned(),
                required_for: "Dart / Flutter lint/verify".to_owned(),
                status: "missing".to_owned(),
                reason: None,
                install_hint: None,
                repository: Some("repo".to_owned()),
            }],
            verification_failures: 0,
            configuration_failures: 0,
            finding_status: FindingStatus::Findings,
            pending_transformations: 0,
            risk: RiskLevel::Low,
            verification: None,
            evidence: None,
            report_path: None,
            message: String::new(),
        };
        let summary = FleetRunSummary::from_repositories(
            "run",
            "fleet",
            Timestamp::now(),
            PathBuf::from(".codeforge"),
            vec![repository],
        );
        assert_eq!(summary.execution_status, ExecutionStatus::Partial);
        assert_eq!(summary.finding_status, FindingStatus::Findings);
        assert_eq!(summary.source_findings, 3);
        assert_eq!(summary.tool_gaps.len(), 1);
    }

    #[test]
    fn accepted_requires_positive_evidence_for_required_slots() {
        let mut result = VerificationResult::default();
        assert!(!result.accepted(), "all NotRun must not be accepted");

        result.syntax = VerificationCheck::passed("ok", 1);
        assert!(
            !result.accepted(),
            "NotRun build/tests must not satisfy required slots"
        );

        result.build = VerificationCheck::unavailable("no cargo");
        result.tests = VerificationCheck::skipped("no tests");
        assert!(
            !result.accepted(),
            "Unavailable build must not satisfy the gate"
        );

        result.build = VerificationCheck::skipped("operator declined build");
        result.tests = VerificationCheck::skipped("operator declined tests");
        assert!(
            result.accepted(),
            "explicit Skipped required slots plus passed syntax are accepted"
        );

        result.tests = VerificationCheck::passed("all tests pass", 42);
        assert!(result.accepted());

        result.equivalence = VerificationCheck::failed("not equivalent", 1);
        assert!(!result.accepted(), "Failed optional slot vetoes the gate");
    }
}
