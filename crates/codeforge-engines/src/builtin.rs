use std::path::Path;

use codeforge_protocol::{
    Confidence, Diagnostic, DiagnosticCategory, Fix, Language, RiskLevel, Severity, SourceContext,
    SourceRange, TextEdit, Transformation, TransformationClass,
};
use tree_sitter::Node;

use crate::language;

#[derive(Debug, Clone)]
struct FixSpec {
    replacement: String,
    safe: bool,
    title: String,
}

#[derive(Debug, Clone)]
struct Finding {
    rule_id: String,
    severity: Severity,
    category: DiagnosticCategory,
    confidence: Confidence,
    message: String,
    explanation: String,
    start_byte: usize,
    end_byte: usize,
    fix: Option<FixSpec>,
}

pub fn analyze_source(
    engine: &str,
    language_id: Language,
    path: &Path,
    source: &str,
) -> Vec<Diagnostic> {
    if !language_id.is_code() {
        return analyze_text_source(engine, language_id, path, source)
            .into_iter()
            .map(|finding| finding_to_diagnostic(engine, language_id, path, source, finding))
            .collect();
    }
    let tree = match language::parse(language_id, path, source) {
        Ok(tree) => tree,
        Err(error) => {
            let range = SourceRange::from_offsets(source, 0, source.len().min(1))
                .unwrap_or(SourceRange::new(0, 0, 1, 1, 1, 1).expect("empty range"));
            return vec![Diagnostic::new(
                engine,
                language_id,
                "PARSE-000",
                Severity::Error,
                DiagnosticCategory::Correctness,
                Confidence::High,
                path.to_path_buf(),
                range,
                format!("Tree-sitter grammar could not be loaded: {error}"),
            )];
        }
    };

    let mut findings = Vec::new();
    collect_tree_findings(language_id, source, tree.root_node(), &mut findings);
    findings.extend(text_findings(language_id, source));
    findings
        .into_iter()
        .take(250)
        .map(|finding| finding_to_diagnostic(engine, language_id, path, source, finding))
        .collect()
}

/// Convert matcher candidates to public fixes. A Go selector is safe only
/// with an actual standard-library import and no possible local binding of
/// that name. The expression matcher alone cannot establish those facts.
pub fn checked_diagnostics(
    engine: &str,
    language_id: Language,
    path: &Path,
    source: &str,
) -> Vec<Diagnostic> {
    let mut diagnostics = analyze_source(engine, language_id, path, source);
    if language_id == Language::Go
        && diagnostics
            .iter()
            .any(|d| d.rule_id == "GO-PERFORMANCE-001")
    {
        let proven = language::parse(language_id, path, source).is_ok_and(|tree| {
            let root = tree.root_node();
            if root.has_error() {
                return false;
            }
            let mut imported = false;
            let mut todo = vec![root];
            while let Some(node) = todo.pop() {
                let text = node_text(source, node);
                if node.kind() == "import_spec" && matches!(text, "\"strings\"" | "`strings`") {
                    imported = true;
                }
                if text == "strings"
                    && node.kind().ends_with("identifier")
                    && !node.parent().is_some_and(|p| {
                        p.kind() == "selector_expression"
                            && p.child_by_field_name("operand")
                                .is_some_and(|n| n.id() == node.id())
                    })
                {
                    return false;
                }
                let mut cursor = node.walk();
                todo.extend(node.named_children(&mut cursor));
            }
            imported
        });
        if !proven {
            for d in diagnostics
                .iter_mut()
                .filter(|d| d.rule_id == "GO-PERFORMANCE-001")
            {
                d.safe_fix_available = false;
                for f in &mut d.fixes {
                    f.safe = false;
                }
            }
        }
    }
    diagnostics
}

pub fn transformations_from_source(
    engine: &str,
    language_id: Language,
    path: &Path,
    source: &str,
) -> Vec<Transformation> {
    checked_diagnostics(engine, language_id, path, source)
        .into_iter()
        .flat_map(|diagnostic| {
            let file = diagnostic.file.clone();
            diagnostic.fixes.into_iter().map(move |fix| {
                let mut transformation = Transformation::new(
                    diagnostic.engine.clone(),
                    diagnostic.language,
                    fix.title,
                    diagnostic.message.clone(),
                    vec![codeforge_protocol::FileEdit {
                        file: file.clone(),
                        edits: fix.edits,
                    }],
                );
                transformation.risk_level = if fix.safe {
                    RiskLevel::Low
                } else {
                    RiskLevel::Medium
                };
                transformation
            })
        })
        .collect()
}

fn finding_to_diagnostic(
    engine: &str,
    language: Language,
    path: &Path,
    source: &str,
    finding: Finding,
) -> Diagnostic {
    let range = SourceRange::from_offsets(source, finding.start_byte, finding.end_byte)
        .unwrap_or_else(|_| SourceRange::new(0, 0, 1, 1, 1, 1).expect("empty range"));
    let transformation_class = class_for_rule(&finding.rule_id, finding.category);
    let source_context = SourceContext::classify_at(path, source, finding.start_byte);
    let (severity, confidence, message, explanation) = adjust_finding_for_context(
        &finding.rule_id,
        finding.severity,
        finding.confidence,
        finding.message,
        finding.explanation,
        source,
        finding.start_byte,
        source_context,
    );
    let mut diagnostic = Diagnostic::new(
        engine,
        language,
        finding.rule_id,
        severity,
        finding.category,
        confidence,
        path.to_path_buf(),
        range.clone(),
        message,
    )
    .with_explanation(explanation)
    .with_source_context(source_context)
    .with_codeforge_rule_placeholder()
    .with_transformation_class(transformation_class);
    if let Some(fix) = finding.fix {
        diagnostic = diagnostic.with_fix(Fix::new(
            fix.title,
            vec![TextEdit {
                range,
                replacement: fix.replacement,
                description: None,
            }],
            fix.safe,
        ));
    }
    diagnostic
}

#[allow(clippy::too_many_arguments)]
fn adjust_finding_for_context(
    rule_id: &str,
    severity: Severity,
    confidence: Confidence,
    mut message: String,
    mut explanation: String,
    source: &str,
    start_byte: usize,
    context: SourceContext,
) -> (Severity, Confidence, String, String) {
    if rule_id == "RS-CORRECTNESS-001"
        && matches!(
            context,
            SourceContext::Test | SourceContext::Benchmark | SourceContext::Fixture
        )
    {
        message = format!("{message} (non-production context)");
        explanation.push_str(
            " This occurrence is in test, benchmark, or fixture context and is informational unless the assertion itself is wrong.",
        );
        return (Severity::Info, Confidence::Low, message, explanation);
    }
    if rule_id == "RS-SECURITY-001" {
        if has_local_safety_argument(source, start_byte) {
            message = "Unsafe block has a local safety argument; verify the invariant".to_owned();
            explanation = "The unsafe boundary documents a safety invariant. Review the invariant and the surrounding ownership, lifetime, and bounds assumptions instead of treating unsafe presence as a vulnerability.".to_owned();
            return (Severity::Info, Confidence::Low, message, explanation);
        }
        message =
            "Unsafe block requires a concrete safety justification and risk review".to_owned();
        explanation = "The unsafe boundary does not have an adjacent safety argument. Identify the invariant, ownership transfer, lifetime, bounds, and nullability assumptions.".to_owned();
        return (Severity::Warning, Confidence::Medium, message, explanation);
    }
    (severity, confidence, message, explanation)
}

fn has_local_safety_argument(source: &str, start_byte: usize) -> bool {
    let prefix = &source[..start_byte.min(source.len())];
    let start = prefix.rfind('\n').map_or(0, |index| index + 1);
    let mut begin = start.saturating_sub(600);
    while !source.is_char_boundary(begin) {
        begin += 1;
    }
    let before = &source[begin..start];
    before.lines().rev().take(10).any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.starts_with("// safety:")
            || line.starts_with("# safety:")
            || line.contains("safety:")
            || line.contains("safety invariant")
    })
}

fn collect_tree_findings(
    language: Language,
    source: &str,
    node: Node<'_>,
    findings: &mut Vec<Finding>,
) {
    if node.is_error() || node.is_missing() {
        let start = node.start_byte();
        let end = node
            .end_byte()
            .max(start.saturating_add(1))
            .min(source.len());
        findings.push(Finding {
            rule_id: "PARSE-001".to_owned(),
            severity: Severity::Error,
            category: DiagnosticCategory::Correctness,
            confidence: Confidence::High,
            message: if node.is_missing() {
                format!("Missing syntax element: {}", node.kind())
            } else {
                "Syntax error".to_owned()
            },
            explanation: "Tree-sitter could not parse this region. Later findings in the same subtree may be incomplete.".to_owned(),
            start_byte: start,
            end_byte: end,
            fix: None,
        });
    }

    if let Some(finding) = rule_for_node(language, source, node) {
        findings.push(finding);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_tree_findings(language, source, child, findings);
    }
}

fn rule_for_node(language: Language, source: &str, node: Node<'_>) -> Option<Finding> {
    match language {
        Language::Python => python_rule(source, node),
        Language::Rust => rust_rule(source, node),
        Language::C => c_rule(source, node),
        Language::JavaScript | Language::TypeScript => javascript_rule(source, node),
        Language::Java => java_rule(source, node),
        Language::Go => go_rule(source, node),
        Language::Dart | Language::PowerShell => None,
        Language::Markdown
        | Language::Json
        | Language::Yaml
        | Language::Toml
        | Language::Html
        | Language::Css => None,
    }
}

fn analyze_text_source(
    _engine: &str,
    language: Language,
    path: &Path,
    source: &str,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    match language {
        Language::Markdown => {
            for (start, link) in markdown_links(source) {
                if is_remote_link(&link) || link.starts_with('#') {
                    continue;
                }
                let target = link.split('#').next().unwrap_or(&link);
                if target.is_empty() {
                    continue;
                }
                let candidate = path.parent().unwrap_or_else(|| Path::new(".")).join(target);
                if !candidate.exists() {
                    findings.push(text_finding(
                        "CF-MD-001",
                        Severity::Warning,
                        DiagnosticCategory::Correctness,
                        Confidence::High,
                        format!("Broken relative reference: {link}"),
                        "The Markdown target is not present in the workspace.",
                        source,
                        start,
                        start + link.len(),
                    ));
                }
            }
        }
        Language::Json => {
            if let Err(error) = serde_json::from_str::<serde_json::Value>(source) {
                findings.push(text_finding(
                    "CF-JSON-001",
                    Severity::Error,
                    DiagnosticCategory::Correctness,
                    Confidence::High,
                    format!("Invalid JSON: {error}"),
                    "JSON configuration must parse before tools consume it.",
                    source,
                    0,
                    source.len().min(1),
                ));
            }
        }
        Language::Yaml => {
            if source.lines().any(|line| line.contains('\t')) {
                findings.push(text_finding(
                    "CF-YAML-001",
                    Severity::Warning,
                    DiagnosticCategory::Style,
                    Confidence::High,
                    "YAML indentation contains a tab",
                    "YAML indentation should use spaces to avoid parser ambiguity.",
                    source,
                    0,
                    source.len().min(1),
                ));
            }
        }
        Language::Toml => {
            if let Err(error) = toml::from_str::<toml::Value>(source) {
                findings.push(text_finding(
                    "CF-TOML-001",
                    Severity::Error,
                    DiagnosticCategory::Correctness,
                    Confidence::High,
                    format!("Invalid TOML: {error}"),
                    "TOML must parse before tools can consume the configuration.",
                    source,
                    0,
                    source.len().min(1),
                ));
            }
        }
        Language::Html => {
            if !source.to_ascii_lowercase().contains("<html") {
                findings.push(text_finding(
                    "CF-HTML-001",
                    Severity::Info,
                    DiagnosticCategory::Style,
                    Confidence::Medium,
                    "HTML document has no <html> root element",
                    "Fragments are valid, but standalone documents should declare a root element.",
                    source,
                    0,
                    source.len().min(1),
                ));
            }
        }
        Language::Css => {
            let opens = source.chars().filter(|character| *character == '{').count();
            let closes = source.chars().filter(|character| *character == '}').count();
            if opens != closes {
                findings.push(text_finding(
                    "CF-CSS-001",
                    Severity::Error,
                    DiagnosticCategory::Correctness,
                    Confidence::High,
                    format!("Unbalanced CSS braces: {opens} opening, {closes} closing"),
                    "Unbalanced braces indicate a malformed stylesheet.",
                    source,
                    0,
                    source.len().min(1),
                ));
            }
        }
        _ => {}
    }
    findings
}

fn text_findings(language: Language, source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    match language {
        Language::Dart => {
            for (needle, rule_id, severity, category, message) in [
                (
                    "print(",
                    "CF-DART-001",
                    Severity::Info,
                    DiagnosticCategory::Style,
                    "Dart code uses print()",
                ),
                (
                    "TODO",
                    "CF-DART-002",
                    Severity::Info,
                    DiagnosticCategory::Maintainability,
                    "Dart TODO marker",
                ),
                (
                    "dynamic ",
                    "CF-DART-003",
                    Severity::Info,
                    DiagnosticCategory::Maintainability,
                    "Dart dynamic type hides static contracts",
                ),
            ] {
                for start in source
                    .match_indices(needle)
                    .map(|(index, _)| index)
                    .take(50)
                {
                    findings.push(text_finding(
                        rule_id,
                        severity,
                        category,
                        Confidence::Medium,
                        message,
                        "This heuristic is review-only in v0.2.",
                        source,
                        start,
                        start + needle.len(),
                    ));
                }
            }
        }
        Language::PowerShell => {
            for (needle, rule_id, severity, category, message) in [
                (
                    "Invoke-Expression",
                    "CF-PS-001",
                    Severity::Warning,
                    DiagnosticCategory::Security,
                    "PowerShell uses Invoke-Expression",
                ),
                (
                    "ConvertTo-SecureString",
                    "CF-PS-002",
                    Severity::Warning,
                    DiagnosticCategory::Security,
                    "PowerShell secure-string conversion requires review",
                ),
                (
                    "Write-Host",
                    "CF-PS-003",
                    Severity::Info,
                    DiagnosticCategory::Style,
                    "PowerShell uses Write-Host",
                ),
            ] {
                for start in source
                    .match_indices(needle)
                    .map(|(index, _)| index)
                    .take(50)
                {
                    findings.push(text_finding(
                        rule_id,
                        severity,
                        category,
                        Confidence::Medium,
                        message,
                        "This heuristic is review-only in v0.2.",
                        source,
                        start,
                        start + needle.len(),
                    ));
                }
            }
        }
        _ => {}
    }
    findings
}

#[allow(clippy::too_many_arguments)]
fn text_finding(
    rule_id: &str,
    severity: Severity,
    category: DiagnosticCategory,
    confidence: Confidence,
    message: impl Into<String>,
    explanation: impl Into<String>,
    source: &str,
    start: usize,
    end: usize,
) -> Finding {
    Finding {
        rule_id: rule_id.to_owned(),
        severity,
        category,
        confidence,
        message: message.into(),
        explanation: explanation.into(),
        start_byte: start.min(source.len()),
        end_byte: end.min(source.len()).max(start.min(source.len())),
        fix: None,
    }
}

fn markdown_links(source: &str) -> Vec<(usize, String)> {
    let mut links = Vec::new();
    let mut remainder = source;
    let mut offset = 0;
    while let Some(open) = remainder.find("](") {
        let link_start = open + 2;
        let Some(close) = remainder[link_start..].find(')') else {
            break;
        };
        let link = remainder[link_start..link_start + close].trim().to_owned();
        links.push((offset + link_start, link));
        offset += link_start + close + 1;
        remainder = &remainder[link_start + close + 1..];
    }
    links
}

fn is_remote_link(link: &str) -> bool {
    link.contains("://") || link.starts_with("mailto:")
}

fn class_for_rule(rule_id: &str, category: DiagnosticCategory) -> TransformationClass {
    if rule_id.starts_with("CF-MD-")
        || rule_id.starts_with("CF-JSON-")
        || rule_id.starts_with("CF-YAML-")
        || rule_id.starts_with("CF-TOML-")
        || rule_id.starts_with("CF-HTML-")
        || rule_id.starts_with("CF-CSS-")
        || rule_id.starts_with("CF-DART-")
        || rule_id.starts_with("CF-PS-")
    {
        return TransformationClass::SafeAstFix;
    }
    match category {
        DiagnosticCategory::Style => TransformationClass::StyleOnly,
        DiagnosticCategory::DeadCode => TransformationClass::DeadCode,
        DiagnosticCategory::Complexity => TransformationClass::ComplexityReduction,
        DiagnosticCategory::Performance => TransformationClass::PerformanceCandidate,
        DiagnosticCategory::ApiMisuse => TransformationClass::ApiRefactor,
        _ => TransformationClass::SafeAstFix,
    }
}

fn python_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    match node.kind() {
        "except_clause" if text.trim() == "except:" => Some(Finding {
            rule_id: "PY-STYLE-001".to_owned(),
            severity: Severity::Warning,
            category: DiagnosticCategory::Correctness,
            confidence: Confidence::High,
            message: "Bare except catches system-exiting exceptions".to_owned(),
            explanation: "Use `except Exception:` unless BaseException handling is intentional."
                .to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: Some(FixSpec {
                replacement: "except Exception:".to_owned(),
                // Catching a narrower class can change exception propagation.
                safe: false,
                title: "Replace bare except".to_owned(),
            }),
        }),
        "comparison_operator" => {
            let mut cursor = node.walk();
            let children = node.children(&mut cursor).collect::<Vec<_>>();
            let mut operand_cursor = node.walk();
            let operands = node.named_children(&mut operand_cursor).collect::<Vec<_>>();
            if operands.len() != 2 || !operands.iter().any(|operand| operand.kind() == "none") {
                return None;
            }
            let operator = children
                .iter()
                .find(|child| matches!(child.kind(), "==" | "!="))?;
            let replacement_operator = if operator.kind() == "!=" {
                " is not "
            } else {
                " is "
            };
            let replacement = format!(
                "{}{}{}",
                node_text(source, operands[0]).trim(),
                replacement_operator,
                node_text(source, operands[1]).trim()
            );
            Some(Finding {
                rule_id: "PY-CORRECTNESS-001".to_owned(),
                severity: Severity::Warning,
                category: DiagnosticCategory::Correctness,
                confidence: Confidence::High,
                message: "Identity should be used when comparing with None".to_owned(),
                explanation: "`== None` can be overridden by user-defined equality and is less precise than `is None`.".to_owned(),
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                fix: Some(FixSpec {
                    replacement,
                    // A variable or call can implement custom equality. Only
                    // singleton comparisons have a syntactically known meaning.
                    safe: operands.iter().all(|o|matches!(o.kind(),"none"|"true"|"false")),
                    title: "Use identity comparison".to_owned(),
                }),
            })
        }
        "call" if text.starts_with("print(") => Some(Finding {
            rule_id: "PY-MAINTAINABILITY-001".to_owned(),
            severity: Severity::Info,
            category: DiagnosticCategory::Maintainability,
            confidence: Confidence::Low,
            message: "Print call may be debug output".to_owned(),
            explanation: "Library code usually uses logging or structured output instead of print."
                .to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        _ => None,
    }
}

fn rust_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    match node.kind() {
        "call_expression" if text.ends_with(".unwrap()") => Some(Finding {
            rule_id: "RS-CORRECTNESS-001".to_owned(),
            severity: Severity::Warning,
            category: DiagnosticCategory::Correctness,
            confidence: Confidence::High,
            message: "Unwrap can panic at runtime".to_owned(),
            explanation: "Handle the error or document why the invariant makes unwrap infallible.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        "binary_expression" => {
            // Inspect immediate operands, never search the complete expression text:
            // nested boolean expressions can contain unrelated len() and == 0.
            let operator = node.child_by_field_name("operator")?;
            let left = node.child_by_field_name("left")?;
            let right = node.child_by_field_name("right")?;
            if node_text(source, operator) != "=="
                || left.kind() != "call_expression"
                || right.kind() != "integer_literal"
                || node_text(source, right) != "0"
            {
                return None;
            }
            let function = left.child_by_field_name("function")?;
            let arguments = left.child_by_field_name("arguments")?;
            if function.kind() != "field_expression" || arguments.named_child_count() != 0 {
                return None;
            }
            let field = function.child_by_field_name("field")?;
            if node_text(source, field) != "len" {
                return None;
            }
            let receiver = node_text(source, function.child_by_field_name("value")?);
            Some(Finding {
                rule_id: "RS-PERFORMANCE-001".to_owned(),
                severity: Severity::Info,
                category: DiagnosticCategory::Performance,
                confidence: Confidence::Medium,
                message: "Length comparison can use is_empty".to_owned(),
                explanation: "Syntax suggests an emptiness check. Receiver types and custom method semantics are unresolved; review before applying and retain build/test gates.".to_owned(),
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                fix: Some(FixSpec {
                    replacement: format!("{receiver}.is_empty()"),
                    safe: false,
                    title: "Use is_empty".to_owned(),
                }),
            })
        }
        "unsafe_block" => Some(Finding {
            rule_id: "RS-SECURITY-001".to_owned(),
            severity: Severity::Warning,
            category: DiagnosticCategory::Security,
            confidence: Confidence::Medium,
            message: "Unsafe block requires a local safety argument".to_owned(),
            explanation: "Keep unsafe blocks minimal and document the invariants that make the operation sound.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        "macro_invocation" if text.trim_start().starts_with("panic!") => Some(Finding {
            rule_id: "RS-RUNTIME-001".to_owned(),
            severity: Severity::Info,
            category: DiagnosticCategory::Correctness,
            confidence: Confidence::Medium,
            message: "panic! is used in production code".to_owned(),
            explanation: "Return a typed error when callers can recover; reserve panic for unreachable invariants.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        _ => None,
    }
}

fn c_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    if node.kind() == "binary_expression" && text.contains("strlen(") && text.contains("== 0") {
        let start = text.find("strlen(")? + "strlen(".len();
        let end = text[start..].find(')')? + start;
        let argument = text[start..end].trim();
        if argument.is_empty() {
            return None;
        }
        return Some(Finding {
            rule_id: "C-PERFORMANCE-001".to_owned(),
            severity: Severity::Info,
            category: DiagnosticCategory::Performance,
            confidence: Confidence::Medium,
            message: "strlen equality can test the first byte".to_owned(),
            explanation: "This avoids scanning the full string, but requires a documented non-null precondition.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: Some(FixSpec {
                replacement: format!("{argument}[0] == '\\0'"),
                safe: false,
                title: "Use first-byte empty check".to_owned(),
            }),
        });
    }
    if node.kind() != "call_expression" {
        return None;
    }
    let (rule_id, message, explanation) = if text.starts_with("gets(") {
        (
            "C-SECURITY-001",
            "gets has no bounds checking",
            "Replace gets with fgets or a bounded parser.",
        )
    } else if text.starts_with("strcpy(") {
        (
            "C-SECURITY-002",
            "strcpy can overflow the destination buffer",
            "Prefer snprintf or an explicitly checked bounded copy.",
        )
    } else if text.starts_with("sprintf(") {
        (
            "C-SECURITY-003",
            "sprintf can overflow the destination buffer",
            "Prefer snprintf with an accurate destination size.",
        )
    } else if text.starts_with("system(") {
        (
            "C-SECURITY-004",
            "system executes a command string",
            "Use an exec-family API with structured arguments when possible.",
        )
    } else {
        return None;
    };
    Some(Finding {
        rule_id: rule_id.to_owned(),
        severity: Severity::Error,
        category: DiagnosticCategory::Security,
        confidence: Confidence::High,
        message: message.to_owned(),
        explanation: explanation.to_owned(),
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
        fix: None,
    })
}

fn javascript_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    match node.kind() {
        "variable_declaration" if text.trim_start().starts_with("var ") => Some(Finding {
            rule_id: "JS-MODERNIZE-001".to_owned(),
            severity: Severity::Warning,
            category: DiagnosticCategory::Maintainability,
            confidence: Confidence::Medium,
            message: "var has function scope and permits redeclaration".to_owned(),
            explanation: "Use let or const when hoisting behavior is not required. Verify closure capture before applying.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.start_byte() + 3,
            fix: Some(FixSpec {
                replacement: "let".to_owned(),
                safe: false,
                title: "Replace var with let".to_owned(),
            }),
        }),
        "binary_expression" => {
            let mut cursor = node.walk();
            let operator = node.children(&mut cursor).find(|child| {
                matches!(child.kind(), "==" | "!=")
            })?;
            let replacement = if operator.kind() == "==" { "===" } else { "!==" };
            Some(Finding {
                rule_id: "JS-CORRECTNESS-001".to_owned(),
                severity: Severity::Warning,
                category: DiagnosticCategory::Correctness,
                confidence: Confidence::Medium,
                message: "Loose equality performs implicit coercion".to_owned(),
                explanation: "Strict equality is usually safer, but verify intentional null/undefined coercion before applying.".to_owned(),
                start_byte: operator.start_byte(),
                end_byte: operator.end_byte(),
                fix: Some(FixSpec {
                    replacement: replacement.to_owned(),
                    safe: false,
                    title: "Use strict equality".to_owned(),
                }),
            })
        }
        "call_expression" if text.starts_with("console.log(") => Some(Finding {
            rule_id: "JS-STYLE-001".to_owned(),
            severity: Severity::Hint,
            category: DiagnosticCategory::Style,
            confidence: Confidence::Medium,
            message: "console.log may be debug output".to_owned(),
            explanation: "Route diagnostics through the application logger in production code.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        _ => None,
    }
}

fn java_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    match node.kind() {
        "catch_clause" => {
            let body = node.child_by_field_name("body")?;
            if body.named_child_count() != 0 {
                return None;
            }
            Some(Finding {
                rule_id: "JAVA-CORRECTNESS-001".to_owned(),
                severity: Severity::Warning,
                category: DiagnosticCategory::Correctness,
                confidence: Confidence::Medium,
                message: "Empty catch block swallows failures".to_owned(),
                explanation:
                    "Log, translate, or explicitly document why the exception can be ignored."
                        .to_owned(),
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                fix: None,
            })
        }
        "method_invocation" if text.starts_with("System.out.print") => Some(Finding {
            rule_id: "JAVA-MAINTAINABILITY-001".to_owned(),
            severity: Severity::Hint,
            category: DiagnosticCategory::Maintainability,
            confidence: Confidence::Medium,
            message: "System.out is usually not suitable for application logging".to_owned(),
            explanation: "Use a logging facade and structured context in production code."
                .to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        "binary_expression" if text.contains("==") && text.contains('"') => {
            let (left, right) = text.split_once("==")?;
            let left = left.trim();
            let right = right.trim();
            let replacement = if left.starts_with('"') && left.ends_with('"') {
                format!("{left}.equals({right})")
            } else if right.starts_with('"') && right.ends_with('"') {
                format!("{right}.equals({left})")
            } else {
                return None;
            };
            Some(Finding {
                rule_id: "JAVA-CORRECTNESS-002".to_owned(),
                severity: Severity::Warning,
                category: DiagnosticCategory::Correctness,
                confidence: Confidence::Medium,
                message: "String identity comparison is suspicious".to_owned(),
                explanation: "Value comparison with a string literal should use equals; the generated edit still requires a type check.".to_owned(),
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                fix: Some(FixSpec {
                    replacement,
                    safe: false,
                    title: "Compare by string value".to_owned(),
                }),
            })
        }
        _ => None,
    }
}

fn go_rule(source: &str, node: Node<'_>) -> Option<Finding> {
    let text = node_text(source, node);
    match node.kind() {
        "call_expression" if text.starts_with("strings.Index(") => {
            let parent = node.parent()?;
            if parent.kind() != "binary_expression" {
                return None;
            }
            let operator = node_text(source, parent.child_by_field_name("operator")?);
            if operator.trim() != ">=" {
                return None;
            }
            let left = parent.child_by_field_name("left")?;
            if node.id()!=left.id() || parent.has_error()
                || node_text(source,parent).contains("/*") || node_text(source,parent).contains("//") {
                return None;
            }
            // Only the exact presence check rewrites safely. A threshold like
            // `>= 0x10` compares a real index and must not be flattened.
            if node_text(source, parent.child_by_field_name("right")?).trim() != "0" {
                return None;
            }
            let args = text
                .strip_prefix("strings.Index(")?
                .strip_suffix(')')?;
            Some(Finding {
                rule_id: "GO-PERFORMANCE-001".to_owned(),
                severity: Severity::Info,
                category: DiagnosticCategory::Performance,
                confidence: Confidence::High,
                message: "Use strings.Contains for substring presence".to_owned(),
                explanation: "`strings.Index(s, sub) >= 0` computes an index that is not otherwise used.".to_owned(),
                start_byte: parent.start_byte(),
                end_byte: parent.end_byte(),
                fix: Some(FixSpec {
                    replacement: format!("strings.Contains({args})"),
                    safe: true,
                    title: "Use strings.Contains".to_owned(),
                }),
            })
        }
        "call_expression" if text.starts_with("panic(") => Some(Finding {
            rule_id: "GO-RUNTIME-001".to_owned(),
            severity: Severity::Info,
            category: DiagnosticCategory::Correctness,
            confidence: Confidence::Medium,
            message: "panic is used in production code".to_owned(),
            explanation: "Return an error when callers can recover; keep panic for unrecoverable startup failures.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        "call_expression" if text.starts_with("fmt.Print") => Some(Finding {
            rule_id: "GO-MAINTAINABILITY-001".to_owned(),
            severity: Severity::Hint,
            category: DiagnosticCategory::Maintainability,
            confidence: Confidence::Low,
            message: "Direct print call may be debug output".to_owned(),
            explanation: "CLI entry points may intentionally print; libraries generally return data or errors.".to_owned(),
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            fix: None,
        }),
        _ => None,
    }
}

fn node_text<'a>(source: &'a str, node: Node<'_>) -> &'a str {
    source.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_none_comparison_has_safe_fix() {
        let findings = analyze_source(
            "python-builtin",
            Language::Python,
            Path::new("example.py"),
            "if value == None:\n    pass\n",
        );
        let finding = findings
            .iter()
            .find(|item| item.rule_id == "PY-CORRECTNESS-001")
            .expect("finding");
        assert_eq!(finding.fixes.len(), 1);
        assert_eq!(finding.fixes[0].edits[0].replacement, "value is None");
    }

    #[test]
    fn python_none_rule_ignores_string_literals_and_chained_comparisons() {
        for source in [
            "if value == \"None\":\n    pass\n",
            "if value == None == other:\n    pass\n",
            "if value is None:\n    pass\n",
        ] {
            let findings = analyze_source(
                "python-builtin",
                Language::Python,
                Path::new("example.py"),
                source,
            );
            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.rule_id == "PY-CORRECTNESS-001"),
                "{source}"
            );
        }
    }

    #[test]
    fn java_empty_catch_rule_uses_ast_body_and_ignores_documented_or_nonempty_handlers() {
        let empty = "class Example { void run() { try { work(); } catch (Exception e) { } } }";
        let findings = analyze_source(
            "java-builtin",
            Language::Java,
            Path::new("Example.java"),
            empty,
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.rule_id == "JAVA-CORRECTNESS-001")
        );

        for source in [
            "class Example { void run() { try { work(); } catch (Exception e) { /* documented */ } } }",
            "class Example { void run() { try { work(); } catch (Exception e) { log(e); } } }",
        ] {
            let findings = analyze_source(
                "java-builtin",
                Language::Java,
                Path::new("Example.java"),
                source,
            );
            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.rule_id == "JAVA-CORRECTNESS-001"),
                "{source}"
            );
        }
    }

    #[test]
    fn broken_rust_is_reported_as_parse_error() {
        let findings = analyze_source(
            "rust-builtin",
            Language::Rust,
            Path::new("example.rs"),
            "fn main( {",
        );
        assert!(findings.iter().any(|item| item.rule_id == "PARSE-001"));
    }

    #[test]
    fn rust_length_rule_uses_direct_operands_and_does_not_claim_type_evidence() {
        for expression in [
            "items.len() >= limit || remaining == 0",
            "items.len() + remaining == 0",
            "items.len() == 0xff",
            "items.len() == 01",
            "items.len(1) == 0",
            "items.length() == 0",
        ] {
            let source = format!("fn check() {{ let result = {expression}; }}");
            let findings = analyze_source(
                "rust-builtin",
                Language::Rust,
                Path::new("example.rs"),
                &source,
            );
            assert!(
                !findings.iter().any(|f| f.rule_id == "RS-PERFORMANCE-001"),
                "{expression}"
            );
        }
        let source = "fn check() { let result = items.len()==0 || remaining == 0; }";
        let findings = analyze_source(
            "rust-builtin",
            Language::Rust,
            Path::new("example.rs"),
            source,
        );
        let findings: Vec<_> = findings
            .iter()
            .filter(|f| f.rule_id == "RS-PERFORMANCE-001")
            .collect();
        assert_eq!(findings.len(), 1);
        let finding = findings[0];
        assert_eq!(
            &source[finding.range.start_byte..finding.range.end_byte],
            "items.len()==0"
        );
        assert!(!finding.safe_fix_available);
        assert_eq!(finding.confidence, Confidence::Medium);
        assert_eq!(finding.fixes[0].edits[0].replacement, "items.is_empty()");
    }

    #[test]
    fn go_presence_check_rewrites_exact_zero_comparison() {
        let source =
            "package p\n\nfunc check(s string) bool {\n\treturn strings.Index(s, \"x\") >= 0\n}\n";
        let findings = analyze_source("go-builtin", Language::Go, Path::new("example.go"), source);
        let findings: Vec<_> = findings
            .iter()
            .filter(|f| f.rule_id == "GO-PERFORMANCE-001")
            .collect();
        assert_eq!(findings.len(), 1);
        let finding = findings[0];
        assert!(
            finding.safe_fix_available,
            "exact `>= 0` presence checks are safely rewritten"
        );
        assert_eq!(
            finding.fixes[0].edits[0].replacement,
            "strings.Contains(s, \"x\")"
        );
    }

    #[test]
    fn go_presence_check_does_not_rewrite_index_threshold() {
        for source in [
            "package p\n\nfunc check(s string) bool {\n\treturn strings.Index(s, \"x\") >= 0x10\n}\n",
            "package p\n\nfunc check(s string) bool {\n\treturn strings.Index(s, \"x\") > -1\n}\n",
            "package p\n\nfunc check(s string) int {\n\treturn strings.Index(s, \"x\")\n}\n",
            "package p\n\nfunc check(s string) bool {\n\treturn 0 <= strings.Index(s, \"x\")\n}\n",
        ] {
            let findings =
                analyze_source("go-builtin", Language::Go, Path::new("example.go"), source);
            assert!(
                !findings.iter().any(|f| f.rule_id == "GO-PERFORMANCE-001"),
                "{source}"
            );
        }
    }
}
