//! Bounded syntax facts for on-demand context. Name matching is not call resolution.
use std::path::Path;

use codeforge_protocol::{Language, SourceRange};
use serde::Serialize;

use crate::{EngineError, language};

#[derive(Debug, Clone, Serialize)]
pub struct SyntaxSymbol {
    pub name: String,
    pub range: SourceRange,
    pub calls: Vec<String>,
    pub test_hint: bool,
}

/// One import declaration exactly as written. The specifier is never resolved
/// here: turning it into a workspace file is [ADR-0009](../../../docs/genesis/adr/ADR-0009-dependency-analysis.md)'s
/// resolver job, and keeping the two apart is what stops a guess from being
/// reported as a dependency fact.
#[derive(Debug, Clone, Serialize)]
pub struct SyntaxImport {
    /// Specifier text without quotes or angle brackets.
    pub specifier: String,
    /// Grammar node kind that produced the declaration.
    pub kind: String,
    /// Names bound by a `from ... import ...` / `import ...` style declaration.
    pub names: Vec<String>,
    /// True for `#include <...>`; those never resolve inside a workspace.
    pub system: bool,
    /// 1-based line of the declaration.
    pub line: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyntaxFacts {
    pub symbols: Vec<SyntaxSymbol>,
    pub truncated: bool,
    pub syntax_errors: bool,
}
pub fn syntax_facts(
    language: Language,
    path: &Path,
    source: &str,
) -> Result<SyntaxFacts, EngineError> {
    let detailed = syntax_facts_with_imports(language, path, source)?;
    Ok(SyntaxFacts {
        symbols: detailed.symbols,
        truncated: detailed.truncated,
        syntax_errors: detailed.syntax_errors,
    })
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct ExtendedSyntaxFacts {
    pub symbols: Vec<SyntaxSymbol>,
    pub imports: Vec<SyntaxImport>,
    /// False for languages outside the ADR-0009 first batch. A false here means
    /// "not extracted", which is different from "extracted and found nothing".
    pub imports_supported: bool,
    pub truncated: bool,
    pub syntax_errors: bool,
}

/// Languages whose import declarations are extracted. Dart has a vendored grammar
/// but no named field for its import URI, and PowerShell has no import syntax;
/// both stay out rather than produce uncertain edges.
pub fn import_supported(language: Language) -> bool {
    matches!(
        language,
        Language::Rust
            | Language::Python
            | Language::JavaScript
            | Language::TypeScript
            | Language::Go
            | Language::Java
            | Language::C
    )
}

const MAX_IMPORTS: usize = 2048;

/// Reuse the existing grammars. Bounds limit AST work as well as returned facts.
pub fn syntax_facts_with_imports(
    language: Language,
    path: &Path,
    source: &str,
) -> Result<ExtendedSyntaxFacts, EngineError> {
    let tree = language::parse(language, path, source)
        .map_err(|error| EngineError::Failed(error.to_string()))?;
    let mut facts = ExtendedSyntaxFacts {
        syntax_errors: tree.root_node().has_error(),
        imports_supported: import_supported(language),
        ..ExtendedSyntaxFacts::default()
    };
    if facts.imports_supported {
        let (imports, truncated) = extract_imports(language, source, tree.root_node());
        facts.imports = imports;
        facts.truncated |= truncated;
    }
    let mut stack = vec![(tree.root_node(), None)];
    let mut visited = 0;
    let mut calls = 0;
    while let Some((node, mut owner)) = stack.pop() {
        visited += 1;
        if visited > 100_000 || facts.symbols.len() >= 512 || calls >= 4096 {
            facts.truncated = true;
            break;
        }
        if matches!(
            node.kind(),
            "function_item"
                | "function_definition"
                | "function_declaration"
                | "method_definition"
                | "method_declaration"
        ) && let Some(name) = node.child_by_field_name("name")
            && let Ok(name) = name.utf8_text(source.as_bytes())
        {
            let range = SourceRange::from_offsets(source, node.start_byte(), node.end_byte())
                .map_err(|error| EngineError::Failed(error.to_string()))?;
            owner = Some(facts.symbols.len());
            let prefix = &source[..node.start_byte()];
            let preceding = prefix.lines().rev().take(2).collect::<Vec<_>>().join(" ");
            facts.symbols.push(SyntaxSymbol {
                name: name.to_owned(),
                range,
                calls: Vec::new(),
                test_hint: name.starts_with("test_")
                    || name.starts_with("Test")
                    || preceding.contains("#[test]")
                    || preceding.contains("#[tokio::test]"),
            });
        }
        if matches!(
            node.kind(),
            "call_expression" | "call" | "method_invocation"
        ) && let Some(owner) = owner
            && let Some(function) = node
                .child_by_field_name("function")
                .or_else(|| node.child_by_field_name("name"))
        {
            let name = if matches!(function.kind(), "identifier" | "field_identifier") {
                Some(function)
            } else {
                function
                    .child_by_field_name("name")
                    .or_else(|| function.child_by_field_name("field"))
                    .or_else(|| function.child_by_field_name("attribute"))
            };
            if let Some(name) = name.and_then(|name| name.utf8_text(source.as_bytes()).ok()) {
                facts.symbols[owner].calls.push(name.to_owned());
                calls += 1;
            }
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev().map(|child| (child, owner)));
    }
    for symbol in &mut facts.symbols {
        symbol.calls.sort();
        symbol.calls.dedup();
    }
    Ok(facts)
}

fn extract_imports(
    language: Language,
    source: &str,
    root: tree_sitter::Node,
) -> (Vec<SyntaxImport>, bool) {
    let mut imports = Vec::new();
    let mut truncated = false;
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            truncated = true;
            break;
        }
        if let Some(import) = import_for(language, source, node) {
            if imports.len() >= MAX_IMPORTS {
                truncated = true;
                break;
            }
            imports.push(import);
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    (imports, truncated)
}

fn import_for(language: Language, source: &str, node: tree_sitter::Node) -> Option<SyntaxImport> {
    let line = node.start_position().row as u32 + 1;
    let push = |specifier: String, kind: &str, names: Vec<String>, system: bool| {
        Some(SyntaxImport {
            specifier,
            kind: kind.to_owned(),
            names,
            system,
            line,
        })
    };
    match language {
        // The grammar locates the declaration; the specifier is then normalised
        // textually because `use` allows brace groups, wildcards and aliases that
        // the tree spreads across several node kinds.
        Language::Rust if matches!(node.kind(), "use_declaration" | "mod_item") => {
            if node.kind() == "mod_item" {
                // `mod name;` pulls another file in; `mod name { .. }` is inline.
                if node.child_by_field_name("body").is_some() {
                    return None;
                }
                let name = node.child_by_field_name("name")?;
                return push(node_text(name, source)?, "mod_item", Vec::new(), false);
            }
            let text = node_text(node, source)?;
            let inner = text.strip_prefix("use")?.trim_start();
            let inner = inner.strip_suffix(';')?.trim_end();
            let head = match inner.find('{') {
                Some(index) => inner[..index].trim_end(),
                None => inner,
            };
            let path = head.split_whitespace().next()?.trim_end();
            let path = path.strip_suffix("::*").unwrap_or(path);
            let path = path.trim_end_matches(':');
            if path.is_empty() {
                None
            } else {
                push(path.to_owned(), "use_declaration", Vec::new(), false)
            }
        }
        Language::Python => match node.kind() {
            "import_statement" => {
                let mut specifiers = Vec::new();
                collect_kind_text(node, source, &["dotted_name"], &mut specifiers);
                if specifiers.is_empty() {
                    None
                } else {
                    Some(SyntaxImport {
                        specifier: specifiers.join(","),
                        kind: "import_statement".to_owned(),
                        names: Vec::new(),
                        system: false,
                        line,
                    })
                }
            }
            "import_from_statement" => {
                let module = node.child_by_field_name("module_name")?;
                let specifier = node_text(module, source)?;
                let mut names = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.id() == module.id() {
                        continue;
                    }
                    if matches!(child.kind(), "identifier" | "dotted_name")
                        && let Ok(text) = child.utf8_text(source.as_bytes())
                    {
                        names.push(text.to_owned());
                    }
                }
                push(specifier, "import_from_statement", names, false)
            }
            _ => None,
        },
        Language::JavaScript | Language::TypeScript => {
            if !matches!(
                node.kind(),
                "import_statement" | "export_statement" | "import_require_clause"
            ) {
                return None;
            }
            let literal = node.child_by_field_name("source")?;
            push(
                unquote(&node_text(literal, source)?).to_owned(),
                node.kind(),
                Vec::new(),
                false,
            )
        }
        Language::Go if node.kind() == "import_spec" => {
            let literal = node.child_by_field_name("path")?;
            push(
                unquote(&node_text(literal, source)?).to_owned(),
                "import_spec",
                Vec::new(),
                false,
            )
        }
        Language::Java if node.kind() == "import_declaration" => {
            let path = first_preorder(node, &["scoped_identifier"])?;
            push(
                node_text(path, source)?,
                "import_declaration",
                Vec::new(),
                false,
            )
        }
        Language::C if node.kind() == "preproc_include" => {
            let literal = node.child_by_field_name("path")?;
            let system = literal.kind() == "system_lib_string";
            push(
                unquote(&node_text(literal, source)?).to_owned(),
                "preproc_include",
                Vec::new(),
                system,
            )
        }
        _ => None,
    }
}

fn node_text(node: tree_sitter::Node, source: &str) -> Option<String> {
    node.utf8_text(source.as_bytes()).ok().map(str::to_owned)
}

/// Drops the quoting a grammar leaves on a literal: `"x"`, `'x'`, `` `x` ``, `<x>`.
fn unquote(text: &str) -> &str {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && matches!(
            (bytes[0], bytes[bytes.len() - 1]),
            (b'"', b'"') | (b'\'', b'\'') | (b'`', b'`') | (b'<', b'>')
        )
    {
        return &trimmed[1..trimmed.len() - 1];
    }
    trimmed
}

fn first_preorder<'tree>(
    node: tree_sitter::Node<'tree>,
    kinds: &[&str],
) -> Option<tree_sitter::Node<'tree>> {
    if kinds.contains(&node.kind()) {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = first_preorder(child, kinds) {
            return Some(found);
        }
    }
    None
}

fn collect_kind_text(node: tree_sitter::Node, source: &str, kinds: &[&str], out: &mut Vec<String>) {
    if kinds.contains(&node.kind())
        && let Ok(text) = node.utf8_text(source.as_bytes())
    {
        out.push(text.to_owned());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_kind_text(child, source, kinds, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_calls_but_not_comments_or_string_literals() {
        let source = "fn leaf() {}\n#[test]\nfn test_leaf() { leaf(); let s = \"imaginary()\"; /* nope() */ }";
        let facts = syntax_facts_with_imports(Language::Rust, Path::new("test.rs"), source)
            .expect("fixture");
        assert_eq!(facts.symbols.len(), 2);
        assert_eq!(facts.symbols[1].calls, ["leaf"]);
        assert!(facts.symbols[1].test_hint);
        assert_eq!(facts.symbols[1].range.start_line, 3);
    }

    #[test]
    fn nested_python_calls_belong_to_the_inner_function() {
        let facts = syntax_facts_with_imports(
            Language::Python,
            Path::new("a.py"),
            "def outer():\n    def inner():\n        target()\n    inner()\n",
        )
        .expect("fixture");
        assert_eq!(facts.symbols[0].calls, ["inner"]);
        assert_eq!(facts.symbols[1].calls, ["target"]);
    }

    #[test]
    fn rust_module_and_use_declarations_are_extracted_with_normalised_paths() {
        let facts = syntax_facts_with_imports(
            Language::Rust,
            Path::new("src/main.rs"),
            "mod leaf;\nmod inline {\n    fn inner() {}\n}\nuse std::collections::HashMap;\nuse crate::model::{User, Role};\nuse serde::Serialize as Ser;\nuse super::leaf;\n",
        )
        .expect("fixture");
        assert!(facts.imports_supported);
        let declarations: Vec<_> = facts
            .imports
            .iter()
            .map(|import| (import.specifier.as_str(), import.kind.as_str()))
            .collect();
        assert_eq!(
            declarations,
            [
                ("leaf", "mod_item"),
                ("std::collections::HashMap", "use_declaration"),
                ("crate::model", "use_declaration"),
                ("serde::Serialize", "use_declaration"),
                ("super::leaf", "use_declaration"),
            ]
        );
    }

    #[test]
    fn python_imports_keep_the_module_and_the_bound_names() {
        let facts = syntax_facts_with_imports(
            Language::Python,
            Path::new("a.py"),
            "import os.path\nfrom .rels import leaf, stem\n",
        )
        .expect("fixture");
        assert_eq!(facts.imports.len(), 2);
        assert_eq!(facts.imports[0].kind, "import_statement");
        assert_eq!(facts.imports[0].specifier, "os.path");
        assert!(facts.imports[0].names.is_empty());
        assert_eq!(facts.imports[1].kind, "import_from_statement");
        assert_eq!(facts.imports[1].specifier, ".rels");
        assert_eq!(facts.imports[1].names, ["leaf", "stem"]);
    }

    #[test]
    fn javascript_and_typescript_imports_keep_the_literal_specifier() {
        let js = syntax_facts_with_imports(
            Language::JavaScript,
            Path::new("a.js"),
            "import fs from \"node:fs\";\nimport \"./style.css\";\nexport * from \"./mod.js\";\n",
        )
        .expect("fixture");
        let specifiers: Vec<_> = js
            .imports
            .iter()
            .map(|import| import.specifier.as_str())
            .collect();
        assert_eq!(specifiers, ["node:fs", "./style.css", "./mod.js"]);

        let ts = syntax_facts_with_imports(
            Language::TypeScript,
            Path::new("a.ts"),
            "import { readFileSync } from \"node:fs\";\nexport { value } from \"./y.js\";\n",
        )
        .expect("fixture");
        let specifiers: Vec<_> = ts
            .imports
            .iter()
            .map(|import| import.specifier.as_str())
            .collect();
        assert_eq!(specifiers, ["node:fs", "./y.js"]);
    }

    #[test]
    fn go_import_specs_are_extracted_with_and_without_a_binding() {
        let facts = syntax_facts_with_imports(
            Language::Go,
            Path::new("a.go"),
            "import (\n    \"fmt\"\n    spec \"example.com/internal/pkg\"\n)\n",
        )
        .expect("fixture");
        let specifiers: Vec<_> = facts
            .imports
            .iter()
            .map(|import| import.specifier.as_str())
            .collect();
        assert_eq!(specifiers, ["fmt", "example.com/internal/pkg"]);
    }

    #[test]
    fn java_import_declarations_are_extracted() {
        let facts = syntax_facts_with_imports(
            Language::Java,
            Path::new("A.java"),
            "import java.util.List;\nimport static java.util.Collections.emptyList;\n",
        )
        .expect("fixture");
        let specifiers: Vec<_> = facts
            .imports
            .iter()
            .map(|import| import.specifier.as_str())
            .collect();
        assert_eq!(
            specifiers,
            ["java.util.List", "java.util.Collections.emptyList"]
        );
    }

    #[test]
    fn c_includes_distinguish_system_from_local() {
        let facts = syntax_facts_with_imports(
            Language::C,
            Path::new("a.c"),
            "#include <stdio.h>\n#include \"local.h\"\n",
        )
        .expect("fixture");
        assert_eq!(facts.imports.len(), 2);
        assert_eq!(facts.imports[0].specifier, "stdio.h");
        assert!(facts.imports[0].system);
        assert_eq!(facts.imports[1].specifier, "local.h");
        assert!(!facts.imports[1].system);
    }

    #[test]
    fn languages_outside_the_first_batch_report_unsupported_instead_of_silently_empty() {
        for (language, path, source) in [
            (Language::Dart, "a.dart", "void main() {}"),
            (Language::PowerShell, "a.ps1", "Write-Host 'x'"),
        ] {
            let facts =
                syntax_facts_with_imports(language, Path::new(path), source).expect("fixture");
            assert!(
                !facts.imports_supported,
                "{language:?} must be declared unsupported"
            );
            assert!(facts.imports.is_empty());
        }
        assert!(syntax_facts_with_imports(Language::Markdown, Path::new("a.md"), "# x").is_err());
    }
}
