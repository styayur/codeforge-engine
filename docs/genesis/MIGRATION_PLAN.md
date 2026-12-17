# 迁移计划（MIGRATION_PLAN）

> 状态：G0 提案。**本轮不执行任何代码变更**；所有动作均需在对应阶段获得授权后进行。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 相关：[MODULE_MAP.md](MODULE_MAP.md)、[DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md)、[ROADMAP.md](ROADMAP.md)。

## 1. 原则

1. **行为等价优先**：每个迁移步骤必须可证明不改变对外行为，或明确声明为有意的契约变更并单独授权。
2. **小步可回滚**：单步只做一件事；每步独立可编译、可测试、可回滚。
3. **先加后减**：先建立新模块与适配层，再切换调用方，最后清理旧路径；不在同一步内既新增又删除。
4. **门禁可观测**：每步的通过条件必须是可执行命令或可检查的依赖图断言，不是主观判断。
5. **删除需授权**：删除 crate、模块、公共类型、CLI 子命令、文件格式均属公共契约变更，必须单独授权。

## 2. 全局门禁（每一步都必须满足）

| 门禁 | 命令/检查 |
|---|---|
| 格式 | `cargo fmt --all -- --check` |
| 静态检查 | `cargo clippy --workspace --all-targets -- -D warnings` |
| 测试 | `cargo test --workspace` |
| 依赖图 | `cargo metadata --no-deps` 边集断言：无反向边、无跨层边、无死边（脚本化检查，见 §6） |
| 桌面端 | `pnpm install --frozen-lockfile --dir apps/desktop`；`pnpm --dir apps/desktop run build` |
| 行为等价 | 该步声明的等价性测试（CLI 快照 / JSON 输出对比 / 既有测试全绿） |
| 契约 | 该步若触及公共契约，必须附兼容证据（见 §5） |

> 平台特定验证（Windows 符号链接/UNC/长路径/Job Object、macOS）必须在对应 runner 上执行，不得以单一平台结果代替（见 [SECURITY_MODEL.md](SECURITY_MODEL.md) §12）。

## 3. 阶段总览

| 阶段 | 对应 Roadmap | 主题 | 是否改动代码 |
|---|---|---|---|
| M0 | G0 | 审计 + 架构蓝图（本文档集） | **否** |
| M1 | G1 | 基础层与 Agent 接口骨架 | 是 |
| M2 | G2 | 项目智能与代码智能 | 是 |
| M3 | G3 | 变更智能（预览/事务/影响） | 是 |
| M4 | G4 | 验证与证据重写 | 是 |
| M5 | G5 | 生态与批量编排降级 | 是 |

## 4. 逐阶段迁移动作

### M0（G0，本轮）— 零代码变更

| 动作 | 产物 |
|---|---|
| 全仓审计 | 本目录全部文档 |
| 依赖图实证 | [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md) |
| 目标架构 | [ARCHITECTURE.md](ARCHITECTURE.md) |
| 决策记录 | `adr/ADR-0001…0005` |
| 风险与决策点 | [RISKS.md](RISKS.md) |

不做：改代码、删模块、改公共 API、改 tag/release、合并 PR、升级依赖、改许可证。

### M1（G1）— 基础层 + Agent 接口骨架

目标：在不改变现有对外行为的前提下，建立 L0 与 L2 骨架，并接入一个真实外部 Agent 完成端到端验收。

| 步骤 | 动作 | 门禁 | 回滚 |
|---|---|---|---|
| M1-1 | 新增 `foundation`（路径边界、原子写、哈希、取消令牌、错误基类），**不接入**现有调用方 | 编译 + 新增单元测试 + 现有测试全绿 | 删除新 crate |
| M1-2 | 为 `foundation` 补齐安全测试（PB-01…PB-08、TX-01…TX-03、CN-01…CN-04），Windows/Linux 各自运行 | 测试全绿（双平台） | 同上 |
| M1-3 | 新增 `agent` Core API（工具注册表、输入校验、权限判定入口、超时/取消、结果封装），先包装现有 `CodeForgeEngine` 方法 | 现有行为等价；新 API 有独立测试 | 摘除适配层 |
| M1-4 | 新增 `policy`（六等级判定 + 默认拒绝），先以“全部拒绝 Write/Execute/Publish”上线 | 拒绝路径无副作用测试 | 关闭策略层 |
| M1-5 | 新增 `mcp` 适配器（stdio），仅暴露只读工具（`project_inspect`、`code_search`、`symbol_lookup`、`diagnostics_run` 只读模式） | MCP 协议一致性测试；能力集合与 Core API 对齐 | 移除适配器 |
| M1-6 | 接入 `foundation` 路径边界到 `workspace` 与 `transform`（**这是行为变更**：越界路径由“允许”变为“拒绝”） | 需单独授权 + 兼容证据；破坏性用例显式记录 | 保留旧路径开关仅用于回滚窗口 |
| M1-7 | 接入原子写与历史完整性哈希到 `transform` | 崩溃一致性测试；`undo` 兼容测试 | 回退到旧写入路径 |
| M1-8 | 取消令牌接入 L1 解析与 L3 进程执行；进程组/Job Object 终止 | CN-01…CN-04、CE-07 双平台 | 回退 |
| M1-9 | 端到端验收：真实外部 Agent 经 MCP 完成“理解项目 → 检索 → 只读诊断 → 生成计划”，不写盘 | [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) G1 条目 | — |

M1 明确不做：不暴露 `change_apply`；不引入 LSP；不重写 `verification` 判定语义；不改动 CLI 既有子命令行为。

### M2（G2）— 项目智能与代码智能

| 步骤 | 动作 | 门禁 |
|---|---|---|
| M2-1 | `project` 模块：构建系统/包管理器/入口/测试布局/工具链可用性 | 与现有 `ProjectDetector` 输出等价性测试 |
| M2-2 | `parser` 从 `codeforge-engines` 拆出（grammar、语法事实、解析超时/取消） | 现有语言 fixture 测试全绿 |
| M2-3 | `semantic` 端口 + `TreeSitterHeuristic` 实现（显式标注启发式），符号/引用输出带 provenance | 现有符号测试等价；新增“不得表述为语义事实”断言 |
| M2-4 | ~~引入 import/use/require 解析，使 `dependency_trace` 从 `unavailable` 变为可用~~ **语法级部分已在 G1 提前落地**（[ADR-0009](adr/ADR-0009-dependency-analysis.md)：Rust/Python/JavaScript/TypeScript/Go/Java/C 的导入声明解析 + 清单包依赖，覆盖率与限制随结果返回）。**本步骤余项**：语义层解析（LSP/编译器前端）、跨 crate 与别名解析、再导出链、宏与构建期生成代码 | 已交付部分：每语言语料夹具测试 + 不支持语言显式清单（`coverage.unsupported_files`）+ `limits` 非空断言。余项：至少一个语言端到端语义可用 |
| M2-5 | `graph` 拆分（依赖图/影响图/上限与 `truncated`） | 与现有 `impact_*` 输出等价 |
| M2-6 | 评估 `LspProvider`（G2 内是否落地取决于语言覆盖成本，见 [RISKS.md](RISKS.md)） | 至少一个语言端到端可用 |
| M2-7 | `codeforge-diagnostics` 合并入 `parser`/`semantic` 输出层 | 聚合/去重行为等价测试 |

### M3（G3）— 变更智能

| 步骤 | 动作 | 门禁 |
|---|---|---|
| M3-1 | `transform` 接入事务完整性（TX-01…TX-07）、并发检测（CM-01…CM-05）、工作区级锁 | 崩溃/并发测试 |
| M3-2 | `change_preview` / `change_apply` 工具上线（需 Write 授权 + 证据） | 权限拒绝无副作用；越界拒绝 |
| M3-3 | 规则安全性加固：移除/降级会产生错误改写的“safe”修复（现状 `GO-PERFORMANCE-001` 等） | 规则级安全语料测试（见 [RISKS.md](RISKS.md)） |
| M3-4 | `impact_analyze` 上线 | 深度/节点上限与 `truncated` 测试 |
| M3-5 | git 读写分离：L1 只读；写操作移入 L3 并要求 `Publish` | CE-08 测试 |

### M4（G4）— 验证与证据重写

| 步骤 | 动作 | 门禁 |
|---|---|---|
| M4-1 | 验证器注册表 + 显式计划（VP-01…VP-06） | 计划/结果一致性测试 |
| M4-2 | 结构化结果（退出码、工具版本、cwd、env 摘要、输出哈希、隔离级别） | VR-06、VR-07 |
| M4-3 | 判定语义重写（VG-01…VG-06），移除 `accepted()` 单点闸门 | VR-02、VR-03、VR-12、VR-13 |
| M4-4 | `evidence` 单一所有者：记录模型、哈希链、manifest、原子写 + fsync | EVT-01…EVT-14 |
| M4-5 | 脱敏管道（SR-01…SR-04、ER-09…ER-11） | EVT-10 |
| M4-6 | 单仓库路径也产生证据（CLI/desktop） | EVT-14 |
| M4-7 | `baseline` 指纹算法修复（行号漂移、路径大小写） | 回归语料测试 |
| M4-8 | `benchmark` 补环境记录与历史对比 | 可重复性测试 |

### M5（G5）— 生态与批量编排

| 步骤 | 动作 | 门禁 |
|---|---|---|
| M5-1 | `fleet` 降级为批量编排：单仓库操作必须经 `agent` + `policy`，移除自带闸门与重复实现 | 行为等价 + 闸门唯一性断言 |
| M5-2 | 死依赖清理（`core → plugin`、`core → scheduler`）：接入或删除，需授权 | 依赖图断言 |
| M5-3 | `core::ai`、`protocol::TaskRecord`/`TaskStatus`、`protocol::EvidenceLevel`、`engines/*/engine.toml` 处置（需授权） | `core::ai`/`plugin`/`scheduler`/`engine.toml`/`TaskRecord` 已删（`e723372`/`737a99f`/`c79a3c5`/`a37666f`/`d591cb4`）；余 `EvidenceLevel` 待处置（阻塞 G4） |
| M5-4 | JSON-RPC 适配器、Streamable HTTP（按需） | 能力集合对齐测试 |
| M5-5 | 桌面端维护模式：只跟随 Core API，不新增能力 | 桌面端构建与既有功能回归 |

## 5. 兼容策略

| 对象 | 策略 |
|---|---|
| CLI 行为（v1.1.1） | M1–M3 期间保持子命令、参数、退出码、JSON 字段不变；新增字段只增不改；破坏性变更必须单独授权并提供迁移说明 |
| 协议类型（`codeforge-protocol`） | 新增字段使用 `#[serde(default)]`；新增枚举变体属**破坏性变更**（Rust 穷尽匹配 + JSON 校验），必须单独授权（见 [RISKS.md](RISKS.md)） |
| 文件格式（`.codeforge/history`、`baseline`、`fleet` 报告） | 引入 `schema_version`；读旧写新；提供一次性升级命令；不得静默重写既有文件 |
| 发行标识 | 不改 Stable Tag/Release；不覆盖既有 release 资产；不 force-push |
| 依赖 | 不做大规模升级；新增依赖需说明来源、许可证、离线可用性 |

## 6. 依赖图门禁（建议实现）

在 CI 增加一个只读检查脚本（属 M1 范围，需授权）：

1. 解析 `cargo metadata --no-deps --format-version 1` 的边集。
2. 断言：无环；每个 crate 的层号单调（禁止反向与跨层）；适配器 crate 不得直接依赖 L3–L5 实现 crate。
3. 断言：无死边（声明依赖但零 `.rs` 引用的 crate），除非在白名单中并注明原因。
4. 断言：`protocol` 不依赖任何 L1–L5 crate。
5. 失败即阻断，不使用警告模式。

## 7. 风险与回滚

| 风险 | 缓解 |
|---|---|
| 路径边界接入导致既有工作流失败（越界路径由允许变拒绝） | 先只读模式运行并收集拒绝样本，再切换；保留回滚窗口 |
| 原子写/锁引入性能回退 | 基准对比（`codeforge-benchmark` 需先修复环境记录） |
| 取消与进程组终止在 Windows 上行为差异 | 双平台测试 + Job Object 实现先行验证 |
| 协议枚举扩展破坏外部消费者 | 单独授权 + 兼容测试 + 版本字段 |
| 迁移期双实现漂移 | 每步完成后立即删除旧路径（先加后减），不长期并存 |

## 8. 未验证事项

- 未验证各阶段拆分的编译边界与循环风险（未实现）。
- 未验证 `codeforge-diagnostics` 合并后的行为等价性。
- 未验证删除 `core::ai`、`TaskRecord`、`EvidenceLevel`、`engine.toml` 是否影响 `docs/`、`scripts/`、`benchmarks/`、`apps/` 中的非 Rust 引用（仅确认 crates 内 `.rs` 零引用）。
- 未评估 M1-6（路径边界接入）对现有用户工作流的实际影响面。
- 未验证引入 `rmcp` 后的离线构建可行性（本机无网络验证条件，见 [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md)）。
