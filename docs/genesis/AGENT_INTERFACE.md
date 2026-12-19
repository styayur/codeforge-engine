# Agent 接口设计（AGENT_INTERFACE）

> 状态：G0 设计提案，**未实现**。设计顺序：先统一 Core API（§1–§4），再 MCP 适配器（§6）。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 设计规则

1. **无隐式会话**：每个工具调用自包含。工作区通过 `root`（绝对路径）传入；跨调用状态只用显式句柄（`transaction_id`、`task_id`、`evidence_id`）。
2. **先权限后副作用**：权限判定失败必须在任何写盘/进程启动之前返回。
3. **能力边界必须随结果返回**：每个结果携带 `capability`（证据类别 + 已知限制），禁止把启发式结果表述为语义事实。
4. **缺失即显式**：工具不可用、工具链缺失、解析失败必须返回 `unavailable`/`failed`，禁止静默成功。
5. **证据必达**：任何产生副作用或执行外部命令的调用必须返回 `evidence[]`。
6. **截断必报**：任何上限（条数、深度、字节、时长）触发时必须 `truncated: true` 并在 `warnings` 说明。

## 2. 权限等级

| 等级 | 含义 | 默认 |
|---|---|---|
| `Read` | 只读工作区内容与元数据 | 允许 |
| `Analyze` | 只读分析，可能消耗较多资源；不执行项目命令 | 允许 |
| `Prepare` | 生成补丁/计划/草稿，**不写盘** | 允许 |
| `Write` | 修改工作区文件（必须经事务） | **默认拒绝** |
| `Execute` | 启动外部进程（编译器、测试、格式化器、linter） | **默认拒绝** |
| `Publish` | 产生工作区外可见的副作用（git push、PR、导出到外部路径、网络） | **默认拒绝** |

授权来源（待决策，见 [SECURITY_MODEL.md](SECURITY_MODEL.md)）：策略文件、启动参数、逐次审批（MCP 可用 `input_required` 多轮请求实现人工确认）。

## 3. 统一信封

### 3.1 成功结果

```json
{
  "schema_version": "1",
  "request_id": "0f1c…",
  "tool": "code_search",
  "ok": true,
  "data": { "…工具特定…" },
  "capability": {
    "level": "heuristic",
    "limits": ["符号提取仅覆盖 5 类语法节点", "Dart/PowerShell 可能返回 0 符号"]
  },
  "warnings": [{ "code": "CF_TRUNCATED", "message": "结果超过 max_results=200" }],
  "truncated": false,
  "evidence": [{ "evidence_id": "e-1", "kind": "enumeration", "hash": "sha256:…" }]
}
```

### 3.2 错误信封

```json
{
  "schema_version": "1",
  "request_id": "0f1c…",
  "tool": "change_apply",
  "ok": false,
  "error": {
    "code": "CF_PATH_ESCAPE",
    "kind": "denied",
    "message": "目标路径解析后位于工作区之外",
    "retryable": false,
    "details": { "requested": "…", "resolved": "…" }
  }
}
```

`kind` 取值：`invalid_input` | `denied` | `unavailable` | `timeout` | `cancelled` | `conflict` | `not_found` | `internal`。

### 3.3 错误码命名空间

| 前缀 | 领域 |
|---|---|
| `CF_PATH_*` | 路径边界、符号链接、规范化 |
| `CF_POLICY_*` | 权限、审批、命令策略 |
| `CF_WORKSPACE_*` | 工作区发现、枚举、句柄 |
| `CF_ANALYSIS_*` | 解析、语义、图、诊断 |
| `CF_CHANGE_*` | 预览、事务、冲突 |
| `CF_VERIFY_*` | 验证计划与执行 |
| `CF_EVIDENCE_*` | 证据读写与完整性 |

映射规则：MCP 中 `invalid_input` 与未知工具走 JSON-RPC 错误；其余走 `isError: true` 的工具结果（可自纠）。应用错误码分配在 JSON-RPC 保留区间（`-32768`–`-32000`）之外。

### 3.4 通用输入字段

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `root` | string | 是 | 工作区根目录绝对路径；每次调用重新校验边界 |
| `deadline_ms` | integer | 否 | 调用方期望时限；服务端取 `min(默认, deadline)` |
| `max_*` | integer | 否 | 各工具的资源上限，触发即 `truncated` |

### 3.5 超时与取消（所有工具）

- 取消：MCP `notifications/cancelled` / Rust API `CancelToken`。**MCP 侧已实现**：令牌贯穿 protocol/verification/transform，且 stdio 传输改为并发调度后，取消通知在请求执行期间真实可达（不再排在其后），真实子进程验收见 [ADR-0007](adr/ADR-0007-stdio-transport-concurrency.md)。**CLI `SIGINT` 仍未接令牌**（全仓无 `tokio::signal`/`ctrlc`），属 §7 待办。
- 超时：每个工具有默认值与硬上限；超时返回 `kind: "timeout"`，且必须清理子进程树。
- 进度：长任务（`diagnostics_run`、`impact_analyze`、`verification_run`）必须支持 `progressToken`。

## 4. 首批 12 个工具

> Schema 使用 JSON Schema 2020-12；下表为设计约束，非最终字段全集。
>
> **广告面必须自足**：`tools/list` 里每个工具的 `inputSchema` 是客户端唯一能看到的契约，因此其中**不允许出现空 schema 对象**（`{}`）。空对象在 JSON Schema 下合法，却不对客户端传达任何字段，真实 Agent 只能靠猜判别符：对 Codex CLI 0.174.0 实测一次 `change_preview` 调用花了 20 次被拒的 `source.kind` 猜测才命中，因为 `source` 当时广告为 `{}`。该约束由 `registry::tests::no_advertised_property_is_an_empty_schema` 钉住；已修正的三处是 `change_preview.source`（`rule_fix` / `edits` 两个变体）、`change_apply.patch`、`evidence_export.destination`（`inline` / `path`）。

### 4.1 `project_inspect`

- **用途**：返回项目模型：VCS 状态、语言分布、构建系统、入口、测试布局、配置、工具链可用性、能力矩阵。
- **权限**：`Read`
- **输入**：`{ root, include?: ["vcs","languages","build","entrypoints","tests","config","toolchain"], max_files? }`
- **输出**：`{ root_canonical, snapshot_id, vcs?: {branch, head, dirty, changed_files}, languages: [{language, files, bytes}], build_systems: [{kind, path, provenance}], entrypoints: [...], test_layout: {...}, config_files: [...], toolchain: [{name, available, version?, provenance}], capabilities: {tool: available|unavailable, reason} }`
- **错误**：`CF_WORKSPACE_NOT_FOUND`、`CF_PATH_ESCAPE`、`CF_WORKSPACE_TOO_LARGE`
- **超时/取消**：默认 30s；文件遍历可取消。
- **证据**：`enumeration`（文件数、忽略规则、清单哈希）。
- **能力边界**：工具链可用性仅来自本地探测（PATH / 本地目录），**不执行项目命令**；语言识别基于扩展名与内容启发式。

### 4.2 `project_map`

- **用途**：模块/包结构与模块间关系。
- **权限**：`Read`
- **输入**：`{ root, depth?, max_nodes? }`
- **输出**：`{ modules: [{id, path, kind, files, provenance}], edges: [{from, to, kind, provenance}], unresolved: [{from, specifier, line, reason, candidates}], coverage: {files_scanned, declarations_found, resolved, ambiguous, unresolved, manifest_dependencies, unsupported_files, by_language}, limits: [...], partial, truncated }`
- **错误**：`CF_WORKSPACE_NOT_FOUND`、`CF_PATH_ESCAPE`、`CF_WORKSPACE_TOO_LARGE`（不再返回 `CF_ANALYSIS_UNAVAILABLE`：依赖解析已实现，见 [ADR-0009](adr/ADR-0009-dependency-analysis.md)）
- **证据**：`graph_build`（带哈希：扫描/解析/边/模块计数）。
- **能力边界**：模块边界是**一级目录启发式**，`provenance: "heuristic"`；模块间边来自语法解析的 `import` 声明并聚合到模块粒度，**唯一命中才成边**，多义记 `ambiguous`、零命中记 `unresolved{reason}`，绝不用目录名近似匹配包名。`CF_NO_IMPORT_RESOLUTION` 是**条件性**告警：只在支持语言中确实没有任何导入声明时发出，含义是「没有声明」而非「解析缺失」。存在不支持语言时改发 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE` 并计入 `coverage.unsupported_files`，不静默读作「无依赖」。清单包依赖不进入模块边，见 §4.5。`capability.level` 为 `heuristic`，**永不** `semantic`。

### 4.3 `code_search`

- **用途**：文本/正则检索（确定性、无语义）。
- **权限**：`Read`
- **输入**：`{ root, query, mode: "literal"|"regex", languages?, include_paths?, exclude_paths?, context_lines?, max_results? }`
- **输出**：`{ matches: [{path, range, snippet, line}], truncated }`
- **错误**：`CF_ANALYSIS_INVALID_QUERY`、`CF_WORKSPACE_*`
- **证据**：`search`（查询、扫描文件数、命中数）。
- **能力边界**：仅文本层面；不解析语法、不跨语言等价；不提供结构化搜索（未实现则不暴露该模式）。

### 4.4 `symbol_lookup`

- **用途**：按名称查找定义位置。
- **权限**：`Read`
- **输入**：`{ root, name, exact?: bool, kinds?: [...], languages?, max_results? }`
- **输出**：`{ symbols: [{name, kind, path, range, provenance: "heuristic"|"lsp"|"compiler", ambiguous_with?: [...]}], truncated }`
- **错误**：`CF_ANALYSIS_UNAVAILABLE`、`CF_ANALYSIS_AMBIGUOUS`
- **证据**：`symbol_index`（索引规模、来源）。
- **能力边界（关键）**：现状仅识别 5 类语法节点（`crates/codeforge-engines/src/context.rs:91-98`），查找为子串匹配（`crates/codeforge-core/src/context.rs:172`），Dart/PowerShell 可能返回 0 符号。**必须**在 `capability.limits` 中声明，不得让 Agent 误判为“无此符号”。同文件的导入声明提取（`SyntaxImport`）只服务 §4.2/§4.5 的依赖图，**不**为 `symbol_lookup` 提供额外精度。

### 4.5 `dependency_trace`

- **用途**：追踪依赖/被依赖关系。
- **权限**：`Analyze`（全程只读，不写盘、不 spawn）
- **输入**：`{ root, from: {path} | {module}, direction?: "outbound"|"inbound"|"both", depth?, edge_kinds?: ["import","manifest_dependency"], max_nodes? }`
- **输出**：`{ edges: [{from, to, kind, provenance, specifier, line}], unresolved: [{from, specifier, line, reason, candidates}], coverage: {...}, limits: [...], partial, truncated }`
- **错误**：`CF_ANALYSIS_INVALID_QUERY`（`from` 既无 `path` 也无 `module`，例如只给符号名——符号名不是依赖选择子）、`CF_PATH_ESCAPE`（选择子为绝对路径或含 `..`）、`CF_INVALID_INPUT`（未知 `direction` / `edge_kinds`）、`CF_WORKSPACE_*`。**不再返回 `CF_ANALYSIS_UNAVAILABLE`**：导入解析已实现，见 [ADR-0009](adr/ADR-0009-dependency-analysis.md)。
- **证据**：`graph_build`（带哈希：扫描/解析/未解析/边计数）。
- **能力边界（关键）**：
  - 两层边不得互相冒充：`import` 的 `to` 是工作区内真实文件（Go 为**包目录**而非文件），`manifest_dependency` 的 `to` 是清单自述的**包名**，永不指向文件。
  - 名称匹配的符号调用边**不在本图内**（`DependencyEdge` 无法承载多义标记），由 §4.6 `impact_analyze` 消费，其 `heuristic` 标注不变；`edge_kinds` 拒绝 `"semantic"` 与 `"symbol_reference"`。
  - 支持语言首批为 Rust、Python、JavaScript、TypeScript、Go、Java、C。Dart、PowerShell 与非代码语言计入 `coverage.unsupported_files` 并触发 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE`，**不静默产出空结果**。
  - 裸说明符（`serde`、`lodash`、`fmt`、`os.path`）记 `reason: "external_package"`，**禁止**按目录名近似匹配到工作区文件。
  - 相对说明符（`./`、`../`、`crate::`、`self::`、`super::`、Python `.`/`..`）只在工作区内解析；超出 `root` 即丢弃并记 `not_in_workspace`，不缩短为根内路径，也不越界读取。
  - `coverage` 是**全仓扫描计数**，不是选择子范围内的计数；`limits` 逐条列出未覆盖机制（tsconfig `paths`、条件导出、`__init__.py` 再导出链、宏与构建期生成代码、多 crate workspace、Java/C 单根布局假设等）。
  - `capability.level` 为 `syntax`，**永不** `semantic`；多义声明不择一，记 `ambiguous` 并附候选列表。

### 4.6 `impact_analyze`

- **用途**：变更影响面（反向可达）。
- **权限**：`Analyze`
- **输入**：`{ root, targets: [{path|symbol}], depth?, include_tests?, max_nodes? }`
- **输出**：`{ impacted: [{id, path, reason, provenance, confidence}], ambiguous_edges: [...], truncated }`
- **错误**：`CF_ANALYSIS_AMBIGUOUS`、`CF_ANALYSIS_TOO_LARGE`
- **证据**：`graph_build`（深度、节点数、截断）。
- **能力边界**：现状按**符号名精确字符串**建边（`crates/codeforge-core/src/context.rs:129-151`），同名多目标标 `ambiguous`；深度上限 32（`:224-274`）。结果必须标注 `heuristic`，不得作为“语义影响”的证据。

### 4.7 `diagnostics_run`

- **用途**：运行内置规则与（可选）外部分析器。
- **权限**：仅内置规则 → `Analyze`；启用外部工具 → 入口先过 `Execute` 等级闸门（`CF_POLICY_DENIED`），实际 spawn 的 ruff/clippy 以 `Analyze` 绑主机程序允许列表（`CF_POLICY_COMMAND_DENIED`）
- **输入**：`{ root, engines?: ["builtin", "ruff", "clippy", …], languages?, paths?, baseline?: path, max_findings? }`
- **输出**：`{ findings: [{rule_id, severity, confidence, category, path, range, message, explanation, fix?: {available, safe_flag, requires_approval}, engine, provenance}], baseline?: {new, existing, resolved, ambiguous}, truncated }`
- **错误**：`CF_ANALYSIS_UNAVAILABLE`、`CF_POLICY_DENIED`、`CF_POLICY_COMMAND_DENIED`、`CF_VERIFY_TIMEOUT`
- **超时/取消**：默认 300s；外部工具按工具上限；必须清理进程树。
- **证据**：每个引擎一条 `external_command` 证据（命令、退出码、耗时、输出哈希、工具版本）。
- **能力边界**：
  - 内置规则为启发式；Dart/PowerShell 仅原文子串扫描（`crates/codeforge-engines/src/builtin.rs:375-467`）。
  - 每文件上限 250 条且现状无截断标记（`builtin.rs:67`）→ 必须补 `truncated`。
  - `safe` 标记不可信：已验证 `GO-PERFORMANCE-001` 会整段替换父节点并标 `safe: true`（`builtin.rs:880-901`），`strings.Index(s, sub) >= 0x10` 会被误改写。**Agent 不得依据 `safe` 自动应用**。
  - 规则 ID 与 `docs/rule-ids.md` 不一致（20+ 未登记）→ `rule_id` 稳定性未验证。

### 4.8 `change_preview`

- **用途**：生成补丁预览，**不写盘**。
- **权限**：`Prepare`
- **输入**：`{ root, source: {kind: "rule_fix", rule_id, path, fix_index} | {kind: "edits", edits: [{path, range, replacement}]}, max_diff_bytes? }`
- **输出**：`{ preview_id, patch: unified diff, files: [{path, before_hash, after_hash, bytes}], risk: "low"|"review_required", requires_approval: bool, reasons: [...] }`
- **错误**：`CF_CHANGE_AMBIGUOUS_SELECTOR`、`CF_PATH_ESCAPE`、`CF_SYMLINK_ESCAPE`、`CF_CHANGE_NOT_APPLICABLE`
- **证据**：`preview`（输入、补丁哈希、文件哈希）。
- **能力边界**：预览不保证语义正确；`risk` 来自规则自述，**不构成安全保证**；`preview_id` 有 TTL 且不可用于跨进程长期引用（可由 `patch` + 哈希重建）。

### 4.9 `change_apply`

- **用途**：在事务内应用变更。
- **权限**：`Write`
- **输入**：`{ root, preview_id | patch, expected_before_hashes: [{path, hash}], verification?: {require: ["syntax"], plan_id?} }`
- **输出**：`{ transaction_id, applied: [{path, before_hash, after_hash}], verification?: {...}, evidence: [...] }`
- **错误**：`CF_CHANGE_STALE_PREVIEW`、`CF_CHANGE_UNDO_CONFLICT`、`CF_PATH_ESCAPE`、`CF_SYMLINK_ESCAPE`、`CF_POLICY_DENIED`、`CF_VERIFY_REJECTED`
- **证据**：`transaction`（补丁、哈希、审批来源）+ 验证证据。
- **能力边界（关键，G1 前禁止暴露）**：
  - 现状写入非原子（`crates/codeforge-transform/src/lib.rs:208,238`），无 fsync、无锁。
  - `undo` 路径**无边界校验**（`:229,237`），历史文件被篡改可导致越界写入。
  - `resolve_and_validate` 只规范化父目录（`:284-301`），末段符号链接可逃逸。
  - 历史文件明文保存完整源码且无完整性哈希。

### 4.10 `verification_plan`

- **用途**：给出可执行验证计划（不执行）。
- **权限**：`Read`（读取配置与探测工具）；若探测需执行 `--version` 则为 `Execute`
- **输入**：`{ root, change?: {transaction_id}, profile?: string }`
- **输出**：`{ plan_id, checks: [{id, kind: "syntax"|"typecheck"|"build"|"test"|"lint"|"benchmark"|"differential"|"equivalence", command: {program, args, cwd}, required: bool, available: bool, reason?, expected_evidence: "compiler_verified"|"test_verified"|…}] }`
- **错误**：`CF_VERIFY_NO_CONFIG`、`CF_WORKSPACE_*`
- **证据**：`plan`（来源配置路径、探测结果）。
- **能力边界**：计划来自 `.codeforge.toml` 与语言启发式（现状 9 语言启发式在 `crates/codeforge-core/src/lib.rs:719-910`）；**不得**声称编译器/测试存在，除非探测成功。

### 4.11 `verification_run`

- **用途**：执行验证计划。
- **权限**：入口过 `Execute` 等级闸门（`CF_POLICY_DENIED`）；每条命令 spawn 前再按具体程序过允许列表与仓库收窄（`CF_POLICY_COMMAND_DENIED`）
- **输入**：`{ root, plan_id | checks: [...], timeout_ms?, max_output_bytes?, isolation?: "none"|"process_group"|"sandbox" }`
- **输出**：`{ results: [{id, kind, status: "passed"|"failed"|"unavailable"|"skipped"|"not_run"|"timeout"|"cancelled", evidence_category, exit_code?, duration_ms, output_hash, truncated, message}], summary: {passed, failed, unavailable, skipped, not_run} }`
- **错误**：`CF_POLICY_DENIED`、`CF_POLICY_COMMAND_DENIED`、`CF_VERIFY_PLAN_MISMATCH`、`CF_VERIFY_TIMEOUT`、`CF_VERIFY_CANCELLED`、`CF_VERIFY_UNAVAILABLE`
- **证据**：每个检查一条 `external_command` 证据（结构化退出码、工具版本、cwd、env 摘要、输出哈希、耗时）。
- **能力边界（关键）**：
  - 超时与取消走 `kill_tree`/进程组终止路径（`crates/codeforge-verification/src/lib.rs`）；Windows 与 Linux 的实际残留率仍需在各自 runner 验证。
  - `skipped`/`not_run`/`unavailable` 不计为通过；验收以退出码与原因令牌绑定判定。
  - 证据类别必须逐项标注，不得合并为单一等级（见 [EVIDENCE_MODEL.md](EVIDENCE_MODEL.md)）。

### 4.12 `evidence_export`

- **用途**：导出证据包。
- **权限**：`Read`（内联返回）｜`Write`（写入工作区内路径）｜`Publish`（工作区外，默认拒绝）
- **输入**：`{ root, selector: {evidence_ids?: [...], transaction_id?, run_id?}, format: "json"|"sarif"|"markdown", destination?: {kind: "inline"|"path", path?} }`
- **输出**：`{ bundle: {...} | path, hashes: [{artifact, sha256}], redaction: {applied: bool, rules: [...]}, integrity: "verified"|"unverified" }`
- **错误**：`CF_EVIDENCE_NOT_FOUND`、`CF_PATH_ESCAPE`、`CF_POLICY_PUBLISH_DENIED`
- **证据**：导出自指记录（导出时间、选择器、产物哈希）。
- **开发分支可选分享模式**：`{ root, mode: "share" }` 仅返回内联 JSON。只分享 `data.share_summary`，不要分享原始 MCP 交互；字段省略不等于凭据扫描。实际导出与账本契约见 [ADR-0010](adr/ADR-0010-evidence-export-correlation.md#可选分享摘要)。
- **G0 历史边界**：当时 `EvidenceBundle` 无哈希/签名、全仓无哈希链；不表示当前导出没有链。实际 `content_integrity`、来源与签名分开，原 `integrity` 兼容字段仍为 `unverified`。
- **开发分支持久到期**：path bundle 可选 `expires_at`（严格 RFC3339 的绝对未来时刻），追加绑定清单完整摘要的规则，不变更 manifest schema 2；规则不是删除授权。share/inline 不接受该参数。

### 4.13 `evidence_retention`（独立开发增量，正式 rc.5 不含）

- **输入/权限**：`{root, action:"status"}` 需要 Read；`{root, action:"cleanup", authorize_cleanup:true}` 另需宿主 Write，未授权不写入。开发工具数为 13，legacy stdio 修订不变。
- **行为**：规则重启后有效；只删除本 evidence store 中没有有效/无期限引用的可归属到期工件；先写持久意图、后删除、再追加完成记录。清单、规则、处置历史与未知对象不删除。
- **输出**：status 分别给出 `reference_status` 与 `artifact_status`；cleanup 记录实际释放/占用、完成意图与跳过项，跳过损坏/缺失不称完成。失败返回可重试错误，新进程可恢复；未完成意图阻止同工件重新发布。
- **边界**：共享工作区锁保护在飞发布；回拨拒绝清理，冻结时钟可重复操作；已清理旧引用不因相同字节重建而改变，也不升级完整性/来源/签名。参见 [PUBLIC_API](PUBLIC_API.md#mcp-持久证据保留依赖-104-的独立开发增量) 与 [EVIDENCE_MODEL §11](EVIDENCE_MODEL.md#11-g4-持久保留到期与可重试清理独立开发增量)。

## 5. 工具与现有 CLI 的对应关系

| 工具 | 现有 CLI 命令（v1.1.1） | 差异 |
|---|---|---|
| `project_inspect` | `scan`、`doctor` | 需结构化 + 能力矩阵 |
| `project_map` | — | 新增 |
| `code_search` | — | 新增（现无检索命令） |
| `symbol_lookup` | `context`（部分） | 现状为子串 + 片段 |
| `dependency_trace` | — | 新增（v1.1.1 无对应命令；MCP 侧语法级导入解析已落地，见 [ADR-0009](adr/ADR-0009-dependency-analysis.md)） |
| `impact_analyze` | `impact` | 需 provenance 与截断标志 |
| `diagnostics_run` | `lint`/`review`/`scan` | 需结构化证据与截断标志 |
| `change_preview` | `refactor`、`apply`（默认预览） | 需显式预览句柄与哈希 |
| `change_apply` | `apply --apply` | 需权限模型与边界修复 |
| `verification_plan` | `verify`（隐式） | 需显式计划与可用性 |
| `verification_run` | `verify`、`benchmark` | 需证据类别与进程清理 |
| `evidence_export` | `ci --sarif`、`fleet` 报告 | 需哈希与完整性声明 |

不纳入首批工具的现有能力：`fleet *`（批量编排，属 CLI/CI 场景）、`import-sarif`、`codeql`、`baseline *`、`undo`、`history`、`beautify`、`optimize`、`stats`。其中 `undo`/`history` 必须在 `change_apply` 之后作为同一事务接口的一部分提供。

## 6. MCP 适配器映射

| 工具 | MCP 工具名 | `annotations`（仅提示，不作为安全依据） |
|---|---|---|
| `project_inspect` | `project_inspect` | `readOnlyHint: true` |
| `project_map` | `project_map` | `readOnlyHint: true` |
| `code_search` | `code_search` | `readOnlyHint: true` |
| `symbol_lookup` | `symbol_lookup` | `readOnlyHint: true` |
| `dependency_trace` | `dependency_trace` | `readOnlyHint: true` |
| `impact_analyze` | `impact_analyze` | `readOnlyHint: true` |
| `diagnostics_run` | `diagnostics_run` | `readOnlyHint: true`（外部引擎时为 false） |
| `change_preview` | `change_preview` | `readOnlyHint: true` |
| `change_apply` | `change_apply` | `destructiveHint: true`, `idempotentHint: false` |
| `verification_plan` | `verification_plan` | `readOnlyHint: true` |
| `verification_run` | `verification_run` | `openWorldHint: true` |
| `evidence_export` | `evidence_export` | `readOnlyHint: false`（`destination.kind == "path"` 会写 `.codeforge/evidence/`；静态注解不能随调用变化，故恒 false） |
| `evidence_retention`（开发增量） | `evidence_retention` | `readOnlyHint: false`、`destructiveHint: true`；status 只读，cleanup 才可删除工件，仍须服务端按次校验授权 |

MCP 约束（已验证，见 [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md)）：

- 工具名符合 `[A-Za-z0-9_.-]`、1–128 字符；`tools/list` 返回确定性顺序并携带 `ttlMs`/`cacheScope`。
- `inputSchema`/`outputSchema` 为 JSON Schema 2020-12；`structuredContent` 与 `content`（序列化 JSON 文本块）同时返回。
- 权限审批可通过 `resultType: "input_required"`（MRTR）实现人工确认；重试必须使用**新的请求 id**。
- 客户端**必须**把 `annotations` 视为不可信；权限判定只在服务端 `policy` 执行。

### 6.1 启动路径与客户端配置

协议身份：**本服务是 legacy-only 服务端，修订 `2024-11-05`**（`crates/codeforge-mcp/src/lib.rs:24`）。它实现 `initialize` 握手，不实现 `server/discover`，不按请求校验 `_meta` 里的协议版本。据此三类客户端的可连性不同（兼容矩阵与推导依据见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)）：

| 客户端时代 | 结果 | 机制 |
|---|---|---|
| legacy（`2025-11-25` 及更早） | 可连 | 直接 `initialize` |
| dual-era | 可连 | 先发 `server/discover` → 收到 `-32601`（未知方法）→ 回落 `initialize` |
| 只讲 `2026-07-28` 且不回落 | **连不上** | 已记录的代价（ADR-0008 决策 3），不是缺陷 |

二进制来源，两条途径证据边界不同，不得互相替代：

| 途径 | 位置 | 能证明什么 |
|---|---|---|
| 开发构建 | `cargo build --release --locked -p codeforge-mcp` → `target/release/codeforge-mcp[.exe]` | 可构建、可启动、协议行为；**不是发行物证据** |
| 发行归档 | `codeforge-mcp-<tag>-<target>.zip`（Windows）/ `.tar.gz`（Linux），内含 `codeforge-mcp[.exe]` + `LICENSE` + `README.md` + `RELEASE_NOTES.md` | 发行物证据；验收**必须从解压后的归档**执行（[ADR-0011](adr/ADR-0011-mcp-delivery-route.md)） |

> `v2.0.0-rc.4` 的 6 个资产里**没有** MCP 二进制（2026-12-14 复核：`checksums.txt`、CLI zip、CLI tar.gz、AppImage、deb、`x64-setup.exe`）。MCP 归档从下一个候选起才存在，所以下面的配置示例目前只能指向开发构建。

握手与调用顺序（stdio；消息以换行分隔且不得内嵌换行；`stdout` 只允许 MCP 消息，日志走 `stderr`）：

```jsonc
// 1) 客户端启动子进程并接管其 stdin/stdout，然后发起握手
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{
     "protocolVersion":"2024-11-05",
     "clientInfo":{"name":"<host>","version":"<version>"}}}
← {"jsonrpc":"2.0","id":1,"result":{
     "protocolVersion":"2024-11-05",
     "capabilities":{"tools":{"listChanged":true}},
     "serverInfo":{"name":"codeforge-mcp","title":"CodeForge MCP","version":"<crate 版本>"},
     "_meta":{"client_info":{...}}}}

// 2) 通知，服务端不应答
→ {"jsonrpc":"2.0","method":"notifications/initialized"}

// 3) 列工具
→ {"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
← {"jsonrpc":"2.0","id":2,"result":{
     "resultType":"complete","ttlMs":60000,"cacheScope":"public","tools":[...]}}

// 4) 调工具；root 是工作区根，每次调用都在服务端重新解析并校验边界
→ {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
     "name":"project_inspect","arguments":{"root":"E:/path/to/repo"}}}

// 5) 在飞取消：服务端只按 requestId 关联取消令牌（lib.rs:83-92），reason 字段被忽略
→ {"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3,"reason":"user aborted"}}
```

四处不得误读的细节：

1. `resultType` / `ttlMs` / `cacheScope` 是 modern 时代的**字段形状**，它们的存在**不**证明本服务支持 modern 时代（ADR-0008 决策 5）。其中 `cacheScope` 原写作 `"session"`，**不在** [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md) §2.2 允许的两个取值（`"public"`/`"private"`）之内；严格反序列化列表结果的客户端会因这一个字段越界而丢弃**整个** `tools/list` 应答，故 2026-12-16 改为 `"public"`（工具清单是静态的、与调用者无关，不含任何 per-caller 数据）。该取值现由 `codeforge-mcp` 的 `tools_list_carries_a_spec_valid_cache_scope` 钉住。
2. `initialize` 应答里的 `_meta.client_info` 是 snake_case 的回显，**不是**规范的 `io.modelcontextprotocol/*` 命名空间字段。
3. 握手顺序是**文档路径，不是强制前置**：服务端在 `initialize` 之前也会应答 `tools/list`/`tools/call`（`lib.rs:53-77` 无握手门禁）。这一宽容性未被测试钉住，见 ADR-0008「未验证」。
4. `tools/call` 可带 `_meta.request_id` 作为**服务端内部**的关联 ID（缺失时自动生成 UUIDv4，`lib.rs:217-222`）；它是 snake_case 的自有字段，**不是**规范的 `_meta` 命名空间，客户端不应依赖其取值。

宿主配置示例。`env` 是**宿主会话级**授权入口：仓库内容不能自提权，仓库 `.codeforge/policy.toml` 只能收紧（[ADR-0006](adr/ADR-0006-trusted-authorization-sources.md)）。

只读默认（不设 `env`，写/执行/发布一律拒绝）：

```json
{
  "mcpServers": {
    "codeforge": {
      "command": "E:/GitHub/codeforge-engine/target/release/codeforge-mcp.exe",
      "args": []
    }
  }
}
```

需要写入与执行时，**必须同时**给出工作区绑定与程序允许列表：

```json
{
  "mcpServers": {
    "codeforge": {
      "command": "E:/GitHub/codeforge-engine/target/release/codeforge-mcp.exe",
      "args": [],
      "env": {
        "CODEFORGE_ALLOW_WRITE": "1",
        "CODEFORGE_ALLOW_EXECUTE": "1",
        "CODEFORGE_ALLOW_PROGRAMS": "cargo,python",
        "CODEFORGE_GRANT_WORKSPACES": "E:/GitHub/codeforge-engine"
      }
    }
  }
}
```

两条容易踩空的地方（`codeforge-protocol/src/policy.rs`）：

- `CODEFORGE_ALLOW_EXECUTE=1` 而**不**给 `CODEFORGE_ALLOW_PROGRAMS` 时，程序允许列表默认为「任意程序」（`policy.rs:921-926` 的向后兼容默认）。这不是建议的配置形状。
- `CODEFORGE_GRANT_WORKSPACES` 为空时，grant 绑定到「本宿主会话打开的任意工作区」（`policy.rs:157-159`）。要让授权只作用于一个仓库，必须显式列出该路径。
- 只有 `1`/`true`/`yes`（大小写不敏感、去空白）算真，其余一律为假（`policy.rs:942-949`），故 `"0"`、`"false"` 与不设三者等价。

## 7. 现状差距（必须在 G1 修复才能暴露对应工具）

| 工具 | 阻塞项 | 证据 |
|---|---|---|
| `change_apply` | 写入非原子、undo 无边界校验、符号链接逃逸 | `transform/src/lib.rs:208,229,237,284-301` |
| `verification_run` | 只杀直接子进程；`accepted()` 把 skipped 视为通过 | `verification/src/lib.rs:219`；`protocol/src/lib.rs:882-887` |
| 全部工具 | ✅ 已修复：取消令牌接入 `codeforge-protocol::CancellationToken`，贯穿 protocol/verification/transform/MCP；`codeforge-scheduler` crate 已删（`b6d485f`/`2412483`/`32f337d`/`c79a3c5`）。stdio 传输改为并发调度 + 在飞取消（[ADR-0007](adr/ADR-0007-stdio-transport-concurrency.md)），长任务执行期间取消真实可达 | 见 ACCEPTANCE_MATRIX CN-01…CN-04 |
| CLI 交互 | `SIGINT`/`SIGTERM` 未接 `CancellationToken`，CLI 长任务只能靠超时收尾 | 全仓无 `tokio::signal`/`ctrlc` 引用 |
| 全部工具 | 统一错误信封缺失；CLI 退出码由错误文案子串决定 | `cli/src/main.rs:484-499` |
| `evidence_export` | 无哈希、无结构化退出码、无工具版本 | `protocol/src/lib.rs:806-814,1335-1355` |
| `diagnostics_run` | 外部引擎失败被静默吞掉 | `core/src/lib.rs:679,710` |
| `dependency_trace` | ✅ 已修复：导入声明解析落地（Rust/Python/JavaScript/TypeScript/Go/Java/C），`import` 与 `manifest_dependency` 两层边、唯一命中才成边、覆盖率与 10 条限制随结果返回；Dart/PowerShell 与非代码语言计入 `coverage.unsupported_files` 而非静默为空 | [ADR-0009](adr/ADR-0009-dependency-analysis.md)；`core/src/dependencies.rs`、`engines/src/context.rs` |
| `symbol_lookup` | 覆盖 5 类节点、子串匹配、Dart/PowerShell 可能为 0 | `engines/src/context.rs:91-98`；`core/src/context.rs:172` |

## 8. 未验证事项

- 输入 Schema 已按工具手写并随 `tools/list` 广告（`registry.rs::tool_definitions`），但**未做往返校验**：没有客户端把广告 Schema 与真实调用做对照测试，也没有 Schema 与解析代码的一致性测试（`source.kind` 的判别符在 `tools.rs::change_preview` 与 Schema 里各写一份）。
- 未验证 MCP 客户端对 12 个工具的 `outputSchema` 校验行为。
- 未验证 MRTR 审批流在主流宿主上的可用性。
- 未验证 `deadline_ms` 与 MCP 客户端超时的交互。
