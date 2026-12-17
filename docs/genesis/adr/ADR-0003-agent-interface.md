# ADR-0003：Agent 接口（Core API 优先，MCP 为首选外部适配器）

- 状态：**提议（G0）**，未生效
- 日期：2026-12-12
- 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`
- 关联：[AGENT_INTERFACE.md](../AGENT_INTERFACE.md)、[PROTOCOL_DESIGN.md](../PROTOCOL_DESIGN.md)、[ROADMAP.md](../ROADMAP.md) §G1、[RISKS.md](../RISKS.md) D-02…D-05

## 背景

- 仓库内**不存在**任何 Agent 接口实现：无 MCP、无 JSON-RPC、无 stdio 协议（全仓 grep 仅命中 `std::process::Stdio` 与一个 `.mjs` 脚本）。
- 现有对外形态只有 CLI（20 个顶层子命令）与 Tauri 桌面端；桌面端把全部错误降级为字符串（`apps/desktop/src-tauri/src/lib.rs` 等 15 处），CLI 退出码由错误文案子串匹配决定（`crates/codeforge-cli/src/main.rs:484-499`）。
- 无取消通道：`codeforge-scheduler` 零引用；验证超时只杀直接子进程。
- JSON 输出无 schema/版本信封。

## 决策

1. **先设计统一 Core API（`agent`），再设计 MCP 适配器**；Core API 不得出现任何 MCP 字段。
2. MCP 是**首选外部接口**，但只是**平级适配器**之一；`cli` 与 `jsonrpc` 同级。**MCP 不得成为内部强制依赖**。
3. 首批 12 个工具：`project_inspect`、`project_map`、`code_search`、`symbol_lookup`、`dependency_trace`、`impact_analyze`、`diagnostics_run`、`change_preview`、`change_apply`、`verification_plan`、`verification_run`、`evidence_export`。每个工具必须声明：用途、输入/输出 Schema、错误类型、权限等级、超时/取消行为、执行证据、能力边界。
4. 统一结果信封：成功 `{ schema_version, request_id, tool, ok, data, capability, warnings, truncated, evidence }`；错误 `{ code, kind, message, retryable, details }`；错误码命名空间 `CF_PATH_*` / `CF_POLICY_*` / `CF_WORKSPACE_*` / `CF_ANALYSIS_*` / `CF_CHANGE_*` / `CF_VERIFY_*` / `CF_EVIDENCE_*`。
5. **无隐式会话**：句柄显式传递（`workspace_id`、`transaction_id`、`task_id`、`evidence_id`）；句柄不是能力凭证；授权不跨调用继承。
6. **能力边界必须随结果返回**；能力缺失必须显式 `unavailable`，不得静默降级为成功。本条原以 `dependency_trace` 为例（当时全仓无 import 解析）；该例已被 [ADR-0009](ADR-0009-dependency-analysis.md) 的实施取代——现在它返回真实语法级边，`unavailable` 不再是它的口径。规则本身不变：**任何**能力缺失仍须显式标注，部分能力须随结果返回 `coverage`/`limits`，不得静默降级为成功。
7. 传输：初期仅 **stdio**；Streamable HTTP 延后（决策 D-05）。
8. 协议依据：MCP revision `2026-07-28`（JSON-RPC 2.0；无状态、每请求 `_meta`；必须实现 `server/discover`；结果携带 `resultType`；工具名 1–128 字符 `[A-Za-z0-9_.-]`；`tools/list` 需 `ttlMs` + `cacheScope`；stdio 为行分隔 JSON、stdout 仅 MCP 消息、日志走 stderr、不得向 stdout 写 JSON-RPC 请求；取消用 `notifications/cancelled`；关闭通过关闭 stdin）。详见 [PROTOCOL_DESIGN.md](../PROTOCOL_DESIGN.md) §2。**实施现状（2026-12-14 复核）**：本条是 G0 的**目标**修订，不是实现事实——`codeforge-mcp` 是 **legacy-only @ `2024-11-05`**，未实现 `server/discover`、未校验每请求 `_meta`；`tools/list` 虽已发出 `resultType`/`ttlMs`/`cacheScope`，但那三项**不构成** modern 时代的证据。见 [ADR-0008](ADR-0008-mcp-protocol-version-support.md)。
9. SDK：`rmcp` 3.13.0 为官方 Rust SDK，但其引入属依赖变更，需兼容性证据与授权（决策 D-02）；G1 可先实现 Core API + 手工 JSON-RPC stdio 适配器。
10. 首批**只暴露只读工具**；`change_apply` 在 G1 不得暴露（路径边界、事务完整性未修复）。

## 理由

- 若先做 MCP，接口会被 MCP 语义（`_meta`、`resultType`、扩展协商）污染，导致 CLI/JSON-RPC 能力无法对齐。
- 统一错误信封是三适配器一致映射的前提，也是消除“桌面端错误降级为字符串”“CLI 退出码靠文案匹配”的必要条件。
- 无隐式会话与显式句柄是权限可判定与证据可关联的前提。
- 只读优先可让 G1 在不引入写入风险的情况下完成真实 Agent 端到端验收。

## 后果

- 需要新增 `agent`、`mcp`（及后续 `jsonrpc`）crate；`cli` 需逐步改为 `agent` 的适配器（行为保持 v1.1.1 兼容）。
- 12 个工具中多个在现状下只能返回 `unavailable` 或降级能力，必须如实标注。
- 协议版本兼容矩阵需要测试（2026-07-28 与 legacy `initialize` 的取舍见 D-03）。**已由 [ADR-0008](ADR-0008-mcp-protocol-version-support.md) 接管**：定为 legacy-only @ `2024-11-05`，并以「时代判定」回归（`server/discover` → `-32601`）钉住回落路径；真实客户端行为仍未验证。
- 长任务（`verification_run`）与 MCP 无状态模型存在张力，需选择 Tasks 扩展或本地句柄轮询（D-04）。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 直接以 MCP 作为内部核心协议 | 违反“不得将 MCP 变成内部强制依赖”，且 CLI/JSON-RPC 能力对齐困难 |
| 仅提供 CLI，不提供 MCP | 与“Agent-Native”定位冲突；外部 Agent 需要结构化、可发现、可取消的接口 |
| 首批即暴露写工具 | 路径边界与事务完整性缺口未修复，违反默认拒绝原则 |
| 自研 JSON-RPC 框架并长期维护 | 官方 SDK 与规范演进更快；自研仅作为 G1 过渡方案 |

## 未验证

- `rmcp` 3.13.0 与本仓 MSRV 1.90 / edition 2024 的兼容性与离线构建未验证。**现状**：D-02 已决定 G1 先自实现手工 JSON-RPC stdio 适配器，`crates/codeforge-mcp/Cargo.toml` 与 `Cargo.lock` 中**均无 `rmcp`**，故本条目前是「未引入、未验证」而非「已引入待验证」。
- 目标 Agent 客户端对 2026-07-28（无 `initialize` 握手）的支持情况未验证。**现状（[ADR-0008](ADR-0008-mcp-protocol-version-support.md)）**：本服务是 legacy-only，按规格兼容矩阵 **Modern × Legacy = 失败**——只讲 `2026-07-28` 且不回落的客户端**当前连不上**；dual-era 客户端可经 `server/discover` → `-32601` 回落到 `initialize`。该回落路径是按规格文本推断，**未用真实客户端实测**。
- 12 个工具的 Schema 尚未经过真实 Agent 试用验证（属 G1 验收内容）。
