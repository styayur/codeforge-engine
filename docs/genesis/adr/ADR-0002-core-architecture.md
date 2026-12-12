# ADR-0002：核心架构（六层单向分层）

- 状态：**提议（G0）**，未生效
- 日期：2026-12-12
- 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`
- 关联：[ARCHITECTURE.md](../ARCHITECTURE.md)、[MODULE_MAP.md](../MODULE_MAP.md)、[DEPENDENCY_GRAPH.md](../DEPENDENCY_GRAPH.md)、[MIGRATION_PLAN.md](../MIGRATION_PLAN.md)

## 背景

现状（已验证）：

- `codeforge-core` 是枢纽：2896 行（单文件 `lib.rs` 1426 行），同时承担门面、外部进程编排（`:645-717`）、两套 JSON 解析器（`:953-1180`）、9 语言验证计划启发式（`:719-910`）、基准命令探测（`:912-940`）、语法校验（`:1209-1288`）、git 分支同步（`:1312`）。
- `codeforge-fleet` 绕过 core 门面直接使用下层 crate，并重复实现 git 分支同步、诊断→变换转换、sandbox→preview→apply→verify 流程。
- 死依赖：`core → plugin`、`core → scheduler` 声明但全仓 `.rs` 零引用。
- 无接口层、无策略层、无证据层、无观测层；协议类型无版本字段（仅 `BaselineFile` 有 `schema_version`）。
- 现状依赖图为 DAG，`protocol` 为唯一底层，**这一点应保留**。

## 决策

1. 采用六层单向分层：**L0 Foundation → L1 Intelligence → L2 Agent Interface → L3 Execution → L4 Verification → L5 Evidence**；禁止反向与跨层依赖，同层允许横向依赖。
2. 目标逻辑模块：`foundation`、`protocol`、`observability`、`workspace`、`git`、`parser`、`semantic`、`graph`、`project`、`agent`、`mcp`、`cli`、`jsonrpc`、`execution`、`transform`、`verification`、`policy`、`evidence`、`baseline`、`benchmark`、`fleet`。
3. **模块是逻辑模块，不强制一模块一 crate**；物理 crate 划分以降低耦合与编译面为准（建议见 MODULE_MAP §5）。
4. `agent` 是唯一对外门面（Core API）；`mcp`/`cli`/`jsonrpc` 为**平级适配器**，仅依赖 `agent` + L0，不得直接依赖 L3–L5 实现。
5. `semantic` 必须定义为端口（`SemanticProvider`），至少两个实现：`TreeSitterHeuristic`（标注启发式）与 `LspProvider`；输出携带 provenance。
6. `policy` 为权限判定的**单一判定点**；`evidence` 为证据的**单一所有者**；`observability` 契约化 span 与关联 ID。
7. **协议版本化**：`Patch`、`TransactionRecord`、`EvidenceBundle`、`FleetRunSummary`、`ToolResult` 等线上格式必须带 `schema_version`；变更需兼容测试。
8. 迁移顺序：先建 `foundation` 与 `agent`（不改对外行为），再接入适配器，再拆 L1，最后重写 L4/L5 与降级 fleet。

## 理由

- 枢纽过载与重复实现是现状最主要的技术债来源；单向分层可在编译期阻断回流。
- 先加后减的迁移顺序可在不破坏 v1.1.1 行为的前提下建立新结构。
- 端口化语义层是“Tree-sitter 不等于语义”这一事实的必然要求。
- 协议版本字段是跨版本兼容与审计的前提。

## 后果

- 迁移期会短暂存在双实现；必须“每步完成后立即删除旧路径”，避免漂移。
- 需要新增依赖图门禁（CI 只读检查脚本）以保证分层不被破坏。
- `fleet` 必须降级为批量编排，闸门不得在 fleet 内另立一套。
- 协议版本字段的引入属于线上格式变更，需要兼容证据。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 保持现有 crate 划分，仅在 core 内分模块 | 无法阻断 fleet 绕过门面，也无法建立策略/证据单一所有者 |
| 一模块一 crate | 编译单元与依赖面过大，迁移成本高 |
| 以 MCP 作为内部核心协议 | 违反“不得将 MCP 变成内部强制依赖”的约束，且会使 CLI/JSON-RPC 能力对齐困难 |
| 立即删除 `plugin`/`scheduler`/`core::ai` | 属公共契约变更，需单独授权（见 RISKS D-07/D-08/D-09） |

## 未验证

- 拆分后的编译边界与循环风险未验证（未实现）。
- `codeforge-diagnostics` 合并后的行为等价性未验证。
- 依赖图门禁脚本的具体实现未验证。
