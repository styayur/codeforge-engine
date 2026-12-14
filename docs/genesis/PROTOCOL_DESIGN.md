# 协议设计（PROTOCOL_DESIGN）

> 状态：G0 设计提案。协议事实来自 MCP 官方规范站点（2026-12-12 抓取），Rust SDK 事实来自 crates.io API 与官方仓库。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 本文只定义**外部接口**。内部架构不依赖 MCP，见 [ARCHITECTURE.md](ARCHITECTURE.md)。

## 1. 结论摘要

| 决策 | 结论 | 依据 |
|---|---|---|
| 首选外部 Agent 接口 | MCP | 开放协议、JSON-RPC、已有官方 Rust SDK |
| 目标规范版本 | `2026-07-28`（当前稳定版）——**G0 目标，不是本轮实现事实** | 规范站点索引列出 2026-07-28 为当前版本（2026-12-14 复抓核实）。实现现状是 **legacy-only @ `2024-11-05`**：未实现 `server/discover`、不校验每请求 `_meta`，见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md) |
| 传输 | 初期仅 stdio；Streamable HTTP 延后 | 任务要求本地优先；stdio 不需要授权框架 |
| SDK | `rmcp` 3.13.0（Apache-2.0，MSRV 1.88，edition 2024） | crates.io API；仓库 README 声明实现 2026-07-28 并兼容 2025-11-25 及更早版本 |
| 内部架构是否依赖 MCP | **否** | 先设计统一 Core API，MCP 仅为适配器 |
| 向后兼容策略 | **已定（[ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)）**：本轮只实现 legacy `initialize`（修订 `2024-11-05`），**不**实现 `server/discover`；转 dual-era 记为 G2 义务 | 原表述「实现 `server/discover`；是否兼容 legacy `initialize` 待决策」与实现恰好相反；D-2 已由 ADR-0008 接管 |

## 2. 已验证的协议事实（2026-07-28）

### 2.1 基础协议

- 消息遵循 JSON-RPC 2.0；请求 `id` 必须为 string 或 number，**不得为 null**。
- 结果响应**必须**含 `resultType`：`"complete"` 或 `"input_required"`。对省略该字段的旧版服务端，客户端**必须**视为 `"complete"`。
- 协议是**无状态**的：服务端**不得**依赖同一连接上的先前请求建立上下文；每个请求在 `_meta` 中自带协议版本与客户端能力。
- 客户端请求 `_meta` 必填字段：`io.modelcontextprotocol/protocolVersion`、`io.modelcontextprotocol/clientCapabilities`；建议 `io.modelcontextprotocol/clientInfo`；可选 `io.modelcontextprotocol/logLevel`。缺失必填字段时服务端**必须**以 `-32602` 拒绝。
- 服务端**不得**依赖客户端未声明的能力；需要未声明能力时**必须**返回 `-32021 MissingRequiredClientCapability`。
- 服务端结果 `_meta` **应**含 `io.modelcontextprotocol/serverInfo`。
- 服务端**必须**实现 `server/discover`，公布支持的协议版本、能力与身份。
- 错误码：标准 JSON-RPC `-32700`、`-32600`–`-32603`；`-32000`–`-32019` 为 legacy（不得新分配）；`-32020`–`-32099` 保留给规范（`-32020 HeaderMismatch`、`-32021 MissingRequiredClientCapability`、`-32022 UnsupportedProtocolVersion`）；**应用自定义错误码应分配在 JSON-RPC 保留区间之外**。
- JSON Schema：默认方言 2020-12，实现**必须**支持；`$ref` 指向网络 URI 时**不得**自动解引用。
- OpenTelemetry 追踪上下文通过 `_meta` 的 `traceparent`/`tracestate`/`baggage` 传播。

### 2.2 工具（Tools）

- 方法：`tools/list`（支持分页与缓存）、`tools/call`。
- Tool 字段：`name`、`title`、`description`、`icons`、`inputSchema`（必填，合法 JSON Schema 对象）、`outputSchema`、`annotations`。
- 工具名：建议 1–128 字符，仅 `[A-Za-z0-9_.-]`，区分大小写，服务端内唯一。
- `tools/list` **应**返回确定性顺序；工具集合**不得**按连接变化。
- 列表类结果**必须**携带 `ttlMs` 与 `cacheScope`（`"public"`/`"private"`）。
- 结果：非结构化 `content`、结构化 `structuredContent`（可配合 `outputSchema` 校验）、`isError`。
- 错误二分：**协议错误**（未知工具、请求畸形、服务端错误）走 JSON-RPC error；**工具执行错误**（可自纠的输入/业务错误）走 `isError: true` 的工具结果。
- 客户端**必须**将工具 `annotations` 视为不可信（除非来自可信服务端）。
- 有状态工具：协议无会话概念，跨调用状态**必须**用显式句柄传递；句柄应不透明、高熵、有界生命周期，且每次调用都要重新校验授权。

### 2.3 stdio 传输

- 客户端启动服务端子进程；服务端从 `stdin` 读、向 `stdout` 写 JSON-RPC 消息。
- 消息以换行分隔，**不得**内嵌换行。
- 服务端**不得**向 `stdout` 写任何非 MCP 消息；日志写 `stderr`。
- 服务端**不得**向 `stdout` 写 JSON-RPC 请求（服务端到客户端的交互改用 `InputRequiredResult`）。
- 取消：客户端发送 `notifications/cancelled`；服务端**应**尽快停止且**不得**再为该请求发消息。
- 关闭：客户端关闭 `stdin`，服务端**应**在 EOF 时及时退出。
- stdio 传输**不应**使用 MCP 授权框架，凭据应从环境获取。

### 2.4 扩展与弃用

- 官方扩展（opt-in，通过能力协商）：**Tasks**（长任务异步执行、轮询 `tasks/get`、客户端输入 `tasks/update`、持久句柄）、Skills over MCP、MCP Apps。
- 多轮请求（MRTR）：服务端返回 `resultType: "input_required"` + `inputRequests` + `requestState`，客户端以**新的请求 id** 重试并携带 `inputResponses`。
- 订阅：`subscriptions/listen` 取代旧的 GET/SSE 与 `resources/subscribe`。
- 已弃用（12 个月最小弃用窗口）：**Roots、Sampling、Logging**；HTTP+SSE 传输；OAuth 动态客户端注册。
- 下一版规范目标日期：2027-03-30。

## 3. 分层：Core API 优先，MCP 为适配器

```text
            ┌─────────────────────────────────────────┐
            │  外部 Agent / 宿主                        │
            └───────────┬─────────────────┬───────────┘
                        │                 │
              MCP (stdio)│                 │CLI / JSON-RPC / Rust API
                        ▼                 ▼
            ┌─────────────────────────────────────────┐
            │  L2 适配器层（薄）                        │
            │  mcp adapter | cli adapter | jsonrpc    │
            └───────────┬─────────────────────────────┘
                        ▼
            ┌─────────────────────────────────────────┐
            │  L2 Core API（工具注册表 + Schema + 权限） │
            │  不含任何协议类型                        │
            └───────────┬─────────────────────────────┘
                        ▼
            L1 智能 / L3 执行 / L4 验证 / L5 证据
```

硬性约束：

1. Core API 的请求/响应类型**不得**出现 MCP 字段（`resultType`、`structuredContent`、`_meta` 等）。
2. MCP 适配器是唯一允许依赖 `rmcp` 的 crate。
3. CLI 与 JSON-RPC 适配器与 MCP 适配器**平级**，共享同一 Core API；任何能力不得只在 MCP 下可用。

## 4. 工具命名与 Schema 约定

- 工具名使用任务给定的 snake_case 名（`project_inspect` 等），符合 `[A-Za-z0-9_.-]` 要求。
- 每个工具的 `inputSchema` 与 `outputSchema` 均使用 JSON Schema 2020-12，由 Rust 类型经 `schemars` 生成，禁止手写漂移。
- 工具 `description` 必须包含**能力边界**声明（例如“依赖关系为名称启发式，非编译器解析”），因为模型会依据描述决策。
- `annotations` 只作为提示，不作为安全依据；权限判定一律由服务端策略引擎执行（见 [SECURITY_MODEL.md](SECURITY_MODEL.md)）。

## 5. 无状态与句柄

由于协议无状态，CodeForge 的跨调用状态必须显式句柄化：

| 句柄 | 来源 | 生命周期 | 校验 |
|---|---|---|---|
| `workspace_id` | `project_inspect` | 进程内缓存 + 可重建 | 每次调用重新解析并校验根路径仍在授权边界内 |
| `transaction_id` | `change_preview` / `change_apply` | 持久化于 `.codeforge/history` | 每次调用重算 `before_hash` |
| `task_id` | `verification_run`（长任务） | 有界 TTL | 每次轮询重验授权 |
| `evidence_id` | 证据引擎 | 与证据存储同生命周期 | 校验哈希 |

句柄必须不透明（UUIDv4）、不可猜测；句柄**不是**能力凭证，每次调用都要独立做权限判定。

> 风险：MCP 无状态模型与“长任务”存在张力。`verification_run` 可能超过单次请求合理时长，需评估 Tasks 扩展（`io.modelcontextprotocol/tasks`）或本地轮询句柄方案——见 §7 决策点 D-3。

## 6. 取消、超时与进度

| 机制 | 规范依据 | CodeForge 义务 |
|---|---|---|
| 取消 | `notifications/cancelled` | 必须在**执行点**响应：进程执行需 kill 进程组，解析需可中断，调度需传播 token |
| 超时 | 客户端实现超时；服务端无标准码 | 每个工具声明默认超时与上限；超时返回工具执行错误并标记 `timed_out` |
| 进度 | `_meta.progressToken` + `notifications/progress` | 长任务（验证、基准、影响分析）必须支持进度 |
| 本地错误 | 规范未分配错误码 | 必须避免与对端错误混淆，使用保留区间外的应用码 |

现状差距（已验证）：`codeforge-scheduler` 的取消只在任务启动前检查（`crates/codeforge-scheduler/src/lib.rs:240-241`），运行中任务不可中止；验证超时只杀直接子进程（`crates/codeforge-verification/src/lib.rs:219`）。这两点必须在 G1 修复，否则无法诚实声明取消语义。

## 7. 需要用户决策的问题

- **D-1（SDK 引入时机）**：`rmcp` 3.13.0 约 5.2 万行 Rust、77 个历史版本、迭代频繁（2026-12-09 发布 3.13.0）。引入它属于依赖变更，按 `AGENTS.md` 需要兼容性证据与授权。选项：(a) G1 直接引入；(b) G1 先实现 Core API + 手工 JSON-RPC stdio 适配器，G2 再评估引入 rmcp。
- **D-2（legacy 兼容）**：是否兼容 `2025-11-25` 及更早的 `initialize` 握手？兼容可扩大宿主覆盖面，但增加测试矩阵；不兼容则旧宿主会以 `-32601/-32602` 失败。**已决定（[ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)）**：只实现 legacy 握手（修订 `2024-11-05`），故 legacy 与 dual-era 客户端可连（dual-era 经 `server/discover` → `-32601` 回落到 `initialize`），**只讲 `2026-07-28` 且不回落的客户端连不上**。原问题的方向反了：不实现 modern 不会让旧宿主失败，只会让新宿主失败。
- **D-3（长任务）**：`verification_run` 采用 Tasks 扩展，还是采用“本地任务句柄 + 轮询工具”方案？前者更标准但依赖扩展协商，后者更简单但需自行定义轮询语义。
- **D-4（Streamable HTTP）**：是否需要远程/多客户端场景？若需要，必须同时设计授权（规范建议 HTTP 传输遵循授权框架，stdio 不遵循）。

## 8. 兼容性验证方法（G1 执行）

1. 用 `rmcp` 官方仓库的 `conformance` 目录核对实现一致性（存在性已验证，内容未核对）。
2. 协议版本协商测试：客户端分别以 `2026-07-28`、`2025-11-25`、未知版本调用，断言错误码与降级行为。**已执行**（`crates/codeforge-mcp/src/lib.rs` 两条回归）：六种客户端声明版本（`2024-11-05`/`2025-06-18`/`2025-11-25`/`2026-07-28`/未知串/缺失）均应答 `2024-11-05` 且**不产生错误**——legacy 语义下服务端只命名它支持的修订，降级行为不是错误码；另钉住 `server/discover` → `-32601` 的时代判定，因为客户端走回落还是重试完全取决于错误码的**可识别性**。见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)。
3. 无状态测试：同一 stdio 进程上交错发送不相关请求，断言结果不互相影响。
4. stdio 纯净性测试：断言 `stdout` 只出现合法 MCP 消息，日志全部走 `stderr`。
5. 取消测试：在工具执行中发送 `notifications/cancelled`，断言进程树被清理且不再产生消息。
6. Schema 测试：对 12 个工具的 `inputSchema`/`outputSchema` 做往返校验，断言与 Rust 类型一致。

> **执行情况（2026-12-14 复核）**：第 2 条已落地（见上）。第 5 条由 `crates/codeforge-mcp/tests/stdio_cancellation.rs` 覆盖（真实子进程、在飞取消、`reason: "cancelled"` 且不计通过）。第 **1/3/4/6** 条**未系统执行**：`rmcp` conformance 目录只核实存在性、内容未核对；无「同一进程交错不相关请求」的无状态测试；stdio 纯净性只在验收脚本里**隐含**（脚本只从 stdout 读 JSON-RPC，未断言 stdout 无其他内容）；12 工具 Schema 未做往返校验。**不得因第 2 条落地而把本节读成全部完成。**

## 9. 未验证事项

- `rmcp` 的实际 API 细节与 feature 组合（仅从 crates.io feature 列表与 README 摘要推断：`server`/`macros`/`transport-io`/`schemars` 存在）。
- 官方 conformance 测试的具体内容与通过标准。
- Tasks 扩展的完整规范（仅从 changelog 摘要了解 `tasks/get`、`tasks/update` 与句柄语义）。
- `rmcp` 与本仓库 MSRV 1.90、`[patch.crates-io] glib`、`deny.toml` 许可策略的实际兼容性（未构建）。
