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
    DetailedVerificationResult, Diagnostic, FileEdit, Language, Severity, SourceRange, TextEdit,
    Transformation, VerificationStatus, diagnostics_to_sarif,
};
use codeforge_transform::{PreparedChange, TransactionManager};
use codeforge_verification::ScopedVerificationPlan;
use codeforge_workspace::{WorkspaceManager, hash_bytes};

use crate::envelope::{Capability, ErrorKind, EvidenceItem, ToolError, Warning};
use crate::ledger::TaskLedger;
mod operation;
use crate::policy::{Authorization, Grant, GrantSource, PermissionLevel, PolicyEngine};
use operation::Operation;

const MAX_PREVIEWS: usize = 64;
const PREVIEW_TTL: Duration = Duration::from_secs(300);
const MAX_PLAN_IDENTITIES: usize = 64;
const PLAN_IDENTITY_TTL: Duration = Duration::from_secs(1800);
/// Same file budget `SourceGraph::build` uses, so the two graph surfaces degrade
/// at the same size instead of one silently scanning less than the other.
const MAX_GRAPH_FILES: usize = 8192;

struct StoredPreview {
    operation: Option<uuid::Uuid>,
    root: PathBuf,
    preview: PreparedChange,
    created: Instant,
}

struct PlanIdentity {
    root: PathBuf,
    digest: String,
    public: String,
    touched: Instant,
}

pub struct McpServer {
    policy: PolicyEngine,
    previews: RwLock<HashMap<String, StoredPreview>>,
    plan_identities: RwLock<Vec<PlanIdentity>>,
    /// The server's own record of what it did per request. Evidence correlation
    /// reads this instead of trusting ids supplied by the caller.
    ledger: TaskLedger,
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
            plan_identities: RwLock::new(Vec::new()),
            ledger: TaskLedger::default(),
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
        self.handle_tool_with_context(name, arguments, None, None)
            .await
    }

    /// Dispatches one tool call carrying the transport's request id.
    ///
    /// Legacy host keys name session records. Explicit work items use a
    /// reserved namespace and reconstruct durable receipts from history.
    pub async fn handle_tool_with_context(
        &self,
        name: &str,
        arguments: &Value,
        cancellation: Option<codeforge_protocol::CancellationToken>,
        request_id: Option<&str>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        // Pure reads have no commit point. Observe cancellation before starting
        // and discard their results if it arrives during a synchronous scan.
        // Never turn an already committed write or audit entry into a cancellation.
        let read_token = match name {
            "project_inspect" | "project_map" | "code_search" | "symbol_lookup"
            | "dependency_trace" | "impact_analyze" | "diagnostics_run" => cancellation.clone(),
            _ => None,
        };
        let check_cancelled = || {
            if read_token
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
            {
                return Err(ToolError {
                    code: "CF_CANCELLED".to_owned(),
                    kind: ErrorKind::Cancelled,
                    message: "Read request was cancelled".to_owned(),
                    retryable: true,
                    details: None,
                });
            }
            Ok(())
        };
        check_cancelled()?;
        if request_id.is_some_and(|key| key.starts_with("operation:")) {
            return Err(ToolError::invalid_input(
                "CF_EVIDENCE_CORRELATION",
                "reserved work item key",
            ));
        }
        let selected = Operation::select(self, name, arguments, request_id)?;
        let op = selected.as_ref();
        let request_id = op.map(|o| o.key.as_str()).or(request_id);
        let result = match name {
            "project_inspect" => self.project_inspect(arguments).await,
            "project_map" => self.project_map(arguments).await,
            "code_search" => self.code_search(arguments).await,
            "symbol_lookup" => self.symbol_lookup(arguments).await,
            "dependency_trace" => self.dependency_trace(arguments).await,
            "impact_analyze" => self.impact_analyze(arguments).await,
            "diagnostics_run" => self.diagnostics_run(arguments, cancellation).await,
            "change_preview" => self.change_preview(arguments, request_id, op).await,
            "change_apply" => {
                self.change_apply(arguments, cancellation, request_id, op)
                    .await
            }
            "verification_plan" => self.verification_plan(arguments, request_id, op).await,
            "verification_run" => {
                self.verification_run(arguments, cancellation, request_id, op)
                    .await
            }
            "evidence_export" => self.evidence_export(arguments, request_id, op).await,
            "evidence_retention" => self.evidence_retention(arguments).await,
            _ => Err(ToolError::invalid_input(
                "CF_INVALID_TOOL",
                format!("unknown tool {name}"),
            )),
        };
        let mut redactor =
            codeforge_protocol::redaction::CredentialRedactor::from_arguments(arguments);
        match result {
            Ok((mut data, mut capability, mut warnings, mut truncated, mut evidence)) => {
                check_cancelled()?;
                if let Some(op) = op {
                    data["operation_id"] = json!(op.id);
                    data["operation_state"] = json!(if op.persistent
                        || matches!(name, "change_apply" | "verification_run")
                    {
                        "persistent"
                    } else {
                        "memory"
                    });
                    data["operation_request_id"] = json!(op.request);
                }
                if matches!(
                    name,
                    "symbol_lookup" | "dependency_trace" | "impact_analyze"
                ) && let Some(position) = arguments.get("semantic")
                {
                    let semantic = self
                        .semantic_query(
                            name,
                            arguments,
                            position,
                            read_token.clone().unwrap_or_default(),
                        )
                        .await?;
                    check_cancelled()?;
                    if semantic["level"] == "semantic" {
                        truncated |= semantic["resolution"]["omitted"] != 0;
                        capability.limits.push("Only data.semantic is language-server evidence. Its position is independent of graph traversal limits.".into());
                    } else {
                        warnings.push(Warning {
                            code: "CF_SEMANTIC_UNAVAILABLE".into(),
                            message: "No semantic result. Original analysis retained.".into(),
                        });
                    }
                    data["semantic"] = semantic;
                }
                // Exported artifact bytes are already projected before their hashes are computed.
                if name != "evidence_export" && name != "evidence_retention" {
                    redactor.value(&mut data);
                }
                if let Some(semantic) = data.get("semantic") {
                    evidence.push(EvidenceItem::hashed(
                        "semantic_query",
                        hash_bytes(semantic.to_string().as_bytes()),
                    ));
                }
                if matches!(name, "verification_plan" | "verification_run") {
                    let hash = hash_bytes(
                        &serde_json::to_vec(&data)
                            .map_err(|error| ToolError::internal(error.to_string()))?,
                    );
                    for item in &mut evidence {
                        if matches!(item.kind.as_str(), "plan" | "verification") {
                            item.hash = Some(hash.clone());
                        }
                    }
                }
                for warning in &mut warnings {
                    warning.message = redactor.text(&warning.message);
                }
                if redactor.metadata()["replacements"].as_u64().unwrap() > 0 {
                    warnings.push(Warning {
                        code: "CF_OUTPUT_REDACTION_SCOPE".to_owned(),
                        message: "credential output projection applied; structural paths, execution identities and raw transactions are unchanged; not all-secret detection".to_owned(),
                    });
                }
                Ok((data, capability, warnings, truncated, evidence))
            }
            Err(mut error) => {
                error.message = redactor.text(&error.message);
                if let Some(details) = &mut error.details {
                    redactor.value(details);
                }
                Err(error)
            }
        }
    }

    /// The correlation ledger, for hosts and tests that need to inspect what the
    /// server recorded for a request.
    pub fn ledger(&self) -> &TaskLedger {
        &self.ledger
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

    async fn semantic_query(
        &self,
        tool: &str,
        arguments: &Value,
        position: &Value,
        cancel: codeforge_protocol::CancellationToken,
    ) -> Result<Value, ToolError> {
        use codeforge_core::semantic::{LanguageServer, PositionQuery, SemanticProvider};
        use codeforge_verification::{VerificationError, VerificationFailure};
        let root = root_arg(arguments)?;
        self.policy.require(&root, PermissionLevel::Analyze, None)?;
        let mut query: PositionQuery = serde_json::from_value(position.clone()).map_err(|_| {
            ToolError::invalid_input(
                "CF_INVALID_INPUT",
                "expected semantic path, line and character",
            )
        })?;
        let path = relative_selector(query.path.to_str().unwrap_or_default())?;
        query.path = PathBuf::from(&path);
        let file =
            codeforge_protocol::path::WorkspacePath::bind(&root, &query.path).map_err(|_| {
                ToolError::denied(
                    "CF_PATH_ESCAPE",
                    "semantic source must resolve inside workspace",
                )
            })?;
        let bound = match tool {
            "dependency_trace" => {
                arguments["from"]["path"] == path
                    || arguments["from"]["module"]
                        .as_str()
                        .is_some_and(|m| path.starts_with(&format!("{m}/")))
            }
            "impact_analyze" => arguments["targets"]
                .as_array()
                .is_some_and(|items| items.iter().any(|t| t["path"] == path)),
            _ => {
                let languages = languages_arg(arguments)?;
                let language = query
                    .path
                    .extension()
                    .and_then(|s| s.to_str())
                    .and_then(Language::from_extension);
                let source = std::fs::File::open(file.absolute())
                    .and_then(|f| {
                        use std::io::Read;
                        let mut text = String::new();
                        f.take(1024 * 1024).read_to_string(&mut text)?;
                        Ok(text)
                    })
                    .map_err(|_| {
                        ToolError::invalid_input("CF_INVALID_INPUT", "unreadable semantic source")
                    })?;
                let name = string_arg(arguments, "name")?;
                (languages.is_empty() || language.is_some_and(|l| languages.contains(&l)))
                    && source.lines().nth(query.line as usize).is_some_and(|line| {
                        let mut previous = 0;
                        let mut units = 0;
                        let width = name.encode_utf16().count();
                        width > 0
                            && line.match_indices(&name).any(|(i, _)| {
                                units += line[previous..i].encode_utf16().count();
                                previous = i;
                                (units..units + width).contains(&(query.character as usize))
                            })
                    })
            }
        };
        if !bound {
            return Err(ToolError::invalid_input(
                "CF_ANALYSIS_INVALID_QUERY",
                "semantic position does not match selector",
            ));
        }
        let unavailable =
            |reason: &str| json!({"level":"unavailable","position":query,"reason":reason});
        let Some(server) = LanguageServer::configured(&query.path) else {
            return Ok(unavailable("unsupported language or missing host provider"));
        };
        match server
            .resolve(&root, &query, self.policy.authorization().clone(), cancel)
            .await
        {
            Ok(resolution) => {
                let mut dependencies = BTreeSet::new();
                // Do not invent edges from an ambiguous definition set.
                if let [definition] = resolution.definitions.as_slice() {
                    for location in &resolution.references {
                        if location.path != definition.path {
                            dependencies.insert((&location.path, &definition.path));
                        }
                    }
                }
                let mut edges: Vec<_> = dependencies.iter().map(|(from,to)| {
                    json!({"from":from,"to":to,"kind":"symbol_reference","provenance":"semantic"})
                }).collect();
                // A resolved use can point through a re-export even when the
                // provider lists only the alias declaration as a reference.
                if let [definition] = resolution.definitions.as_slice()
                    && path != definition.path
                    && !dependencies.contains(&(&path, &definition.path))
                {
                    edges.push(json!({"from":path,"to":definition.path,"kind":"definition","provenance":"semantic"}));
                }
                Ok(
                    json!({"level":"semantic","position":query,"resolution":resolution,"edges":edges,
                    "coverage":"One position, workspace definitions and references only. Aliases follow the server. Rust excludes sysroot, build scripts and procedural macros. References indicate potential impact, not a complete call graph."}),
                )
            }
            Err(error) => match error.failure() {
                Some(VerificationFailure::Denied { code, message }) => {
                    Err(ToolError::denied(code, message))
                }
                Some(VerificationFailure::Cancelled { .. }) => Err(ToolError::new(
                    "CF_CANCELLED",
                    ErrorKind::Cancelled,
                    "semantic analysis cancelled",
                )),
                None => Ok(unavailable(match error {
                    VerificationError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                        "provider timeout"
                    }
                    VerificationError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        "no workspace definition"
                    }
                    _ => "provider failed or source changed",
                })),
            },
        }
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
            changed.push(PathBuf::from(relative_selector(path)?));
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
        token: Option<codeforge_protocol::CancellationToken>,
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
            .review_with_cancellation(
                ReviewOptions {
                    languages,
                    changed_only: false,
                    include_external,
                },
                token.unwrap_or_default(),
            )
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
        let partial = truncated
            || report
                .coverage
                .external_runs
                .iter()
                .any(|r| r.status != VerificationStatus::Passed);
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
            "coverage": report.coverage,
            "partial":partial,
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
            partial,
            vec![EvidenceItem::hashed("diagnostics", evidence_hash)],
        ))
    }

    async fn change_preview(
        &self,
        arguments: &Value,
        request_id: Option<&str>,
        op: Option<&Operation>,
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
        let preview_id = preview.patch.id.clone();
        if let Some(request_id) = request_id {
            self.ledger.record_preview(request_id, &root, &preview_id);
        }
        self.store_preview(preview_id.clone(), root, preview.clone(), op.map(|o| o.id));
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
        if fix_index >= diagnostic.fixes.len() {
            return Err(ToolError::invalid_input(
                "CF_CHANGE_NOT_APPLICABLE",
                "fix_index does not identify a fix",
            ));
        }
        let index = fix_index;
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
        request_id: Option<&str>,
        op: Option<&Operation>,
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
        if let Some(op) = op
            && let Some(tx) = op
                .transactions(&root)?
                .into_iter()
                .find(|t| t.preview_id == preview_id)
        {
            if tx.status != "committed" {
                return Err(ToolError::new(
                    "CF_CHANGE_STALE_PREVIEW",
                    ErrorKind::Conflict,
                    "transaction is not committed",
                )
                .with_details(json!({"transaction_id":tx.transaction_id,"status":tx.status})));
            }
            return Ok((
                json!({"transaction_id":tx.transaction_id,"applied":tx.changes,"replayed":true,
                "evidence_id":tx.evidence_id,"status":tx.status}),
                Capability::new(
                    "transaction",
                    ["Prior commit receipt only. No changes reapplied."],
                ),
                vec![],
                false,
                vec![EvidenceItem::new("transaction")],
            ));
        }
        let stored = self
            .previews
            .read()
            .map(|map| {
                map.get(&preview_id)
                    .filter(|stored| {
                        stored.created.elapsed() < PREVIEW_TTL
                            && stored.operation == op.map(|o| o.id)
                    })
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
        let record = engine
            .apply_preview_with_operation(
                &stored,
                "MCP change_apply",
                false,
                cancellation,
                op.map(|o| (o.id, o.request)),
            )
            .map_err(core_error)?;
        let applied = record
            .files
            .iter()
            .map(|file| json!({ "path": file.path, "before_hash": file.before_hash, "after_hash": file.after_hash }))
            .collect::<Vec<_>>();
        let mut data = json!({ "transaction_id": record.id, "applied": applied });
        if let Some(op) = op {
            data["status"] = json!("committed");
            data["replayed"] = json!(false);
            match op
                .transactions(&root)
                .ok()
                .and_then(|all| all.into_iter().find(|t| t.transaction_id == record.id))
            {
                Some(tx) => data["evidence_id"] = json!(tx.evidence_id),
                None => data["evidence_pending"] = json!(true),
            }
        }
        if let Some(request_id) = request_id {
            self.ledger.record_apply(
                request_id,
                &root,
                Some(&preview_id),
                &record.id,
                record.files.len(),
            );
        }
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

    fn plan_identity(&self, root: &Path, checks: &[Value]) -> Result<String, ToolError> {
        let digest = hash_bytes(
            &serde_json::to_vec(checks).map_err(|error| ToolError::internal(error.to_string()))?,
        );
        let mut identities = self
            .plan_identities
            .write()
            .map_err(|_| ToolError::internal("plan identity lock poisoned"))?;
        let now = Instant::now();
        identities.retain(|entry| now.duration_since(entry.touched) < PLAN_IDENTITY_TTL);
        if let Some(entry) = identities
            .iter_mut()
            .find(|entry| entry.root == root && entry.digest == digest)
        {
            entry.touched = now;
            return Ok(entry.public.clone());
        }
        if identities.len() >= MAX_PLAN_IDENTITIES {
            let oldest = identities
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(index, _)| index)
                .unwrap();
            identities.remove(oldest);
        }
        // A public raw digest would allow offline guessing of credential arguments.
        let public = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        identities.push(PlanIdentity {
            root: root.to_path_buf(),
            digest,
            public: public.clone(),
            touched: now,
        });
        Ok(public)
    }

    fn scoped_plan(
        &self,
        root: &Path,
        checks: &[Value],
        op: Option<&Operation>,
        full: bool,
    ) -> Result<String, ToolError> {
        match op {
            Some(op) => self.plan_identity(
                root,
                &[json!({"operation_id":op.id,"checks":checks,"full":full})],
            ),
            None => self.plan_identity(root, checks),
        }
    }

    async fn verification_plan(
        &self,
        arguments: &Value,
        request_id: Option<&str>,
        op: Option<&Operation>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        self.policy
            .require(&root_arg(arguments)?, PermissionLevel::Read, None)?;
        let root = root_arg(arguments)?;
        let full = bool_arg(arguments, "full").unwrap_or(true);
        let engine = self.engine(&root)?;
        let plan = engine.build_verification_plan(full);
        let checks = plan_checks(&plan);
        let plan_id = uuid::Uuid::new_v4().to_string();
        let hash = self.scoped_plan(&root, &checks, op, full)?;
        let data = json!({ "plan_id": plan_id, "plan_hash": hash, "checks": checks,
            "slots": plan_slots(&checks) });
        if let Some(request_id) = request_id {
            self.ledger
                .record_plan(request_id, &root, &hash, checks.len());
        }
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
            vec![EvidenceItem::new("plan")],
        ))
    }

    async fn verification_run(
        &self,
        arguments: &Value,
        cancellation: Option<codeforge_protocol::CancellationToken>,
        request_id: Option<&str>,
        op: Option<&Operation>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        self.policy.require(&root, PermissionLevel::Execute, None)?;
        let full = bool_arg(arguments, "full").unwrap_or(true);
        let engine = self.engine(&root)?;
        let plan = engine.build_verification_plan(full);
        let checks = plan_checks(&plan);
        let plan_hash = self.scoped_plan(&root, &checks, op, full)?;
        if let Some(expected) = arguments.get("plan_hash").and_then(Value::as_str)
            && expected != plan_hash
        {
            return Err(ToolError::new(
                "CF_VERIFY_PLAN_MISMATCH",
                ErrorKind::Conflict,
                "verification plan changed since it was produced; re-run verification_plan",
            ));
        }
        let workspace = if op.is_some() {
            self.policy.require(&root, PermissionLevel::Write, None)?;
            if arguments["plan_hash"] != plan_hash
                || !request_id.is_some_and(|key| self.ledger.issued_plan(key, &plan_hash))
            {
                return Err(ToolError::new(
                    "CF_VERIFY_PLAN_MISMATCH",
                    ErrorKind::Conflict,
                    "obtain a plan for this operation in this session",
                ));
            }
            for check in &checks {
                if let Some(program) = check["command"]["program"].as_str() {
                    self.policy
                        .require(&root, PermissionLevel::Execute, Some(program))?;
                }
            }
            Some(WorkspaceManager::open(&root).map_err(workspace_error)?)
        } else {
            None
        };
        let _guard = workspace
            .as_ref()
            .map(|ws| ws.lock_artifacts())
            .transpose()
            .map_err(workspace_error)?;
        let start = op.map(|op| op.prepare_run(&root, &plan_hash)).transpose()?;
        let token = cancellation.unwrap_or_default();
        let (result, captures) = if let Some(start) = &start {
            operation::execute_copy(
                &root,
                &engine,
                plan,
                token,
                self.policy.authorization(),
                start,
            )
            .await.map_err(|err|err.with_details(json!({"operation_id":op.map(|o|o.id),"execution_id":start.id,"receipt":"unconfirmed"})))?
        } else {
            (
                engine
                    .verify_with_cancellation(full, token)
                    .await
                    .map_err(core_error)?,
                Vec::new(),
            )
        };
        let (results, summary) = verification_results(&result);
        if let Some(request_id) = request_id {
            self.ledger
                .record_verification(request_id, &root, &plan_hash, result.clone());
        }
        let truncated = results.iter().any(|row| row["truncated"] == true);
        let mut data = json!({ "plan_hash": plan_hash, "results": results, "summary": summary });
        if let (Some(op), Some(start)) = (op, start) {
            let execution_id = start.id;
            let mut cancelled = 0;
            if let Some(rows) = data["results"].as_array_mut() {
                for (row, capture) in rows.iter_mut().zip(captures) {
                    row["capture"] = capture;
                    if row["reason"] == "cancelled" {
                        row["status"] = json!("cancelled");
                        cancelled += 1;
                    }
                }
            }
            if cancelled > 0 {
                data["summary"]["failed"] =
                    json!(data["summary"]["failed"].as_i64().unwrap_or(0) - cancelled);
                data["summary"]["cancelled"] = json!(cancelled);
            }
            op.finish_run(&root,start,&result,&mut data).map_err(|err|err.with_details(json!({"operation_id":op.id,"execution_id":execution_id,"executed":true,"receipt":"unconfirmed"})))?;
        }
        Ok((
            data,
            Capability::new(
                "execute",
                [
                    "隔离级别为 process_group",
                    "skipped/unavailable 不计为通过",
                    "显式工作项收据记录实际输出摘要，超限捕获仅覆盖前缀",
                ],
            ),
            Vec::new(),
            truncated,
            vec![EvidenceItem::new("verification")],
        ))
    }

    async fn evidence_export(
        &self,
        arguments: &Value,
        request_id: Option<&str>,
        op: Option<&Operation>,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        let expires_at = crate::evidence::expiry(arguments)?;
        let share = match arguments.get("mode") {
            None => false,
            Some(value) if value.as_str() == Some("share") => true,
            Some(_) => {
                return Err(ToolError::invalid_input(
                    "CF_EVIDENCE_MODE",
                    "unknown export mode",
                ));
            }
        };
        if share
            && (arguments
                .get("format")
                .is_some_and(|value| value.as_str() != Some("json"))
                || arguments.get("destination").is_some_and(|value| {
                    value != &json!({}) && value != &json!({ "kind": "inline" })
                }))
        {
            return Err(ToolError::invalid_input(
                "CF_EVIDENCE_SHARE_OPTIONS",
                "share mode supports only inline JSON",
            ));
        }
        let destination = arguments
            .get("destination")
            .cloned()
            .unwrap_or(json!({ "kind": "inline" }));
        let kind = destination
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("inline");
        let max_retained_bytes = arguments
            .get("max_retained_bytes")
            .map(|value| {
                value.as_u64().filter(|_| kind == "path").ok_or_else(|| {
                    ToolError::invalid_input(
                        "CF_EVIDENCE_QUOTA_OPTIONS",
                        "max_retained_bytes requires path export and a nonnegative integer",
                    )
                })
            })
            .transpose()?;
        if kind == "path" {
            self.policy.require(&root, PermissionLevel::Write, None)?;
        } else {
            self.policy.require(&root, PermissionLevel::Read, None)?;
        }
        let (mut correlation, verification) = self
            .ledger
            .export_snapshot(request_id, &root)
            .ok_or_else(|| {
                ToolError::new(
                    "CF_EVIDENCE_CORRELATION",
                    ErrorKind::Conflict,
                    "the recorded request spans a different workspace than this export",
                )
            })?;
        if let Some(op) = op {
            op.reconcile(&root, &mut correlation)?;
        }
        self.require_correlation_is_backed(arguments, request_id, &correlation)?;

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
        let categories = if op.is_some() {
            if correlation["verification"].is_null() {
                DetailedVerificationResult::default().categories()
            } else {
                serde_json::from_value(correlation["verification"]["categories"].clone())
                    .map_err(|_| ToolError::internal("invalid verification categories"))?
            }
        } else {
            verification
                .map(|v| v.categories())
                .unwrap_or_else(|| DetailedVerificationResult::default().categories())
        };

        if share {
            let [hint, info, warning, error] =
                diagnostics.iter().fold([0; 4], |mut counts, item| {
                    let index = match item.severity {
                        Severity::Hint => 0,
                        Severity::Info => 1,
                        Severity::Warning => 2,
                        Severity::Error => 3,
                    };
                    counts[index] += 1;
                    counts
                });
            let categories = categories
                .into_iter()
                .map(|entry| {
                    json!({
                        "category": entry.category,
                        "slot": entry.slot,
                        "status": entry.status,
                    })
                })
                .collect::<Vec<_>>();
            let missing = correlation["missing"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["stage"].as_str())
                .collect::<Vec<_>>();
            let mut summary = json!({
                "schema_version": 1,
                "diagnostics_by_severity": { "hint": hint, "info": info, "warning": warning, "error": error },
                "categories": categories,
                "stages": { "resolved": correlation["resolved"], "missing": missing },
                "privacy": "allow-listed fields plus bounded credential redaction; not all-secret detection",
            });
            let mut redactor =
                codeforge_protocol::redaction::CredentialRedactor::from_arguments(arguments);
            redactor.value(&mut summary);
            summary["redaction"] = redactor.metadata();
            return Ok((
                json!({"share_summary": summary}),
                Capability::new("evidence", ["Summary only; no artifact integrity or trust claim"]),
                vec![Warning {
                    code: "CF_EVIDENCE_SHARE_SCOPE".to_owned(),
                    message: "Share only share_summary, not the MCP transcript; even counts and statuses can be sensitive".to_owned(),
                }],
                false,
                Vec::new(),
            ));
        }

        let mut redactor =
            codeforge_protocol::redaction::CredentialRedactor::from_arguments(arguments);
        let recorded = op.map(|_| correlation.clone());
        redactor.value(&mut correlation);
        let missing = codeforge_protocol::EvidenceCategory::ALL
            .into_iter()
            .filter(|category| {
                *category != codeforge_protocol::EvidenceCategory::Unverified
                    && !categories
                        .iter()
                        .any(|e| e.category == *category && e.status == VerificationStatus::Passed)
            })
            .map(|category| format!("{category:?}"))
            .collect::<Vec<_>>();
        let mut categories = json!(categories);
        redactor.value(&mut categories);
        let artifacts =
            render_artifacts(&format, &root, &diagnostics, &mut redactor).ok_or_else(|| {
                ToolError::invalid_input("CF_EVIDENCE_FORMAT", "unknown export format")
            })?;

        let environment = json!({
            "os": std::env::consts::OS,
            "family": std::env::consts::FAMILY,
            "arch": std::env::consts::ARCH,
            "process_id": std::process::id(),
            "protocol_version": crate::PROTOCOL_VERSION,
            "codeforge_version": env!("CARGO_PKG_VERSION"),
        });
        // `trusted` is never claimed: this build has no trusted external content
        // source, so every byte here is either derived from the analyzed workspace
        // or synthesized by the server.
        let provenance = json!({
            "category": "repository",
            "produced_by": "evidence_export",
            "codeforge_version": env!("CARGO_PKG_VERSION"),
            "workspace_root": root,
            "authorization_grant_sources": self
                .policy
                .authorization()
                .grants()
                .iter()
                .map(|grant| grant.source().label())
                .collect::<Vec<_>>(),
            "trusted_content_source": false,
        });
        let redaction = redactor.metadata();
        let mut warnings = vec![
            Warning {
                code: "CF_EVIDENCE_UNVERIFIED".to_owned(),
                message: "hashes are fingerprints, not signatures; the bundle is not signed"
                    .to_owned(),
            },
            Warning {
                code: "CF_EVIDENCE_REDACTION_SCOPE".to_owned(),
                message: "bounded credential redaction is applied; structural paths and unidentified secrets may remain; hashes are of the new output, not the raw source".to_owned(),
            },
        ];

        if kind == "path" {
            let workspace = WorkspaceManager::open(&root).map_err(workspace_error)?;
            let writer = workspace.lock_artifacts().map_err(|error| {
                workspace_error(error).with_details(json!({
                    "written": [],
                    "pending": artifacts.iter().map(|(name, _)| name).collect::<Vec<_>>(),
                }))
            })?;
            if let (Some(op), Some(original)) = (op, recorded) {
                let mut recheck = original.clone();
                op.reconcile(&root, &mut recheck)?;
                if original != recheck {
                    return Err(ToolError::new(
                        "CF_EVIDENCE_CORRELATION",
                        ErrorKind::Conflict,
                        "operation changed before export",
                    ));
                }
            }
            let evidence_dir = workspace.root().join(".codeforge").join("evidence");
            match std::fs::symlink_metadata(&evidence_dir) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                    workspace.bind(&evidence_dir).map_err(workspace_error)?;
                }
                Ok(_) => {
                    return Err(ToolError::invalid_input(
                        "CF_EVIDENCE_DIRECTORY",
                        "the evidence path must be a regular workspace directory",
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(workspace_error(error.into())),
            }
            crate::evidence::directory(&workspace)?;
            // Inspect only the chain before recovering. A full retention snapshot
            // must reject the incomplete lease until its manifest is restored.
            let mut head = manifest_head(&evidence_dir, true)?;
            let predecessor = head
                .as_ref()
                .and_then(|(_, _, v, _)| v["bundle_hash"].as_str());
            if crate::evidence::recover_publication(
                &workspace,
                &writer,
                predecessor,
                head.as_ref().map(|(_, _, _, digest)| digest.as_str()),
                head.as_ref().map(|(t, _, _, _)| *t),
                max_retained_bytes.is_some(),
            )? {
                head = manifest_head(&evidence_dir, true)?;
                warnings.push(Warning {
                    code: "CF_EVIDENCE_PUBLICATION_RECOVERED".to_owned(),
                    message: "Completed a previously interrupted retained publication".to_owned(),
                });
            }
            let HistoryRecheck {
                prev_hash,
                mismatches,
                previous_timestamp,
            } = recheck_head(&evidence_dir, head.as_ref())?;
            let content_integrity = if mismatches.iter().any(|entry| entry["status"] != "cleaned") {
                "corrupted"
            } else if previous_timestamp.is_none() || !mismatches.is_empty() {
                "unverified"
            } else {
                "verified"
            };
            if content_integrity == "corrupted" {
                warnings.push(Warning {
                    code: "CF_EVIDENCE_CORRUPTED".to_owned(),
                    message: format!(
                        "artifacts recorded by an earlier manifest no longer match: {}",
                        serde_json::to_string(&mismatches).unwrap_or_default()
                    ),
                });
            }

            crate::evidence::directory(&workspace)?;
            let relative_dir = Path::new(".codeforge/evidence");
            let mut index = Vec::with_capacity(artifacts.len());
            let mut planned = Vec::with_capacity(artifacts.len());
            for (name, content) in &artifacts {
                let hash = hash_bytes(content.as_bytes());
                let file_name = content_addressed_name(name, &hash);
                let relative = relative_dir.join(&file_name);
                index.push(json!({
                    "name": file_name,
                    "relative_path": portable_relative(&relative),
                    "logical_name": name,
                    "sha256": hash,
                    "bytes": content.len(),
                }));
                planned.push((relative, content.as_bytes()));
            }
            let bundle_hash = bundle_hash(&index);
            let generated_at = next_manifest_timestamp(manifest_timestamp(), previous_timestamp)?;
            let observed = crate::evidence::now()?;
            let manifest = json!({
                "schema_version": 2,
                "generated_at": generated_at,
                "prev_manifest_sha256": head.as_ref().map(|(_,_,_,digest)| digest),
                "retention_binding": expires_at.map(|expiry| json!({"observed_at": observed,"expires_at": expiry})),
                "codeforge_version": env!("CARGO_PKG_VERSION"),
                "repository": root,
                "format": format,
                "diagnostics_count": diagnostics.len(),
                "artifacts": index,
                "bundle_hash": bundle_hash,
                "prev_hash": prev_hash,
                "correlation": correlation,
                "categories": categories,
                "missing":missing,
                "content_integrity": content_integrity,
                "integrity_mismatches": mismatches,
                "provenance": provenance,
                "signature": "absent",
                "redaction": redaction,
                "environment": environment,
            });
            let manifest_bytes = serde_json::to_string_pretty(&manifest)
                .map_err(|error| ToolError::internal(error.to_string()))?;
            let manifest_relative = relative_dir.join(format!(
                "manifest-{}.json",
                &hash_bytes(manifest_bytes.as_bytes())[..12]
            ));
            let lease = expires_at
                .map(|expires_at| {
                    crate::evidence::lease(
                        &workspace,
                        &manifest_relative,
                        manifest_bytes.as_bytes(),
                        observed,
                        expires_at,
                    )
                    .and_then(|lease| crate::evidence::lease_bytes(&lease))
                })
                .transpose()?;
            let stage = format!("publish-{}.pending", hash_bytes(manifest_bytes.as_bytes()));
            let stage_relative = relative_dir.join(&stage);
            if let Some(limit) = max_retained_bytes {
                check_evidence_quota(
                    &evidence_dir,
                    limit,
                    planned
                        .iter()
                        .map(|(relative, bytes)| (relative.as_path(), *bytes))
                        .chain(std::iter::once((
                            manifest_relative.as_path(),
                            manifest_bytes.as_bytes(),
                        )))
                        .chain(
                            lease
                                .iter()
                                .map(|_| (stage_relative.as_path(), manifest_bytes.as_bytes())),
                        )
                        .chain(
                            lease
                                .iter()
                                .map(|(path, bytes)| (path.as_path(), bytes.as_slice())),
                        ),
                )?;
            }
            let managed = lease.is_some() || crate::evidence::has_lifecycle(&evidence_dir)?;
            if managed {
                crate::evidence::prepare_publication(&workspace, &planned)?;
                crate::evidence::check_publication(
                    &evidence_dir,
                    &manifest_relative,
                    manifest_bytes.as_bytes(),
                )?;
                if let Some((path, bytes)) = &lease {
                    crate::evidence::check_publication(&evidence_dir, path, bytes)?;
                }
            }
            crate::evidence::publication_barrier()?;
            let mut paths = Vec::new();
            let mut hashes = Vec::new();
            let mut duplicate = true;
            for (position, (relative, bytes)) in planned.into_iter().enumerate() {
                // Legacy uncapped exports repair a damaged artifact named by
                // their predecessor. Preserve the exact displaced bytes first.
                // Never repair a new collision, a leased or a quota-bound item.
                let repair = mismatches.iter().find(|m| {
                    !managed
                        && max_retained_bytes.is_none()
                        && m["status"] == "hash_mismatch"
                        && m["artifact"] == index[position]["name"]
                        && m["expected"] == index[position]["sha256"]
                });
                let publication = if let Some(m) = repair {
                    let original = crate::evidence::read(
                        &evidence_dir,
                        m["artifact"].as_str().unwrap_or_default(),
                    )?
                    .filter(|v| m["found"] == hash_bytes(v))
                    .ok_or_else(|| {
                        ToolError::new(
                            "CF_EVIDENCE_PUBLICATION_CONFLICT",
                            ErrorKind::Conflict,
                            "damaged artifact changed during repair",
                        )
                    })?;
                    let backup =
                        relative_dir.join(format!("quarantine-{}.bin", hash_bytes(&original)));
                    writer
                        .publish_immutable(&backup, &original)
                        .map_err(workspace_error)?;
                    writer.write_if_unchanged(&relative, Some(&original), bytes)
                } else {
                    writer.publish_immutable(&relative, bytes)
                };
                let written = publication.map_err(|error| {
                    workspace_error(error).with_details(json!({
                        "written": index[..position],
                        "pending": artifacts[position..].iter().map(|(name, _)| name).collect::<Vec<_>>(),
                    }))
                })?;
                duplicate &= !written.written;
                paths.push(written.path.absolute().to_path_buf());
                hashes.push(json!({
                    "artifact": index[position]["logical_name"],
                    "sha256": written.hash,
                    "written_as": portable_relative(&written.relative_path),
                }));
            }
            if let Some((relative, bytes)) = &lease {
                crate::evidence::publish(
                    &writer,
                    &evidence_dir,
                    &stage_relative,
                    manifest_bytes.as_bytes(),
                )?;
                crate::evidence::publish(&writer, &evidence_dir, relative, bytes)?;
                crate::evidence::after_lease()?;
            }
            let manifest_written =
                match writer.publish_immutable(&manifest_relative, manifest_bytes.as_bytes()) {
                    Ok(written) => written,
                    Err(error) => {
                        return Err(workspace_error(error).with_details(json!({
                            "written": index,
                            "pending": ["manifest"],
                        })));
                    }
                };

            if lease.is_some() {
                crate::evidence::discard_stage(&evidence_dir, &stage, manifest_bytes.as_bytes())?;
            }
            return Ok((
                json!({
                    // Legacy shape, unchanged in meaning: absolute paths written and
                    // a fingerprint per logical artifact. `integrity` below is the
                    // old single grade and is not the conclusion.
                    "path": paths,
                    "hashes": hashes,
                    "integrity": "unverified",
                    "redaction": redaction,
                    "manifest": {
                        "path": manifest_written.path.absolute(),
                        "relative_path": portable_relative(&manifest_written.relative_path),
                        "sha256": manifest_written.hash,
                        "schema_version": 2,
                        "bundle_hash": bundle_hash,
                        "prev_hash": prev_hash,
                        "duplicate": !manifest_written.written,
                    },
                    "artifacts": index,
                    "correlation": correlation,
                    "categories": categories,
                "missing":missing,
                    "content_integrity": content_integrity,
                    "integrity_mismatches": mismatches,
                    "provenance": provenance,
                    "signature": "absent",
                    "environment": environment,
                    "duplicate": duplicate,
                    "generated_at": generated_at,
                    "diagnostics_count": diagnostics.len(),
                    "retention": lease.as_ref().map(|(path, _)| json!({"relative_path": portable_relative(path), "expires_at": expires_at})),
                }),
                Capability::new(
                    "evidence",
                    [
                        "结论口径是 categories 与 content_integrity/provenance/signature 三分",
                        "integrity 为兼容字段，只表示未签名",
                        "工件按内容寻址命名，重复导出幂等且不覆盖既有证据",
                        "写出经工作区受控接口，与 apply/undo 共用排他锁",
                    ],
                ),
                warnings,
                false,
                vec![EvidenceItem::hashed("evidence_export", bundle_hash)],
            ));
        }

        let hashes = artifacts
            .iter()
            .map(|(name, content)| {
                json!({ "artifact": name, "sha256": hash_bytes(content.as_bytes()) })
            })
            .collect::<Vec<_>>();
        let inline = artifacts
            .into_iter()
            .map(|(name, content)| json!({ "kind": name, "content": content }))
            .collect::<Vec<_>>();
        Ok((
            json!({
                "bundle": json!({
                    "schema_version": 2,
                    "generated_at": unix_seconds(),
                    "repository": root,
                    "diagnostics_count": diagnostics.len(),
                }),
                "artifacts": inline,
                "hashes": hashes,
                "integrity": "unverified",
                "redaction": redaction,
                "correlation": correlation,
                "categories": categories,
                "missing":missing,
                "content_integrity": "unverified",
                "provenance": provenance,
                "signature": "absent",
                "environment": environment,
            }),
            Capability::new(
                "evidence",
                [
                    "结论口径是 categories 与 content_integrity/provenance/signature 三分",
                    "integrity 为兼容字段，只表示未签名",
                    "内联导出不落盘，content_integrity 恒为 unverified",
                ],
            ),
            warnings,
            false,
            vec![EvidenceItem::new("evidence_export")],
        ))
    }

    async fn evidence_retention(
        &self,
        arguments: &Value,
    ) -> Result<(Value, Capability, Vec<Warning>, bool, Vec<EvidenceItem>), ToolError> {
        let root = root_arg(arguments)?;
        let action = string_arg(arguments, "action")?;
        let cleanup = match action.as_str() {
            "status" => false,
            "cleanup"
                if arguments.get("authorize_cleanup").and_then(Value::as_bool) == Some(true) =>
            {
                true
            }
            "cleanup" => {
                return Err(ToolError::denied(
                    "CF_EVIDENCE_CLEANUP_AUTHORIZATION",
                    "cleanup requires authorize_cleanup=true for this call; retention records are not grants",
                ));
            }
            _ => {
                return Err(ToolError::invalid_input(
                    "CF_EVIDENCE_RETENTION_OPTIONS",
                    "action must be status or cleanup",
                ));
            }
        };
        self.policy.require(
            &root,
            if cleanup {
                PermissionLevel::Write
            } else {
                PermissionLevel::Read
            },
            None,
        )?;
        let workspace = WorkspaceManager::open(&root).map_err(workspace_error)?;
        let data = if cleanup {
            let writer = workspace.lock_artifacts().map_err(workspace_error)?;
            crate::evidence::cleanup(&workspace, &writer)?
        } else {
            crate::evidence::inspect(&workspace)?
        };
        Ok((
            data,
            Capability::new(
                "evidence",
                [
                    "Retention records do not grant deletion authority",
                    "Status reads are not an isolated snapshot; cleanup shares the workspace publication lock",
                    "Unleased manifests pin artifacts indefinitely; audit manifests and disposal records are never deleted",
                ],
            ),
            Vec::new(),
            false,
            Vec::new(),
        ))
    }

    /// Rejects a self-reported correlation the ledger cannot back.
    ///
    /// The claimed ids are checked against what this server actually produced for
    /// the same request, so a fabricated chain fails closed rather than being
    /// recorded in an export that later looks authoritative.
    fn require_correlation_is_backed(
        &self,
        arguments: &Value,
        request_id: Option<&str>,
        correlation: &Value,
    ) -> Result<(), ToolError> {
        let Some(claimed) = arguments
            .get("correlation")
            .filter(|value| !value.is_null())
        else {
            return Ok(());
        };
        let claimed = claimed.as_object().ok_or_else(|| {
            ToolError::invalid_input("CF_EVIDENCE_CORRELATION", "correlation must be an object")
        })?;
        let Some(id) = request_id else {
            return Err(ToolError::new(
                "CF_EVIDENCE_CORRELATION",
                ErrorKind::Conflict,
                "a correlation was claimed but the transport supplied no request id to check it against",
            ));
        };
        let unbacked = |what: String| {
            ToolError::new(
                "CF_EVIDENCE_CORRELATION",
                ErrorKind::Conflict,
                format!(
                    "{what} was claimed but this server recorded no such work for request {id}"
                ),
            )
        };
        for (key, value) in claimed {
            if !matches!(key.as_str(), "preview_id" | "transaction_id" | "plan_hash")
                || !value.is_string()
            {
                return Err(unbacked(format!("invalid claim {key}")));
            }
        }
        if correlation["scope"] == "operation"
            && (claimed.contains_key("transaction_id")
                || claimed.contains_key("preview_id") && claimed.contains_key("plan_hash"))
        {
            let matched = correlation["transactions"]
                .as_array()
                .is_some_and(|entries| {
                    entries.iter().any(|t| {
                        claimed
                            .get("preview_id")
                            .is_none_or(|id| *id == t["preview_id"])
                            && claimed
                                .get("transaction_id")
                                .is_none_or(|id| *id == t["transaction_id"])
                            && (!claimed.contains_key("plan_hash")
                                || (t["status"] == "committed"
                                    && correlation["verification"]["source_state"]["covered_transactions"]
                                        .as_array().is_some_and(|ids|ids.contains(&t["transaction_id"]))))
                    })
                });
            if !matched {
                return Err(unbacked("transaction association".to_owned()));
            }
        }
        if let Some(transaction_id) = claimed.get("transaction_id").and_then(Value::as_str)
            && !correlation["transactions"]
                .as_array()
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry["transaction_id"].as_str() == Some(transaction_id))
                })
        {
            return Err(unbacked(format!("transaction {transaction_id}")));
        }
        if let Some(preview_id) = claimed.get("preview_id").and_then(Value::as_str)
            && !correlation["previews"].as_array().is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.as_str() == Some(preview_id))
            })
        {
            return Err(unbacked(format!("preview {preview_id}")));
        }
        if let Some(plan_hash) = claimed.get("plan_hash").and_then(Value::as_str)
            && correlation["verification"]["plan_hash"].as_str() != Some(plan_hash)
        {
            return Err(unbacked(format!("verification plan {plan_hash}")));
        }
        Ok(())
    }

    fn store_preview(
        &self,
        id: String,
        root: PathBuf,
        preview: PreparedChange,
        operation: Option<uuid::Uuid>,
    ) {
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
                    operation,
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

fn plan_checks(plan: &ScopedVerificationPlan) -> Vec<Value> {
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
                    "timeout_ms": spec.timeout.as_millis(),
                    "max_output_bytes":spec.max_output_bytes,
                    "required": required,
                    "available": find_executable(&spec.program).is_some(),
                })
            })
        })
        .collect()
}

// Preserve the existing configured-command list. This projection also
// accounts for excluded categories, in exactly the order of the results.
fn plan_slots(checks: &[Value]) -> Vec<Value> {
    [
        "syntax",
        "typecheck",
        "build",
        "tests",
        "fuzz",
        "differential",
        "equivalence",
        "benchmark",
    ]
    .into_iter()
    .map(|id| {
        let check = checks.iter().find(|v| v["id"] == id);
        let rationale = match check {
            None if id == "syntax" => "built-in parser for supported workspace files",
            None => "no verifier selected for this scope",
            Some(c) if c["available"] == false => "configured executable not found during planning",
            Some(_) => "verifier selected for this scope, execution still requires authorization",
        };
        json!({"id":id,"selected":check.is_some() || id=="syntax","rationale":rationale})
    })
    .collect()
}

fn verification_results(result: &DetailedVerificationResult) -> (Vec<Value>, Value) {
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
                "truncated": matches!(check.reason.as_deref(), Some("timeout" | "output_truncated")),
                "rationale": match check.status {
                    VerificationStatus::NotRun => Some("not run in this verification scope"),
                    VerificationStatus::Skipped => Some(check.message.as_deref().unwrap_or("no verifier selected")),
                    VerificationStatus::Unavailable => Some(check.reason.as_deref().unwrap_or("verifier unavailable")),
                    _ => None,
                },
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

/// Names an artifact after the content it carries.
///
/// Content addressing is what makes a repeat export idempotent without ever
/// overwriting earlier evidence: identical bytes produce an identical name so the
/// write is a no-op, and different bytes land beside the old file instead of
/// replacing audit evidence.
fn content_addressed_name(name: &str, hash: &str) -> String {
    let prefix: String = hash.chars().take(12).collect();
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-{prefix}.{extension}"),
        _ => format!("{name}-{prefix}"),
    }
}

/// A workspace-relative path in the portable form used for emitted identifiers.
///
/// `Path::join` uses the host separator, so recording a `PathBuf` verbatim would
/// put `.codeforge\evidence\...` in a Windows manifest and `.codeforge/evidence/...`
/// in a Linux one. Since `bundle_hash` covers the artifact index, that would make
/// the same export hash differently per platform. The rest of the codebase already
/// normalises this way (`codeforge-transform`, `codeforge-core::context`).
fn portable_relative(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Hash over the artifact index, so two exports carrying the same bytes produce
/// the same bundle hash regardless of when they ran, and regardless of which
/// platform produced them.
pub(crate) fn bundle_hash(index: &[Value]) -> String {
    hash_bytes(serde_json::to_string(index).unwrap_or_default().as_bytes())
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Microsecond stamp for the manifest chain head.
///
/// Seconds are not enough: two exports inside the same second would tie, and the
/// tie-break would then choose the chain head by file name rather than by time, so
/// an export could chain onto a manifest that is not the latest one.
fn manifest_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_micros() as u64)
        .unwrap_or(0)
}

fn next_manifest_timestamp(now: u64, previous: Option<u64>) -> Result<u64, ToolError> {
    match previous {
        Some(previous) if previous >= now => previous.checked_add(1).ok_or_else(|| {
            ToolError::new(
                "CF_EVIDENCE_HISTORY_INVALID",
                ErrorKind::Conflict,
                "the previous manifest timestamp cannot be advanced",
            )
        }),
        _ => Ok(now),
    }
}

#[derive(Default)]
struct HistoryRecheck {
    prev_hash: Option<String>,
    mismatches: Vec<Value>,
    previous_timestamp: Option<u64>,
}

/// Finds the manifest an export chains onto and rechecks the artifacts it recorded.
/// No manifest means the first export: there is nothing to compare against, so
/// integrity can only be `unverified`. Computing a fresh hash is not the same claim
/// as matching one that was written earlier.
pub(crate) type ManifestHead = (u64, String, Value, String);

pub(crate) fn manifest_head(
    evidence_dir: &Path,
    validate_chain: bool,
) -> Result<Option<ManifestHead>, ToolError> {
    let unreadable = |name: Option<&str>, reason: String| {
        ToolError::new(
            "CF_EVIDENCE_HISTORY_UNREADABLE",
            ErrorKind::Conflict,
            "the previous manifest cannot be established from disk",
        )
        .with_details(json!({"manifest": name, "reason": reason, "written": []}))
    };
    let entries = match std::fs::read_dir(evidence_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(unreadable(None, error.to_string())),
    };
    let mut latest: Option<ManifestHead> = None;
    let mut links = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| unreadable(None, error.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("manifest-") || !name.ends_with(".json") {
            continue;
        }
        let ty = entry
            .file_type()
            .map_err(|error| unreadable(Some(&name), error.to_string()))?;
        if !ty.is_file() || ty.is_symlink() {
            return Err(unreadable(
                Some(&name),
                "not a regular manifest file".into(),
            ));
        }
        let content = std::fs::read(entry.path())
            .map_err(|error| unreadable(Some(&name), error.to_string()))?;
        let value = serde_json::from_slice::<Value>(&content)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                ToolError::new(
                    "CF_EVIDENCE_HISTORY_INVALID",
                    ErrorKind::Conflict,
                    "a previous manifest is not a JSON object",
                )
                .with_details(json!({"manifest": name, "written": []}))
            })?;
        let at = value
            .get("generated_at")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if validate_chain {
            if value["schema_version"] != 2 || value["generated_at"].as_u64().is_none() {
                return Err(ToolError::new(
                    "CF_EVIDENCE_HISTORY_INVALID",
                    ErrorKind::Conflict,
                    "cannot verify a manifest with unsupported schema or timestamp",
                )
                .with_details(json!({"manifest":name,"written":[]})));
            }
            let hash = hash_bytes(&content);
            let expected = value["artifacts"]
                .as_array()
                .filter(|a| !a.is_empty())
                .map(|a| bundle_hash(a));
            if name != format!("manifest-{}.json", &hash[..12])
                || expected.is_none()
                || value["bundle_hash"].as_str() != expected.as_deref()
            {
                return Err(ToolError::new(
                    "CF_EVIDENCE_HISTORY_INVALID",
                    ErrorKind::Conflict,
                    "manifest digest or artifact index mismatch",
                )
                .with_details(json!({"manifest":name,"written":[]})));
            }
        }
        if validate_chain {
            links.push((
                at,
                name.clone(),
                value["prev_hash"].clone(),
                value["bundle_hash"].clone(),
                value.get("prev_manifest_sha256").cloned(),
                hash_bytes(&content),
            ));
        }
        if latest
            .as_ref()
            .is_none_or(|(timestamp, filename, _, _)| (at, &name) > (*timestamp, filename))
        {
            latest = Some((at, name, value, hash_bytes(&content)));
        }
    }
    links.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut previous = Value::Null;
    let mut previous_manifest = Value::Null;
    for (_, name, parent, bundle, predecessor, digest) in links {
        if parent != previous || predecessor.is_some_and(|v| v != previous_manifest) {
            return Err(ToolError::new(
                "CF_EVIDENCE_HISTORY_INVALID",
                ErrorKind::Conflict,
                "manifest predecessor mismatch",
            )
            .with_details(json!({"manifest":name,"written":[]})));
        }
        previous_manifest = Value::String(digest);
        previous = bundle;
    }
    Ok(latest)
}

#[cfg(test)]
fn recheck_previous_manifest(evidence_dir: &Path) -> Result<HistoryRecheck, ToolError> {
    recheck_head(evidence_dir, manifest_head(evidence_dir, false)?.as_ref())
}

fn recheck_head(
    evidence_dir: &Path,
    head: Option<&ManifestHead>,
) -> Result<HistoryRecheck, ToolError> {
    let Some(&(previous_timestamp, _, ref manifest, ref manifest_sha256)) = head else {
        return Ok(HistoryRecheck::default());
    };
    let prev_hash = manifest
        .get("bundle_hash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(recorded) = manifest
        .get("artifacts")
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty())
    else {
        return Ok(HistoryRecheck {
            prev_hash,
            mismatches: vec![json!({"error": "missing artifact index"})],
            previous_timestamp: Some(previous_timestamp),
        });
    };
    let mut mismatches = Vec::new();
    for (index, artifact) in recorded.iter().enumerate() {
        let (Some(name), Some(expected)) = (
            artifact.get("name").and_then(Value::as_str),
            artifact.get("sha256").and_then(Value::as_str),
        ) else {
            mismatches.push(json!({"index": index, "status": "incomplete", "error": "incomplete artifact reference"}));
            continue;
        };
        if crate::evidence::cleaned(evidence_dir, manifest_sha256, name, expected)? {
            mismatches.push(json!({"artifact": name, "expected": expected, "status": "cleaned"}));
            continue;
        }
        match read_recorded_artifact(evidence_dir, name) {
            Ok(found) if found != expected => mismatches.push(json!({
                "artifact": name,
                "expected": expected,
                "found": found,
                "status": "hash_mismatch",
            })),
            Ok(_) => {}
            Err((status, error)) => mismatches.push(json!({
                "artifact": name,
                "expected": expected,
                "status": status,
                "error": error,
            })),
        }
    }
    Ok(HistoryRecheck {
        prev_hash,
        mismatches,
        previous_timestamp: Some(previous_timestamp),
    })
}

fn read_recorded_artifact(
    evidence_dir: &Path,
    name: &str,
) -> Result<String, (&'static str, String)> {
    use codeforge_protocol::path::{RelativePath, WorkspacePath};
    let unusable = |reason: String| ("unusable", format!("unusable artifact name: {reason}"));
    let io_status = |error: std::io::Error| {
        let status = if error.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unreadable"
        };
        (status, error.to_string())
    };
    let relative = RelativePath::parse(Path::new(name))
        .map_err(|error| unusable(error.to_string()))?
        .to_pathbuf();
    // Published artifacts are flat; never probe an untrusted ancestor to classify a missing entry.
    if relative.components().count() != 1 {
        return Err(unusable("expected a single file name".into()));
    }
    let metadata = std::fs::symlink_metadata(evidence_dir.join(&relative)).map_err(io_status)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(unusable("not a regular artifact file".into()));
    }
    let target = WorkspacePath::bind(evidence_dir, &relative)
        .map_err(|error| unusable(error.to_string()))?;
    let bytes = std::fs::read(target.absolute()).map_err(io_status)?;
    Ok(hash_bytes(&bytes))
}

fn check_evidence_quota<'a>(
    evidence_dir: &Path,
    limit: u64,
    planned: impl Iterator<Item = (&'a Path, &'a [u8])>,
) -> Result<(), ToolError> {
    let unreadable = |error: std::io::Error| {
        ToolError::new(
            "CF_EVIDENCE_QUOTA_UNREADABLE",
            ErrorKind::Conflict,
            "cannot measure evidence occupancy",
        )
        .with_details(json!({"reason": error.to_string(), "written": []}))
    };
    let mut occupied_bytes = 0u128;
    match std::fs::read_dir(evidence_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(unreadable)?;
                let ty = entry.file_type().map_err(unreadable)?;
                if !ty.is_file() || ty.is_symlink() {
                    return Err(unreadable(std::io::Error::other(
                        "evidence contains a non-regular entry",
                    )));
                }
                occupied_bytes += u128::from(entry.metadata().map_err(unreadable)?.len());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(unreadable(error)),
    }
    let mut projected_bytes = occupied_bytes;
    for (relative, bytes) in planned {
        let name = relative.file_name().expect("planned evidence filename");
        let path = evidence_dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || metadata.len() != bytes.len() as u64
                    || std::fs::read(&path).map_err(unreadable)? != bytes
                {
                    return Err(ToolError::new(
                        "CF_EVIDENCE_QUOTA_CONFLICT", ErrorKind::Conflict,
                        "capped export will not replace different bytes at an existing evidence path",
                    ).with_details(json!({"artifact": name.to_string_lossy(), "written": []})));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                projected_bytes += bytes.len() as u128;
            }
            Err(error) => return Err(unreadable(error)),
        }
    }
    if projected_bytes > u128::from(limit) {
        return Err(ToolError::new(
            "CF_EVIDENCE_QUOTA_EXCEEDED",
            ErrorKind::Conflict,
            "the export would exceed max_retained_bytes; no evidence was written or removed",
        )
        .with_details(json!({
            "limit_bytes": limit,
            "occupied_bytes": u64::try_from(occupied_bytes).unwrap_or(u64::MAX),
            "projected_bytes": u64::try_from(projected_bytes).unwrap_or(u64::MAX),
            "written": [],
        })));
    }
    Ok(())
}

fn render_artifacts(
    format: &str,
    root: &Path,
    diagnostics: &[Diagnostic],
    redactor: &mut codeforge_protocol::redaction::CredentialRedactor,
) -> Option<Vec<(String, String)>> {
    let mut projection = serde_json::to_value(diagnostics).ok()?;
    redactor.value(&mut projection);
    let diagnostics: Vec<Diagnostic> = serde_json::from_value(projection).ok()?;
    match format {
        "json" => Some(vec![(
            "evidence.json".to_owned(),
            serde_json::to_string_pretty(&json!({
                // This artifact carries its own version, and the manifest carries a
                // different one. Without the discriminator a reader that opened both
                // would see two `schema_version` keys and assume they disagree.
                "document": "diagnostics",
                "schema_version": 1,
                "repository": root,
                "diagnostics": diagnostics,
            }))
            .ok()?,
        )]),
        "sarif" => Some(vec![(
            "diagnostics.sarif".to_owned(),
            serde_json::to_string_pretty(&diagnostics_to_sarif(&diagnostics)).ok()?,
        )]),
        "markdown" => Some(vec![(
            "report.md".to_owned(),
            redactor.text(&render_markdown(root, &diagnostics)),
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

pub(crate) fn workspace_error(error: codeforge_workspace::WorkspaceError) -> ToolError {
    match error.failure() {
        Some(codeforge_workspace::WorkspaceFailure::OutsideWorkspace(path)) => ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!("path escapes the workspace: {}", path.display()),
            retryable: false,
            details: None,
        },
        // A target that cannot name a file inside the workspace (empty, `.`, or a
        // path carrying no ordinary component) is refused with the same code as an
        // escape: both are "this surface will not write there", not a transport or
        // input-format fault. Callers already branch on CF_PATH_ESCAPE.
        Some(codeforge_workspace::WorkspaceFailure::InvalidRelative(path)) => ToolError {
            code: "CF_PATH_ESCAPE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!("not a usable workspace-relative path: {}", path.display()),
            retryable: false,
            details: None,
        },
        Some(codeforge_workspace::WorkspaceFailure::ReservedDeviceName { name, path }) => {
            ToolError {
                code: "CF_RESERVED_NAME".to_owned(),
                kind: ErrorKind::Denied,
                message: format!(
                    "path uses a Windows reserved device name ({name}): {}",
                    path.display()
                ),
                retryable: false,
                details: None,
            }
        }
        Some(codeforge_workspace::WorkspaceFailure::WorkspaceBusy(path)) => ToolError {
            code: "CF_WORKSPACE_BUSY".to_owned(),
            kind: ErrorKind::Conflict,
            message: format!(
                "workspace is busy, another operation holds the lock: {}",
                path.display()
            ),
            retryable: true,
            details: None,
        },
        Some(codeforge_workspace::WorkspaceFailure::NotRegularFile(path)) => ToolError {
            code: "CF_NOT_REGULAR_FILE".to_owned(),
            kind: ErrorKind::Denied,
            message: format!(
                "write target exists but is not a regular file: {}",
                path.display()
            ),
            retryable: false,
            details: None,
        },
        Some(codeforge_workspace::WorkspaceFailure::ArtifactCorrupted(path)) => ToolError {
            code: "CF_ARTIFACT_CORRUPTED".to_owned(),
            kind: ErrorKind::Internal,
            message: format!(
                "write did not round-trip, the temporary file was discarded: {}",
                path.display()
            ),
            retryable: true,
            details: None,
        },
        None => ToolError::internal(error.to_string()),
    }
}

/// Every transaction and concurrency fault is a decision the caller can branch
/// on, so each variant carries its own code instead of falling through to the
/// internal-error catch-all (ADR-0020). The two path rejections keep the wording
/// `workspace_error` already uses for the same fact, so the preview and apply
/// entry points agree; every other variant reports `error.to_string()` verbatim,
/// which is what keeps existing log and document quotations intact.
fn transform_error(error: codeforge_transform::TransformError) -> ToolError {
    let (code, kind, retryable, message) = match (error.failure(), &error) {
        (None, codeforge_transform::TransformError::OutsideWorkspace(path)) => (
            "CF_PATH_ESCAPE",
            ErrorKind::Denied,
            false,
            format!("path escapes the workspace: {}", path.display()),
        ),
        (Some(codeforge_transform::TransformFailure::ReservedDeviceName { name, path }), _) => (
            "CF_RESERVED_NAME",
            ErrorKind::Denied,
            false,
            format!(
                "path uses a Windows reserved device name ({name}): {}",
                path.display()
            ),
        ),
        (None, codeforge_transform::TransformError::MissingWorkspace(_))
        | (None, codeforge_transform::TransformError::RangeOutsideFile { .. })
        | (None, codeforge_transform::TransformError::OverlappingEdits(_))
        | (None, codeforge_transform::TransformError::InvalidUtf8Boundary(_))
        | (Some(codeforge_transform::TransformFailure::InvalidTransactionId(_)), _) => (
            "CF_INVALID_INPUT",
            ErrorKind::InvalidInput,
            false,
            error.to_string(),
        ),
        (None, codeforge_transform::TransformError::StalePreview(_)) => (
            "CF_STALE_PREVIEW",
            ErrorKind::Conflict,
            false,
            error.to_string(),
        ),
        (None, codeforge_transform::TransformError::UndoConflict(_)) => (
            "CF_UNDO_CONFLICT",
            ErrorKind::Conflict,
            false,
            error.to_string(),
        ),
        (Some(codeforge_transform::TransformFailure::WorkspaceBusy(_)), _) => (
            "CF_WORKSPACE_BUSY",
            ErrorKind::Conflict,
            true,
            error.to_string(),
        ),
        (None, codeforge_transform::TransformError::TransactionNotFound(_)) => (
            "CF_TRANSACTION_NOT_FOUND",
            ErrorKind::NotFound,
            false,
            error.to_string(),
        ),
        (None, codeforge_transform::TransformError::VerificationRejected) => (
            "CF_VERIFY_REJECTED",
            ErrorKind::Conflict,
            false,
            error.to_string(),
        ),
        (Some(codeforge_transform::TransformFailure::Cancelled(_)), _) => (
            "CF_CANCELLED",
            ErrorKind::Cancelled,
            true,
            error.to_string(),
        ),
        (None, codeforge_transform::TransformError::CorruptTransaction(_))
        | (None, codeforge_transform::TransformError::Io(_))
        | (None, codeforge_transform::TransformError::Json(_)) => {
            ("CF_INTERNAL", ErrorKind::Internal, false, error.to_string())
        }
    };
    ToolError {
        code: code.to_owned(),
        kind,
        message,
        retryable,
        details: None,
    }
}

fn core_error(error: codeforge_core::CoreError) -> ToolError {
    match error {
        codeforge_core::CoreError::Workspace(inner) => workspace_error(inner),
        codeforge_core::CoreError::Transform(inner) => transform_error(inner),
        other => unclassified_core_error(&other),
    }
}

/// Variants ADR-0020 does not classify keep the message-based fallback, so an
/// unclassified fault still surfaces as an internal error instead of being
/// guessed at. `VerificationError` cancellation and rejection are still decided
/// by wording here; classifying them belongs to the same ADR's next batch.
fn unclassified_core_error(error: &codeforge_core::CoreError) -> ToolError {
    let message = error.to_string();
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
        use sha2::{Digest, Sha256};
        let output_hash = Sha256::digest(serde_json::to_vec(&data).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            evidence
                .iter()
                .find(|item| item.kind == "verification")
                .unwrap()
                .hash
                .as_deref(),
            Some(output_hash.as_str())
        );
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

    /// ADR-0020 decision 6: each transaction variant carries its own
    /// `(code, kind, retryable)` triple, so a caller can tell a conflict it may
    /// retry from a fault it may not. The match in [`transform_error`] is
    /// exhaustive, which is what stops a variant added later from silently
    /// landing back on `CF_INTERNAL`.
    #[test]
    fn every_transaction_variant_maps_to_its_own_code() {
        use codeforge_transform::TransformError;
        let path = || PathBuf::from("ws/a.py");
        let cases: Vec<(TransformError, &str, ErrorKind, bool)> = vec![
            (
                TransformError::MissingWorkspace(path()),
                "CF_INVALID_INPUT",
                ErrorKind::InvalidInput,
                false,
            ),
            (
                TransformError::OutsideWorkspace(path()),
                "CF_PATH_ESCAPE",
                ErrorKind::Denied,
                false,
            ),
            (
                TransformError::from(codeforge_transform::TransformFailure::ReservedDeviceName {
                    name: "CON".to_owned(),
                    path: path(),
                }),
                "CF_RESERVED_NAME",
                ErrorKind::Denied,
                false,
            ),
            (
                TransformError::RangeOutsideFile {
                    file: path(),
                    start: 4,
                    end: 2,
                },
                "CF_INVALID_INPUT",
                ErrorKind::InvalidInput,
                false,
            ),
            (
                TransformError::OverlappingEdits(path()),
                "CF_INVALID_INPUT",
                ErrorKind::InvalidInput,
                false,
            ),
            (
                TransformError::InvalidUtf8Boundary(path()),
                "CF_INVALID_INPUT",
                ErrorKind::InvalidInput,
                false,
            ),
            (
                TransformError::from(codeforge_transform::TransformFailure::InvalidTransactionId(
                    "no-such-id".to_owned(),
                )),
                "CF_INVALID_INPUT",
                ErrorKind::InvalidInput,
                false,
            ),
            (
                TransformError::StalePreview(path()),
                "CF_STALE_PREVIEW",
                ErrorKind::Conflict,
                false,
            ),
            (
                TransformError::UndoConflict(path()),
                "CF_UNDO_CONFLICT",
                ErrorKind::Conflict,
                false,
            ),
            (
                TransformError::from(codeforge_transform::TransformFailure::WorkspaceBusy(path())),
                "CF_WORKSPACE_BUSY",
                ErrorKind::Conflict,
                true,
            ),
            (
                TransformError::TransactionNotFound("no-such-id".to_owned()),
                "CF_TRANSACTION_NOT_FOUND",
                ErrorKind::NotFound,
                false,
            ),
            (
                TransformError::VerificationRejected,
                "CF_VERIFY_REJECTED",
                ErrorKind::Conflict,
                false,
            ),
            (
                TransformError::from(codeforge_transform::TransformFailure::Cancelled(1)),
                "CF_CANCELLED",
                ErrorKind::Cancelled,
                true,
            ),
            (
                TransformError::CorruptTransaction("no-such-id".to_owned()),
                "CF_INTERNAL",
                ErrorKind::Internal,
                false,
            ),
            (
                TransformError::Io(std::io::Error::other("disk")),
                "CF_INTERNAL",
                ErrorKind::Internal,
                false,
            ),
            (
                TransformError::Json(serde_json::from_str::<Value>("{").unwrap_err()),
                "CF_INTERNAL",
                ErrorKind::Internal,
                false,
            ),
        ];
        for (error, code, kind, retryable) in cases {
            let verbatim = error.to_string();
            let mapped = transform_error(error);
            assert_eq!(mapped.code, code, "code for {verbatim}");
            assert_eq!(mapped.kind, kind, "kind for {verbatim}");
            assert_eq!(mapped.retryable, retryable, "retryable for {verbatim}");
            assert!(!mapped.message.is_empty(), "message for {verbatim}");
            assert!(mapped.details.is_none(), "details stay empty (ADR-0020)");
        }
    }

    /// ADR-0020 decision 3: the two path rejections keep the wording
    /// `workspace_error` already uses for the same fact, so the preview and the
    /// apply entry points cannot drift apart on a message a document quotes.
    #[test]
    fn transaction_path_rejections_keep_the_shared_wording() {
        use codeforge_transform::TransformError;
        let escaped = transform_error(TransformError::OutsideWorkspace(PathBuf::from("ws/../x")));
        assert_eq!(escaped.code, "CF_PATH_ESCAPE");
        assert_eq!(
            escaped.message, "path escapes the workspace: ws/../x",
            "the preview path already reports this wording"
        );
        let reserved = transform_error(TransformError::from(
            codeforge_transform::TransformFailure::ReservedDeviceName {
                name: "CON".to_owned(),
                path: PathBuf::from("ws/CON"),
            },
        ));
        assert_eq!(reserved.code, "CF_RESERVED_NAME");
        assert_eq!(
            reserved.message,
            "path uses a Windows reserved device name (CON): ws/CON"
        );
    }

    /// A second in-flight transaction is the concurrency case ADR-0020 exists
    /// for: it has to come back as a retryable conflict, leave the bytes and the
    /// transaction ledger alone, and still apply once the lock is released.
    #[tokio::test]
    async fn a_concurrent_transaction_is_a_conflict_not_an_internal_fault() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write a");
        let root = dir.path().to_str().unwrap().to_owned();
        let server = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let (preview_data, ..) = server
            .handle_tool(
                "change_preview",
                &json!({
                    "root": root,
                    "source": {
                        "kind": "edits",
                        "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                    }
                }),
            )
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let apply_args = json!({ "root": root, "preview_id": preview_id });

        // Holding the lock is exactly what another transaction holds while it is
        // in flight; `WorkspaceLock` refuses a second holder instead of queueing.
        let held = codeforge_workspace::WorkspaceLock::acquire(
            &codeforge_protocol::path::WorkspacePath::bind(dir.path(), Path::new("a.py"))
                .expect("bind"),
        )
        .expect("hold the workspace lock");
        let error = server
            .handle_tool("change_apply", &apply_args)
            .await
            .expect_err("a busy workspace must refuse the apply");
        assert_eq!(error.code, "CF_WORKSPACE_BUSY", "{error:?}");
        assert_eq!(error.kind, ErrorKind::Conflict);
        assert!(error.retryable, "losing a lock is worth retrying");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 1\n",
            "a refused apply may not rewrite the file"
        );
        assert!(
            !dir.path().join(".codeforge").join("history").exists(),
            "a refused apply may not record a transaction"
        );
        drop(held);

        // The refusal was clean, so the very same preview still applies.
        let (applied, ..) = server
            .handle_tool("change_apply", &apply_args)
            .await
            .expect("apply once the lock is released");
        assert!(applied["transaction_id"].as_str().is_some());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 11\n"
        );
    }

    /// A preview that is still valid but whose target file was rewritten since is
    /// a different fact from an expired `preview_id` (`CF_CHANGE_STALE_PREVIEW`):
    /// the caller has to re-preview, not re-fetch an id. Both must stay
    /// distinguishable and neither may be an internal fault (ADR-0020 decision
    /// 4).
    #[tokio::test]
    async fn a_worktree_changed_after_preview_is_a_conflict_not_an_internal_fault() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write a");
        let root = dir.path().to_str().unwrap().to_owned();
        let server = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let (preview_data, ..) = server
            .handle_tool(
                "change_preview",
                &json!({
                    "root": root,
                    "source": {
                        "kind": "edits",
                        "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                    }
                }),
            )
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();

        std::fs::write(dir.path().join("a.py"), "x = 2\n").expect("rewrite a");
        let error = server
            .handle_tool(
                "change_apply",
                &json!({ "root": root, "preview_id": preview_id }),
            )
            .await
            .expect_err("a rewritten target must refuse the apply");
        assert_eq!(error.code, "CF_STALE_PREVIEW", "{error:?}");
        assert_eq!(error.kind, ErrorKind::Conflict);
        assert!(!error.retryable, "re-previewing is a decision, not a retry");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 2\n",
            "the newer content must survive the refusal"
        );
        assert!(
            !dir.path().join(".codeforge").join("history").exists(),
            "a refused apply may not record a transaction"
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
            .handle_tool_with_context("change_apply", &apply_args, Some(token), None)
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
    async fn verification_plan_binds_session_stable_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "full": true });
        let (data, _cap, _warnings, _truncated, evidence) = server
            .handle_tool("verification_plan", &arguments)
            .await
            .expect("plan");
        let checks = data["checks"].as_array().expect("checks");
        assert!(
            checks.iter().all(|check| check["available"].is_boolean()),
            "each check must carry an honest PATH-probe availability flag"
        );
        let hash = data["plan_hash"].as_str().expect("plan_hash");
        assert_eq!(hash.len(), 64);
        assert_eq!(
            evidence[0].hash.as_deref(),
            Some(hash_bytes(&serde_json::to_vec(&data).unwrap()).as_str())
        );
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
    async fn redaction_plan_identity_hides_low_entropy_digest_and_is_session_bound() {
        let dir = tempfile::tempdir().unwrap();
        let config = "[commands.syntax]\nprogram = \"rustc\"\nargs = [\"--password=q7z-pin\"]\ncwd = \".\"\n";
        std::fs::write(dir.path().join(".codeforge.toml"), config).unwrap();
        let server = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Read, PermissionLevel::Execute],
            ["rustc"],
        );
        let engine = server.engine(dir.path()).unwrap();
        let raw_checks = plan_checks(&engine.build_verification_plan(false));
        let raw_digest = hash_bytes(&serde_json::to_vec(&raw_checks).unwrap());
        let arguments = json!({"root":dir.path(),"full":false});
        let (data, _, _, _, evidence) = server
            .handle_tool_with_context("verification_plan", &arguments, None, Some("privacy-plan"))
            .await
            .unwrap();
        assert!(!data.to_string().contains("q7z-pin"));
        assert!(!data.to_string().contains(&raw_digest));
        assert_ne!(evidence[0].hash.as_deref(), Some(raw_digest.as_str()));
        assert_eq!(
            evidence[0].hash.as_deref(),
            Some(hash_bytes(&serde_json::to_vec(&data).unwrap()).as_str())
        );
        assert!(
            server
                .ledger
                .export_snapshot(Some("privacy-plan"), &dir.path().canonicalize().unwrap())
                .unwrap()
                .0
                .to_string()
                .contains(data["plan_hash"].as_str().unwrap())
        );
        assert_eq!(
            plan_checks(&engine.build_verification_plan(false)),
            raw_checks
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".codeforge.toml")).unwrap(),
            config
        );
        let other = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Read, PermissionLevel::Execute],
            ["rustc"],
        );
        let (other_data, ..) = other
            .handle_tool("verification_plan", &arguments)
            .await
            .unwrap();
        assert_ne!(data["plan_hash"], other_data["plan_hash"]);
        for (instance, expected) in [
            (&server, json!(raw_digest)),
            (&other, data["plan_hash"].clone()),
        ] {
            let error = instance
                .handle_tool(
                    "verification_run",
                    &json!({"root":dir.path(),"full":false,"plan_hash":expected}),
                )
                .await
                .unwrap_err();
            assert_eq!(error.code, "CF_VERIFY_PLAN_MISMATCH");
        }
    }

    #[test]
    fn plan_identity_cache_bounds_expiry_workspace_and_concurrent_reads() {
        let server = std::sync::Arc::new(McpServer::new());
        let root = Path::new("fixture");
        let checks = vec![json!({"command":["runner","--password=7319"]})];
        let first = server.plan_identity(root, &checks).unwrap();
        let threads = (0..8)
            .map(|_| {
                let server = server.clone();
                let checks = checks.clone();
                std::thread::spawn(move || {
                    server.plan_identity(Path::new("fixture"), &checks).unwrap()
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), first);
        }
        assert_ne!(
            server.plan_identity(Path::new("other"), &checks).unwrap(),
            first
        );
        for index in 0..MAX_PLAN_IDENTITIES {
            server
                .plan_identity(root, &[json!({"index":index})])
                .unwrap();
        }
        assert_eq!(
            server.plan_identities.read().unwrap().len(),
            MAX_PLAN_IDENTITIES
        );
        let replacement = server.plan_identity(root, &checks).unwrap();
        assert_ne!(replacement, first);
        for entry in server.plan_identities.write().unwrap().iter_mut() {
            entry.touched = Instant::now() - PLAN_IDENTITY_TTL;
        }
        assert_ne!(server.plan_identity(root, &checks).unwrap(), replacement);
        assert_eq!(server.plan_identities.read().unwrap().len(), 1);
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
        assert_eq!(
            data["bundle"]["schema_version"], 2,
            "the bundle carries the conclusive categories and the three-way split, so \
             it is not the schema_version 1 shape"
        );
        assert_eq!(
            data["integrity"], "unverified",
            "the legacy single grade stays, and only ever says the bundle is unsigned"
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

    /// ADR-0010 decision 1: the export reports every category with its own status
    /// and never re-promotes a folded level into the conclusion.
    #[tokio::test]
    async fn evidence_export_reports_categories_not_a_single_level() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let (data, _cap, _warnings, _truncated, _ev) = server
            .handle_tool(
                "evidence_export",
                &json!({ "root": dir.path().to_str().unwrap(), "format": "json" }),
            )
            .await
            .expect("export");
        let categories = data["categories"].as_array().expect("categories");
        let names: Vec<&str> = categories
            .iter()
            .map(|entry| entry["category"].as_str().expect("category name"))
            .collect();
        for expected in [
            "heuristic",
            "static_analysis",
            "compiler_verified",
            "test_verified",
            "differential_verified",
            "equivalence_verified",
            "benchmark_evidence",
            "unverified",
        ] {
            assert!(
                names.contains(&expected),
                "every category must be listed; {expected} is missing from {names:?}"
            );
        }
        assert!(
            categories.iter().all(|entry| entry["status"] == "not_run"),
            "no verification ran, so no category may claim a pass"
        );
        assert!(
            data.get("evidence_level").is_none(),
            "a folded evidence level must not reappear as the export conclusion"
        );
        assert_eq!(
            data["integrity"], "unverified",
            "the legacy grade stays and only ever says the bundle is unsigned"
        );
    }

    /// ADR-0010 decision 2: the chain is read back out of the server's own ledger,
    /// naming the transaction this request really produced.
    #[tokio::test]
    async fn evidence_export_correlates_preview_transaction_and_verification() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write");
        let root = dir.path().to_str().unwrap().to_owned();
        let server = McpServer::authorized_for(
            dir.path(),
            [
                PermissionLevel::Read,
                PermissionLevel::Prepare,
                PermissionLevel::Write,
            ],
            std::iter::empty::<&str>(),
        );
        let request_id = "req-correlation";
        let (preview_data, ..) = server
            .handle_tool_with_context(
                "change_preview",
                &json!({
                    "root": root,
                    "source": {
                        "kind": "edits",
                        "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                    }
                }),
                None,
                Some(request_id),
            )
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let (applied, ..) = server
            .handle_tool_with_context(
                "change_apply",
                &json!({ "root": root, "preview_id": preview_id }),
                None,
                Some(request_id),
            )
            .await
            .expect("apply");
        let transaction_id = applied["transaction_id"]
            .as_str()
            .expect("transaction_id")
            .to_owned();
        let applied_files = applied["applied"].as_array().expect("applied").len();

        let (data, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &json!({ "root": root, "format": "json" }),
                None,
                Some(request_id),
            )
            .await
            .expect("export");

        let correlation = &data["correlation"];
        assert_eq!(correlation["request_id"], request_id);
        let resolved: Vec<String> = correlation["resolved"]
            .as_array()
            .expect("resolved")
            .iter()
            .map(|stage| stage.as_str().expect("stage").to_owned())
            .collect();
        for stage in ["workspace", "preview", "transaction"] {
            assert!(
                resolved.iter().any(|entry| entry == stage),
                "{stage} must be resolved, got {resolved:?}"
            );
        }
        let missing: Vec<(String, String)> = correlation["missing"]
            .as_array()
            .expect("missing")
            .iter()
            .map(|entry| {
                (
                    entry["stage"].as_str().expect("stage").to_owned(),
                    entry["reason"].as_str().expect("reason").to_owned(),
                )
            })
            .collect();
        assert!(
            missing.contains(&("verification".to_owned(), "no_verification".to_owned())),
            "no verification ran for this request, so it must be listed as missing: {missing:?}"
        );
        assert_eq!(correlation["previews"][0], preview_id);
        assert_eq!(
            correlation["transactions"][0]["transaction_id"], transaction_id,
            "the export must name the transaction this request actually produced"
        );
        assert_eq!(correlation["transactions"][0]["preview_id"], preview_id);
        assert_eq!(
            correlation["transactions"][0]["files"], applied_files,
            "the ledger must record as many files as the apply reported"
        );
        assert!(correlation["verification"].is_null());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).expect("read a"),
            "x = 11\n",
            "the correlated export describes the state the apply produced"
        );
    }

    /// ADR-0010 decision 2: an unbroken chain is never implied. Every stage with no
    /// record is listed with a reason, and "no request id" is not "an empty record".
    #[tokio::test]
    async fn evidence_export_lists_missing_correlation_with_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let arguments = json!({ "root": dir.path().to_str().unwrap(), "format": "json" });

        let (with_id, ..) = server
            .handle_tool_with_context("evidence_export", &arguments, None, Some("req-idle"))
            .await
            .expect("export");
        let pairs: Vec<(String, String)> = with_id["correlation"]["missing"]
            .as_array()
            .expect("missing")
            .iter()
            .map(|entry| {
                (
                    entry["stage"].as_str().expect("stage").to_owned(),
                    entry["reason"].as_str().expect("reason").to_owned(),
                )
            })
            .collect();
        for (stage, reason) in [
            ("workspace", "no_record"),
            ("preview", "no_record"),
            ("transaction", "no_record"),
            ("verification", "no_record"),
        ] {
            assert!(
                pairs.contains(&(stage.to_owned(), reason.to_owned())),
                "{stage} must be reported missing with {reason}, got {pairs:?}"
            );
        }
        assert!(
            with_id["correlation"]["resolved"]
                .as_array()
                .expect("resolved")
                .is_empty(),
            "an idle request resolves nothing"
        );

        let (without_id, ..) = server
            .handle_tool("evidence_export", &arguments)
            .await
            .expect("export");
        assert!(without_id["correlation"]["request_id"].is_null());
        assert!(
            without_id["correlation"]["missing"]
                .as_array()
                .expect("missing")
                .iter()
                .all(|entry| entry["reason"] == "no_request_id"),
            "without a request id every stage is unattributable"
        );
    }

    /// ADR-0010 decision 2: a claimed chain the ledger cannot back is refused, and
    /// the same claim is accepted once the server really produced it. Rejecting
    /// every claim would also pass, so the accepted half is what makes this test
    /// mean something.
    #[tokio::test]
    async fn evidence_export_rejects_self_reported_correlation() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write");
        let root = dir.path().to_path_buf();
        let server = McpServer::authorized_for(
            &root,
            [
                PermissionLevel::Read,
                PermissionLevel::Prepare,
                PermissionLevel::Write,
            ],
            std::iter::empty::<&str>(),
        );
        let error = server
            .handle_tool_with_context(
                "evidence_export",
                &json!({
                    "root": root.to_str().unwrap(),
                    "format": "json",
                    "destination": { "kind": "path" },
                    "correlation": { "transaction_id": "fabricated-transaction" },
                }),
                None,
                Some("req-fabricated"),
            )
            .await
            .expect_err("a transaction the ledger never produced");
        assert_eq!(error.code, "CF_EVIDENCE_CORRELATION");
        assert_eq!(error.kind, ErrorKind::Conflict);
        assert!(
            !root.join(".codeforge").join("evidence").exists(),
            "a rejected correlation must leave no evidence behind"
        );

        let request_id = "req-backed";
        let (preview_data, ..) = server
            .handle_tool_with_context(
                "change_preview",
                &json!({
                    "root": root.to_str().unwrap(),
                    "source": {
                        "kind": "edits",
                        "edits": [{ "path": "a.py", "replacement": "x = 11\n" }]
                    }
                }),
                None,
                Some(request_id),
            )
            .await
            .expect("preview");
        let preview_id = preview_data["preview_id"]
            .as_str()
            .expect("preview_id")
            .to_owned();
        let (applied, ..) = server
            .handle_tool_with_context(
                "change_apply",
                &json!({ "root": root.to_str().unwrap(), "preview_id": preview_id }),
                None,
                Some(request_id),
            )
            .await
            .expect("apply");
        let transaction_id = applied["transaction_id"]
            .as_str()
            .expect("transaction_id")
            .to_owned();

        let (data, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &json!({
                    "root": root.to_str().unwrap(),
                    "format": "json",
                    "destination": { "kind": "path" },
                    "correlation": {
                        "preview_id": preview_id,
                        "transaction_id": transaction_id,
                    }
                }),
                None,
                Some(request_id),
            )
            .await
            .expect("a claim the ledger can back must be accepted");
        assert_eq!(data["correlation"]["resolved"][0], "workspace");
        assert_eq!(
            data["correlation"]["transactions"][0]["transaction_id"], transaction_id,
            "the backed claim must also appear as the server's own record"
        );
    }

    #[tokio::test]
    async fn evidence_export_rejects_a_different_or_mixed_workspace_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        for root in [&first, &second] {
            std::fs::create_dir(root).expect("workspace");
            std::fs::write(root.join("a.py"), "x = 1\n").expect("source");
        }
        let server = McpServer::authorized_for(
            dir.path(),
            [
                PermissionLevel::Read,
                PermissionLevel::Prepare,
                PermissionLevel::Write,
            ],
            std::iter::empty::<&str>(),
        );
        let request_id = "req-workspace-bound";
        let preview_arguments = |root: &Path| {
            json!({
                "root": root,
                "source": {
                    "kind": "edits",
                    "edits": [{ "path": "a.py", "replacement": "x = 11\n" }],
                },
            })
        };
        let (preview, ..) = server
            .handle_tool_with_context(
                "change_preview",
                &preview_arguments(&first),
                None,
                Some(request_id),
            )
            .await
            .expect("first preview");
        for claim in [json!(null), json!({ "preview_id": preview["preview_id"] })] {
            let error = server
                .handle_tool_with_context(
                    "evidence_export",
                    &json!({
                        "root": second,
                        "format": "json",
                        "destination": { "kind": "path" },
                        "correlation": claim,
                    }),
                    None,
                    Some(request_id),
                )
                .await
                .expect_err("a different export root cannot inherit the chain");
            assert_eq!(error.code, "CF_EVIDENCE_CORRELATION");
            assert!(!second.join(".codeforge/evidence").exists());
        }
        server
            .handle_tool_with_context(
                "change_preview",
                &preview_arguments(&second),
                None,
                Some(request_id),
            )
            .await
            .expect("second preview");
        for root in [&first, &second] {
            let error = server
                .handle_tool_with_context(
                    "evidence_export",
                    &json!({ "root": root, "format": "json", "destination": { "kind": "path" } }),
                    None,
                    Some(request_id),
                )
                .await
                .expect_err("a mixed chain cannot describe either workspace");
            assert_eq!(error.code, "CF_EVIDENCE_CORRELATION");
            assert!(!root.join(".codeforge/evidence").exists());
            assert_eq!(
                std::fs::read_to_string(root.join("a.py")).expect("source"),
                "x = 1\n"
            );
        }
        server
            .handle_tool_with_context(
                "change_preview",
                &preview_arguments(&first),
                None,
                Some("req-single-root"),
            )
            .await
            .expect("single-root preview");
        let (exported, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &json!({ "root": first, "format": "json", "destination": { "kind": "path" } }),
                None,
                Some("req-single-root"),
            )
            .await
            .expect("a same-root chain remains exportable");
        assert_eq!(
            exported["correlation"]["previews"]
                .as_array()
                .expect("previews")
                .len(),
            1
        );
        assert!(first.join(".codeforge/evidence").exists());
    }

    /// ADR-0010 decisions 4 and 5: integrity, provenance and signature are separate
    /// claims, the first export can only be `unverified`, a later export compares
    /// against the manifest it chained onto, and tampering is reported rather than
    /// silently re-stamped.
    #[tokio::test]
    async fn evidence_export_separates_integrity_provenance_and_signature() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let root = dir.path().to_path_buf();
        let server = McpServer::authorized_for(
            &root,
            [PermissionLevel::Read, PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let arguments = json!({
            "root": root.to_str().unwrap(),
            "format": "json",
            "destination": { "kind": "path" },
        });
        let (first, ..) = server
            .handle_tool_with_context("evidence_export", &arguments, None, Some("req-integrity-1"))
            .await
            .expect("first export");
        assert_eq!(
            first["content_integrity"], "unverified",
            "the first export has no manifest to compare against"
        );
        assert_eq!(
            first["signature"], "absent",
            "unsigned must be stated, not omitted"
        );
        assert_eq!(first["provenance"]["category"], "repository");
        assert_eq!(first["provenance"]["trusted_content_source"], false);
        assert!(first["manifest"]["prev_hash"].is_null());
        assert_eq!(first["duplicate"], false);

        let (second, ..) = server
            .handle_tool_with_context("evidence_export", &arguments, None, Some("req-integrity-2"))
            .await
            .expect("second export");
        assert_eq!(
            second["content_integrity"], "verified",
            "the artifacts the previous manifest recorded are still on disk unchanged"
        );
        assert_eq!(
            second["duplicate"], true,
            "identical bytes must not be rewritten"
        );
        assert_eq!(
            second["manifest"]["prev_hash"], first["manifest"]["bundle_hash"],
            "the manifest must chain onto the export before it"
        );
        assert_eq!(second["signature"], "absent");
        assert!(
            second["integrity_mismatches"]
                .as_array()
                .expect("mismatches")
                .is_empty()
        );

        let evidence_dir = root.join(".codeforge").join("evidence");
        let tampered = second["artifacts"][0]["name"]
            .as_str()
            .expect("artifact name");
        let tampered_name = Path::new(tampered)
            .file_name()
            .expect("file name")
            .to_owned();
        std::fs::write(evidence_dir.join(&tampered_name), b"tampered").expect("tamper");

        let (third, _cap, warnings, ..) = server
            .handle_tool_with_context("evidence_export", &arguments, None, Some("req-integrity-3"))
            .await
            .expect("third export");
        assert_eq!(
            third["content_integrity"], "corrupted",
            "a manifest whose recorded artifact no longer matches is corruption"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == "CF_EVIDENCE_CORRUPTED"),
            "corruption must be warned about, not only recorded"
        );
        let mismatches = third["integrity_mismatches"]
            .as_array()
            .expect("mismatches");
        assert_eq!(mismatches.len(), 1);
        assert_eq!(
            mismatches[0]["artifact"],
            tampered_name.to_string_lossy().as_ref(),
            "the mismatch must name the artifact, so the tampered copy stays traceable \
             even though the export repairs it"
        );
        assert_eq!(mismatches[0]["found"].as_str().expect("found").len(), 64);
        assert_eq!(
            hash_bytes(&std::fs::read(evidence_dir.join(&tampered_name)).expect("read back")),
            third["artifacts"][0]["sha256"].as_str().expect("sha256"),
            "the export rewrites the artifact from the content it was given"
        );
        let saved = format!("quarantine-{}.bin", hash_bytes(b"tampered"));
        assert_eq!(
            std::fs::read(evidence_dir.join(saved)).unwrap(),
            b"tampered"
        );
        assert_eq!(third["signature"], "absent");
    }

    #[test]
    fn manifest_publication_order_survives_frozen_and_backwards_clocks() {
        assert_eq!(next_manifest_timestamp(100, None).unwrap(), 100);
        assert_eq!(next_manifest_timestamp(100, Some(100)).unwrap(), 101);
        assert_eq!(next_manifest_timestamp(90, Some(101)).unwrap(), 102);
        assert_eq!(next_manifest_timestamp(103, Some(102)).unwrap(), 103);
        assert_eq!(
            next_manifest_timestamp(90, Some(u64::MAX))
                .unwrap_err()
                .code,
            "CF_EVIDENCE_HISTORY_INVALID"
        );
    }

    #[test]
    fn a_present_directory_is_not_a_readable_evidence_artifact() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("artifact.json")).expect("directory fixture");
        let (status, _) =
            read_recorded_artifact(dir.path(), "artifact.json").expect_err("not a file");
        assert_eq!(status, "unusable");
    }

    #[test]
    fn evidence_quota_counts_a_duplicate_once_and_includes_the_manifest() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("existing.json"), b"12345").expect("fixture");
        let planned = [
            (Path::new("existing.json"), b"12345".as_slice()),
            (Path::new("manifest-next.json"), b"{}".as_slice()),
        ];
        assert!(check_evidence_quota(dir.path(), 7, planned.into_iter()).is_ok());
        let error =
            check_evidence_quota(dir.path(), 6, planned.into_iter()).expect_err("over budget");
        assert_eq!(error.code, "CF_EVIDENCE_QUOTA_EXCEEDED");
        assert!(!dir.path().join("manifest-next.json").exists());
    }

    #[test]
    fn previous_manifest_reports_missing_and_incomplete_references() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manifest = dir.path().join("manifest-test.json");
        let expected = hash_bytes(b"kept");
        std::fs::write(dir.path().join("kept.json"), b"kept").unwrap();
        std::fs::write(
            &manifest,
            json!({"artifacts": [
                {"name": "kept.json", "sha256": expected},
                {"name": "removed.json", "sha256": expected},
                {"name": "incomplete.json"}
            ]})
            .to_string(),
        )
        .unwrap();
        let HistoryRecheck {
            mismatches,
            previous_timestamp,
            ..
        } = recheck_previous_manifest(dir.path()).expect("read manifest");
        assert!(previous_timestamp.is_some());
        assert_eq!(mismatches.len(), 2);
        assert_eq!(mismatches[0]["artifact"], "removed.json");
        assert_eq!(mismatches[0]["status"], "missing");
        assert!(mismatches[0].get("found").is_none());
        assert_eq!(mismatches[1]["index"], 2);
        assert_eq!(mismatches[1]["status"], "incomplete");
        assert_eq!(mismatches[1]["error"], "incomplete artifact reference");

        std::fs::write(manifest, b"{\"artifacts\": []}").unwrap();
        let HistoryRecheck {
            mismatches,
            previous_timestamp,
            ..
        } = recheck_previous_manifest(dir.path()).expect("read manifest");
        assert!(previous_timestamp.is_some());
        assert_eq!(mismatches, vec![json!({"error": "missing artifact index"})]);
    }

    /// PB-07b: the recheck reads artifact names from a manifest **on disk**. Disk
    /// content is repository content, not a caller grant, so a name is not allowed to
    /// select which file gets hashed. Joined unchecked, `../secret.txt` turns this
    /// integrity pass into a hash-and-existence oracle for anywhere the process can
    /// reach; binding first makes both spellings of the escape a refusal.
    #[test]
    fn manifest_artifact_names_cannot_reach_outside_the_evidence_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let evidence_dir = dir.path().join("evidence");
        std::fs::create_dir_all(&evidence_dir).expect("create evidence dir");
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, b"outside").expect("write secret");
        std::fs::write(evidence_dir.join("evidence-aaaaaaaaaaaa.json"), b"inside")
            .expect("write artifact");

        let manifest = json!({
            "schema_version": 2,
            "generated_at": 1,
            "bundle_hash": "b1",
            "artifacts": [
                { "name": "evidence-aaaaaaaaaaaa.json", "sha256": hash_bytes(b"inside") },
                { "name": "../secret.txt", "sha256": hash_bytes(b"outside") },
                {
                    "name": secret.canonicalize().expect("canonical secret")
                        .to_string_lossy()
                        .into_owned(),
                    "sha256": hash_bytes(b"outside"),
                },
            ],
        });
        std::fs::write(
            evidence_dir.join("manifest-000000000001.json"),
            serde_json::to_string_pretty(&manifest).expect("encode manifest"),
        )
        .expect("write manifest");

        let HistoryRecheck {
            prev_hash,
            mismatches,
            previous_timestamp,
        } = recheck_previous_manifest(&evidence_dir).expect("read manifest");
        assert_eq!(prev_hash.as_deref(), Some("b1"));
        assert!(
            previous_timestamp.is_some(),
            "a readable manifest means a prior export"
        );
        assert_eq!(
            mismatches.len(),
            2,
            "both escape spellings are refused and the contained artifact stays clean: {mismatches:?}"
        );
        for mismatch in &mismatches {
            let error = mismatch["error"].as_str().expect("error");
            assert!(
                error.starts_with("unusable artifact name"),
                "the refusal names the boundary, not a failed read: {error}"
            );
            assert!(
                mismatch.get("found").is_none(),
                "nothing outside the evidence directory is read or hashed: {mismatch}"
            );
        }
        assert!(
            mismatches
                .iter()
                .any(|mismatch| mismatch["artifact"] == "../secret.txt"),
            "the escaping name is still reported, so the record stays traceable"
        );
    }

    /// ADR-0010 decision 5: content-addressed names make a repeat export idempotent,
    /// keep different generations side by side, and leave the manifest append-only.
    #[tokio::test]
    async fn evidence_export_path_writes_are_content_addressed_and_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let root = dir.path().to_path_buf();
        let server = McpServer::authorized_for(
            &root,
            [PermissionLevel::Read, PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let evidence_dir = root.join(".codeforge").join("evidence");
        let arguments_for = |format: &str| {
            json!({
                "root": root.to_str().unwrap(),
                "format": format,
                "destination": { "kind": "path" },
            })
        };

        let (first, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &arguments_for("json"),
                None,
                Some("req-names-1"),
            )
            .await
            .expect("export");
        assert_eq!(first["duplicate"], false);
        let first_path = first["path"][0].as_str().expect("path").to_owned();
        let first_name = Path::new(&first_path)
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        assert_ne!(
            first_name, "evidence.json",
            "artifacts are named after their content, not after a fixed name"
        );
        assert!(first_name.starts_with("evidence-") && first_name.ends_with(".json"));

        let before = std::fs::read_dir(&evidence_dir).expect("read_dir").count();
        let (second, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &arguments_for("json"),
                None,
                Some("req-names-2"),
            )
            .await
            .expect("repeat export");
        assert_eq!(
            second["duplicate"], true,
            "identical bytes must not be rewritten"
        );
        assert_eq!(
            second["path"][0].as_str().expect("path"),
            first_path,
            "the same content must resolve to the same artifact"
        );
        assert_eq!(
            std::fs::read_dir(&evidence_dir).expect("read_dir").count(),
            before + 1,
            "only the append-only manifest may be added by a repeat export"
        );

        for (format, request_id, stem) in [
            ("sarif", "req-names-3", "diagnostics"),
            ("markdown", "req-names-4", "report"),
        ] {
            let (data, ..) = server
                .handle_tool_with_context(
                    "evidence_export",
                    &arguments_for(format),
                    None,
                    Some(request_id),
                )
                .await
                .expect("export");
            assert_eq!(
                data["duplicate"], false,
                "a format not exported before creates new artifacts"
            );
            let written = data["path"][0].as_str().expect("path");
            let name = Path::new(written)
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            assert!(
                name.starts_with(&format!("{stem}-")),
                "{format} must produce {stem}-<content hash>, got {name}"
            );
        }

        let names: Vec<String> = std::fs::read_dir(&evidence_dir)
            .expect("read_dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with("manifest-"))
            .collect();
        assert_eq!(
            names.len(),
            3,
            "three generations must sit side by side, none overwriting another: {names:?}"
        );
        assert!(
            names.iter().any(|name| name.starts_with("evidence-")),
            "the json generation must survive later exports: {names:?}"
        );
        assert!(
            names.iter().any(|name| name.starts_with("diagnostics-")),
            "the sarif generation must be present: {names:?}"
        );
        assert!(
            names.iter().any(|name| name.starts_with("report-")),
            "the markdown generation must be present: {names:?}"
        );
    }

    /// The artifact index is what `bundle_hash` covers, so a host separator leaking
    /// into `relative_path` would make the same export hash differently per
    /// platform. The portable form has to keep resolving on disk, too.
    #[tokio::test]
    async fn evidence_export_records_workspace_relative_paths_portably() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let root = dir.path().to_path_buf();
        let server = McpServer::authorized_for(
            &root,
            [PermissionLevel::Read, PermissionLevel::Write],
            std::iter::empty::<&str>(),
        );
        let (data, ..) = server
            .handle_tool_with_context(
                "evidence_export",
                &json!({
                    "root": root.to_str().unwrap(),
                    "format": "json",
                    "destination": { "kind": "path" },
                }),
                None,
                Some("req-portable-paths"),
            )
            .await
            .expect("export");

        let artifact = &data["artifacts"][0];
        let name = artifact["name"].as_str().expect("artifact name");
        let relative = artifact["relative_path"].as_str().expect("relative_path");
        assert_eq!(
            relative,
            format!(".codeforge/evidence/{name}"),
            "the recorded location must be the portable join, not a host path"
        );
        assert!(
            !relative.contains('\\'),
            "no host separator may reach the manifest: {relative}"
        );
        assert_eq!(
            data["hashes"][0]["written_as"]
                .as_str()
                .expect("written_as"),
            relative,
            "the legacy fingerprint must agree with the portable form"
        );

        let manifest_relative = data["manifest"]["relative_path"]
            .as_str()
            .expect("manifest relative_path");
        assert!(
            manifest_relative.starts_with(".codeforge/evidence/manifest-"),
            "got {manifest_relative}"
        );
        assert!(!manifest_relative.contains('\\'));

        // Forward slashes are a valid Windows path as well, so the recorded form must
        // still open the file that is really there.
        let on_disk = std::fs::read(root.join(relative)).expect("read at the recorded path");
        assert_eq!(
            on_disk.len() as u64,
            artifact["bytes"].as_u64().expect("bytes"),
            "the portable path must resolve to the recorded artifact"
        );
    }

    /// ADR-0010 cross-platform `bundle_hash`: the manifest hashes the artifact index and
    /// `portable_relative` collapses host separators to `/` first, so one location spelled
    /// with `\` and the same spelled with `/` must hash identically. No `#[cfg]` gate, so it
    /// runs on both runners. Pins the normalisation layer only — a real export's content
    /// carries host-absolute paths (`render_artifacts`), so the full hash is host-specific.
    #[test]
    fn portable_relative_collapses_host_separators_before_hashing() {
        let backslash = Path::new(".codeforge\\evidence\\main.rs");
        let forward = Path::new(".codeforge/evidence/main.rs");

        assert_eq!(
            portable_relative(backslash),
            portable_relative(forward),
            "the two host spellings of one location must normalise identically"
        );
        assert_eq!(portable_relative(backslash), ".codeforge/evidence/main.rs");

        let from_backslash =
            bundle_hash(&[json!({ "relative_path": portable_relative(backslash) })]);
        let from_forward = bundle_hash(&[json!({ "relative_path": portable_relative(forward) })]);
        assert_eq!(
            from_backslash, from_forward,
            "an index whose only difference is host separator form must hash identically"
        );
    }

    #[test]
    fn redaction_artifacts_project_before_serialization_and_hashing() {
        use codeforge_protocol::{Confidence, DiagnosticCategory, Fix};
        use sha2::{Digest, Sha256};
        let mut diagnostic = Diagnostic::new(
            "synthetic",
            Language::Rust,
            "SYNTHETIC",
            Severity::Warning,
            DiagnosticCategory::Security,
            Confidence::High,
            PathBuf::from("main.rs"),
            SourceRange::new(0, 1, 1, 1, 1, 2).unwrap(),
            "Authorization: Bearer synthetic-message",
        );
        diagnostic.explanation =
            Some("password=\"synthetic explanation\"; explanation preserved".to_owned());
        diagnostic.fixes.push(Fix::new(
            "safe synthetic display",
            vec![TextEdit {
                range: diagnostic.range.clone(),
                replacement: "api_key=\"synthetic replacement\"".to_owned(),
                description: None,
            }],
            false,
        ));
        let root = tempfile::tempdir().unwrap();
        let workspace = WorkspaceManager::open(root.path()).unwrap();
        let writer = workspace.lock_artifacts().unwrap();
        for format in ["json", "sarif", "markdown"] {
            let mut redactor = codeforge_protocol::redaction::CredentialRedactor::default();
            let artifacts =
                render_artifacts(format, root.path(), &[diagnostic.clone()], &mut redactor)
                    .unwrap();
            for (name, content) in artifacts {
                assert!(!content.contains("synthetic-message"));
                assert!(!content.contains("synthetic explanation"));
                assert!(!content.contains("synthetic replacement"));
                if format != "markdown" {
                    let parsed: Value = serde_json::from_str(&content).unwrap();
                    assert!(parsed.to_string().contains("[REDACTED]"));
                    assert!(content.contains("explanation preserved"));
                }
                let digest = Sha256::digest(content.as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                let relative =
                    Path::new(".codeforge/evidence").join(content_addressed_name(&name, &digest));
                let written = writer
                    .write_artifact(&relative, content.as_bytes())
                    .unwrap();
                assert_eq!(written.hash, digest);
                assert_eq!(
                    std::fs::read(written.path.absolute()).unwrap(),
                    content.as_bytes()
                );
            }
            assert!(redactor.metadata()["replacements"].as_u64().unwrap() > 0);
        }
        assert!(diagnostic.message.contains("synthetic-message"));
        assert!(
            diagnostic.fixes[0].edits[0]
                .replacement
                .contains("synthetic replacement")
        );
    }

    #[tokio::test]
    async fn redaction_plan_display_preserves_execution_identity_and_tool_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config = |secret: &str| {
            format!(
                "[commands.syntax]\nprogram = \"rustc\"\nargs = [\"--token={secret}\"]\ncwd = \".\"\n"
            )
        };
        std::fs::write(
            dir.path().join(".codeforge.toml"),
            config("synthetic-first-token"),
        )
        .unwrap();
        let server = McpServer::authorized_for(
            dir.path(),
            [PermissionLevel::Read, PermissionLevel::Execute],
            ["rustc"],
        );
        let arguments = json!({"root":dir.path(),"full":false});
        let (first, ..) = server
            .handle_tool("verification_plan", &arguments)
            .await
            .unwrap();
        assert!(!first.to_string().contains("synthetic-first-token"));
        assert!(first.to_string().contains("[REDACTED]"));
        std::fs::write(
            dir.path().join(".codeforge.toml"),
            config("synthetic-second-token"),
        )
        .unwrap();
        let (second, ..) = server
            .handle_tool("verification_plan", &arguments)
            .await
            .unwrap();
        assert_ne!(first["plan_hash"], second["plan_hash"]);
        let error = server
            .handle_tool(
                "verification_run",
                &json!({"root":dir.path(),"full":false,"plan_hash":first["plan_hash"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "CF_VERIFY_PLAN_MISMATCH");
        let error = server
            .handle_tool("unknown Bearer synthetic-error-token", &json!({}))
            .await
            .unwrap_err();
        assert!(!error.message.contains("synthetic-error-token"));
        assert!(error.message.contains("unknown tool"));
        let envelope = crate::envelope::failure(
            "synthetic-request",
            "unknown Bearer synthetic-error-token",
            error,
        );
        assert!(!envelope.to_string().contains("synthetic-error-token"));
        assert_eq!(envelope["error"]["code"], "CF_INVALID_TOOL");
    }

    #[tokio::test]
    async fn evidence_export_reports_bounded_redaction() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let server = McpServer::new();
        let (data, _cap, warnings, _truncated, _ev) = server
            .handle_tool(
                "evidence_export",
                &json!({ "root": dir.path().to_str().unwrap(), "format": "json" }),
            )
            .await
            .expect("export");
        assert_eq!(data["redaction"]["applied"], true);
        assert!(data["redaction"]["scanned_bytes"].as_u64().unwrap() > 0);
        assert!(
            !data["redaction"]["rules"]
                .as_array()
                .expect("rules")
                .is_empty()
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == "CF_EVIDENCE_REDACTION_SCOPE")
        );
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
    fn planned_slots_match_results_and_explain_exclusions_and_truncation() {
        let slots = plan_slots(&[json!({"id":"syntax", "available":true})]);
        let mut result = DetailedVerificationResult::default();
        result.syntax.status = VerificationStatus::Failed;
        result.syntax.reason = Some("output_truncated".into());
        result.syntax.exit_code = Some(0);
        let (items, summary) = verification_results(&result);
        assert_eq!(items.len(), slots.len());
        assert_eq!(summary["passed"], 0);
        for (slot, item) in slots.iter().zip(&items) {
            assert_eq!(slot["id"], item["id"]);
            assert!(slot["rationale"].is_string());
            if item["id"] == "syntax" {
                assert_eq!(item["truncated"], true);
                assert_eq!(item["status"], "failed");
                assert_eq!(item["exit_code"], 0);
            } else {
                assert_eq!(slot["selected"], false);
                assert!(item["rationale"].is_string());
            }
        }
    }

    #[test]
    fn verification_summary_never_counts_skipped_or_unavailable_as_passed() {
        use codeforge_protocol::DetailedVerificationCheck;
        let result = DetailedVerificationResult {
            syntax: DetailedVerificationCheck::passed("ok", 1),
            typecheck: DetailedVerificationCheck::failed("type error", 2),
            build: DetailedVerificationCheck::skipped("declined by operator"),
            tests: DetailedVerificationCheck::unavailable("no test runner on PATH"),
            ..DetailedVerificationResult::default()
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
