//! Workspace dependency analysis (ADR-0009).
//!
//! Import declarations are resolved against the real file set. A specifier that
//! matches nothing is reported with a reason; it is never turned into a guess,
//! and a manifest dependency is never reported as a file edge.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use codeforge_engines::{SyntaxImport, import_supported, syntax_facts_with_imports};
use codeforge_protocol::Language;
use codeforge_workspace::{FileRecord, WorkspaceManager};
use serde::Serialize;

use crate::CoreError;

const MAX_FILES: usize = 8192;
const MAX_EDGES: usize = 20_000;
const MAX_SOURCE_BYTES: usize = 1024 * 1024;

/// The two relationship layers this graph can carry. They never impersonate each
/// other: an import edge names a workspace file (a Go package directory for Go),
/// a manifest edge names a declared package. The name-match symbol layer is not a
/// dependency edge — it keeps its own `ambiguous` marker in
/// [`crate::context::SourceGraph`] and is surfaced by `impact_analyze`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyEdgeKind {
    Import,
    ManifestDependency,
}

impl DependencyEdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::ManifestDependency => "manifest_dependency",
        }
    }

    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "import" => Some(Self::Import),
            "manifest_dependency" => Some(Self::ManifestDependency),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DependencyEdge {
    /// Workspace-relative importer, or the manifest file for a package dependency.
    pub from: String,
    /// Workspace-relative target file, Go package directory, or package name.
    pub to: String,
    pub kind: DependencyEdgeKind,
    /// `syntax`, `manifest` or `heuristic`. Never `semantic`.
    pub provenance: &'static str,
    /// Specifier exactly as written in the source.
    pub specifier: String,
    /// 1-based declaration line; 0 for manifest dependencies.
    pub line: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnresolvedImport {
    pub from: String,
    pub specifier: String,
    pub line: u32,
    pub reason: &'static str,
    /// Candidates that made the declaration ambiguous; empty for every other reason.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LanguageCoverage {
    pub files: usize,
    pub declarations: usize,
    pub resolved: usize,
    pub ambiguous: usize,
    pub unresolved: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DependencyCoverage {
    pub files_scanned: usize,
    pub declarations_found: usize,
    pub resolved: usize,
    pub ambiguous: usize,
    pub unresolved: usize,
    pub manifest_dependencies: usize,
    /// Files whose language is outside the ADR-0009 first batch. Counted, never
    /// silently treated as "no dependencies".
    pub unsupported_files: usize,
    pub by_language: BTreeMap<String, LanguageCoverage>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DependencyGraph {
    pub edges: Vec<DependencyEdge>,
    pub unresolved: Vec<UnresolvedImport>,
    pub coverage: DependencyCoverage,
    pub limits: Vec<String>,
    /// Set when a file could not be read or parsed, or the file budget ran out.
    pub partial: bool,
    /// Set when the edge budget ran out.
    pub truncated: bool,
}

/// Mechanisms that are deliberately not modelled. Reported with every result so
/// a partial graph can never be read as a complete one.
pub const LIMITS: [&str; 10] = [
    "tsconfig paths / package.json imports aliases are not resolved",
    "conditional exports and bundler extension resolution are not modelled",
    "Python re-export chains are not followed; a from-import reports the module it names and only falls back to submodule names when that module does not resolve",
    "a Rust `use` path whose last segment is both a submodule and an item inside the preceding module resolves to the submodule reading",
    "bare require() call expressions are not treated as import declarations",
    "macro-, attribute- and build-time generated imports are invisible",
    "multi-crate Cargo workspaces and cross-crate imports are not resolved",
    "Go import edges name package directories, not individual files",
    "Java and C resolution assumes single-root source layouts; custom include paths are reported unresolved",
    "Cargo target-specific dependencies are not collected",
];

pub fn build(root: &Path, max_files: usize) -> Result<DependencyGraph, CoreError> {
    let workspace = WorkspaceManager::open(root)?;
    let mut records = workspace.records();
    records.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let limit = max_files.clamp(1, MAX_FILES);

    let files: BTreeSet<String> = records
        .iter()
        .map(|record| normalize(&record.relative_path))
        .collect();
    let dirs: BTreeSet<String> = ancestor_dirs(&files);
    let crate_root = rust_crate_root(&files, root);
    let go_module = go_module_path(root);

    let mut graph = DependencyGraph {
        partial: records.len() > limit,
        ..Default::default()
    };
    for record in records.iter().take(limit) {
        let relative = normalize(&record.relative_path);
        let Some(language) = record.language else {
            graph.coverage.unsupported_files += 1;
            continue;
        };
        if !import_supported(language) {
            graph.coverage.unsupported_files += 1;
            continue;
        }
        if record.size > MAX_SOURCE_BYTES as u64 {
            graph.truncated = true;
            continue;
        }
        let Ok(source) = std::fs::read_to_string(&record.path) else {
            graph.partial = true;
            continue;
        };
        let Ok(facts) = syntax_facts_with_imports(language, &record.relative_path, &source) else {
            graph.partial = true;
            continue;
        };
        graph.partial |= facts.truncated;
        graph.coverage.files_scanned += 1;
        let entry = graph
            .coverage
            .by_language
            .entry(language.as_str().to_owned())
            .or_default();
        entry.files += 1;
        for import in &facts.imports {
            entry.declarations += 1;
            graph.coverage.declarations_found += 1;
            let resolution = resolve(
                language,
                &relative,
                import,
                &files,
                &dirs,
                crate_root.as_deref(),
                go_module.as_deref(),
            );
            let targets = match resolution {
                Resolution::Edge(target) => vec![target],
                Resolution::Edges(targets) => targets,
                Resolution::Ambiguous(candidates) => {
                    graph.unresolved.push(UnresolvedImport {
                        from: relative.clone(),
                        specifier: import.specifier.clone(),
                        line: import.line,
                        reason: "ambiguous",
                        candidates,
                    });
                    entry.ambiguous += 1;
                    graph.coverage.ambiguous += 1;
                    continue;
                }
                Resolution::Unresolved(reason) => {
                    graph.unresolved.push(UnresolvedImport {
                        from: relative.clone(),
                        specifier: import.specifier.clone(),
                        line: import.line,
                        reason,
                        candidates: Vec::new(),
                    });
                    entry.unresolved += 1;
                    graph.coverage.unresolved += 1;
                    continue;
                }
            };
            for target in targets {
                if graph.edges.len() >= MAX_EDGES {
                    graph.truncated = true;
                    break;
                }
                graph.edges.push(DependencyEdge {
                    from: relative.clone(),
                    to: target,
                    kind: DependencyEdgeKind::Import,
                    provenance: "syntax",
                    specifier: import.specifier.clone(),
                    line: import.line,
                });
                entry.resolved += 1;
                graph.coverage.resolved += 1;
            }
        }
    }

    for edge in manifest_dependencies(&records) {
        if graph.edges.len() >= MAX_EDGES {
            graph.truncated = true;
            break;
        }
        graph.coverage.manifest_dependencies += 1;
        graph.edges.push(edge);
    }
    graph.limits = LIMITS.iter().map(|limit| (*limit).to_owned()).collect();
    Ok(graph)
}

/// Package names declared by manifests. These are reported as facts the project
/// states about itself; they are never resolved to files.
fn manifest_dependencies(records: &[FileRecord]) -> Vec<DependencyEdge> {
    let mut edges = Vec::new();
    for record in records {
        let relative = normalize(&record.relative_path);
        let file_name = relative.rsplit('/').next().unwrap_or("");
        let Ok(text) = std::fs::read_to_string(&record.path) else {
            continue;
        };
        let names: Vec<String> = match file_name {
            "Cargo.toml" => {
                let Ok(value) = toml::from_str::<toml::Value>(&text) else {
                    continue;
                };
                let mut names = Vec::new();
                for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    table_keys(&value, table, &mut names);
                }
                names
            }
            "package.json" => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                let mut names = Vec::new();
                for table in [
                    "dependencies",
                    "devDependencies",
                    "peerDependencies",
                    "optionalDependencies",
                ] {
                    if let Some(object) = value.get(table).and_then(serde_json::Value::as_object) {
                        names.extend(object.keys().cloned());
                    }
                }
                names
            }
            "pyproject.toml" => {
                let Ok(value) = toml::from_str::<toml::Value>(&text) else {
                    continue;
                };
                let mut names = Vec::new();
                if let Some(requirements) = value
                    .get("project")
                    .and_then(|project| project.get("dependencies"))
                    .and_then(toml::Value::as_array)
                {
                    for requirement in requirements {
                        if let Some(text) = requirement.as_str()
                            && let Some(name) = leading_package_name(text)
                        {
                            names.push(name.to_owned());
                        }
                    }
                }
                names
            }
            "go.mod" => go_require_names(&text),
            _ => Vec::new(),
        };
        for name in names {
            edges.push(DependencyEdge {
                from: relative.clone(),
                to: name,
                kind: DependencyEdgeKind::ManifestDependency,
                provenance: "manifest",
                specifier: String::new(),
                line: 0,
            });
        }
    }
    edges
}

fn table_keys(value: &toml::Value, key: &str, out: &mut Vec<String>) {
    if let Some(table) = value.get(key).and_then(toml::Value::as_table) {
        out.extend(table.keys().cloned());
    }
}

/// Both `require` forms of a `go.mod`: `require X vY` and `require ( X vY )`.
fn go_require_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if in_block {
            if let Some(inner) = trimmed.strip_suffix(')') {
                in_block = false;
                if let Some(name) = require_package(inner) {
                    names.push(name);
                }
            } else if let Some(name) = require_package(trimmed) {
                names.push(name);
            }
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("require") else {
            continue;
        };
        let rest = rest.trim();
        if rest.starts_with('(') {
            in_block = true;
        } else if let Some(name) = require_package(rest) {
            names.push(name);
        }
    }
    names
}

/// First token of a `require` entry, rejecting the block closer and comments.
fn require_package(rest: &str) -> Option<String> {
    let token = rest.split_whitespace().next()?;
    if token.starts_with("//") || token.starts_with(')') {
        return None;
    }
    Some(token.to_owned())
}

/// PEP 508 requirement: the package name is the leading identifier run.
fn leading_package_name(requirement: &str) -> Option<&str> {
    let end = requirement
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '[')))
        .unwrap_or(requirement.len());
    let name = &requirement[..end];
    if name.is_empty() { None } else { Some(name) }
}

/// A candidate group. `multiple` is set only for a `from ... import a, b` name
/// tier, where each distinct name is its own dependency rather than an
/// alternative reading of one declaration.
struct CandidateGroup {
    paths: Vec<String>,
    multiple: bool,
}

impl CandidateGroup {
    fn single(paths: Vec<String>) -> Self {
        Self {
            paths,
            multiple: false,
        }
    }

    fn many(paths: Vec<String>) -> Self {
        Self {
            paths,
            multiple: true,
        }
    }
}

enum Resolution {
    Edge(String),
    Edges(Vec<String>),
    Ambiguous(Vec<String>),
    Unresolved(&'static str),
}

/// Candidate groups in priority order. The first group holding at least one real
/// workspace file wins; a group holding two is ambiguity and is reported as such
/// rather than resolved by picking one.
fn resolve(
    language: Language,
    from: &str,
    import: &SyntaxImport,
    files: &BTreeSet<String>,
    dirs: &BTreeSet<String>,
    crate_root: Option<&str>,
    go_module: Option<&str>,
) -> Resolution {
    let specifier = import.specifier.trim();
    if specifier.is_empty() {
        return Resolution::Unresolved("not_in_workspace");
    }
    if import.system {
        return Resolution::Unresolved("external_package");
    }
    let (groups, fallback) = candidates(language, from, import, crate_root, go_module);
    for group in &groups {
        let hits: Vec<String> = group
            .paths
            .iter()
            .filter(|candidate| {
                if language == Language::Go {
                    dirs.contains(candidate.as_str())
                } else {
                    files.contains(candidate.as_str())
                }
            })
            .cloned()
            .collect();
        match hits.len() {
            0 => {}
            1 => return Resolution::Edge(hits.into_iter().next().expect("one hit")),
            _ if group.multiple => return Resolution::Edges(hits),
            _ => return Resolution::Ambiguous(hits),
        }
    }
    Resolution::Unresolved(fallback)
}

fn candidates(
    language: Language,
    from: &str,
    import: &SyntaxImport,
    crate_root: Option<&str>,
    go_module: Option<&str>,
) -> (Vec<CandidateGroup>, &'static str) {
    let from_dir = parent_dir(from);
    let specifier = import.specifier.trim();
    match language {
        Language::Rust => {
            // `mod name;` names a module of the current module, with no item
            // reading: there is exactly one file it can mean.
            if import.kind == "mod_item" {
                let path = module_path(&module_dir(from), specifier);
                return (
                    vec![CandidateGroup::single(rust_file_candidates(&path))],
                    "not_in_workspace",
                );
            }
            let (base, rest, item_reading) = if let Some(rest) = specifier.strip_prefix("crate::") {
                match crate_root {
                    Some(base) => (base.to_owned(), rest.to_owned(), true),
                    None => return (Vec::new(), "source_root_unknown"),
                }
            } else if let Some(rest) = specifier.strip_prefix("super::") {
                (super_base(from), rest.to_owned(), true)
            } else if let Some(rest) = specifier.strip_prefix("self::") {
                (module_dir(from), rest.to_owned(), false)
            } else {
                return (Vec::new(), "external_package");
            };
            if base.is_empty() {
                // `super::` at the crate root has no parent. Reinterpreting it as
                // a root-level module would invent an edge.
                return (Vec::new(), "not_in_workspace");
            }
            let path = module_path(&base, &rest);
            if !item_reading {
                return (
                    vec![CandidateGroup::single(rust_file_candidates(&path))],
                    "not_in_workspace",
                );
            }
            // A `use` path's last segment is either a module of its own or an item
            // inside the preceding module. Both readings are offered, module first,
            // so a unique hit is still required before any edge is produced.
            let mut groups = vec![CandidateGroup::single(rust_file_candidates(&path))];
            if let Some((parent, _)) = path.rsplit_once('/') {
                groups.push(CandidateGroup::single(rust_file_candidates(parent)));
            }
            (groups, "not_in_workspace")
        }
        Language::Python => {
            if specifier.starts_with('.') {
                let dots = specifier.chars().take_while(|c| *c == '.').count();
                let mut base = from_dir.to_owned();
                for _ in 1..dots {
                    if base.is_empty() {
                        // More dots than there are packages above this file.
                        return (Vec::new(), "not_in_workspace");
                    }
                    base = parent_dir(&base);
                }
                let Some(target) = join_lexical(&base, &specifier[dots..]) else {
                    return (Vec::new(), "not_in_workspace");
                };
                let mut groups = vec![CandidateGroup::single(python_file_candidates(&target))];
                if !import.names.is_empty() {
                    let mut names = Vec::new();
                    for name in &import.names {
                        let joined = if target.is_empty() {
                            name.clone()
                        } else {
                            format!("{target}/{name}")
                        };
                        names.extend(python_file_candidates(&joined));
                    }
                    groups.push(CandidateGroup::many(dedup(names)));
                }
                (groups, "not_in_workspace")
            } else {
                // A bare specifier names an installed package. Decision 4 forbids
                // guessing a workspace path from it.
                (Vec::new(), "external_package")
            }
        }
        Language::JavaScript | Language::TypeScript => {
            if specifier.starts_with('.') || specifier.starts_with('/') {
                let base = if specifier.starts_with('/') {
                    ""
                } else {
                    &from_dir
                };
                match join_lexical(base, specifier) {
                    Some(path) => (
                        vec![CandidateGroup::single(js_file_candidates(&path))],
                        "not_in_workspace",
                    ),
                    None => (Vec::new(), "not_in_workspace"),
                }
            } else {
                (Vec::new(), "external_package")
            }
        }
        Language::Go => {
            let path = if specifier.starts_with("./") || specifier.starts_with("../") {
                match join_lexical(&from_dir, specifier) {
                    Some(path) => path,
                    None => return (Vec::new(), "not_in_workspace"),
                }
            } else if let Some(module) = go_module {
                match specifier
                    .strip_prefix(module)
                    .map(|rest| rest.trim_start_matches('/'))
                {
                    Some(rest) if !rest.is_empty() => rest.to_owned(),
                    _ => return (Vec::new(), "external_package"),
                }
            } else {
                return (Vec::new(), "external_package");
            };
            let path = path.trim_matches('/');
            if path.is_empty() {
                return (Vec::new(), "not_in_workspace");
            }
            (
                vec![CandidateGroup::single(vec![path.to_owned()])],
                "not_in_workspace",
            )
        }
        Language::Java => {
            let file = format!("{}.java", specifier.replace('.', "/"));
            (
                vec![CandidateGroup::single(dedup(vec![
                    format!("src/main/java/{file}"),
                    format!("src/test/java/{file}"),
                    file,
                ]))],
                "not_in_workspace",
            )
        }
        Language::C => {
            let Some(path) = join_lexical(&from_dir, specifier) else {
                return (Vec::new(), "not_in_workspace");
            };
            (
                vec![CandidateGroup::single(dedup(vec![
                    path,
                    specifier.to_owned(),
                ]))],
                "not_in_workspace",
            )
        }
        // `build` only calls this for languages `import_supported` accepts, so this
        // arm exists for exhaustiveness. Failing closed keeps a future language
        // without rules from producing edges.
        _ => (Vec::new(), "not_in_workspace"),
    }
}

fn rust_file_candidates(module_path: &str) -> Vec<String> {
    dedup(vec![
        format!("{module_path}.rs"),
        format!("{module_path}/mod.rs"),
    ])
}

fn python_file_candidates(module_path: &str) -> Vec<String> {
    dedup(vec![
        format!("{module_path}.py"),
        format!("{module_path}/__init__.py"),
    ])
}

fn js_file_candidates(path: &str) -> Vec<String> {
    let mut out = vec![path.to_owned()];
    for extension in ["ts", "tsx", "js", "jsx", "mjs", "cjs"] {
        out.push(format!("{path}.{extension}"));
        out.push(format!("{path}/index.{extension}"));
    }
    dedup(out)
}

fn dedup(mut values: Vec<String>) -> Vec<String> {
    values.retain(|value| !value.is_empty());
    values.sort();
    values.dedup();
    values
}

/// Directory a file's own `mod` declarations resolve against. A crate-root file
/// (`src/main.rs`, `src/lib.rs`, or a root-level `main.rs`/`lib.rs`) declares
/// siblings in its own directory; every other `.rs` file nests them one level
/// deeper, which is what makes `super::` from `a/b.rs` land in `a/`.
fn module_dir(relative: &str) -> String {
    let parent = parent_dir(relative);
    if is_crate_root(relative) || file_name(relative) == "mod.rs" {
        return parent;
    }
    match file_name(relative).strip_suffix(".rs") {
        Some(stem) if !stem.is_empty() => {
            if parent.is_empty() {
                stem.to_owned()
            } else {
                format!("{parent}/{stem}")
            }
        }
        _ => parent,
    }
}

fn is_crate_root(relative: &str) -> bool {
    let parent = parent_dir(relative);
    matches!(file_name(relative), "lib.rs" | "main.rs") && (parent.is_empty() || parent == "src")
}

/// Directory `super::` resolves against: one level above the file's own module.
/// Empty for a crate root, which has no parent.
fn super_base(relative: &str) -> String {
    parent_dir(&module_dir(relative))
}

fn module_path(base: &str, rest: &str) -> String {
    let path = rest.split("::").filter(|part| !part.is_empty());
    let mut joined = base.to_owned();
    for part in path {
        joined = if joined.is_empty() {
            part.to_owned()
        } else {
            format!("{joined}/{part}")
        };
    }
    joined
}

fn parent_dir(relative: &str) -> String {
    match relative.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => String::new(),
    }
}

fn file_name(relative: &str) -> &str {
    relative.rsplit('/').next().unwrap_or(relative)
}

/// Lexically joins `base` and `specifier`, collapsing `.` and `..`. `None` when
/// `..` would climb above the workspace root: such a specifier is discarded and
/// reported, never reinterpreted as a shorter in-root path.
fn join_lexical(base: &str, specifier: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base.is_empty() {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for component in specifier.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn normalize(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn ancestor_dirs(files: &BTreeSet<String>) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for file in files {
        let mut current = file.to_owned();
        while let Some((parent, _)) = current.rsplit_once('/') {
            dirs.insert(parent.to_owned());
            current = parent.to_owned();
        }
    }
    dirs
}

/// Crate root directory for `crate::` resolution. Only the conventional layout
/// is claimed; anything else reports `source_root_unknown` instead of guessing.
fn rust_crate_root(files: &BTreeSet<String>, root: &Path) -> Option<String> {
    if files.contains("src/lib.rs") || files.contains("src/main.rs") {
        return Some("src".to_owned());
    }
    let cargo = root.join("Cargo.toml");
    let Ok(text) = std::fs::read_to_string(cargo) else {
        return None;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return None;
    };
    for key in ["lib", "bin"] {
        let Some(target) = value.get(key) else {
            continue;
        };
        let entries: Vec<&toml::Value> = match target {
            toml::Value::Table(_) => vec![target],
            toml::Value::Array(items) => items.iter().collect(),
            _ => Vec::new(),
        };
        for entry in entries {
            if let Some(path) = entry.get("path").and_then(toml::Value::as_str) {
                let normalized = path.replace('\\', "/");
                if let Some((parent, _)) = normalized.rsplit_once('/') {
                    return Some(parent.to_owned());
                }
            }
        }
    }
    None
}

fn go_module_path(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("go.mod")).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("module") {
            let module = rest.trim().trim_matches('"');
            if !module.is_empty() {
                return Some(module.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(files: &[(&str, &str)]) -> (tempfile::TempDir, DependencyGraph) {
        let dir = tempfile::tempdir().expect("fixture");
        for (relative, source) in files {
            let path = dir.path().join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("fixture");
            }
            std::fs::write(path, source).expect("fixture");
        }
        let graph = build(dir.path(), 1000).expect("fixture");
        (dir, graph)
    }

    fn imports(graph: &DependencyGraph) -> Vec<(String, String, String, u32)> {
        let mut edges: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == DependencyEdgeKind::Import)
            .map(|edge| {
                (
                    edge.from.clone(),
                    edge.to.clone(),
                    edge.specifier.clone(),
                    edge.line,
                )
            })
            .collect();
        edges.sort();
        edges
    }

    #[test]
    fn rust_mod_and_crate_use_resolve_to_real_workspace_files() {
        let (_dir, graph) = fixture(&[
            (
                "src/main.rs",
                "mod lib;\nuse crate::model::User;\nuse serde::Serialize;\nfn main() {}\n",
            ),
            ("src/lib.rs", "pub fn leaf() {}\n"),
            ("src/model.rs", "pub struct User;\n"),
        ]);
        assert_eq!(
            imports(&graph),
            [
                (
                    "src/main.rs".to_owned(),
                    "src/lib.rs".to_owned(),
                    "lib".to_owned(),
                    1
                ),
                (
                    "src/main.rs".to_owned(),
                    "src/model.rs".to_owned(),
                    "crate::model::User".to_owned(),
                    2
                ),
            ]
        );
        assert!(graph.edges.iter().all(|edge| edge.provenance == "syntax"));
        assert_eq!(graph.coverage.files_scanned, 3);
        assert_eq!(graph.coverage.resolved, 2);
        let serde = graph
            .unresolved
            .iter()
            .find(|item| item.specifier == "serde::Serialize")
            .expect("serde is unresolved");
        assert_eq!(serde.reason, "external_package");
        assert!(serde.candidates.is_empty());
        assert!(!graph.partial && !graph.truncated);
    }

    #[test]
    fn nested_rust_modules_super_and_crate_paths_resolve_per_module_rules() {
        let (_dir, graph) = fixture(&[
            ("src/main.rs", "mod a;\n"),
            (
                "src/a.rs",
                "mod b;\nuse super::helper::run;\nuse crate::a::b::work;\n",
            ),
            ("src/a/b.rs", "pub fn work() {}\n"),
            ("src/helper.rs", "pub fn run() {}\n"),
        ]);
        assert_eq!(
            imports(&graph),
            [
                (
                    "src/a.rs".to_owned(),
                    "src/a/b.rs".to_owned(),
                    "b".to_owned(),
                    1
                ),
                (
                    "src/a.rs".to_owned(),
                    "src/a/b.rs".to_owned(),
                    "crate::a::b::work".to_owned(),
                    3
                ),
                (
                    "src/a.rs".to_owned(),
                    "src/helper.rs".to_owned(),
                    "super::helper::run".to_owned(),
                    2
                ),
                (
                    "src/main.rs".to_owned(),
                    "src/a.rs".to_owned(),
                    "a".to_owned(),
                    1
                ),
            ]
        );
        assert_eq!(graph.coverage.unresolved, 0);
    }

    #[test]
    fn super_at_the_crate_root_never_resolves_to_a_root_level_file() {
        let (_dir, graph) = fixture(&[
            ("src/main.rs", "use super::outside::Thing;\n"),
            ("src/outside.rs", "pub struct Thing;\n"),
        ]);
        assert!(imports(&graph).is_empty());
        assert_eq!(graph.unresolved.len(), 1);
        assert_eq!(graph.unresolved[0].reason, "not_in_workspace");
    }

    #[test]
    fn two_matching_candidates_are_reported_ambiguous_instead_of_picked() {
        let (_dir, graph) = fixture(&[
            ("src/a.ts", "export const value = 1;\n"),
            ("src/a.js", "export const value = 1;\n"),
            ("src/main.ts", "import { value } from \"./a\";\n"),
        ]);
        assert!(imports(&graph).is_empty());
        assert_eq!(graph.unresolved.len(), 1);
        assert_eq!(graph.unresolved[0].specifier, "./a");
        assert_eq!(graph.unresolved[0].reason, "ambiguous");
        assert_eq!(graph.unresolved[0].candidates, ["src/a.js", "src/a.ts"]);
        assert_eq!(graph.coverage.ambiguous, 1);
        assert_eq!(graph.coverage.resolved, 0);
    }

    #[test]
    fn bare_python_specifiers_are_never_matched_to_a_same_named_directory() {
        let (_dir, graph) = fixture(&[
            ("app.py", "import os\nimport os.path\nimport requests\n"),
            ("os/__init__.py", ""),
            ("os/path.py", ""),
            ("requests/__init__.py", ""),
        ]);
        assert!(graph.edges.is_empty());
        assert_eq!(graph.unresolved.len(), 3);
        assert!(
            graph
                .unresolved
                .iter()
                .all(|item| item.reason == "external_package")
        );
        assert_eq!(graph.coverage.resolved, 0);
        assert_eq!(graph.coverage.unresolved, 3);
    }

    #[test]
    fn python_relative_imports_resolve_to_modules_and_fall_back_to_named_submodules() {
        let (_dir, graph) = fixture(&[
            (
                "app.py",
                "from .pkg import leaf\nfrom .rels import leaf, stem\n",
            ),
            ("pkg/__init__.py", ""),
            ("rels/leaf.py", "A = 1\n"),
            ("rels/stem.py", "B = 2\n"),
        ]);
        assert_eq!(
            imports(&graph),
            [
                (
                    "app.py".to_owned(),
                    "pkg/__init__.py".to_owned(),
                    ".pkg".to_owned(),
                    1
                ),
                (
                    "app.py".to_owned(),
                    "rels/leaf.py".to_owned(),
                    ".rels".to_owned(),
                    2
                ),
                (
                    "app.py".to_owned(),
                    "rels/stem.py".to_owned(),
                    ".rels".to_owned(),
                    2
                ),
            ]
        );
        assert_eq!(graph.coverage.unresolved, 0);
    }

    #[test]
    fn a_specifier_climbing_above_the_root_is_discarded_not_shortened() {
        let (_dir, graph) = fixture(&[
            ("escape.ts", "export const x = 1;\n"),
            ("src/a.ts", "import outside from \"../../escape\";\n"),
        ]);
        assert!(imports(&graph).is_empty());
        assert_eq!(graph.unresolved.len(), 1);
        assert_eq!(graph.unresolved[0].specifier, "../../escape");
        assert_eq!(graph.unresolved[0].reason, "not_in_workspace");
    }

    #[test]
    fn go_import_edges_name_package_directories_and_bare_packages_stay_external() {
        let (_dir, graph) = fixture(&[
            ("go.mod", "module example.com/demo\n\ngo 1.22\n"),
            (
                "cmd/app/main.go",
                "package main\n\nimport (\n\t\"fmt\"\n\t\"example.com/demo/internal/store\"\n)\n\nfunc main() {}\n",
            ),
            ("internal/store/store.go", "package store\n"),
        ]);
        assert_eq!(
            imports(&graph),
            [(
                "cmd/app/main.go".to_owned(),
                "internal/store".to_owned(),
                "example.com/demo/internal/store".to_owned(),
                5
            )]
        );
        assert_eq!(graph.unresolved.len(), 1);
        assert_eq!(graph.unresolved[0].specifier, "fmt");
        assert_eq!(graph.unresolved[0].reason, "external_package");
    }

    #[test]
    fn c_includes_resolve_locally_and_system_headers_stay_external() {
        let (_dir, graph) = fixture(&[
            ("src/a.c", "#include <stdio.h>\n#include \"local.h\"\n"),
            ("src/local.h", "int value;\n"),
        ]);
        assert_eq!(
            imports(&graph),
            [(
                "src/a.c".to_owned(),
                "src/local.h".to_owned(),
                "local.h".to_owned(),
                2
            )]
        );
        let stdio = &graph.unresolved[0];
        assert_eq!(stdio.specifier, "stdio.h");
        assert_eq!(stdio.reason, "external_package");
    }

    #[test]
    fn java_imports_resolve_against_a_single_root_source_layout() {
        let (_dir, graph) = fixture(&[
            (
                "src/main/java/com/demo/App.java",
                "package com.demo;\n\nimport com.demo.util.Names;\n\npublic class App {}\n",
            ),
            (
                "src/main/java/com/demo/util/Names.java",
                "package com.demo.util;\n\npublic class Names {}\n",
            ),
        ]);
        assert_eq!(
            imports(&graph),
            [(
                "src/main/java/com/demo/App.java".to_owned(),
                "src/main/java/com/demo/util/Names.java".to_owned(),
                "com.demo.util.Names".to_owned(),
                3
            )]
        );
        assert_eq!(graph.coverage.unresolved, 0);
    }

    #[test]
    fn manifest_dependencies_are_package_names_never_workspace_files() {
        let (_dir, graph) = fixture(&[
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1\"\nanyhow = \"1\"\n\n[dev-dependencies]\ntokio = \"1\"\n",
            ),
            (
                "package.json",
                "{\n  \"dependencies\": { \"lodash\": \"^4\" },\n  \"devDependencies\": { \"vitest\": \"^2\" }\n}\n",
            ),
            (
                "pyproject.toml",
                "[project]\nname = \"demo\"\ndependencies = [\"requests>=2.31\", \"rich\"]\n",
            ),
            (
                "go.mod",
                "module example.com/demo\n\ngo 1.22\n\nrequire (\n\tgithub.com/stretchr/testify v1.9.0\n)\n\nrequire github.com/pkg/errors v0.9.1\n",
            ),
        ]);
        let manifest: Vec<(String, String)> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == DependencyEdgeKind::ManifestDependency)
            .map(|edge| (edge.from.clone(), edge.to.clone()))
            .collect();
        assert_eq!(
            manifest,
            [
                ("Cargo.toml".to_owned(), "anyhow".to_owned()),
                ("Cargo.toml".to_owned(), "serde".to_owned()),
                ("Cargo.toml".to_owned(), "tokio".to_owned()),
                (
                    "go.mod".to_owned(),
                    "github.com/stretchr/testify".to_owned()
                ),
                ("go.mod".to_owned(), "github.com/pkg/errors".to_owned()),
                ("package.json".to_owned(), "lodash".to_owned()),
                ("package.json".to_owned(), "vitest".to_owned()),
                ("pyproject.toml".to_owned(), "requests".to_owned()),
                ("pyproject.toml".to_owned(), "rich".to_owned()),
            ]
        );
        assert!(
            graph
                .edges
                .iter()
                .filter(|edge| edge.kind == DependencyEdgeKind::ManifestDependency)
                .all(|edge| edge.provenance == "manifest" && edge.line == 0)
        );
        assert_eq!(graph.coverage.manifest_dependencies, 9);
        assert!(imports(&graph).is_empty());
    }

    #[test]
    fn unsupported_languages_are_counted_rather_than_read_as_no_dependencies() {
        let (_dir, graph) = fixture(&[
            ("README.md", "# demo\n"),
            ("data.json", "{}\n"),
            ("src/main.rs", "mod lib;\n"),
            ("src/lib.rs", "pub fn leaf() {}\n"),
        ]);
        assert_eq!(graph.coverage.unsupported_files, 2);
        assert_eq!(graph.coverage.files_scanned, 2);
        assert_eq!(imports(&graph).len(), 1);
        assert_eq!(graph.coverage.by_language["rust"].files, 2);
        assert_eq!(graph.coverage.by_language["rust"].declarations, 1);
    }

    #[test]
    fn edge_kinds_round_trip_and_never_claim_semantic_provenance() {
        for (kind, label) in [
            (DependencyEdgeKind::Import, "import"),
            (
                DependencyEdgeKind::ManifestDependency,
                "manifest_dependency",
            ),
        ] {
            assert_eq!(kind.as_str(), label);
            assert_eq!(DependencyEdgeKind::parse(label), Some(kind));
        }
        assert_eq!(DependencyEdgeKind::parse("semantic"), None);
        assert_eq!(DependencyEdgeKind::parse("Import"), None);
        // The name-match symbol layer is not a dependency edge kind.
        assert_eq!(DependencyEdgeKind::parse("symbol_reference"), None);
    }

    #[test]
    fn build_is_deterministic_read_only_and_reports_its_limits() {
        let dir = tempfile::tempdir().expect("fixture");
        std::fs::create_dir_all(dir.path().join("src")).expect("fixture");
        std::fs::write(
            dir.path().join("src/main.rs"),
            "mod lib;\nuse serde::Serialize;\n",
        )
        .expect("fixture");
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn leaf() {}\n").expect("fixture");
        let before = std::fs::read_dir(dir.path()).expect("fixture").count();
        let first = build(dir.path(), 100).expect("fixture");
        let second = build(dir.path(), 100).expect("fixture");
        assert_eq!(
            before,
            std::fs::read_dir(dir.path()).expect("fixture").count()
        );
        assert_eq!(
            serde_json::to_string(&first).expect("fixture"),
            serde_json::to_string(&second).expect("fixture")
        );
        assert_eq!(
            first.limits,
            LIMITS
                .iter()
                .map(|limit| (*limit).to_owned())
                .collect::<Vec<_>>()
        );
        assert!(!first.partial && !first.truncated);
    }

    #[test]
    fn an_exhausted_file_budget_is_reported_as_partial() {
        let dir = tempfile::tempdir().expect("fixture");
        std::fs::create_dir_all(dir.path().join("src")).expect("fixture");
        std::fs::write(dir.path().join("src/main.rs"), "mod lib;\n").expect("fixture");
        std::fs::write(dir.path().join("src/lib.rs"), "").expect("fixture");
        let graph = build(dir.path(), 1).expect("fixture");
        assert!(graph.partial);
        assert_eq!(graph.coverage.files_scanned, 1);
        assert!(imports(&graph).is_empty());
    }
}
