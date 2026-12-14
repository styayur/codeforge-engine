//! Tool dispatch and business implementations for the MCP surface.
//!
//! Read-only tools return real data with honest capability limits. Write and
//! execute tools are gated by the policy engine before any side effect.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use codeforge_core::context::SourceGraph;
use codeforge_core::dependencies::{DependencyEdge, DependencyEdgeKind};
use codeforge_core::{CodeForgeEngine, ReviewOptions};
use codeforge_engines::find_executable;
use codeforge_git::GitRepository;
use codeforge_protocol::{
    Diagnostic, FileEdit, Language, SourceRange, TextEdit, Transformation, VerificationResult,
    VerificationStatus, diagnostics_to_sarif,
};
use codeforge_transform::{PreparedChange, TransactionManager};
use codeforge_verification::VerificationPlan;
use codeforge_workspace::{WorkspaceManager, hash_bytes};

use crate::envelope::{Capability, ErrorKind, EvidenceItem, ToolError, Warning};
use crate::policy::{Authorization, Grant, GrantSource, PermissionLevel, PolicyEngine};

const MAX_PREVIEWS: usize = 64;
const PREVIEW_TTL: Duration = Duration::from_secs(300);
/// Same file budget `SourceGraph::build` uses, so the two graph surfaces degrade
/// at the same size instead of one silently scanning less than the other.
const MAX_GRAPH_FILES: usize = 8192;

struct StoredPreview {
    root: PathBuf,
    preview: PreparedChange,
    created: Instant,
}

pub struct McpServer {
    policy: PolicyEngine,
    previews: RwLock<HashMap<String, StoredPreview>>,
}

impl Default for McpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl McpServer {
    /// Snapshots the ambient host authorization (session env plus trusted files).
    pub fn new() -> Self {
        Self::with_authorization(Authorization::ambient())
    }

    /// Builds the surface with an explicit trusted grant set.
    ///
    /// This is the path an embedding host uses to authorize specific workspaces
    /// without touching the process environment, and the path tests use to stay
    /// independent of the machine running them.
    pub fn with_authorization(authorization: Authorization) -> Self {
        Self {
            policy: PolicyEngine::with_authorization(authorization),
            previews: RwLock::new(HashMap::new()),
        }
    }

    /// Authorizes exactly one workspace, as if the host had written a trusted
    /// grant bound to that root.
    pub fn authorized_for<P, I, J>(root: &Path, levels: I, programs: J) -> Self
    where
        P: AsRef<str>,
        I: IntoIterator<Item = PermissionLevel>,
        J: IntoIterator<Item = P>,
    {
        Self::with_authorization(Authorization::with_grants([Grant::new(
            GrantSource::HostSession,
            [root.to_path_buf()],
            levels,
            programs,
        )]))
    }

    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// Opens the core engine carrying this server's trusted grant set.
    ///
    /// Without the hand-down, the tool surface and the spawn-time check would
    /// resolve authority from two different snapshots, so a host that injected an
    /// `Authorization` could admit a call here and then refuse every command in
    /// the verification plan.
    fn engine(&self, root: &Path) -> Result<CodeForgeEngine, ToolError> {
        CodeForgeEngine::open(root)
            .map(|engine| engine.with_authorization(self.policy.authorization().clone()))
            .map_err(core_error)
    }

    pub async fn handle_tool(
        &self,
        name: &str,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.handle_tool_with_cancellation(name, arguments, None)
            .await
    }

    pub async fn handle_tool_with_cancellation(
        &self,
        name: &str,
        arguments: &Value,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        match name {
            "project_inspect" => self.project_inspect(arguments).await,
            "project_map" => self.project_map(arguments).await,
            "code_search" => self.code_search(arguments).await,
            "symbol_lookup" => self.symbol_lookup(arguments).await,
            "dependency_trace" => self.dependency_trace(arguments).await,
            "impact_analyze" => self.impact_analyze(arguments).await,
            "diagnostics_run" => self.diagnostics_run(arguments).await,
            "change_preview" => self.change_preview(arguments).await,
            "change_apply" => self.change_apply(arguments, cancellation).await,
            "verification_plan" => self.verification_plan(arguments).await,
            "verification_run" => self.verification_run(arguments, cancellation).await,
            "evidence_export" => self.evidence_export(arguments).await,
            _ => Err(ToolError::invalid_input(
                "CF_INVALID_TOOL",
                format!("unknown tool {name}"),
            )),
        }
    }

    async fn project_inspect(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let workspace = WorkspaceManager::open(&root).map_err(workspace_error)?;
        let include = string_list(arguments, "include");
        let section = |name: &str| include.is_empty() || include.iter().any(|i| i == name);

        let mut data =
            json!({ "root_canonical": root, "snapshot_id": uuid::Uuid::new_v4().to_string() });

        let languages = workspace
            .language_stats()
            .into_iter()
            .map(|(language, stats)| {
                json!({ "language": language.as_str(), "files": stats.files, "bytes": stats.bytes })
            })
            .collect::<Vec<_>>();
        if section("languages") {
            data["languages"] = json!(languages);
        }

        if section("config") {
            data["config_files"] = json!(workspace.summary().project_markers);
        }
        if section("build") {
            data["build_systems"] =
                json!(detect_build_systems(&root).into_iter().collect::<Vec<_>>());
        }
        if section("entrypoints") {
            data["entrypoints"] = json!(detect_entrypoints(&root).into_iter().collect::<Vec<_>>());
        }
        if section("tests") {
            let test_dirs = ["tests", "test", "__tests__", "spec"]
                .into_iter()
                .filter(|dir| root.join(dir).is_dir())
                .collect::<Vec<_>>();
            data["test_layout"] = json!({ "directories": test_dirs });
        }
        if section("vcs")
            && let Ok(repository) = GitRepository::discover(&root)
        {
            let dirty = !repository.is_clean().await.unwrap_or(true);
            data["vcs"] = json!({
                "branch": repository.branch().await.unwrap_or_default(),
                "head": repository.head_commit().await.unwrap_or_default(),
                "dirty": dirty,
                "changed_files": repository.changed_files().await.map(|f| f.len()).unwrap_or(0),
            });
        }
        if section("toolchain") {
            let engine = self.engine(&root)?;
            data["toolchain"] = json!(
                engine
                    .engine_statuses()
                    .into_iter()
                    .map(|status| {
                        json!({
                            "name": status.metadata.name,
                            "available": status.available,
                            "reason": status.reason,
                            "executable": status.metadata.executable,
                        })
                    })
                    .collect::<Vec<_>>()
            );
        }

        let manifest = workspace
            .records()
            .iter()
            .map(|r| format!("{}:{}", r.relative_path.display(), r.hash))
            .collect::<Vec<_>>()
            .join("\n");
        let evidence = vec![EvidenceItem::hashed(
            "enumeration",
            hash_bytes(manifest.as_bytes()),
        )];
        let capability = Capability::new(
            "heuristic",
            [
                "工具链可用性仅来自本地探测，不执行项目命令",
                "语言识别基于扩展名与内容启发式",
            ],
        );
        Ok((data, capability, Vec::new(), false, evidence))
    }

    async fn project_map(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let workspace = WorkspaceManager::open(&root).map_err(workspace_error)?;
        let max_nodes = usize_arg(arguments, "max_nodes")
            .unwrap_or(500)
            .clamp(1, 10_000);

        let mut modules: BTreeMap<String, (PathBuf, usize)> = BTreeMap::new();
        for record in workspace.records() {
            let group = record
                .relative_path
                .components()
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .filter(|c| !c.is_empty())
                .unwrap_or(".");
            let entry = modules.entry(group.to_owned()).or_insert_with(|| {
                (
                    if group == "." {
                        root.clone()
                    } else {
                        root.join(group)
                    },
                    0,
                )
            });
            entry.1 += 1;
        }
        let truncated_modules = modules.len() > max_nodes;
        let module_list = modules
            .into_iter()
            .take(max_nodes)
            .map(|(id, (path, files))| {
                json!({ "id": id, "path": path, "kind": "directory", "files": files, "provenance": "heuristic" })
            })
            .collect::<Vec<_>>();

        // ADR-0009: module identity stays a directory heuristic, but the edges
        // between modules are resolved import declarations, not fabricated.
        let graph =
            codeforge_core::dependencies::build(&root, MAX_GRAPH_FILES).map_err(core_error)?;
        let mut edges: Vec<Value> = Vec::new();
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        let mut truncated = graph.truncated;
        for edge in &graph.edges {
            if edge.kind != DependencyEdgeKind::Import {
                continue;
            }
            let (from, to) = (module_of(&edge.from), module_of(&edge.to));
            if !seen.insert((from.clone(), to.clone())) {
                continue;
            }
            if edges.len() >= max_nodes {
                truncated = true;
                break;
            }
            edges.push(json!({
                "from": from,
                "to": to,
                "kind": edge.kind.as_str(),
                "provenance": edge.provenance,
            }));
        }
        let unresolved = unresolved_json(&graph.unresolved, max_nodes);

        let mut warnings = Vec::new();
        if graph.coverage.declarations_found == 0 {
            warnings.push(Warning {
                code: "CF_NO_IMPORT_RESOLUTION".to_owned(),
                message: "no import declaration was found in the supported languages; empty edges mean nothing was declared, not that resolution failed"
                    .to_owned(),
            });
        }
        if graph.coverage.unsupported_files > 0 {
            warnings.push(Warning {
                code: "CF_ANALYSIS_UNSUPPORTED_LANGUAGE".to_owned(),
                message: format!(
                    "{} file(s) are outside the ADR-0009 language batch and are counted in coverage.unsupported_files, never read as dependency-free",
                    graph.coverage.unsupported_files
                ),
            });
        }
        let data = json!({
            "modules": module_list,
            "edges": edges,
            "unresolved": unresolved,
            "coverage": graph.coverage,
            "limits": graph.limits,
            "partial": graph.partial,
            "truncated": truncated || truncated_modules,
        });
        let capability = Capability::new(
            "heuristic",
            [
                "模块边界来自一级目录启发式",
                "模块间边来自语法解析的 import 声明，唯一命中才成边",
                "清单包依赖不进入模块边，见 dependency_trace",
            ],
        );
        Ok((
            data,
            capability,
            warnings,
            truncated || truncated_modules,
            vec![EvidenceItem::hashed(
                "graph_build",
                hash_bytes(
                    format!(
                        "{}|{}|{}|{}",
                        graph.coverage.files_scanned,
                        graph.coverage.resolved,
                        edges.len(),
                        module_list.len()
                    )
                    .as_bytes(),
                ),
            )],
        ))
    }

    async fn code_search(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let query = string_arg(arguments, "query")?;
        if query.is_empty() {
            return Err(ToolError::invalid_input(
                "CF_ANALYSIS_INVALID_QUERY",
                "query must not be empty",
            ));
        }
        let mode = string_arg(arguments, "mode").unwrap_or_else(|_| "literal".to_owned());
        let regex = match mode.as_str() {
            "literal" => None,
            "regex" => Some(regex::Regex::new(&query).map_err(|e| {
                ToolError::invalid_input("CF_ANALYSIS_INVALID_QUERY", e.to_string())
            })?),
            other => {
                return Err(ToolError::invalid_input(
                    "CF_ANALYSIS_INVALID_QUERY",
                    format!("unknown search mode {other}"),
                ));
            }
        };
        let languages = languages_arg(arguments)?;
        let include = string_list(arguments, "include_paths");
        let exclude = string_list(arguments, "exclude_paths");
        let context = usize_arg(arguments, "context_lines").unwrap_or(0).min(20);
        let max_results = usize_arg(arguments, "max_results")
            .unwrap_or(200)
            .clamp(1, 2000);

        let mut matches = Vec::new();
        for record in WorkspaceManager::open(&root)
            .map_err(workspace_error)?
            .records()
        {
            if !languages.is_empty()
                && !record
                    .language
                    .is_some_and(|language| languages.contains(&language))
            {
                continue;
            }
            let rel = record.relative_path.to_string_lossy().replace('\\', "/");
            if !include.is_empty() && !include.iter().any(|p| rel.starts_with(p.as_str())) {
                continue;
            }
            if exclude.iter().any(|p| rel.starts_with(p.as_str())) {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&record.path) else {
                continue;
            };
            let lines: Vec<&str> = source.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let hit = match &regex {
                    Some(regex) => regex.find(line).map(|m| (m.start(), m.end())),
                    None => line.find(&query).map(|s| (s, s + query.len())),
                };
                let Some((start, _end)) = hit else { continue };
                if matches.len() >= max_results {
                    break;
                }
                let start_line = index.saturating_sub(context);
                let end_line = (index + context + 1).min(lines.len());
                matches.push(json!({
                    "path": rel,
                    "line": index + 1,
                    "column": line[..start].chars().count() + 1,
                    "snippet": lines[start_line..end_line].join("\n"),
                }));
            }
        }
        let truncated = matches.len() >= max_results;
        let data = json!({ "matches": matches, "truncated": truncated });
        Ok((
            data,
            Capability::new("text", ["仅文本层面；不解析语法、不做跨语言等价"]),
            Vec::new(),
            truncated,
            vec![EvidenceItem::new("search")],
        ))
    }

    async fn symbol_lookup(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let name = string_arg(arguments, "name")?;
        let exact = bool_arg(arguments, "exact").unwrap_or(false);
        let languages = languages_arg(arguments)?;
        let max_results = usize_arg(arguments, "max_results")
            .unwrap_or(100)
            .clamp(1, 100);
        let graph = SourceGraph::build(&root, 8192).map_err(core_error)?;
        let mut symbols = Vec::new();
        let mut files = std::collections::HashSet::new();
        for symbol in graph.symbols.iter().filter(|s| {
            if !languages.is_empty()
                && !s
                    .file
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .and_then(Language::from_extension)
                    .is_some_and(|language| languages.contains(&language))
            {
                return false;
            }
            if exact {
                s.name == name
            } else {
                s.name.contains(&name)
            }
        }) {
            if symbols.len() >= max_results {
                break;
            }
            files.insert(symbol.file.clone());
            symbols.push(json!({
                "name": symbol.name,
                "kind": "definition",
                "path": symbol.file,
                "range": symbol.range,
                "provenance": "heuristic",
                "test_hint": symbol.test_hint,
            }));
        }
        let ambiguous = files.len() > 1;
        let truncated = symbols.len() >= max_results;
        let mut warnings = Vec::new();
        if ambiguous {
            warnings.push(Warning {
                code: "CF_ANALYSIS_AMBIGUOUS".to_owned(),
                message: format!(
                    "name {:?} matches definitions in {} files",
                    name,
                    files.len()
                ),
            });
        }
        let data = json!({ "symbols": symbols, "truncated": truncated });
        Ok((
            data,
            Capability::new(
                "heuristic",
                [
                    "覆盖有限语法节点",
                    "查找为字面子串匹配",
                    "空结果不证明符号不存在",
                ],
            ),
            warnings,
            truncated,
            vec![EvidenceItem::hashed(
                "symbol_index",
                hash_bytes(graph.symbols.len().to_string().as_bytes()),
            )],
        ))
    }

    /// ADR-0009: resolved import edges and declared manifest packages only. A
    /// specifier that matches nothing stays in `unresolved` with a reason; it is
    /// never turned into a guessed path, and a package name never becomes a file.
    async fn dependency_trace(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        self.policy.require(&root, PermissionLevel::Analyze, None)?;
        let from = arguments
            .get("from")
            .and_then(Value::as_object)
            .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "from is required"))?;
        let path = from
            .get("path")
            .and_then(Value::as_str)
            .map(relative_selector)
            .transpose()?;
        let module = from
            .get("module")
            .and_then(Value::as_str)
            .map(relative_selector)
            .transpose()?;
        if path.is_none() && module.is_none() {
            return Err(ToolError::invalid_input(
                "CF_ANALYSIS_INVALID_QUERY",
                "from must carry path or module; dependency edges are not resolved from a symbol name",
            ));
        }
        let direction = string_arg(arguments, "direction").unwrap_or_else(|_| "both".to_owned());
        if !matches!(direction.as_str(), "outbound" | "inbound" | "both") {
            return Err(ToolError::invalid_input(
                "CF_INVALID_INPUT",
                format!("unknown direction {direction}"),
            ));
        }
        let kinds = edge_kinds_arg(arguments)?;
        let depth = usize_arg(arguments, "depth").unwrap_or(2).clamp(0, 32);
        let max_nodes = usize_arg(arguments, "max_nodes")
            .unwrap_or(200)
            .clamp(1, 10_000);

        let graph =
            codeforge_core::dependencies::build(&root, MAX_GRAPH_FILES).map_err(core_error)?;
        let in_scope = |candidate: &str| -> bool {
            path.as_deref().is_some_and(|path| candidate == path)
                || module.as_deref().is_some_and(|module| {
                    candidate == module || candidate.starts_with(&format!("{module}/"))
                })
        };
        let mut frontier: BTreeSet<String> = BTreeSet::new();
        if let Some(path) = &path {
            frontier.insert(path.clone());
        } else {
            for edge in &graph.edges {
                if in_scope(&edge.from) {
                    frontier.insert(edge.from.clone());
                }
                if in_scope(&edge.to) {
                    frontier.insert(edge.to.clone());
                }
            }
        }

        let mut edges: Vec<Value> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut truncated = graph.truncated;
        let mut visited = frontier.clone();
        'levels: for _ in 0..depth {
            let mut next: BTreeSet<String> = BTreeSet::new();
            for edge in &graph.edges {
                if !kinds.contains(&edge.kind) {
                    continue;
                }
                let outbound = direction != "inbound" && frontier.contains(&edge.from);
                let inbound = direction != "outbound" && frontier.contains(&edge.to);
                if !outbound && !inbound {
                    continue;
                }
                if edges.len() >= max_nodes {
                    truncated = true;
                    break 'levels;
                }
                let key = format!(
                    "{}|{}|{}|{}|{}",
                    edge.from,
                    edge.to,
                    edge.kind.as_str(),
                    edge.specifier,
                    edge.line
                );
                if seen.insert(key) {
                    edges.push(dependency_edge_json(edge));
                }
                if outbound && visited.insert(edge.to.clone()) {
                    next.insert(edge.to.clone());
                }
                if inbound && visited.insert(edge.from.clone()) {
                    next.insert(edge.from.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }

        let unresolved: Vec<Value> = graph
            .unresolved
            .iter()
            .filter(|item| in_scope(&item.from))
            .take(max_nodes)
            .map(unresolved_item_json)
            .collect();
        let data = json!({
            "edges": edges,
            "unresolved": unresolved,
            "coverage": graph.coverage,
            "limits": graph.limits,
            "partial": graph.partial,
            "truncated": truncated,
        });
        Ok((
            data,
            Capability::new(
                "syntax",
                [
                    "导入边来自有界候选集，唯一命中才成边；多义记 ambiguous，零命中记 unresolved",
                    "manifest_dependency 是清单自述的包名，不指向工作区文件",
                    "coverage 是全仓扫描计数，不是选择子范围内的计数",
                    "不支持语言计入 coverage.unsupported_files，不静默为空",
                ],
            ),
            Vec::new(),
            truncated,
            vec![EvidenceItem::hashed(
                "graph_build",
                hash_bytes(
                    format!(
                        "{}|{}|{}|{}",
                        graph.coverage.files_scanned,
                        graph.coverage.resolved,
                        graph.coverage.unresolved,
                        edges.len()
                    )
                    .as_bytes(),
                ),
            )],
        ))
    }

    async fn impact_analyze(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Analyze, None)?;
        let root = root_arg(arguments)?;
        let depth = usize_arg(arguments, "depth").unwrap_or(4).min(32);
        let include_tests = bool_arg(arguments, "include_tests").unwrap_or(true);
        let targets = arguments
            .get("targets")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "targets is required"))?;
        let mut changed = Vec::new();
        for target in targets {
            let Some(path) = target.get("path").and_then(Value::as_str) else {
                return Err(ToolError::invalid_input(
                    "CF_INVALID_INPUT",
                    "targets must carry repository-relative paths",
                ));
            };
            changed.push(PathBuf::from(path.replace('\\', "/")));
        }
        let graph = SourceGraph::build(&root, 8192).map_err(core_error)?;
        let report = graph.impact(changed, depth);
        let impacted = report
            .impacted_symbols
            .into_iter()
            .map(|symbol| {
                json!({
                    "id": symbol.id,
                    "path": symbol.file,
                    "signature": symbol.name,
                    "range": symbol.range,
                    "provenance": "heuristic",
                    "confidence": if symbol.test_hint { "test" } else { "symbol" },
                })
            })
            .collect::<Vec<_>>();
        let mut related_tests = Vec::new();
        if include_tests {
            related_tests = report
                .related_tests
                .into_iter()
                .map(|symbol| json!({ "path": symbol.file, "signature": symbol.name, "range": symbol.range }))
                .collect();
        }
        let data = json!({ "impacted": impacted, "related_tests": related_tests, "partial": report.partial, "truncated": report.partial });
        Ok((
            data,
            Capability::new(
                "heuristic",
                [
                    "按符号名精确字符串建边",
                    "import/动态派发/宏/删除符号未解析",
                    "不得作为语义影响证据",
                ],
            ),
            Vec::new(),
            report.partial,
            vec![EvidenceItem::new("graph_build")],
        ))
    }

    async fn diagnostics_run(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        let include_external = bool_arg(arguments, "include_external").unwrap_or(false);
        if include_external {
            self.policy.require(&root, PermissionLevel::Execute, None)?;
        } else {
            self.policy.require(&root, PermissionLevel::Analyze, None)?;
        }
        let languages = languages_arg(arguments)?;
        let engines = string_list(arguments, "engines");
        let paths = string_list(arguments, "paths");
        let max_findings = usize_arg(arguments, "max_findings")
            .unwrap_or(1000)
            .clamp(1, 10_000);

        let engine = self.engine(&root)?;
        let report = engine
            .review(ReviewOptions {
                languages,
                changed_only: false,
                include_external,
            })
            .await
            .map_err(core_error)?;
        let mut diagnostics = report.diagnostics;
        if !engines.is_empty() {
            diagnostics.retain(|diagnostic| {
                engines.iter().any(|engine| {
                    engine == "builtin"
                        && (diagnostic.engine.contains("builtin") || diagnostic.producer.is_none())
                        || diagnostic.engine.contains(engine.as_str())
                })
            });
        }
        if !paths.is_empty() {
            diagnostics.retain(|diagnostic| {
                let file = diagnostic.file.to_string_lossy().replace('\\', "/");
                paths.iter().any(|path| file.starts_with(path.as_str()))
            });
        }
        let truncated = diagnostics.len() > max_findings;
        diagnostics.truncate(max_findings);
        let findings = diagnostics
            .into_iter()
            .map(|diagnostic| finding_json(&diagnostic))
            .collect::<Vec<_>>();
        let evidence_hash = hash_bytes(
            serde_json::to_string(&findings)
                .unwrap_or_default()
                .as_bytes(),
        );
        let data = json!({
            "findings": findings,
            "truncated": truncated,
            "engines_used": report.engines_used,
        });
        Ok((
            data,
            Capability::new(
                "heuristic",
                [
                    "内置规则为启发式",
                    "外部引擎失败按 unavailable 报告，不静默吞掉",
                ],
            ),
            Vec::new(),
            truncated,
            vec![EvidenceItem::hashed("diagnostics", evidence_hash)],
        ))
    }

    async fn change_preview(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Prepare, None)?;
        let root = root_arg(arguments)?;
        let source = arguments
            .get("source")
            .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "source is required"))?;
        let kind = source.get("kind").and_then(Value::as_str).ok_or_else(|| {
            ToolError::invalid_input("CF_INVALID_INPUT", "source.kind is required")
        })?;
        let preview = match kind {
            "rule_fix" => self.preview_rule_fix(&root, source).await?,
            "edits" => preview_edits(&root, source)?,
            other => {
                return Err(ToolError::invalid_input(
                    "CF_INVALID_INPUT",
                    format!("unknown preview source kind {other}"),
                ));
            }
        };
        let preview_id = uuid::Uuid::new_v4().to_string();
        self.store_preview(preview_id.clone(), root, preview.clone());
        let files = preview
            .files
            .iter()
            .map(|file| {
                json!({
                    "path": file.relative_path,
                    "before_hash": file.before_hash,
                    "after_hash": file.after_hash,
                    "bytes": file.after.len(),
                })
            })
            .collect::<Vec<_>>();
        let patch_text = preview
            .patch
            .files
            .iter()
            .map(|file| file.unified_diff.clone())
            .collect::<Vec<_>>()
            .join("");
        let data = json!({
            "preview_id": preview_id,
            "patch": patch_text,
            "files": files,
            "risk": "review_required",
            "requires_approval": true,
            "reasons": ["preview does not guarantee semantic correctness", "risk does not constitute a safety guarantee"],
        });
        Ok((
            data,
            Capability::new(
                "preview",
                ["预览不保证语义正确", "preview_id 有 TTL 且不可跨进程引用"],
            ),
            Vec::new(),
            false,
            vec![EvidenceItem::hashed(
                "preview",
                hash_bytes(patch_text.as_bytes()),
            )],
        ))
    }

    async fn preview_rule_fix(
        &self,
        root: &Path,
        source: &Value,
    ) -> Result<PreparedChange, ToolError> {
        let rule_id = source
            .get("rule_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::invalid_input("CF_INVALID_INPUT", "source.rule_id is required")
            })?;
        let path = source.get("path").and_then(Value::as_str).ok_or_else(|| {
            ToolError::invalid_input("CF_INVALID_INPUT", "source.path is required")
        })?;
        let fix_index = source.get("fix_index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let engine = self.engine(root)?;
        let language = Language::from_extension(
            Path::new(path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or(""),
        );
        let report = engine
            .review(ReviewOptions {
                languages: language.into_iter().collect(),
                changed_only: false,
                include_external: false,
            })
            .await
            .map_err(core_error)?;
        let diagnostic = report
            .diagnostics
            .into_iter()
            .find(|diagnostic| {
                diagnostic.rule_id == rule_id
                    && diagnostic
                        .file
                        .to_string_lossy()
                        .replace('\\', "/")
                        .ends_with(&path.replace('\\', "/"))
            })
            .ok_or_else(|| {
                ToolError::invalid_input(
                    "CF_CHANGE_NOT_APPLICABLE",
                    "no diagnostic matches the selector",
                )
            })?;
        let index = fix_index.min(diagnostic.fixes.len().saturating_sub(1));
        let preview = engine
            .preview_fix(&diagnostic.id, index)
            .map_err(core_error)?
            .preview;
        Ok(preview)
    }

    async fn change_apply(
        &self,
        arguments: &Value,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        self.policy.require(&root, PermissionLevel::Write, None)?;
        let require_verification = string_list(arguments, "require_verification");
        if require_verification.iter().any(|slot| slot != "syntax") {
            return Err(ToolError::unavailable(
                "CF_VERIFY_UNAVAILABLE",
                "only syntax verification is available for apply in this build",
            ));
        }
        let preview_id = string_arg(arguments, "preview_id")?;
        let stored = self
            .previews
            .read()
            .map(|map| {
                map.get(&preview_id)
                    .map(|s| (s.preview.clone(), s.root.clone()))
            })
            .ok()
            .flatten()
            .filter(|(_, stored_root)| stored_root == &root)
            .map(|(preview, _)| preview)
            .ok_or_else(|| {
                ToolError::invalid_input(
                    "CF_CHANGE_STALE_PREVIEW",
                    "preview_id is unknown or expired",
                )
            })?;

        let engine = self.engine(&root)?;
        let record = match cancellation {
            Some(token) => engine
                .apply_preview_with_cancellation(&stored, "MCP change_apply", false, token)
                .map_err(core_error)?,
            None => engine
                .apply_preview(&stored, "MCP change_apply", false)
                .map_err(core_error)?,
        };
        let applied = record
            .files
            .iter()
            .map(|file| json!({ "path": file.path, "before_hash": file.before_hash, "after_hash": file.after_hash }))
            .collect::<Vec<_>>();
        let data = json!({ "transaction_id": record.id, "applied": applied });
        Ok((
            data,
            Capability::new(
                "transaction",
                ["写入经事务与语法验证", "回滚与历史经统一事务接口提供"],
            ),
            Vec::new(),
            false,
            vec![EvidenceItem::new("transaction")],
        ))
    }

    async fn verification_plan(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let full = bool_arg(arguments, "full").unwrap_or(true);
        let engine = self.engine(&root)?;
        let plan = engine.build_verification_plan(full);
        let checks = plan_checks(&plan);
        let plan_id = uuid::Uuid::new_v4().to_string();
        let hash = hash_bytes(
            serde_json::to_string(&checks)
                .unwrap_or_default()
                .as_bytes(),
        );
        let data = json!({ "plan_id": plan_id, "plan_hash": hash, "checks": checks });
        Ok((
            data,
            Capability::new(
                "plan",
                [
                    "计划来自 .codeforge.toml 与语言启发式",
                    "不声称编译器/测试存在，除非探测成功",
                ],
            ),
            Vec::new(),
            false,
            vec![EvidenceItem::hashed("plan", hash)],
        ))
    }

    async fn verification_run(
        &self,
        arguments: &Value,
        cancellation: Option<codeforge_protocol::CancellationToken>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        self.policy.require(&root, PermissionLevel::Execute, None)?;
        let full = bool_arg(arguments, "full").unwrap_or(true);
        let engine = self.engine(&root)?;
        let plan = engine.build_verification_plan(full);
        let checks = plan_checks(&plan);
        let plan_hash = hash_bytes(
            serde_json::to_string(&checks)
                .unwrap_or_default()
                .as_bytes(),
        );
        if let Some(expected) = arguments.get("plan_hash").and_then(Value::as_str)
            && expected != plan_hash
        {
            return Err(ToolError::new(
                "CF_VERIFY_PLAN_MISMATCH",
                ErrorKind::Conflict,
                "verification plan changed since it was produced; re-run verification_plan",
            ));
        }
        let result = match cancellation {
            Some(token) => engine
                .verify_with_cancellation(full, token)
                .await
                .map_err(core_error)?,
            None => engine.verify(full).await.map_err(core_error)?,
        };
        let (results, summary) = verification_results(&result);
        let data = json!({ "plan_hash": plan_hash, "results": results, "summary": summary });
        Ok((
            data,
            Capability::new(
                "execute",
                [
                    "隔离级别为 process_group",
                    "skipped/unavailable 不计为通过",
                    "结构化退出码输出哈希待完善",
                ],
            ),
            Vec::new(),
            false,
            vec![EvidenceItem::hashed(
                "verification",
                hash_bytes(
                    serde_json::to_string(&result)
                        .unwrap_or_default()
                        .as_bytes(),
                ),
            )],
        ))
    }

    async fn evidence_export(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        let destination = arguments
            .get("destination")
            .cloned()
            .unwrap_or(json!({ "kind": "inline" }));
        let kind = destination
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("inline");
        if kind == "path" {
            self.policy.require(&root, PermissionLevel::Write, None)?;
        } else {
            self.policy.require(&root, PermissionLevel::Read, None)?;
        }
        let format = string_arg(arguments, "format").unwrap_or_else(|_| "json".to_owned());
        let engine = self.engine(&root)?;
        let report = engine
            .review(ReviewOptions {
                languages: Vec::new(),
                changed_only: false,
                include_external: false,
            })
            .await
            .map_err(core_error)?;
        let diagnostics = report.diagnostics;
        let artifacts = render_artifacts(&format, &root, &diagnostics).ok_or_else(|| {
            ToolError::invalid_input("CF_EVIDENCE_FORMAT", "unknown export format")
        })?;
        let mut hashes = Vec::new();
        for (name, content) in &artifacts {
            hashes.push(json!({ "artifact": name, "sha256": hash_bytes(content.as_bytes()) }));
        }
        let warnings = vec![Warning {
            code: "CF_EVIDENCE_UNVERIFIED".to_owned(),
            message: "hashes are fingerprints, not signatures; bundle integrity is unverified"
                .to_owned(),
        }];
        if kind == "path" {
            let dir = root.join(".codeforge").join("evidence");
            std::fs::create_dir_all(&dir).map_err(|e| ToolError::internal(e.to_string()))?;
            let mut written = Vec::new();
            for (name, content) in &artifacts {
                let path = dir.join(name);
                std::fs::write(&path, content).map_err(|e| ToolError::internal(e.to_string()))?;
                written.push(path);
            }
            return Ok((
                json!({ "path": written, "hashes": hashes, "integrity": "unverified", "redaction": { "applied": false, "rules": [] } }),
                Capability::new("evidence", ["完整性为 unverified"]),
                warnings,
                false,
                vec![EvidenceItem::new("evidence_export")],
            ));
        }
        let inline = artifacts.into_iter().collect::<Vec<_>>();
        Ok((
            json!({ "bundle": json!({
                "schema_version": 1,
                "generated_at": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
                "repository": root,
                "diagnostics_count": diagnostics.len(),
            }), "artifacts": inline.into_iter().map(|(name, content)| json!({ "kind": name, "content": content })).collect::<Vec<_>>(), "hashes": hashes, "integrity": "unverified", "redaction": { "applied": false, "rules": [] } }),
            Capability::new("evidence", ["完整性为 unverified"]),
            warnings,
            false,
            vec![EvidenceItem::new("evidence_export")],
        ))
    }

    fn store_preview(&self, id: String, root: PathBuf, preview: PreparedChange) {
        if let Ok(mut map) = self.previews.write() {
            map.retain(|_, stored| stored.created.elapsed() < PREVIEW_TTL);
            while map.len() >= MAX_PREVIEWS {
                let oldest = map
                    .iter()
                    .min_by_key(|(_, stored)| stored.created)
                    .map(|(id, _)| id.clone());
                if let Some(oldest) = oldest {
                    map.remove(&oldest);
                } else {
                    break;
                }
            }
            map.insert(
                id,
                StoredPreview {
                    root,
                    preview,
                    created: Instant::now(),
                },
            );
        }
    }
}

/// First path component, or `.` for a root-level file. `project_map` uses the
/// same grouping for its module ids and for its edge endpoints, so an edge can
/// never name something the module list does not contain.
fn module_of(relative: &str) -> String {
    match relative.split_once('/') {
        Some((head, _)) if !head.is_empty() => head.to_owned(),
        _ => ".".to_owned(),
    }
}

/// Repository-relative graph selector. Absolute paths and `..` are refused rather
/// than normalised into something that could name a different file.
fn relative_selector(value: &str) -> Result<String, ToolError> {
    let normalized = value.replace('\\', "/");
    if Path::new(&normalized).is_absolute() || normalized.split('/').any(|part| part == "..") {
        return Err(ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!("selector must be repository-relative: {value}"),
            retryable: false,
            details: None,
        });
    }
    Ok(normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_owned())
}

fn edge_kinds_arg(arguments: &Value) -> Result<Vec<DependencyEdgeKind>, ToolError> {
    let requested = string_list(arguments, "edge_kinds");
    if requested.is_empty() {
        return Ok(vec![
            DependencyEdgeKind::Import,
            DependencyEdgeKind::ManifestDependency,
        ]);
    }
    let mut kinds = Vec::new();
    for label in &requested {
        match DependencyEdgeKind::parse(label) {
            Some(kind) if !kinds.contains(&kind) => kinds.push(kind),
            Some(_) => {}
            None => {
                return Err(ToolError::invalid_input(
                    "CF_INVALID_INPUT",
                    format!("unknown edge kind {label}"),
                ));
            }
        }
    }
    Ok(kinds)
}

fn dependency_edge_json(edge: &DependencyEdge) -> Value {
    json!({
        "from": edge.from,
        "to": edge.to,
        "kind": edge.kind.as_str(),
        "provenance": edge.provenance,
        "specifier": edge.specifier,
        "line": edge.line,
    })
}

fn unresolved_item_json(item: &codeforge_core::dependencies::UnresolvedImport) -> Value {
    json!({
        "from": item.from,
        "specifier": item.specifier,
        "line": item.line,
        "reason": item.reason,
        "candidates": item.candidates,
    })
}

fn unresolved_json(
    items: &[codeforge_core::dependencies::UnresolvedImport],
    max_nodes: usize,
) -> Vec<Value> {
    items
        .iter()
        .take(max_nodes)
        .map(unresolved_item_json)
        .collect()
}

fn plan_checks(plan: &VerificationPlan) -> Vec<Value> {
    let slots = [
        ("syntax", plan.syntax.as_ref(), true),
        ("typecheck", plan.typecheck.as_ref(), true),
        ("build", plan.build.as_ref(), true),
        ("tests", plan.tests.as_ref(), true),
        ("fuzz", plan.fuzz.as_ref(), false),
        ("differential", plan.differential.as_ref(), false),
        ("equivalence", plan.equivalence.as_ref(), false),
        ("benchmark", plan.benchmark.as_ref(), false),
    ];
    slots
        .into_iter()
        .filter_map(|(id, spec, required)| {
            spec.map(|spec| {
                json!({
                    "id": id,
                    "kind": id,
                    "command": { "program": spec.program, "args": spec.args, "cwd": spec.cwd },
                    "required": required,
                    "available": find_executable(&spec.program).is_some(),
                })
            })
        })
        .collect()
}

fn verification_results(result: &VerificationResult) -> (Vec<Value>, Value) {
    let checks = [
        ("syntax", &result.syntax),
        ("typecheck", &result.typecheck),
        ("build", &result.build),
        ("tests", &result.tests),
        ("fuzz", &result.fuzz),
        ("differential", &result.differential),
        ("equivalence", &result.equivalence),
        ("benchmark", &result.benchmark),
    ];
    let mut summary =
        json!({ "passed": 0, "failed": 0, "unavailable": 0, "skipped": 0, "not_run": 0 });
    let items = checks
        .into_iter()
        .map(|(id, check)| {
            let key = match check.status {
                VerificationStatus::Passed => "passed",
                VerificationStatus::Failed => "failed",
                VerificationStatus::Unavailable => "unavailable",
                VerificationStatus::Skipped => "skipped",
                VerificationStatus::NotRun => "not_run",
            };
            summary[key] = json!(summary[key].as_i64().unwrap_or(0) + 1);
            json!({
                "id": id,
                "kind": id,
                "status": check.status,
                "duration_ms": check.duration_ms,
                "message": check.message,
                "command": check.command,
                "exit_code": check.exit_code,
                "reason": check.reason,
            })
        })
        .collect::<Vec<_>>();
    (items, summary)
}

fn finding_json(diagnostic: &Diagnostic) -> Value {
    json!({
        "rule_id": diagnostic.rule_id,
        "severity": diagnostic.severity,
        "confidence": diagnostic.confidence,
        "category": diagnostic.category,
        "path": diagnostic.file,
        "range": diagnostic.range,
        "message": diagnostic.message,
        "explanation": diagnostic.explanation,
        "engine": diagnostic.engine,
        "producer": diagnostic.producer,
        "fix": diagnostic.fixes.first().map(|fix| json!({
            "available": true,
            "safe": fix.safe,
            "requires_approval": !fix.safe,
        })),
    })
}

fn preview_edits(root: &Path, source: &Value) -> Result<PreparedChange, ToolError> {
    let edits = source
        .get("edits")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "source.edits is required"))?;
    let workspace = WorkspaceManager::open(root).map_err(workspace_error)?;
    let mut file_edits: BTreeMap<PathBuf, Vec<TextEdit>> = BTreeMap::new();
    for edit in edits {
        let path = edit
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "edit.path is required"))?;
        let replacement = edit
            .get("replacement")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::invalid_input("CF_INVALID_INPUT", "edit.replacement is required")
            })?
            .to_owned();
        let content = workspace.read_text(path).map_err(workspace_error)?;
        let (start_byte, end_byte) = match (edit.get("start_byte"), edit.get("end_byte")) {
            (Some(start), Some(end)) => (
                start
                    .as_u64()
                    .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "start_byte"))?
                    as usize,
                end.as_u64()
                    .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", "end_byte"))?
                    as usize,
            ),
            _ => (0, content.len()),
        };
        let range = SourceRange::from_offsets(&content, start_byte, end_byte)
            .map_err(|e| ToolError::invalid_input("CF_CHANGE_NOT_APPLICABLE", e.to_string()))?;
        file_edits
            .entry(PathBuf::from(path))
            .or_default()
            .push(TextEdit {
                range,
                replacement,
                description: None,
            });
    }
    let language = file_edits
        .keys()
        .find_map(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .and_then(Language::from_extension)
        })
        .unwrap_or(Language::Rust);
    let edits: Vec<FileEdit> = file_edits
        .into_iter()
        .map(|(file, edits)| FileEdit { file, edits })
        .collect();
    let transformation = Transformation::new(
        "mcp",
        language,
        "MCP edits",
        "edits requested through the MCP change_preview tool",
        edits,
    );
    TransactionManager::new(root)
        .map_err(transform_error)?
        .preview(&[transformation])
        .map_err(transform_error)
}

fn render_artifacts(
    format: &str,
    root: &Path,
    diagnostics: &[Diagnostic],
) -> Option<Vec<(String, String)>> {
    match format {
        "json" => Some(vec![(
            "evidence.json".to_owned(),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "repository": root,
                "diagnostics": diagnostics,
            }))
            .ok()?,
        )]),
        "sarif" => Some(vec![(
            "diagnostics.sarif".to_owned(),
            serde_json::to_string_pretty(&diagnostics_to_sarif(diagnostics)).ok()?,
        )]),
        "markdown" => Some(vec![(
            "report.md".to_owned(),
            render_markdown(root, diagnostics),
        )]),
        _ => None,
    }
}

fn render_markdown(root: &Path, diagnostics: &[Diagnostic]) -> String {
    let mut output = format!(
        "# CodeForge Evidence Report\n\nRepository: `{}`\n\n{} diagnostics\n\n",
        root.display(),
        diagnostics.len()
    );
    for diagnostic in diagnostics.iter().take(1000) {
        output.push_str(&format!(
            "- {} ({:?}) in `{}`\n",
            diagnostic.rule_id,
            diagnostic.severity,
            diagnostic.file.display()
        ));
    }
    output
}

fn detect_build_systems(root: &Path) -> Vec<Value> {
    [
        ("cargo", "Cargo.toml"),
        ("npm", "package.json"),
        ("python", "pyproject.toml"),
        ("python", "setup.py"),
        ("go", "go.mod"),
        ("maven", "pom.xml"),
        ("gradle", "build.gradle"),
        ("gradle", "build.gradle.kts"),
        ("cmake", "CMakeLists.txt"),
        ("make", "Makefile"),
    ]
    .into_iter()
    .filter(|(_, file)| root.join(file).is_file())
    .map(|(kind, file)| json!({ "kind": kind, "path": file, "provenance": "marker" }))
    .collect()
}

fn detect_entrypoints(root: &Path) -> Vec<Value> {
    [
        ("rust", "src/main.rs", "main.rs"),
        ("python", "src/main.py", "main.py"),
        ("javascript", "src/index.ts", "index.ts"),
        ("javascript", "src/index.js", "index.js"),
        ("go", "main.go", "main.go"),
        ("c", "src/main.c", "main.c"),
    ]
    .into_iter()
    .filter(|(_, path, _)| root.join(path).is_file())
    .map(|(kind, path, name)| json!({ "language": kind, "path": path, "entrypoint": name }))
    .collect()
}

fn root_arg(arguments: &Value) -> Result<PathBuf, ToolError> {
    let raw = arguments
        .get("root")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid_input("CF_WORKSPACE_NOT_FOUND", "root is required"))?;
    let root = PathBuf::from(raw).canonicalize().map_err(|_| {
        ToolError::invalid_input(
            "CF_WORKSPACE_NOT_FOUND",
            format!("root does not exist: {raw}"),
        )
    })?;
    if !root.is_dir() {
        return Err(ToolError::invalid_input(
            "CF_WORKSPACE_NOT_FOUND",
            format!("root is not a directory: {}", root.display()),
        ));
    }
    Ok(root)
}

fn string_arg(arguments: &Value, name: &str) -> Result<String, ToolError> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ToolError::invalid_input("CF_INVALID_INPUT", format!("{name} is required")))
}

fn string_list(arguments: &Value, name: &str) -> Vec<String> {
    arguments
        .get(name)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn bool_arg(arguments: &Value, name: &str) -> Option<bool> {
    arguments.get(name).and_then(Value::as_bool)
}

fn usize_arg(arguments: &Value, name: &str) -> Option<usize> {
    arguments
        .get(name)
        .and_then(Value::as_u64)
        .map(|v| v as usize)
}

fn languages_arg(arguments: &Value) -> Result<Vec<Language>, ToolError> {
    string_list(arguments, "languages")
        .into_iter()
        .map(|name| {
            Language::from_name(&name).map_err(|_| {
                ToolError::invalid_input("CF_INVALID_INPUT", format!("unknown language {name}"))
            })
        })
        .collect()
}

fn workspace_error(error: codeforge_workspace::WorkspaceError) -> ToolError {
    match error {
        codeforge_workspace::WorkspaceError::OutsideWorkspace(path) => ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!("path escapes the workspace: {}", path.display()),
            retryable: false,
            details: None,
        },
        codeforge_workspace::WorkspaceError::ReservedDeviceName { name, path } => ToolError {
            code: "CF_RESERVED_NAME".to_owned(),
            kind: ErrorKind::Denied,
            message: format!(
                "path uses a Windows reserved device name ({name}): {}",
                path.display()
            ),
            retryable: false,
            details: None,
        },
        other => ToolError::internal(other.to_string()),
    }
}

fn transform_error(error: codeforge_transform::TransformError) -> ToolError {
    match error {
        codeforge_transform::TransformError::OutsideWorkspace(path) => ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!("path escapes the workspace: {}", path.display()),
            retryable: false,
            details: None,
        },
        codeforge_transform::TransformError::ReservedDeviceName { name, path } => ToolError {
            code: "CF_RESERVED_NAME".to_owned(),
            kind: ErrorKind::Denied,
            message: format!(
                "path uses a Windows reserved device name ({name}): {}",
                path.display()
            ),
            retryable: false,
            details: None,
        },
        other => ToolError::internal(other.to_string()),
    }
}

fn core_error(error: codeforge_core::CoreError) -> ToolError {
    let message = error.to_string();
    if message.contains("outside the workspace") || message.contains("escapes") {
        return ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message,
            retryable: false,
            details: None,
        };
    }
    if message.contains("was cancelled") {
        return ToolError {
            code: "CF_CANCELLED".to_owned(),
            kind: ErrorKind::Cancelled,
            message,
            retryable: true,
            details: None,
        };
    }
    if message.contains("verification failed") {
        return ToolError {
            code: "CF_VERIFY_REJECTED".to_owned(),
            kind: ErrorKind::Conflict,
            message,
            retryable: false,
            details: None,
        };
    }
    ToolError::internal(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn code_search_finds_literal_match() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("main.rs"),
            "fn main() {\n    let hello = 1;\n}\n",
        )
        .expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "query": "hello" });
        let (data, _, _, _, _) = server
            .handle_tool("code_search", &arguments)
            .await
            .expect("search");
        let matches = data["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["path"], "main.rs");
    }

    #[tokio::test]
    async fn code_search_honors_language_filter() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() { let needle = 1; }").expect("rs");
        std::fs::write(dir.path().join("main.py"), "needle = 1\n").expect("py");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "query": "needle",
            "languages": ["python"],
        });
        let (data, _, _, _, _) = server
            .handle_tool("code_search", &arguments)
            .await
            .expect("search");
        let matches = data["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["path"], "main.py");
    }

    #[tokio::test]
    async fn symbol_lookup_honors_language_filter() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn needle() {}\n").expect("rs");
        std::fs::write(dir.path().join("main.py"), "def needle():\n    pass\n").expect("py");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "name": "needle",
            "languages": ["python"],
        });
        let (data, _, _, _, _) = server
            .handle_tool("symbol_lookup", &arguments)
            .await
            .expect("lookup");
        let symbols = data["symbols"].as_array().expect("symbols");
        assert!(!symbols.is_empty());
        assert!(
            symbols
                .iter()
                .all(|symbol| symbol["path"].as_str().unwrap().ends_with(".py"))
        );
    }

    #[tokio::test]
    async fn project_inspect_reports_languages() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.py"), "print('hi')\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "include": ["languages"] });
        let (data, _, _, _, _) = server
            .handle_tool("project_inspect", &arguments)
            .await
            .expect("inspect");
        let languages = data["languages"].as_array().expect("languages");
        assert!(languages.iter().any(|entry| entry["language"] == "python"));
    }

    #[tokio::test]
    async fn change_apply_is_denied_without_a_trusted_grant() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = McpServer::with_authorization(Authorization::empty());
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "preview_id": "missing" });
        let error = server
            .handle_tool("change_apply", &arguments)
            .await
            .expect_err("denied");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(error.kind, ErrorKind::Denied);
    }

    #[tokio::test]
    async fn unknown_tool_reports_invalid_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap() });
        let error = server
            .handle_tool("does_not_exist", &arguments)
            .await
            .expect_err("unknown");
        assert_eq!(error.code, "CF_INVALID_TOOL");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
    }

    /// ADR-0009 verification row: resolved edges carry provenance, and a
    /// specifier that names an installed package is reported, never matched to a
    /// same-named directory.
    #[tokio::test]
    async fn dependency_trace_resolves_imports_and_reports_what_it_cannot() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        std::fs::write(
            dir.path().join("src").join("main.rs"),
            "mod model;\nuse serde::Serialize;\n",
        )
        .expect("write");
        std::fs::write(
            dir.path().join("src").join("model.rs"),
            "pub struct Model;\n",
        )
        .expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "from": { "path": "src/main.rs" },
            "direction": "outbound",
        });
        let (data, capability, _warnings, _truncated, evidence) = server
            .handle_tool("dependency_trace", &arguments)
            .await
            .expect("trace");
        let edges = data["edges"].as_array().expect("edges");
        assert_eq!(edges.len(), 1, "edges={edges:?}");
        assert_eq!(edges[0]["from"], "src/main.rs");
        assert_eq!(edges[0]["to"], "src/model.rs");
        assert_eq!(edges[0]["kind"], "import");
        assert_eq!(edges[0]["provenance"], "syntax");
        assert_eq!(edges[0]["specifier"], "model");

        let unresolved = data["unresolved"].as_array().expect("unresolved");
        assert_eq!(unresolved.len(), 1, "unresolved={unresolved:?}");
        assert_eq!(unresolved[0]["specifier"], "serde::Serialize");
        assert_eq!(unresolved[0]["reason"], "external_package");

        assert_eq!(capability.level, "syntax");
        assert!(!capability.limits.is_empty());
        assert!(
            data["limits"]
                .as_array()
                .is_some_and(|limits| !limits.is_empty()),
            "limits must travel with the result"
        );
        assert!(
            data["coverage"]["files_scanned"]
                .as_u64()
                .is_some_and(|n| n >= 2)
        );
        assert!(
            evidence
                .iter()
                .any(|item| item.kind == "graph_build" && item.hash.is_some()),
            "evidence={evidence:?}"
        );
    }

    #[tokio::test]
    async fn dependency_trace_reports_two_matching_candidates_as_ambiguous() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        std::fs::create_dir_all(dir.path().join("src").join("model")).expect("mkdir model");
        std::fs::write(dir.path().join("src").join("main.rs"), "mod model;\n").expect("write");
        std::fs::write(dir.path().join("src").join("model.rs"), "pub struct A;\n").expect("write");
        std::fs::write(
            dir.path().join("src").join("model").join("mod.rs"),
            "pub struct B;\n",
        )
        .expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "from": { "path": "src/main.rs" },
        });
        let (data, _capability, _warnings, _truncated, _evidence) = server
            .handle_tool("dependency_trace", &arguments)
            .await
            .expect("trace");
        assert!(
            data["edges"].as_array().expect("edges").is_empty(),
            "an ambiguous declaration may not pick a winner"
        );
        let unresolved = data["unresolved"].as_array().expect("unresolved");
        assert_eq!(unresolved.len(), 1, "unresolved={unresolved:?}");
        assert_eq!(unresolved[0]["reason"], "ambiguous");
        assert_eq!(
            unresolved[0]["candidates"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(data["coverage"]["ambiguous"], 1);
    }

    #[tokio::test]
    async fn dependency_trace_refuses_a_symbol_name_and_an_escaping_selector() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = McpServer::new();
        let by_name = json!({
            "root": dir.path().to_str().unwrap(),
            "from": { "name": "SomeSymbol" },
        });
        let error = server
            .handle_tool("dependency_trace", &by_name)
            .await
            .expect_err("a symbol name is not a dependency selector");
        assert_eq!(error.code, "CF_ANALYSIS_INVALID_QUERY");
        assert_eq!(error.kind, ErrorKind::InvalidInput);

        let escaping = json!({
            "root": dir.path().to_str().unwrap(),
            "from": { "path": "../../etc/passwd" },
        });
        let error = server
            .handle_tool("dependency_trace", &escaping)
            .await
            .expect_err("an escaping selector must be refused");
        assert_eq!(error.code, "CF_PATH_ESCAPE");
        assert_eq!(error.kind, ErrorKind::Denied);

        let unknown_kind = json!({
            "root": dir.path().to_str().unwrap(),
            "from": { "path": "src/main.rs" },
            "edge_kinds": ["semantic"],
        });
        let error = server
            .handle_tool("dependency_trace", &unknown_kind)
            .await
            .expect_err("semantic edges do not exist");
        assert_eq!(error.code, "CF_INVALID_INPUT");
    }

    #[tokio::test]
    async fn verification_run_rejects_mismatched_plan_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A trusted host grant, not a repository file: the plan-hash binding is
        // only reachable once authorization comes from outside the repository.
        let server = McpServer::authorized_for(dir.path(), [PermissionLevel::Execute], ["*"]);
        let arguments =
            json!({ "root": dir.path().to_str().unwrap(), "plan_hash": "definitely-stale" });
        let error = server
            .handle_tool("verification_run", &arguments)
            .await
            .expect_err("plan mismatch");
        assert_eq!(error.code, "CF_VERIFY_PLAN_MISMATCH");
        assert_eq!(error.kind, ErrorKind::Conflict);
    }

    /// Criterion A-2 on the verification surface: with a trusted grant that names
    /// the compiler, `verification_run` must really execute the configured check
    /// and report a passing status backed by an exit code. Admitting the call past
    /// the level gate is not the success flow, and `unavailable` is not a pass.
    #[tokio::test]
    async fn trusted_grant_executes_configured_verification_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(".codeforge.toml"),
            "[commands.syntax]\nprogram = \"rustc\"\nargs = [\"--version\"]\ncwd = \".\"\ntimeout_secs = 120\n",
        )
        .expect("write config");
        let root = dir.path().to_str().unwrap().to_owned();
        let server = McpServer::authorized_for(dir.path(), [PermissionLevel::Execute], ["rustc"]);
        let (plan, ..) = server
            .handle_tool("verification_plan", &json!({ "root": root, "full": false }))
            .await
            .expect("plan");
        let plan_hash = plan["plan_hash"].as_str().expect("plan_hash").to_owned();
        let (data, _cap, _warnings, _truncated, evidence) = server
            .handle_tool(
                "verification_run",
                &json!({ "root": root, "plan_hash": plan_hash }),
            )
            .await
            .expect("trusted grant must execute the configured command");
        let syntax = data["results"]
            .as_array()
            .expect("results array")
            .iter()
            .find(|check| check["id"] == json!("syntax"))
            .expect("syntax slot reported");
        assert_eq!(
            syntax["status"],
            json!("passed"),
            "an authorized command must report the observed outcome, got {syntax:?}"
        );
        assert_eq!(syntax["exit_code"], json!(0), "pass must bind exit code 0");
        assert!(
            syntax["command"]
                .as_array()
                .is_some_and(|line| line.first().is_some_and(|program| program == "rustc")),
            "the recorded command line must be the one that ran, got {:?}",
            syntax["command"]
        );
        assert_eq!(data["plan_hash"], json!(plan_hash));
        assert!(
            evidence
                .iter()
                .any(|item| item.kind == "verification" && item.hash.is_some()),
            "an executed plan must leave hashed verification evidence"
        );
    }

    /// A trusted grant that omits the configured program admits the level but
    /// refuses the spawn, and the refusal must be visible as a denied reason on
    /// the slot rather than a silent pass or an unavailable.
    #[tokio::test]
    async fn grant_without_the_program_denies_the_spawn() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(".codeforge.toml"),
            "[commands.syntax]\nprogram = \"rustc\"\nargs = [\"--version\"]\ncwd = \".\"\ntimeout_secs = 120\n",
        )
        .expect("write config");
        let root = dir.path().to_str().unwrap();
        let server = McpServer::authorized_for(dir.path(), [PermissionLevel::Execute], ["git"]);
        let (data, ..) = server
            .handle_tool("verification_run", &json!({ "root": root, "full": false }))
            .await
            .expect("the level gate opens; the program gate is downstream");
        let syntax = data["results"]
            .as_array()
            .expect("results array")
            .iter()
            .find(|check| check["id"] == json!("syntax"))
            .expect("syntax slot reported");
        assert_eq!(syntax["status"], json!("unavailable"));
        assert_eq!(syntax["reason"], json!("denied"));
        assert!(
            syntax["message"]
                .as_str()
                .is_some_and(|message| message.contains("CF_POLICY_COMMAND_DENIED")),
            "the allow-list refusal must be named, got {:?}",
            syntax["message"]
        );
        assert_eq!(data["summary"]["passed"], json!(0));
    }

    /// Criterion A-1 at the tool surface: a repository that ships a policy
    /// granting itself write, execute and publish still gets refused, and the
    /// refusal is the level code rather than the command allow-list code.
    #[tokio::test]
    async fn repository_policy_cannot_escalate_the_tool_surface() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write");
        std::fs::create_dir_all(dir.path().join(".codeforge")).expect("mkdir");
        std::fs::write(
            dir.path().join(".codeforge").join("policy.toml"),
            "[permissions]\nwrite = true\nexecute = true\npublish = true\n",
        )
        .expect("policy");
        let server = McpServer::with_authorization(Authorization::empty());
        let root = dir.path().to_str().unwrap();

        let preview_args = json!({
            "root": root,
            "source": {
                "kind": "edits",
                "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
            }
        });
        let (preview_data, ..) = server
            .handle_tool("change_preview", &preview_args)
            .await
            .expect("preview is a read-level operation");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();

        let error = server
            .handle_tool(
                "change_apply",
                &json!({ "root": root, "preview_id": preview_id }),
            )
            .await
            .expect_err("repository policy must not authorize a write");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(error.kind, ErrorKind::Denied);
        let error = server
            .handle_tool("verification_run", &json!({ "root": root }))
            .await
            .expect_err("repository policy must not authorize execution");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 1\n",
            "a refusal must leave no side effect behind"
        );
    }

    /// Criteria A-2 and A-5: a correctly scoped trusted grant runs the real
    /// write path, while the same call without a grant refuses before touching
    /// the bytes.
    #[tokio::test]
    async fn trusted_grant_runs_apply_and_absence_refuses_before_side_effect() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write");
        let root = dir.path().to_str().unwrap().to_owned();
        let server = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let preview_args = json!({
            "root": root,
            "source": {
                "kind": "edits",
                "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
            }
        });
        let (preview_data, ..) = server
            .handle_tool("change_preview", &preview_args)
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let (applied, ..) = server
            .handle_tool(
                "change_apply",
                &json!({ "root": root, "preview_id": preview_id }),
            )
            .await
            .expect("trusted write must apply");
        assert!(applied["applied"][0]["after_hash"].is_string());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 11\n",
            "an authorized apply must change the file"
        );

        // Same workspace, no grant: refused before any write, bytes untouched.
        let ungranted = McpServer::with_authorization(Authorization::empty());
        let (preview_data, ..) = ungranted
            .handle_tool("change_preview", &preview_args)
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let error = ungranted
            .handle_tool(
                "change_apply",
                &json!({ "root": root, "preview_id": preview_id }),
            )
            .await
            .expect_err("write without a trusted grant");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 11\n",
            "the refusal may not rewrite the file"
        );
    }

    /// Criterion A-4 at the tool surface: a grant bound to one workspace is not
    /// reusable on another, even within the same server process.
    #[tokio::test]
    async fn grant_does_not_reuse_across_workspaces() {
        let granted = tempfile::tempdir().expect("granted tempdir");
        let other = tempfile::tempdir().expect("other tempdir");
        std::fs::write(other.path().join("a.py"), "x = 1\n").expect("write");
        let server = McpServer::authorized_for(
            granted.path(),
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let error = server
            .handle_tool(
                "change_apply",
                &json!({
                    "root": other.path().to_str().unwrap(),
                    "preview_id": "irrelevant"
                }),
            )
            .await
            .expect_err("grant must not follow the root argument");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(
            std::fs::read_to_string(other.path().join("a.py")).expect("read a"),
            "x = 1\n"
        );
    }

    #[tokio::test]
    async fn change_apply_short_circuits_on_cancelled_token() {
        // CN-01/CN-02 across the MCP boundary: a pre-cancelled token must abort
        // `change_apply` before it touches disk and surface as an ErrorKind of
        // `cancelled` in the tool envelope.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::write(root.join("a.py"), "x = 1\n").expect("write a");
        let server =
            McpServer::authorized_for(root, [PermissionLevel::Write], std::iter::empty::<&str>());
        let preview_args = json!({
            "root": root.to_str().unwrap(),
            "source": {
                "kind": "edits",
                "edits": [{
                    "path": "a.py",
                    "replacement": "x = 11\n"
                }]
            }
        });
        let (preview_data, ..) = server
            .handle_tool("change_preview", &preview_args)
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let token = codeforge_protocol::CancellationToken::new();
        token.cancel();
        let apply_args = json!({
            "root": root.to_str().unwrap(),
            "preview_id": preview_id
        });
        let error = server
            .handle_tool_with_cancellation("change_apply", &apply_args, Some(token))
            .await
            .expect_err("apply must refuse to write with a fired token");
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(
            std::fs::read_to_string(root.join("a.py")).expect("read a"),
            "x = 1\n",
            "cancel before apply may not touch source bytes"
        );
    }

    /// ADR-0009 verification row: `project_map` output carries real edges once
    /// declarations resolve, so the no-resolution warning must not be emitted.
    #[tokio::test]
    async fn project_map_groups_modules_and_emits_resolved_import_edges() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("cmd").join("app")).expect("mkdir cmd");
        std::fs::create_dir_all(dir.path().join("internal").join("store")).expect("mkdir internal");
        std::fs::write(
            dir.path().join("go.mod"),
            "module example.com/demo\n\ngo 1.22\n",
        )
        .expect("write");
        std::fs::write(
            dir.path().join("cmd").join("app").join("main.go"),
            "package main\n\nimport (\n\t\"fmt\"\n\t\"example.com/demo/internal/store\"\n)\n\nfunc main() {}\n",
        )
        .expect("write");
        std::fs::write(
            dir.path().join("internal").join("store").join("store.go"),
            "package store\n",
        )
        .expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap() });
        let (data, capability, warnings, truncated, _evidence) = server
            .handle_tool("project_map", &arguments)
            .await
            .expect("map");
        assert!(!truncated);
        let modules = data["modules"].as_array().expect("modules");
        let ids: Vec<&str> = modules
            .iter()
            .map(|module| module["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"cmd"), "modules={ids:?}");
        assert!(ids.contains(&"internal"), "modules={ids:?}");
        assert!(
            modules
                .iter()
                .all(|module| module["provenance"] == "heuristic"),
            "directory groups must be labelled heuristic"
        );

        let edges = data["edges"].as_array().expect("edges");
        assert_eq!(edges.len(), 1, "edges={edges:?}");
        assert_eq!(edges[0]["from"], "cmd");
        assert_eq!(edges[0]["to"], "internal");
        assert_eq!(edges[0]["kind"], "import");
        assert_eq!(edges[0]["provenance"], "syntax");
        assert_eq!(
            capability.level, "heuristic",
            "module identity stays a heuristic even when its edges are resolved"
        );
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.code == "CF_NO_IMPORT_RESOLUTION"),
            "declarations resolved, so the no-resolution warning must be absent: {warnings:?}"
        );
        let unresolved = data["unresolved"].as_array().expect("unresolved");
        assert_eq!(unresolved.len(), 1, "unresolved={unresolved:?}");
        assert_eq!(unresolved[0]["specifier"], "fmt");
        assert_eq!(unresolved[0]["reason"], "external_package");
        assert!(
            data["limits"]
                .as_array()
                .is_some_and(|limits| !limits.is_empty())
        );
    }

    /// The honest warning is conditional: it means "nothing was declared", not
    /// "resolution is missing".
    #[tokio::test]
    async fn project_map_warns_only_when_nothing_was_declared() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "value = 1\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap() });
        let (data, _capability, warnings, _truncated, _evidence) = server
            .handle_tool("project_map", &arguments)
            .await
            .expect("map");
        assert_eq!(data["edges"].as_array().expect("edges").len(), 0);
        assert_eq!(data["coverage"]["declarations_found"], 0);
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == "CF_NO_IMPORT_RESOLUTION"),
            "warnings={warnings:?}"
        );
    }

    #[tokio::test]
    async fn impact_analyze_requires_targets() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap() });
        let error = server
            .handle_tool("impact_analyze", &arguments)
            .await
            .expect_err("targets required");
        assert_eq!(error.code, "CF_INVALID_INPUT");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn impact_analyze_returns_heuristic_envelope() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.rs"), "pub fn helper() {}\n").expect("write a");
        std::fs::write(dir.path().join("b.rs"), "fn main() {\n    helper();\n}\n")
            .expect("write b");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "targets": [{ "path": "a.rs" }],
        });
        let (data, _cap, _warnings, truncated, _ev) = server
            .handle_tool("impact_analyze", &arguments)
            .await
            .expect("impact");
        assert!(data["impacted"].is_array());
        assert!(data["related_tests"].is_array());
        assert!(data["partial"].is_boolean());
        assert_eq!(data["partial"].as_bool().unwrap(), truncated);
        assert!(
            data["impacted"]
                .as_array()
                .expect("impacted")
                .iter()
                .all(|item| item["provenance"] == "heuristic"),
            "impact items are heuristic, never semantic proof"
        );
    }

    #[tokio::test]
    async fn diagnostics_run_reports_builtin_findings_envelope() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("main.py"),
            "import os\nprint(os.getcwd())\n",
        )
        .expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "engines": ["builtin"],
        });
        let (data, _cap, _warnings, _truncated, _ev) = server
            .handle_tool("diagnostics_run", &arguments)
            .await
            .expect("builtin diagnostics run under the default analyze grant");
        assert!(data["findings"].is_array(), "findings must be an array");
        assert!(
            data["engines_used"].is_array(),
            "engines_used must be an array"
        );
    }

    #[tokio::test]
    async fn diagnostics_run_denies_external_engine_without_execute_grant() {
        // Spawning external analyzers is an Execute-class operation, so it needs
        // a trusted grant that opens `Execute`. The refusal is the *level* code:
        // no program was ever consulted, because the level gate comes first. An
        // empty authorization keeps the assertion independent of the machine.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::with_authorization(Authorization::empty());
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "include_external": true,
        });
        let error = server
            .handle_tool("diagnostics_run", &arguments)
            .await
            .expect_err("external analysis needs an execute grant");
        assert_eq!(error.code, "CF_POLICY_DENIED");
        assert_eq!(error.kind, ErrorKind::Denied);
        // Builtin-only diagnostics stay available at the Analyze level.
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "include_external": false,
        });
        server
            .handle_tool("diagnostics_run", &arguments)
            .await
            .expect("builtin diagnostics need no grant");
    }

    #[tokio::test]
    async fn change_preview_returns_hashed_edit_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "source": {
                "kind": "edits",
                "edits": [{ "path": "a.py", "replacement": "x = 42\n" }]
            }
        });
        let (data, _cap, _warnings, truncated, _ev) = server
            .handle_tool("change_preview", &arguments)
            .await
            .expect("preview");
        assert!(!truncated);
        assert!(
            data["preview_id"].as_str().is_some_and(|id| !id.is_empty()),
            "preview must yield a handle for change_apply"
        );
        assert_eq!(data["risk"], "review_required");
        assert_eq!(data["requires_approval"], true);
        let files = data["files"].as_array().expect("files");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "a.py");
        let before = files[0]["before_hash"].as_str().expect("before_hash");
        let after = files[0]["after_hash"].as_str().expect("after_hash");
        assert_ne!(before, after, "an edit must change the content hash");
        assert_eq!(files[0]["bytes"].as_u64(), Some("x = 42\n".len() as u64));
        assert!(data["patch"].as_str().unwrap().contains("42"));
    }

    #[tokio::test]
    async fn change_preview_rejects_unknown_source_kind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "source": { "kind": "shell", "command": "rm -rf /" },
        });
        let error = server
            .handle_tool("change_preview", &arguments)
            .await
            .expect_err("unknown source kind must be refused");
        assert_eq!(error.code, "CF_INVALID_INPUT");
    }

    #[tokio::test]
    async fn verification_plan_binds_deterministic_plan_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "full": true });
        let (data, _cap, _warnings, _truncated, _ev) = server
            .handle_tool("verification_plan", &arguments)
            .await
            .expect("plan");
        let checks = data["checks"].as_array().expect("checks");
        assert!(
            checks.iter().all(|check| check["available"].is_boolean()),
            "each check must carry an honest PATH-probe availability flag"
        );
        let hash = data["plan_hash"].as_str().expect("plan_hash");
        assert_eq!(hash.len(), 64, "plan_hash is a sha256 fingerprint");
        // The random plan_id differs between calls, but the hash depends only on
        // the checks, so it stays stable — that is what change_apply relies on.
        let (again, ..) = server
            .handle_tool("verification_plan", &arguments)
            .await
            .expect("plan again");
        assert_eq!(again["plan_hash"].as_str().unwrap(), hash);
        assert_ne!(
            again["plan_id"].as_str().unwrap(),
            data["plan_id"].as_str().unwrap()
        );
    }

    #[tokio::test]
    async fn evidence_export_inline_labels_integrity_unverified() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "format": "json",
        });
        let (data, _cap, warnings, _truncated, _ev) = server
            .handle_tool("evidence_export", &arguments)
            .await
            .expect("export");
        assert_eq!(data["bundle"]["schema_version"], 1);
        assert_eq!(
            data["integrity"], "unverified",
            "hashes are fingerprints, not signatures"
        );
        let artifacts = data["artifacts"].as_array().expect("artifacts");
        assert!(
            artifacts
                .iter()
                .any(|artifact| artifact["kind"] == "evidence.json")
        );
        let hashes = data["hashes"].as_array().expect("hashes");
        assert!(
            hashes
                .iter()
                .all(|entry| entry["sha256"].as_str().unwrap().len() == 64)
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == "CF_EVIDENCE_UNVERIFIED"),
            "the unverified-integrity warning must accompany exported evidence"
        );
    }

    #[tokio::test]
    async fn evidence_export_rejects_unknown_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "format": "docx",
        });
        let error = server
            .handle_tool("evidence_export", &arguments)
            .await
            .expect_err("unknown export format");
        assert_eq!(error.code, "CF_EVIDENCE_FORMAT");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn symbol_lookup_labels_heuristic_and_flags_ambiguity() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "def shared():\n    pass\n").expect("write a");
        std::fs::write(dir.path().join("b.py"), "def shared():\n    pass\n").expect("write b");
        let server = McpServer::new();
        let arguments = json!({
            "root": dir.path().to_str().unwrap(),
            "name": "shared",
            "exact": true,
        });
        let (data, _cap, warnings, _truncated, _ev) = server
            .handle_tool("symbol_lookup", &arguments)
            .await
            .expect("lookup");
        let symbols = data["symbols"].as_array().expect("symbols");
        assert!(
            symbols.len() >= 2,
            "definitions in both files should surface, got {symbols:?}"
        );
        assert!(
            symbols
                .iter()
                .all(|symbol| symbol["provenance"] == "heuristic"
                    && symbol["kind"] == "definition"),
            "symbol hits are heuristic definitions, never semantic proof"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == "CF_ANALYSIS_AMBIGUOUS"),
            "one name matching two files must be reported as ambiguous, not silently picked"
        );
    }

    #[test]
    fn verification_summary_never_counts_skipped_or_unavailable_as_passed() {
        use codeforge_protocol::VerificationCheck;
        let result = VerificationResult {
            syntax: VerificationCheck::passed("ok", 1),
            typecheck: VerificationCheck::failed("type error", 2),
            build: VerificationCheck::skipped("declined by operator"),
            tests: VerificationCheck::unavailable("no test runner on PATH"),
            ..VerificationResult::default()
        };
        let (items, summary) = verification_results(&result);
        // Only the single Passed slot is credited; skipped/unavailable never do.
        assert_eq!(summary["passed"], 1);
        assert_eq!(summary["skipped"], 1);
        assert_eq!(summary["unavailable"], 1);
        assert_eq!(summary["failed"], 1);
        assert_eq!(summary["not_run"], 4);
        let tests_item = items
            .iter()
            .find(|item| item["id"] == "tests")
            .expect("tests");
        assert_eq!(tests_item["status"], "unavailable");
        // An unavailable required slot keeps the apply gate shut.
        assert!(
            !result.accepted(),
            "unavailable tests must not satisfy a required slot"
        );
    }
}
