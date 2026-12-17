# 目标架构（ARCHITECTURE）

> 状态：G0 设计提案，未实现。现状审计见 [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md) 与 [MODULE_MAP.md](MODULE_MAP.md)。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 设计原则

1. **确定性优先**：同一工作区快照 + 同一输入 = 同一输出。不引入模型、不引入随机性、不依赖网络。
2. **单向依赖**：L0 → L1 → L2 → L3 → L4 → L5，禁止反向与跨层跳跃。
3. **协议稳定**：对外契约（CLI、JSON、MCP、文件格式）带版本，变更需兼容证据。
4. **可替换实现**：语义层必须能以 LSP / 编译器实现替换 Tree-sitter 启发式，而不改变上层接口。
5. **最小抽象**：trait 只在存在第二个实现或明确的替换计划时引入；单一实现用具体类型。
6. **能力缺失显式化**：工具缺失、解析失败、超时必须报告为 `unavailable`/`failed`，不得静默降级为成功。
7. **证据不可折叠**：不同证据类别不得合并为单一分数或布尔“通过”。

## 2. 六层总览

```text
L5 Evidence      证据层：证据记录、来源、哈希、重放、导出
L4 Verification  验证层：验证器编排、结果分类、策略闸门
L3 Execution     执行层：受控进程执行、变更事务、沙箱适配
L2 Agent Iface   接口层：Core API（工具注册表）+ MCP / CLI / JSON-RPC 适配器
L1 Intelligence  智能层：项目模型、解析、语义、图、检索
L0 Foundation    基础层：路径与 IO、哈希、ID、配置、错误、观测、契约类型
```

### 数据流（Agent 视角）

```text
Agent → [L2 适配器] → 权限判定(policy) → 工具调用
   → L1 智能（项目/解析/语义/图）        ← 只读
   → L3 执行（预览/事务/进程）           ← 需授权
   → L4 验证（验证器 + 策略闸门）
   → L5 证据（记录 + 哈希 + 导出）
   → 结构化结果 + 证据引用 → Agent
```

## 3. L0 Foundation

### 3.1 `foundation`

| 项 | 内容 |
|---|---|
| 职责 | 路径规范化与边界校验、原子写入、哈希、UUID、时间、配置加载、取消令牌、错误基类 |
| 输入 | 原始路径、字节、配置文本 |
| 输出 | `WorkspacePath`（已校验）、`ContentHash`、`CancelToken`、`Config` |
| 依赖 | 仅第三方（`std`、`sha2`、`uuid`、`toml`、`serde`） |
| 生命周期 | 无状态；`CancelToken` 随请求创建 |
| 错误 | `FoundationError`：`PathEscape`、`SymlinkEscape`、`Io`、`Config`、`Cancelled` |

关键设计（现状缺口，见 [SECURITY_MODEL.md](SECURITY_MODEL.md)）：

- **所有**读写必须经 `WorkspacePath::new(root, relative)`，禁止 `root.join(user_input)` 直接落盘。
- 校验顺序：拒绝绝对路径 → 拒绝 `..` 组件 → 规范化 → 逐级解析符号链接 → 断言结果位于 `root` 的规范化前缀内 → 记录大小写规范化结果（Windows）。
- 写入必须 `temp + fsync + rename`，失败时清理临时文件。

### 3.2 `protocol`

| 项 | 内容 |
|---|---|
| 职责 | 跨层数据契约：诊断、补丁、事务、验证结果、证据、句柄、错误信封 |
| 输入 | 无（纯类型） |
| 输出 | 序列化结构 |
| 依赖 | `foundation` |
| 生命周期 | 无状态 |
| 错误 | `ProtocolError`（结构化错误信封） |

必须新增（现状缺失）：

- **版本字段**：`Patch`、`TransactionRecord`、`EvidenceBundle`、`FleetRunSummary`、`ToolResult` 均需 `schema_version`。
- **错误信封**：`{ code, kind, message, retryable, details }`，供三层适配器一致映射。
- **证据类别枚举**（见 [EVIDENCE_MODEL.md](EVIDENCE_MODEL.md)），替代现有 `EvidenceLevel` 单标签。

### 3.3 `observability`

| 项 | 内容 |
|---|---|
| 职责 | tracing span 契约、关联 ID（request/task/transaction/evidence）、指标、审计日志 |
| 输入 | 事件与上下文 |
| 输出 | 结构化日志、指标、trace context |
| 依赖 | `foundation` |
| 生命周期 | 请求级 span；证据级关联 |
| 错误 | 观测失败不得影响主流程（仅降级记录） |

契约：`request_id` 贯穿 L2→L5；每条证据必须可反查 `request_id` 与 `transaction_id`。

## 4. L1 Intelligence

### 4.1 `workspace`

职责：项目发现、文件枚举、忽略规则、文件哈希、语言探测、变更集。
输入：`WorkspacePath`、忽略配置；输出：`WorkspaceSnapshot { files[], hashes[], languages[] }`；依赖：L0；生命周期：每次请求可重建（无增量缓存承诺）；错误：`WorkspaceError::NotFound/Unreadable/TooLarge`。

### 4.2 `git`

职责：只读 git 查询（状态、变更文件、分支、HEAD）；写操作（分支/提交/推送）**不属于 L1**，移入 L3 并受 Publish 权限管控。
输入：`WorkspacePath`；输出：`GitState`、`ChangedSet`；依赖：L0；生命周期：每次调用实时查询；错误：`GitError::Unavailable/CommandFailed/Timeout/NotRepository`。
现状缺口：当前 `codeforge-git` 含 `switch -c`/`add`/`commit`/`push`（`crates/codeforge-git/src/lib.rs:100,117,127,133`），无 dry-run、无确认、无回滚。

### 4.3 `parser`

职责：Tree-sitter 语法树、节点范围、语法事实（syntax facts）。
输入：文件内容 + 语言；输出：`SyntaxTree`、`SyntaxFacts`；依赖：L0 + `workspace`；生命周期：单次请求；错误：`ParseError::UnsupportedLanguage/Timeout/Cancelled`。
约束：解析必须有超时与取消（现状 `language.rs:51-56` 直接 `expect`，无超时）。

### 4.4 `semantic`

职责：符号定义、引用解析、类型/作用域信息、导入解析。
输入：`SyntaxTree` + 可选 LSP/编译器；输出：`Symbol`、`Reference`、`Import`；依赖：L0 + `parser` + `workspace`；生命周期：可缓存（按内容哈希）；错误：`SemanticError::Unavailable/Partial/Ambiguous`。

**这是与现状最大的差异**。现状能力（已验证）：

- 符号提取只识别 5 种节点 kind（`crates/codeforge-engines/src/context.rs:45-52`），Dart/PowerShell 很可能提取 0 个符号。
- 引用关系按**符号名精确字符串**建边（`crates/codeforge-core/src/context.rs:129-151`），同名多目标标记 `ambiguous`。
- **不存在任何 import/use/require 解析**，即“依赖追踪”能力不存在。
- 符号查找是子串匹配（`core/src/context.rs:172`），非精确匹配。

设计要求：`semantic` 必须定义 `SemanticProvider` 端口，至少两个实现：
1. `TreeSitterHeuristic`（现状能力，明确标注为启发式）；
2. `LspProvider`（G2 引入，真实语义）。
输出必须携带 `provenance: Heuristic | StaticAnalysis | CompilerVerified`，上层不得把启发式结果表述为语义事实。

### 4.5 `graph`

职责：依赖图、调用图、影响图、传递闭包、环检测。
输入：`semantic` 输出；输出：`Graph { nodes, edges, provenance }`、`ImpactSet`；依赖：L0 + `semantic`；生命周期：按快照构建；错误：`GraphError::TooLarge/Ambiguous/Partial`。
约束：深度与节点数必须有上限并显式返回 `truncated: true`（现状深度上限 32，`core/src/context.rs:224-274`）。

### 4.6 `project`

职责：项目模型（Project Intelligence）：构建系统、包管理器、入口、测试布局、配置、工具链可用性、模块边界。
输入：`workspace` + `git` + `semantic`；输出：`ProjectModel`（供 `project_inspect` / `project_map` 使用）；依赖：L0 + L1 其余；生命周期：按快照构建；错误：`ProjectError::UnknownLayout/Partial`。

## 5. L2 Agent Interface

### 5.1 `agent`（统一 Core API）

| 项 | 内容 |
|---|---|
| 职责 | 工具注册表、输入校验、权限判定入口、超时/取消、结果封装、证据关联 |
| 输入 | `ToolRequest { name, args, principal, deadline, cancel }` |
| 输出 | `ToolResult { ok, data, evidence_refs, warnings, truncated }` 或 `ToolError` |
| 依赖 | L0 + L1；通过端口 trait 调用 L3–L5 |
| 生命周期 | 每次调用独立（无隐式会话） |
| 错误 | 统一错误信封，映射到各适配器 |

硬性规则：

- **先设计 Core API，再设计 MCP 适配器**；Core API 不得出现任何 MCP 字段。
- 每个工具必须声明：用途、输入/输出 Schema、错误类型、权限等级、超时/取消行为、执行证据、能力边界（见 [AGENT_INTERFACE.md](AGENT_INTERFACE.md)）。
- 句柄显式传递（`workspace_id`、`transaction_id`、`task_id`、`evidence_id`），无隐式会话。

### 5.2 适配器（平级）

| 适配器 | 传输 | 备注 |
|---|---|---|
| `mcp` | stdio（初期）；Streamable HTTP（延后） | 唯一允许依赖 `rmcp` 的 crate |
| `cli` | 进程参数 + stdout/stderr + 退出码 | 保持 v1.1.1 行为兼容 |
| `jsonrpc` | stdio / 本地 socket | 与 MCP 共用 JSON-RPC 但不共享 MCP 语义 |

## 6. L3 Execution

### 6.1 `execution`

职责：受控进程执行（参数数组、无 shell）、超时、取消、输出上限、进程组清理、环境变量策略、进程隔离适配。
输入：`CommandSpec { program, args, cwd, env_allowlist, timeout, output_limit }`；输出：`ProcessResult { exit_code, stdout, stderr, duration, timed_out, truncated }`；依赖：L0；生命周期：单次执行；错误：`ExecutionError::NotFound/PermissionDenied/Timeout/Cancelled/SpawnFailed`。

现状缺口（已验证）：超时只 `child.start_kill()` 杀直接子进程（`crates/codeforge-verification/src/lib.rs:219`），孙进程存活；无进程组/Job Object；无环境变量策略。

### 6.2 `transform`

职责：补丁生成、预览、事务记录、应用、回滚、冲突检测。
输入：`PreparedChange`、授权；输出：`TransactionRecord`、`Patch`；依赖：L0 + `execution`；生命周期：事务持久化于 `.codeforge/history`；错误：`TransformError::StalePreview/UndoConflict/OutsideWorkspace/VerificationRejected`。

现状缺口（已验证，属高危）：

- 写入非原子（`crates/codeforge-transform/src/lib.rs:208,238`），无 fsync、无锁。
- `undo` 路径未做边界校验（`lib.rs:229,237`），历史文件被篡改可导致越界写入。
- `resolve_and_validate` 只规范化父目录（`lib.rs:284-301`），末段符号链接可逃逸。
- 历史文件明文保存完整前后源码，无完整性哈希。

## 7. L4 Verification

### 7.1 `verification`

职责：验证器注册与编排、结果分类、证据类别标注、缺失/跳过/不可用显式化。
输入：`VerificationPlan`、`WorkspacePath`；输出：`VerificationResult`（每项含状态、类别、命令、退出码、耗时、输出哈希）；依赖：L0 + L1 + `execution`；生命周期：单次运行或长任务；错误：`VerificationError::Unavailable/Timeout/Cancelled`。

现状缺口（已验证）：`VerificationResult::accepted()`（`crates/codeforge-protocol/src/lib.rs:882-887`）只要求 syntax 通过且 build/tests/equivalence **不为 Failed**，即 `Skipped`/`NotRun`/`Unavailable` 均视为通过；`evidence_level()`（`:889-903`）把多类证据压成单标签，且 `Benchmarked` 排在 `Compiled` 之前。

### 7.2 `policy`

职责：权限等级判定（Read/Analyze/Prepare/Write/Execute/Publish）、路径边界授权、命令执行策略、变更闸门、发布闸门。
输入：`Principal`、`ToolRequest`、策略配置；输出：`Decision { allow | deny | require_approval, reason }`；依赖：L0 + L1；生命周期：每次调用判定；错误：`PolicyError::InvalidPolicy`。

现状：权限判定分散在 CLI 参数（`--apply`、`--allow-unsafe`、`--force`）与 fleet 策略中；`transform` 的 `apply` 只检查 `accepted()`（`transform/src/lib.rs:174`），fleet 另有更严闸门（`fleet/src/runner.rs:1095-1114`），且沙箱路径用 `force: true` 绕过（`runner.rs:1089`）。

## 8. L5 Evidence

### 8.1 `evidence`

职责：证据记录、来源（provenance）、内容哈希与链、存储、重放、导出、敏感信息脱敏。
输入：各层事件；输出：`EvidenceBundle`、`EvidenceRef`；依赖：L0 + L1 + `verification`；生命周期：持久、可追加、不可变；错误：`EvidenceError::Io/HashMismatch/NotFound`。

现状缺口（已验证）：`EvidenceBundle`（`protocol/src/lib.rs:1335-1355`）无哈希/签名，全仓无哈希链；`VerificationCheck`（`:806-814`）无结构化 `exit_code`、无工具版本、无 cwd/env、无输出哈希；退出码只以自由文本出现在 message（`verification/src/lib.rs:262-281`，截断 500 字符）。

### 8.2 `baseline` / `benchmark`（证据生产者）

- `baseline`：已审阅发现指纹与回归分类。现状指纹被行号变化击穿（`crates/codeforge-baseline/src/lib.rs:757-769` 取 `[line-4, line+3)` 窗口），路径小写化在大小写敏感文件系统上会误合并（`:743-747`）。
- `benchmark`：性能测量。现状无历史对比能力，环境记录缺 CPU 型号/内存/负载（`crates/codeforge-benchmark/src/lib.rs:114-142`），使用总体方差（`protocol/src/lib.rs:992-1000`）。

## 9. 请求生命周期

```text
1. 适配器接收请求 → 解析 Schema → 生成 request_id
2. agent 校验输入 → policy 判定权限（拒绝即返回，未执行任何副作用）
3. 打开/校验工作区句柄（foundation 路径边界）
4. L1 只读分析（可取消、可超时）
5. 若需执行：L3（预览 → 授权 → 应用）或 L4 验证
6. L5 记录证据（含 request_id、transaction_id、哈希）
7. 返回结构化结果 + evidence_refs + warnings + truncated 标志
```

不变量：

- 权限拒绝必须发生在任何副作用之前。
- 任何返回成功的写操作必须存在对应事务与证据。
- 取消必须传播到进程与解析层；超时后不得残留进程。

## 10. 错误处理模型

| 层 | 错误类型 | 规则 |
|---|---|---|
| L0–L1 | `thiserror` 枚举 | 可跨层传播，禁止 `unwrap` 于用户输入路径 |
| L2 | 统一错误信封 | 区分协议错误（结构问题）与工具执行错误（可自纠） |
| L3–L5 | `thiserror` 枚举 | 失败必须携带可判定原因（`Timeout`/`Cancelled`/`Unavailable`/`Denied`） |
| 适配器 | 映射层 | CLI 退出码、JSON-RPC 错误码、MCP `isError` 由同一信封映射 |

现状问题（已验证）：`core` 存在多处静默吞错（`core/src/lib.rs:266,571,593,679,710,954,1084,1154`）；desktop 将所有错误降级为字符串（`apps/desktop/src-tauri/src/lib.rs:52` 等 15 处）；CLI 退出码由错误文案子串匹配决定（`crates/codeforge-cli/src/main.rs:484-499`）。

## 11. 与现状的差异清单

| 现状 | 目标 |
|---|---|
| 无接口层 | L2 Core API + 三适配器 |
| 语义=名称启发式，无 import 解析 | `semantic` 端口 + LSP 实现，输出带 provenance |
| 权限散落在 CLI 参数 | `policy` 单一判定点 |
| 证据无哈希、无结构化退出码 | `evidence` 单一所有者 + 哈希链 + 可重放 |
| 取消/调度 crate 未接入 | 取消令牌贯穿 L1–L5 |
| core 枢纽 + fleet 重复编排 | 单向分层，fleet 复用同一编排与闸门 |
| `plugin`/`scheduler` 死依赖 | 接入或删除（见 MIGRATION_PLAN） |
