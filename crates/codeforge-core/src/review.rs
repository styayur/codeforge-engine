use super::*;
use codeforge_diagnostics::normalize_severity;
use codeforge_protocol::CancellationToken;
use codeforge_verification::{ProcessResult, VerificationFailure};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheHit {
    pub file: PathBuf,
    pub producer: String,
    pub cached: bool,
    pub content_hash: String,
    pub diagnostic_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalRun {
    pub tool: String,
    pub scope: String,
    /// Explicit file arguments. Cargo receives a project, not a list of files.
    pub submitted_files: Option<usize>,
    pub status: VerificationStatus,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
}

#[derive(Default)]
pub(super) struct ReviewInputs {
    pub fresh: Vec<PathBuf>,
    pub reused: Vec<Diagnostic>,
    pub hashes: HashMap<PathBuf, String>,
    pub hits: Vec<CacheHit>,
}

pub(super) fn file_language(path: &Path) -> Option<Language> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(Language::from_extension)
}

impl CodeForgeEngine {
    pub(super) fn partition_cached_files(
        &self,
        files: &[PathBuf],
    ) -> Result<ReviewInputs, CoreError> {
        let mut inputs = ReviewInputs::default();
        for file in files {
            let record = self.workspace.refresh_file(file)?;
            if let Some(language) = record.language
                && let Ok(cache) = self.analysis_cache.read()
                && let Some(entry) = cache.get(file)
                && entry.content_hash == record.hash
            {
                inputs.hits.push(CacheHit {
                    file: record.relative_path,
                    producer: format!("{}-builtin", language.as_str()),
                    cached: true,
                    content_hash: record.hash,
                    diagnostic_ids: entry
                        .diagnostics
                        .iter()
                        .map(|item| item.id.clone())
                        .collect(),
                });
                inputs.reused.extend(entry.diagnostics.iter().cloned());
            } else {
                inputs.hashes.insert(file.clone(), record.hash);
                inputs.fresh.push(file.clone());
            }
        }
        Ok(inputs)
    }

    pub(super) async fn run_external_review(
        &self,
        files: &[PathBuf],
        cancellation: Option<CancellationToken>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Vec<ExternalRun> {
        let mut runs = Vec::new();
        let python = files
            .iter()
            .filter(|path| file_language(path) == Some(Language::Python))
            .cloned()
            .collect::<Vec<_>>();
        let ruff = find_executable("ruff");
        for batch in python.chunks(100) {
            let mut args = vec![
                "check".to_owned(),
                "--output-format=json".to_owned(),
                "--no-fix".to_owned(),
            ];
            args.extend(batch.iter().map(|file| file.to_string_lossy().into_owned()));
            let spec = ruff.as_ref().map(|program| {
                ScopedCommandSpec::new(program, args, &self.root)
                    .label("ruff")
                    .timeout(std::time::Duration::from_secs(120))
                    .max_output_bytes(32 * 1024 * 1024)
            });
            runs.push(
                self.external_batch("ruff", batch, spec, cancellation.as_ref(), diagnostics)
                    .await,
            );
        }
        if self.root.join("Cargo.toml").is_file()
            && files
                .iter()
                .any(|path| file_language(path) == Some(Language::Rust))
        {
            let spec = find_executable("cargo").map(|cargo| {
                ScopedCommandSpec::new(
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
                .timeout(std::time::Duration::from_secs(300))
                .max_output_bytes(64 * 1024 * 1024)
            });
            runs.push(
                self.external_batch("clippy", files, spec, cancellation.as_ref(), diagnostics)
                    .await,
            );
        }
        runs
    }

    async fn external_batch(
        &self,
        tool: &str,
        files: &[PathBuf],
        spec: Option<ScopedCommandSpec>,
        cancellation: Option<&CancellationToken>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> ExternalRun {
        let mut run = ExternalRun {
            tool: tool.into(),
            scope: if tool == "ruff" { "files" } else { "project" }.into(),
            submitted_files: (tool == "ruff").then_some(0),
            status: VerificationStatus::Unavailable,
            exit_code: None,
            reason: None,
        };
        let Some(spec) = spec else {
            run.reason = Some("missing_program".into());
            return run;
        };
        // Keep the independent Analyze ceiling (including its program filter).
        // The spawn itself also needs Execute, as on the MCP surface.
        if policy::PolicyEngine::with_authorization(self.authorization.clone())
            .require_with_repository(
                &self.root,
                PermissionLevel::Analyze,
                Some(&spec.program),
                Some(&self.repository_policy),
            )
            .is_err()
        {
            run.reason = Some("denied".into());
            return run;
        }
        let mut spec = spec
            .with_policy_root(&self.root)
            .with_policy_level(PermissionLevel::Execute)
            .with_authorization(self.authorization.clone())
            .with_repository_policy(self.repository_policy.clone());
        if let Some(token) = cancellation {
            spec = spec.with_cancellation(token.clone());
        }
        match VerificationPipeline.run_scoped_command(spec).await {
            Err(error) => {
                run.reason = Some(
                    match error.failure() {
                        Some(VerificationFailure::Denied { .. }) => "denied",
                        Some(VerificationFailure::Cancelled { .. }) => {
                            run.status = VerificationStatus::Failed;
                            if tool == "ruff" {
                                // The cancellation can occur either before or after spawn.
                                run.submitted_files = None;
                            }
                            "cancelled"
                        }
                        None => "execution_error",
                    }
                    .into(),
                );
            }
            Ok(result) => {
                if tool == "ruff" {
                    run.submitted_files = Some(files.len());
                }
                run.collect(&result, &self.root, files, diagnostics);
            }
        }
        run
    }
}

impl ExternalRun {
    fn collect(
        &mut self,
        result: &ProcessResult,
        root: &Path,
        files: &[PathBuf],
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        self.status = VerificationStatus::Failed;
        self.exit_code = result.exit_code;
        let allowed = files.iter().cloned().collect::<HashSet<_>>();
        if result.timed_out {
            self.reason = Some("timeout".into());
        } else if result.output_truncated {
            self.reason = Some("output_truncated".into());
        } else if self.tool == "ruff" {
            if !matches!(result.exit_code, Some(0 | 1)) {
                self.reason = Some("unexpected_exit".into());
            } else if let Some(items) = parse_ruff_json(&result.stdout, root, &allowed) {
                diagnostics.extend(items);
                self.status = VerificationStatus::Passed;
            } else {
                self.reason = Some("invalid_output".into());
            }
        } else {
            diagnostics.extend(parse_clippy_json(&result.stdout, root, &allowed));
            if result.exit_code != Some(0) {
                self.reason = Some("unexpected_exit".into());
            } else if result.stdout.lines().any(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .is_ok_and(|item| item["reason"] == "build-finished" && item["success"] == true)
            }) {
                self.status = VerificationStatus::Passed;
            } else {
                self.reason = Some("invalid_output".into());
            }
        }
    }
}

fn parse_ruff_json(
    output: &str,
    root: &Path,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<Diagnostic>> {
    let value = serde_json::from_str::<serde_json::Value>(output).ok()?;
    value
        .as_array()?
        .iter()
        .map(|item| {
            let rule_id = item.get("code")?.as_str()?.to_owned();
            let filename = item.get("filename")?.as_str()?;
            let path = resolve_external_path(root, filename);
            if !allowed.contains(&path) {
                return None;
            }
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
        if !allowed.contains(&path) {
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
