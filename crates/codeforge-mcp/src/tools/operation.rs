//! Explicit work items. Preparations live in memory, committed facts in
//! transaction history, and each verification execution gets its own receipt.
use super::*;
use codeforge_transform::OperationTransaction;
use codeforge_workspace::artifact::reject_links;
use std::fs;
use uuid::Uuid;

fn conflict(message: impl Into<String>) -> ToolError {
    ToolError::new("CF_EVIDENCE_CORRELATION", ErrorKind::Conflict, message)
}

fn journal_error(error: impl std::fmt::Display) -> ToolError {
    ToolError::new(
        "CF_EVIDENCE_CORRUPTED",
        ErrorKind::Conflict,
        error.to_string(),
    )
    .with_details(json!({"integrity":"corrupted"}))
}

pub(super) struct Operation {
    pub id: Uuid,
    pub key: String,
    pub request: Uuid,
    pub persistent: bool,
}

impl Operation {
    pub fn select(
        server: &McpServer,
        name: &str,
        args: &Value,
        request_id: Option<&str>,
    ) -> Result<Option<Self>, ToolError> {
        let start = args.get("start_operation") == Some(&Value::Bool(true));
        if !start && args.get("operation_id").is_none() {
            return Ok(None);
        }
        let root = root_arg(args)?;
        server.policy.require(&root, PermissionLevel::Read, None)?;
        let id = if start {
            if args.get("operation_id").is_some()
                || !matches!(
                    name,
                    "project_inspect" | "change_preview" | "verification_plan"
                )
            {
                return Err(conflict("start_operation requires a new work item"));
            }
            Uuid::new_v4()
        } else {
            let raw = string_arg(args, "operation_id")?;
            Uuid::parse_str(&raw)
                .ok()
                .filter(|id| id.to_string() == raw)
                .ok_or_else(|| conflict("invalid operation_id"))?
        };
        let key = format!("operation:{id}");
        let mut op = Self {
            id,
            key,
            request: request_id
                .and_then(|s| Uuid::parse_str(s).ok())
                .unwrap_or_else(Uuid::new_v4),
            persistent: false,
        };
        if !start {
            let tx = op.transactions(&root)?;
            let runs = op.runs(&root)?;
            op.persistent = !tx.is_empty() || !runs.is_empty();
            if !op.persistent && !server.ledger.live_operation(&op.key, &root) {
                return Err(conflict("unknown, expired or foreign operation_id"));
            }
        }
        server.ledger.touch_operation(&op.key, &root);
        Ok(Some(op))
    }

    pub fn transactions(&self, root: &Path) -> Result<Vec<OperationTransaction>, ToolError> {
        TransactionManager::new(root)
            .and_then(|m| m.operation_history(self.id))
            .map_err(journal_error)
    }

    fn directory(&self) -> PathBuf {
        Path::new(".codeforge/history/operations").join(self.id.to_string())
    }

    fn workspace_hash(root: &Path) -> String {
        hash_bytes(root.as_os_str().as_encoded_bytes())
    }

    fn runs(&self, root: &Path) -> Result<Vec<Value>, ToolError> {
        let dir = root.join(self.directory());
        reject_links(root, &dir).map_err(journal_error)?;
        if !dir.try_exists().map_err(journal_error)? {
            return Ok(vec![]);
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&dir).map_err(journal_error)? {
            let path = entry.map_err(journal_error)?.path();
            if path.extension().is_some_and(|e| e == "run")
                && !path
                    .with_extension("intent")
                    .try_exists()
                    .map_err(journal_error)?
            {
                return Err(journal_error("missing execution intent"));
            }
            if path.extension().is_some_and(|e| e == "intent") {
                paths.push(path);
            }
        }
        paths.sort();
        let mut ids = BTreeSet::new();
        let mut runs = Vec::new();
        let mut prev = Value::Null;
        for (i, path) in paths.into_iter().enumerate() {
            reject_links(root, &path).map_err(journal_error)?;
            let broken = || {
                journal_error(format!(
                    "invalid verification record {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ))
            };
            let mut intent: Value =
                serde_json::from_slice(&fs::read(&path).map_err(journal_error)?)
                    .map_err(|_| broken())?;
            let seal = intent
                .as_object_mut()
                .and_then(|o| o.remove("content_hash"))
                .ok_or_else(broken)?;
            let issued = intent["evidence_id"].as_str().ok_or_else(broken)?;
            if seal != digest(&intent)?
                || intent["operation_id"] != self.id.to_string()
                || intent["workspace_hash"] != Self::workspace_hash(root)
                || intent["prev_hash"] != prev
                || Uuid::parse_str(issued).is_err()
                || !ids.insert(issued.to_owned())
                || path != dir.join(format!("{i:016}-{issued}.intent"))
            {
                return Err(broken());
            }
            let path = path.with_extension("run");
            reject_links(root, &path).map_err(journal_error)?;
            if !path.try_exists().map_err(journal_error)? {
                prev = seal.clone();
                intent["content_hash"] = seal;
                intent["receipt"] = json!("unconfirmed");
                runs.push(intent);
                continue;
            }
            let mut run: Value = serde_json::from_slice(&fs::read(&path).map_err(journal_error)?)
                .map_err(|_| broken())?;
            let hash = run
                .as_object_mut()
                .and_then(|o| o.remove("content_hash"))
                .ok_or_else(broken)?;
            let id = run["evidence_id"].as_str().ok_or_else(broken)?;
            if run["schema_version"] != 1
                || run["operation_id"] != self.id.to_string()
                || run["workspace_hash"] != Self::workspace_hash(root)
                || run["prev_hash"] != prev
                || Uuid::parse_str(id).is_err()
                || run["intent_hash"] != seal
                || issued != id
                || run["request_id"] != intent["request_id"]
                || run["before"] != intent["before"]
                || run["plan_hash"] != intent["plan_hash"]
                || path != dir.join(format!("{i:016}-{id}.run"))
                || hash != digest(&run)?
                || !valid_run(&run)
            {
                return Err(broken());
            }
            prev = hash.clone();
            run["content_hash"] = hash;
            runs.push(run);
        }
        Ok(runs)
    }

    pub fn state(&self, root: &Path) -> Result<Value, ToolError> {
        let tx = self.transactions(root)?;
        let mut facts = BTreeMap::new();
        let mut edited = BTreeMap::new();
        let mut owners = BTreeMap::new();
        for t in &tx {
            if t.receipt_pending || matches!(t.status, "pending" | "undoing") {
                return Err(conflict(format!(
                    "transaction {} requires recovery",
                    t.transaction_id
                )));
            }
            facts.insert(t.transaction_id.clone(), json!([t.status, t.integrity]));
            if t.status == "committed" {
                for change in &t.changes {
                    let path = change["path"]
                        .as_str()
                        .ok_or_else(|| journal_error("invalid transaction file"))?;
                    owners.insert(path, &t.transaction_id);
                    edited.insert(
                        path,
                        change["after_hash"]
                            .as_str()
                            .ok_or_else(|| journal_error("missing postimage"))?,
                    );
                }
            }
        }
        let intact = edited.iter().all(|(path, hash)| {
            let file = root.join(path);
            reject_links(root, &file).is_ok()
                && fs::read(file).is_ok_and(|v| hash_bytes(&v) == *hash)
        });
        let covered: Vec<_> = tx
            .iter()
            .filter(|t| {
                intact
                    && t.status == "committed"
                    && t.changes.iter().all(|c| {
                        c["path"]
                            .as_str()
                            .is_some_and(|p| owners.get(p).copied() == Some(&t.transaction_id))
                    })
            })
            .map(|t| &t.transaction_id)
            .collect();
        Ok(
            json!({"source_hash":source_hash(root,&tx)?,"transactions":facts,"postimages_match":intact,"covered_transactions":covered}),
        )
    }

    pub fn prepare_run(&self, root: &Path, plan_hash: &str) -> Result<RunStart, ToolError> {
        let runs = self.runs(root)?;
        let state = self.state(root)?;
        if state["postimages_match"] != true {
            return Err(conflict(
                "current files do not match the operation postimages",
            ));
        }
        let id = Uuid::new_v4();
        let index = runs.len();
        let prev = runs
            .last()
            .map(|r| r["content_hash"].clone())
            .unwrap_or(Value::Null);
        let mut intent = json!({"schema_version":1, "operation_id":self.id,"workspace_hash":Self::workspace_hash(root),
            "request_id":self.request,"evidence_id":id,"prev_hash":prev,"before":state,
            "plan_hash":plan_hash,"created_at":codeforge_protocol::Timestamp::now()});
        let intent_hash = digest(&intent)?;
        intent["content_hash"] = json!(intent_hash);
        self.persist(root, format!("{index:016}-{id}.intent"), &intent)?;
        Ok(RunStart {
            index,
            prev,
            state,
            id,
            intent_hash,
        })
    }

    pub fn finish_run(
        &self,
        root: &Path,
        start: RunStart,
        result: &DetailedVerificationResult,
        data: &mut Value,
    ) -> Result<(), ToolError> {
        let state = self.state(root)?;
        let stable = state == start.state;
        let mut payload = json!({"schema_version":1, "codeforge_version":env!("CARGO_PKG_VERSION"),
            "operation_id":self.id, "workspace_hash":Self::workspace_hash(root),
            "intent_hash":start.intent_hash,"evidence_id":start.id, "request_id":self.request,"prev_hash":start.prev,
            "created_at":codeforge_protocol::Timestamp::now(),"plan_hash":data["plan_hash"],
            "before":start.state, "after":state, "stable":stable,
            "categories":result.categories(), "isolation":"workspace_copy_process_group","sensitivity":"internal",
            "results":data["results"], "summary":data["summary"]});
        let mut redactor = codeforge_protocol::redaction::CredentialRedactor::default();
        redactor.value(&mut payload);
        payload["redaction"] = redactor.metadata();
        bind_slots(&mut payload)?;
        if !valid_run(&payload) {
            return Err(journal_error("incomplete verification receipt"));
        }
        payload["content_hash"] = json!(digest(&payload)?);
        self.persist(
            root,
            format!("{:016}-{}.run", start.index, start.id),
            &payload,
        )?;
        data["execution_id"] = json!(start.id);
        data["source_state"] = payload["before"].clone();
        data["source_unchanged"] = json!(stable);
        data["receipt_hash"] = payload["content_hash"].clone();
        Ok(())
    }

    fn persist(&self, root: &Path, name: String, payload: &Value) -> Result<(), ToolError> {
        let dir = root.join(self.directory());
        reject_links(root, &dir).map_err(journal_error)?;
        fs::create_dir_all(&dir).map_err(journal_error)?;
        reject_links(root, &dir).map_err(journal_error)?;
        let path = dir.join(name);
        let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(journal_error)?;
        let bytes = serde_json::to_vec(payload).map_err(journal_error)?;
        std::io::Write::write_all(&mut tmp, &bytes).map_err(journal_error)?;
        tmp.as_file().sync_all().map_err(journal_error)?;
        if fs::read(tmp.path()).map_err(journal_error)? != bytes {
            return Err(journal_error("run readback mismatch"));
        }
        tmp.persist_noclobber(path).map_err(journal_error)?;
        #[cfg(unix)]
        for ancestor in dir.ancestors().take_while(|p| *p != root) {
            fs::File::open(ancestor)
                .and_then(|f| f.sync_all())
                .map_err(journal_error)?;
        }
        Ok(())
    }

    // Reconstruct committed stages from disk; only uncommitted previews and
    // current-session plan handles are allowed to come from the bounded cache.
    pub fn reconcile(&self, root: &Path, correlation: &mut Value) -> Result<(), ToolError> {
        let tx = self.transactions(root)?;
        let runs = self.runs(root)?;
        let mut previews = correlation["previews"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for t in &tx {
            if !previews.contains(&json!(t.preview_id)) {
                previews.push(json!(t.preview_id));
            }
        }
        let incomplete = tx
            .iter()
            .any(|t| matches!(t.status, "pending" | "undoing") || t.receipt_pending);
        let current = if incomplete {
            Value::Null
        } else {
            self.state(root)?
        };
        let mut executions = Vec::new();
        let mut latest = Value::Null;
        for r in runs {
            let bindings = r["before"]["transactions"]
                .as_object()
                .ok_or_else(|| journal_error("invalid transaction references"))?;
            for (id, binding) in bindings {
                if !tx
                    .iter()
                    .any(|t| t.transaction_id == *id && binding[1] == t.integrity)
                {
                    return Err(journal_error(format!(
                        "record {} has no matching transaction {id}",
                        r["evidence_id"]
                    )));
                }
            }
            let matches = !incomplete
                && current["postimages_match"] == true
                && r["stable"] == true
                && r["before"] == current
                && r["after"] == current;
            let summary = json!({"execution_id":r["evidence_id"],"request_id":r["request_id"],
                "plan_hash":r["plan_hash"],"content_hash":r["content_hash"],"prev_hash":r["prev_hash"],
                "source_state":r["before"], "source_unchanged":r["stable"], "current":matches,
                "categories":r["categories"], "summary":r["summary"], "at":r["created_at"]});
            let mut summary = summary;
            summary["receipt"] = if r["receipt"] == "unconfirmed" {
                json!("unconfirmed")
            } else {
                json!("confirmed")
            };
            latest = if matches {
                summary.clone()
            } else {
                Value::Null
            };
            executions.push(summary);
        }
        let committed = tx
            .iter()
            .any(|t| t.status == "committed" || t.status == "revoked");
        let mut resolved = vec!["workspace"];
        let mut missing = vec![];
        for (stage, ok, reason) in [
            ("preview", !previews.is_empty(), "no_preview"),
            ("transaction", committed, "no_commit"),
            (
                "verification",
                !latest.is_null(),
                if executions
                    .last()
                    .is_some_and(|r| r["receipt"] == "unconfirmed")
                {
                    "receipt_unconfirmed"
                } else if executions.is_empty() {
                    "no_execution"
                } else {
                    "source_or_transactions_changed"
                },
            ),
        ] {
            if ok {
                resolved.push(stage)
            } else {
                missing.push(json!({"stage":stage,"reason":reason}));
            }
        }
        if incomplete {
            missing.push(json!({"stage":"recovery","reason":"transaction_or_receipt_pending"}));
        }
        *correlation = json!({"operation_id":self.id,"scope":"operation","request_id":self.request,
            "workspace":root,"previews":previews,"transactions":tx,"executions":executions,"plans":correlation["plans"],
            "verification":latest,"resolved":resolved,"missing":missing,"current":current});
        Ok(())
    }
}

pub(super) struct RunStart {
    index: usize,
    intent_hash: String,
    prev: Value,
    state: Value,
    pub id: Uuid,
}

fn valid_run(run: &Value) -> bool {
    let required = [
        "intent_hash",
        "schema_version",
        "codeforge_version",
        "operation_id",
        "request_id",
        "workspace_hash",
        "evidence_id",
        "prev_hash",
        "created_at",
        "plan_hash",
        "before",
        "after",
        "stable",
        "categories",
        "isolation",
        "sensitivity",
        "results",
        "summary",
        "redaction",
    ];
    valid_slots(run)
        && required.iter().all(|k| {
            run.get(k)
                .is_some_and(|v| !v.is_null() || *k == "prev_hash")
        })
        && run["request_id"]
            .as_str()
            .is_some_and(|s| Uuid::parse_str(s).is_ok())
        && run["results"].as_array().is_some_and(|rows| {
            rows.len() == 8
                && rows.iter().all(|r| {
                    [
                        "id",
                        "status",
                        "command",
                        "duration_ms",
                        "exit_code",
                        "truncated",
                        "reason",
                    ]
                    .iter()
                    .all(|k| r.get(k).is_some())
                })
        })
        && run["stable"] == (run["before"] == run["after"])
}

pub(super) fn digest(value: &Value) -> Result<String, ToolError> {
    let mut v = value.clone();
    v.sort_all_objects();
    Ok(hash_bytes(&serde_json::to_vec(&v).map_err(journal_error)?))
}

// Bind the whole source tree (including untracked configs), plus every edited
// path even beneath a generated directory. Never traverse links or silently
// skip a failed read. Generated dependencies remain a declared tool boundary.
fn source_hash(root: &Path, tx: &[OperationTransaction]) -> Result<String, ToolError> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = BTreeSet::new();
    while let Some(dir) = pending.pop() {
        reject_links(root, &dir).map_err(journal_error)?;
        for item in fs::read_dir(&dir).map_err(journal_error)? {
            let item = item.map_err(journal_error)?;
            if matches!(
                item.file_name().to_str(),
                Some(
                    ".git"
                        | ".codeforge"
                        | "node_modules"
                        | "target"
                        | "dist"
                        | ".vite"
                        | "__pycache__"
                )
            ) {
                continue;
            }
            let path = item.path();
            reject_links(root, &path).map_err(journal_error)?;
            let ty = item.file_type().map_err(journal_error)?;
            if ty.is_dir() {
                pending.push(path);
            } else if ty.is_file() {
                files.insert(path);
            } else {
                return Err(conflict("source contains a non-regular entry"));
            }
        }
    }
    for t in tx {
        for change in &t.changes {
            let file = root.join(
                change["path"]
                    .as_str()
                    .ok_or_else(|| journal_error("invalid change path"))?,
            );
            reject_links(root, &file).map_err(journal_error)?;
            if file.try_exists().map_err(journal_error)? {
                files.insert(file);
            }
        }
    }
    let mut bytes = 0u64;
    let mut entries = BTreeMap::new();
    for path in files {
        reject_links(root, &path).map_err(journal_error)?;
        bytes = bytes.saturating_add(fs::metadata(&path).map_err(journal_error)?.len());
        if bytes > 2 * 1024 * 1024 * 1024 {
            return Err(conflict("source snapshot exceeds 2 GiB"));
        }
        let rel = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| conflict("invalid source path"))?;
        entries.insert(
            rel.to_owned(),
            hash_bytes(&fs::read(path).map_err(journal_error)?),
        );
    }
    digest(&json!(entries))
}

// Execute the already approved plan in a disposable subtree of the granted
// root. CWD is remapped, grants are never expanded. This limits ordinary build
// outputs, not malicious programs with absolute paths or network access.
pub(super) async fn execute_copy(
    root: &Path,
    engine: &CodeForgeEngine,
    mut plan: ScopedVerificationPlan,
    token: codeforge_protocol::CancellationToken,
    auth: &Authorization,
    start: &RunStart,
) -> Result<(DetailedVerificationResult, Vec<Value>), ToolError> {
    let base = root.join(".codeforge");
    reject_links(root, &base).map_err(journal_error)?;
    let copy = tempfile::Builder::new()
        .prefix("verify-")
        .tempdir_in(&base)
        .map_err(journal_error)?;
    let mut pending = vec![root.to_owned()];
    let mut total = 0u64;
    while let Some(dir) = pending.pop() {
        reject_links(root, &dir).map_err(journal_error)?;
        for item in fs::read_dir(&dir).map_err(journal_error)? {
            if token.is_cancelled() {
                let mut result = DetailedVerificationResult::default();
                result.syntax.status = VerificationStatus::Failed;
                result.syntax.reason = Some("cancelled".into());
                return Ok((result, vec![json!({}); 8]));
            }
            let item = item.map_err(journal_error)?;
            let name = item.file_name();
            let package_file = dir
                .strip_prefix(root)
                .map_err(journal_error)?
                .iter()
                .any(|part| part == "node_modules");
            if matches!(name.to_str(), Some(".git" | ".codeforge"))
                || (!package_file
                    && matches!(
                        name.to_str(),
                        Some("target" | "dist" | ".vite" | "__pycache__")
                    ))
            {
                continue;
            }
            let path = item.path();
            reject_links(root, &path).map_err(journal_error)?;
            let ty = item.file_type().map_err(journal_error)?;
            let dst = copy
                .path()
                .join(path.strip_prefix(root).map_err(journal_error)?);
            if ty.is_dir() {
                fs::create_dir(&dst).map_err(journal_error)?;
                pending.push(path);
            } else if ty.is_file() {
                total = total.saturating_add(item.metadata().map_err(journal_error)?.len());
                if total > 2 * 1024 * 1024 * 1024 {
                    return Err(conflict("verification copy exceeds 2 GiB"));
                }
                fs::copy(path, dst).map_err(journal_error)?;
            } else {
                return Err(conflict("verification copy requires regular files"));
            }
        }
    }
    if source_hash(copy.path(), &[])? != start.state["source_hash"] {
        return Err(conflict(
            "source changed or an edited path is outside the verification copy",
        ));
    }
    for spec in [
        &mut plan.syntax,
        &mut plan.typecheck,
        &mut plan.build,
        &mut plan.tests,
        &mut plan.fuzz,
        &mut plan.differential,
        &mut plan.equivalence,
        &mut plan.benchmark,
    ]
    .into_iter()
    .flatten()
    {
        let cwd = spec.cwd.canonicalize().map_err(journal_error)?;
        spec.cwd = copy.path().join(
            cwd.strip_prefix(root)
                .map_err(|_| conflict("verification cwd escapes workspace"))?,
        );
    }
    let builtin = plan.syntax.is_none();
    let plan = plan
        .with_policy_root(root)
        .with_authorization(auth.clone())
        .with_repository_policy(engine.repository_policy().clone())
        .with_cancellation(token);
    let (mut result, captures) = codeforge_verification::VerificationPipeline
        .run_with_evidence(plan)
        .await;
    if builtin {
        let files = WorkspaceManager::open(copy.path())
            .map_err(workspace_error)?
            .records()
            .into_iter()
            .filter(|r| r.language.is_some())
            .map(|r| r.path)
            .collect::<Vec<_>>();
        result.syntax = codeforge_core::verify_syntax_files(&files);
    }
    if source_hash(copy.path(), &[])? != start.state["source_hash"] {
        // A verifier that changed the checked source cannot attest the input.
        return Err(conflict(
            "verification command modified the source snapshot",
        ));
    }
    Ok((result, captures))
}

// The run manifest covers eight independent slot records. Only the digest of
// the inherited environment and the captured output is retained. Unavailable
// observations stay null, including versions an external tool did not report.
fn bind_slots(run: &mut Value) -> Result<(), ToolError> {
    let mut previous = run["prev_hash"].clone();
    let mut index = Vec::new();
    for i in 0..8 {
        let row = &run["results"][i];
        let slot = &row["id"];
        let category = run["categories"]
            .as_array()
            .and_then(|list| list.iter().find(|c| c["slot"] == *slot))
            .ok_or_else(|| journal_error("slot has no category"))?;
        let capture = &row["capture"];
        let mut event = json!({
            "schema_version":1,"evidence_id":Uuid::new_v4(),"prev_hash":previous,
            "request_id":run["request_id"],"operation_id":run["operation_id"],
            "execution_id":run["evidence_id"],"codeforge_version":run["codeforge_version"],
            "transaction_ids":run["before"]["transactions"],"plan_hash":run["plan_hash"],
            "category":category["category"],"verifier_id":slot,"status":row["status"],
            "command":row["command"],"cwd":capture["cwd"],"env_digest":capture["env_digest"],
            "exit_code":row["exit_code"],"duration_ms":row["duration_ms"],
            "stdout_hash":capture["stdout_hash"],"stderr_hash":capture["stderr_hash"],
            "output_truncated":row["truncated"],"isolation":run["isolation"],"created_at":run["created_at"],
            "tool_version":if slot=="syntax" && row["command"].is_null(){run["codeforge_version"].clone()}else{Value::Null},
            "redaction":if capture["redaction"].is_null(){&run["redaction"]}else{&capture["redaction"]},
            "sensitivity":run["sensitivity"]});
        previous = json!(digest(&event)?);
        index.push(json!({"evidence_id":event["evidence_id"],"content_hash":previous}));
        event["content_hash"] = previous.clone();
        run["results"][i]["record"] = event;
    }
    run["records"] = json!(index);
    Ok(())
}

fn valid_slots(run: &Value) -> bool {
    let required = [
        "schema_version",
        "evidence_id",
        "prev_hash",
        "request_id",
        "operation_id",
        "execution_id",
        "codeforge_version",
        "transaction_ids",
        "plan_hash",
        "category",
        "verifier_id",
        "status",
        "command",
        "cwd",
        "env_digest",
        "exit_code",
        "duration_ms",
        "stdout_hash",
        "stderr_hash",
        "output_truncated",
        "isolation",
        "created_at",
        "tool_version",
        "redaction",
        "sensitivity",
        "content_hash",
    ];
    let mut previous = &run["prev_hash"];
    let mut ids = BTreeSet::new();
    if run["records"].as_array().map(Vec::len) != Some(8) {
        return false;
    }
    for i in 0..8 {
        let row = &run["results"][i];
        let record = &row["record"];
        let index = &run["records"][i];
        if !required.iter().all(|key| record.get(key).is_some())
            || record["prev_hash"] != *previous
            || record["evidence_id"] != index["evidence_id"]
            || record["content_hash"] != index["content_hash"]
            || record["execution_id"] != run["evidence_id"]
            || record["verifier_id"] != row["id"]
            || record["status"] != row["status"]
            || !record["evidence_id"]
                .as_str()
                .is_some_and(|id| Uuid::parse_str(id).is_ok() && ids.insert(id))
        {
            return false;
        }
        let mut body = record.clone();
        body.as_object_mut()
            .expect("object with required keys")
            .remove("content_hash");
        if !digest(&body).is_ok_and(|h| record["content_hash"] == h) {
            return false;
        }
        previous = &record["content_hash"];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_run_and_slot_field_is_required_and_ids_cannot_repeat() {
        let result = DetailedVerificationResult::default();
        let (rows, summary) = verification_results(&result);
        let mut run = json!({"intent_hash":"digest","schema_version":1,"codeforge_version":"2.0.0","operation_id":Uuid::new_v4(),
            "request_id":Uuid::new_v4(),"workspace_hash":"workspace","evidence_id":Uuid::new_v4(),
            "prev_hash":null, "created_at":codeforge_protocol::Timestamp::now(),"plan_hash":"p",
            "before":{"transactions":{}},"after":{"transactions":{}},"stable":true,
            "categories":result.categories(),"isolation":"none","sensitivity":"internal",
            "results":rows,"summary":summary,"redaction":{"replacements":0}});
        bind_slots(&mut run).unwrap();
        assert!(valid_run(&run));
        for key in run.as_object().unwrap().keys() {
            let mut candidate = run.clone();
            candidate.as_object_mut().unwrap().remove(key);
            assert!(!valid_run(&candidate), "run lost {key}");
        }
        for key in run["results"][0]["record"].as_object().unwrap().keys() {
            let mut candidate = run.clone();
            candidate["results"][0]["record"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(!valid_run(&candidate), "record lost {key}");
        }
        run["results"][1]["record"]["evidence_id"] =
            run["results"][0]["record"]["evidence_id"].clone();
        assert!(!valid_run(&run));
    }
}
