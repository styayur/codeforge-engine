# Genesis 路线图（ROADMAP）

> 当前接口见 [Genesis 迁移指南](INTEGRATION.md) 及 [验收矩阵](ACCEPTANCE_MATRIX.md) 为准；下列各阶段设计表保留原始目标。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 相关：[MIGRATION_PLAN.md](MIGRATION_PLAN.md)、[ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md)、[RISKS.md](RISKS.md)。

## 0. 总体约束（所有阶段适用）

- Rust 核心；本地优先；无自有 LLM；无模型厂商锁定；无强制云服务；无默认数据库；无强制向量库。
- Tree-sitter 仅作语法层；语义优先使用 LSP / 语言原生工具 / 编译器。
- MCP 是**外部接口**，不是内部核心协议；不得成为内部强制依赖。
- 不引入其他个人仓库作为强制依赖。
- 保留可复用的既有工程成果；Tauri 桌面端降级为维护模式，G0 不重写。
- 不合并不同证据类别为统一质量分数。
- 发行标识（Stable Tag/Release）不受影响；不 force-push；不删除审计证据。

## 当前交付状态

| 阶段 | 状态 | 已交付与边界 |
|---|---|---|
| G0 | COMPLETED | 架构重置文档和 G0.1 主要整改已交付；不表示风险登记表已清零。 |
| G1 | COMPLETED（限定） | 八条通过：Windows x64、Codex 0.174.0、`07dec52` Windows MSVC 演练归档；宿主 `turn/interrupt` 已验，其他客户端及键盘/控制台未验。正式归档的程序化复验单独记录。 |
| G2 | PARTIALLY_COMPLETED | 项目结构、语法树、语法符号索引和导入/清单依赖已支持；不等于编译器/LSP 语义解析。 |
| G3 | PARTIALLY_COMPLETED | 有预览、受控写入、事务历史及 CLI/核心撤销；MCP 无 undo，影响分析不是任意语义重构安全承诺。 |
| G4 | PARTIALLY_COMPLETED | 有计划、细粒度验证结果、会话关联与可复核导出；依赖 #104 的独立增量实现 path 工件的持久到期规则、按次授权清理、失败重启重试与共享引用保护，原生结果见 EXECUTION_STATE。默认凭据脱敏、跨 sink/适配器判定及所有崩溃恢复仍未闭合。 |
| G5 | PARTIALLY_COMPLETED | CLI/MCP/fleet 等接口已存在；独立第三方 Engine SDK 示例、协商与隔离尚未据实验收。 |

## G0 — 架构重置

| 项 | 内容 |
|---|---|
| 目标 | 建立可靠、可执行、可审查的架构蓝图；完成源码级审计；不做代码变更 |
| 交付物 | `docs/genesis/` 全部文档 + `docs/genesis/adr/ADR-0001…0005` |
| 依赖 | 远端 `main` 最新 SHA 作为唯一审计基线 |
| 技术选择 | 无（纯文档） |
| 测试策略 | 结论逐条回溯源码/测试；本地可执行验证命令实际运行并如实记录 |
| 验收 | [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) §G0 |
| 风险 | 审计遗漏、结论未验证即写入文档 |
| 非目标 | 任何代码改动、模块删除、公共 API 变更、发布、依赖升级、许可证变更 |

## G1 — Agent 基础

| 项 | 内容 |
|---|---|
| 目标 | 让**真实外部 Agent** 通过 MCP 在本地完成一次端到端只读工程任务，并具备可测试的权限与边界 |
| 交付物 | `foundation`（路径边界/原子写/哈希/取消）、`agent` Core API、`policy`（六等级 + 默认拒绝）、`mcp` stdio 适配器、只读工具首批（`project_inspect`、`code_search`、`symbol_lookup`、`diagnostics_run` 只读模式）、`verification_plan`（仅计划，不执行外部命令）、端到端验收记录 |
| 依赖 | G0 文档；`rmcp` 引入需单独授权（见 [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md) D-1） |
| 技术选择 | 现有为手写 legacy-only stdio；`rmcp` 是候选，采用前须验证兼容性；stdio 传输；JSON Schema 2020-12；Core API 与 MCP 解耦 |
| 测试策略 | 单元测试（边界/取消/权限）+ 协议一致性测试 + 双平台安全用例 + **真实 Agent 端到端脚本** |
| 验收 | 见下 §G1 验收 |
| 风险 | 路径边界接入属行为变更；`rmcp` 离线构建；协议版本漂移 |
| 非目标 | 不暴露 `change_apply`；不引入 LSP；不重写验证判定；不改变 CLI 既有行为；不做语义分析增强 |

### G1 端到端验收（真实外部 Agent）

必须满足以下全部条件，且过程留证：

1. 由**真实外部 Agent**（非本仓自研 Agent、非 mock）通过 MCP stdio 连接本仓提供的 server。
2. Agent 自主完成：读取工具清单 → 选择工具 → 传入参数 → 解析结构化结果 → 处理错误信封。
3. 任务至少覆盖：`project_inspect`（理解项目）、`code_search`（定位代码）、`symbol_lookup`（符号）、`diagnostics_run`（只读诊断）、`verification_plan`（生成计划）。
4. 至少一次触发**权限拒绝**（例如请求 `Execute` 级工具），且验证拒绝发生在任何副作用之前。
5. 至少一次触发**能力边界**（例如不受支持的语言被计入 `coverage.unsupported_files` 并触发 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE`、裸外部包名记 `reason: external_package`、以符号名当依赖选择子被 `CF_ANALYSIS_INVALID_QUERY` 拒绝），且 Agent 能据此调整计划。本条原以「`dependency_trace` 返回 `unavailable`」为例，该例已随 [ADR-0009](adr/ADR-0009-dependency-analysis.md) 实施失效：边界现在是**逐文件/逐说明符**的显式降级与拒绝，不再是整工具恒不可用。
6. 至少一次触发**取消**（`notifications/cancelled`），且无残留进程、无副作用。
7. 全程不写工作区；工作区文件哈希集合前后一致。
8. 产出验收记录：工具调用序列、请求/响应样本、错误样本、证据引用、未验证项。

> 未完成上述任一条，G1 不得宣称达成。

## G2 — 项目智能

| 项 | 内容 |
|---|---|
| 目标 | 从“语法启发式”升级为“可声明来源的项目理解”，并首次提供真实依赖追踪 |
| 交付物 | `project`（项目模型）、`parser`（语法事实 + 超时/取消）、`semantic` 端口 + `TreeSitterHeuristic`（带 provenance）、import/use/require 解析、`graph`（依赖/影响 + 上限与 `truncated`）、`codeforge-diagnostics` 合并 |
| 依赖 | G1 的 `foundation` 与 Core API |
| 技术选择 | Tree-sitter 作语法层；LSP 作语义层（`LspProvider`，落地范围见 RISKS）；不引入向量库 |
| 测试策略 | 语言语料测试（每语言正/反例）、provenance 断言、上限与截断测试、与旧输出等价性测试 |
| 验收 | `dependency_trace` 对支持语言返回真实依赖链；不支持语法显式 `unavailable`；启发式结果不得被表述为语义事实 |
| 风险 | 语言覆盖成本；LSP 进程管理与取消；启发式与真实语义混淆 |
| 非目标 | 不做全语言 LSP；不做跨仓库语义；不做向量检索 |

> **G1 已提前交付的部分（[ADR-0009](adr/ADR-0009-dependency-analysis.md)）**：`dependency_trace` 与 `project_map` 的**语法级**导入解析已落地——Rust/Python/JavaScript/TypeScript/Go/Java/C 七种语言的 `import`/`use`/`#include`/`require` 声明解析到工作区真实文件（Go 为包目录），清单依赖独立成 `manifest_dependency` 边，覆盖率与 10 条限制随结果强制返回，`capability.level` 为 `syntax`/`heuristic` 且永不为 `semantic`。本行验收中**仍属 G2 的部分**是语义层：LSP/编译器前端、跨 crate 与别名解析、再导出链、宏与构建期生成代码。不支持语言不再整体返回 `unavailable`，而是逐文件计入 `coverage.unsupported_files` 并触发 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE`——这是有意的口径变更，不是回归。

## G3 — 变更智能

| 项 | 内容 |
|---|---|
| 目标 | 让变更从“预览/应用”升级为“可验证、可回滚、可审计的事务” |
| 交付物 | `transform` 事务完整性（原子写、锁、并发检测、历史完整性哈希）、`change_preview`/`change_apply`/`impact_analyze` 工具、规则安全性加固、git 读写分离 |
| 依赖 | G1 权限层 + G2 影响分析 |
| 技术选择 | temp + fsync + rename；工作区级锁；`before_hash`/`after_hash` 复核；git 写操作要求 `Publish` |
| 测试策略 | 崩溃一致性、并发竞态、越界拒绝、规则安全语料、双平台 |
| 验收 | 任何成功写入必有事务 + 证据；篡改历史被检测；越界路径被拒绝；`safe` 修复不得产生错误改写 |
| 风险 | 规则误改写（现状已存在）；锁引入死锁/性能回退 |
| 非目标 | 不做自动合并冲突解决；不做跨仓库事务 |

## G4 — 验证与证据

| 项 | 内容 |
|---|---|
| 目标 | 验证结果与证据成为可复核的一等公民；消除“缺失即通过” |
| 交付物 | 验证器注册表 + 显式计划、结构化结果、判定语义重写（移除 `accepted()` 单点闸门）、`evidence` 单一所有者（记录模型、哈希链、manifest、fsync）、脱敏管道、`baseline` 指纹修复、`benchmark` 环境记录 |
| 依赖 | G1 权限与取消 + G3 事务 |
| 技术选择 | 哈希链（必需）+ 签名（可选）；追加式不可变存储；导出时校验并标注 `verified`/`unverified` |
| 测试策略 | EVT-01…EVT-14、VR-01…VR-16；双平台进程树终止 |
| 验收 | 缺失类别显式列出；证据可校验；单仓库路径也产生证据；不得出现统一质量分数 |
| 风险 | 协议枚举扩展（破坏性）；证据体积增长；脱敏误伤 |
| 非目标 | 不引入外部数据库；不做云端证据存储 |

## G5 — 生态

| 项 | 内容 |
|---|---|
| 目标 | 批量编排与多适配器对齐；清理死依赖；稳定对外契约 |
| 交付物 | `fleet` 降级为批量编排（复用 `agent` + `policy`）、JSON-RPC 适配器、（按需）Streamable HTTP、死依赖与占位模块处置、桌面端维护模式对齐 |
| 依赖 | G1–G4 |
| 技术选择 | 适配器平级；能力集合对齐测试；不引入强制内部 MCP 依赖 |
| 测试策略 | 三适配器能力集合对齐；fleet 行为等价；依赖图门禁 |
| 验收 | 无死边；无重复闸门；适配器不得绕过策略层 |
| 风险 | fleet 行为漂移；删除公共类型的外部影响 |
| 非目标 | 不做插件执行系统（除非另行授权）；不做多租户/云服务 |

## 阶段间门禁

| 门禁 | 说明 |
|---|---|
| 上一阶段验收未达成 | 不得开始下一阶段 |
| 存在未授权的破坏性变更 | 不得合并 |
| 安全用例未在双平台运行 | 相关能力不得宣称可用 |
| 证据缺失 | 不得将“未验证”表述为“通过” |

## 未验证事项

- 各阶段工期与资源未评估（本轮不做排期）。
- `rmcp` 与本仓 MSRV（1.90）/ edition 2024 的兼容未实测。
- G2 的 LSP 语言覆盖范围未确定。
- G5 是否保留 `codeforge-plugin` 已决策删除（`737a99f`，见 [RISKS.md](RISKS.md) D-07）。
