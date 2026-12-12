# 产品定位（PRODUCT_POSITIONING）

> 状态：G0 架构重置提案，未经实现验证。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 一句话定位

CodeForge 是**独立的、Agent-Native Software Engineering Infrastructure**：
为外部 AI Agent 提供确定性的项目理解、代码智能、工程执行、验证、权限控制与工程证据能力。

## 2. 职责边界

| CodeForge 负责 | 外部 Agent 负责 |
|---|---|
| 确定性解析、枚举、检索、图关系 | 推理、规划、决策 |
| 变更预览、事务、应用、回滚 | 决定改什么、是否改 |
| 验证执行与结果分类 | 判断结果是否可接受 |
| 权限闸门、路径边界、命令策略 | 申请授权、承担意图责任 |
| 证据记录、来源追踪、导出 | 引用证据、生成说明 |

CodeForge **不做**推理，因此**不是** AI Coding Agent；**不提供**编辑器或 IDE 界面；**不把**静态扫描器作为核心产品定位（扫描与规则只是 L1 智能层的一种输入，不是产品终点）。

## 3. 与当前仓库定位的差异（必须显式承认）

当前公开定位（已验证）：

- `README.md:3` — “Project stage: Alpha. Implemented workflows have automated verification; independent installation, upgrade and sustained user validation have not been audited.”
- `README.md:7-9` — “It is for developers who need a small offline engineering tool rather than an IDE or an autonomous coding agent.”
- `README.md:22` — “It is an engineering tool for reviewing and validating changes, rather than an AI coding assistant.”
- `Cargo.toml:21` — workspace description 为 “Local-first, verification-driven, language-aware code transformation runtime”。
- `Cargo.toml:19` — keywords 含 `static-analysis`。

G0 之后的定位变化：

1. **主要使用者**从“人类开发者直接执行 CLI”扩展为“外部 Agent 通过协议调用 + 人类通过 CLI/桌面复核”。这不是新增能力，而是新增**接口面与权限模型**。
2. **静态扫描不再是产品定位**，降级为 L1 的一种证据来源。现有规则、指纹、基线能力保留，但其输出不得再被表述为产品核心价值。
3. **“不是 AI Coding Agent”的声明保持不变且更加强化**：CodeForge 不含模型、不含推理循环、不含提示词工程。

不变的部分：本地优先、离线可用、Apache-2.0、独立仓库、无强制云服务、无强制数据库。

> 决策点：README / Cargo.toml 描述与 keywords 的改写属于公共契约变更，需在 G1 单独授权（见 [RISKS.md](RISKS.md) R-09）。

## 4. 目标用户与使用形态

| 用户 | 形态 | 关键诉求 |
|---|---|---|
| 外部编码 Agent（Claude Code、Codex、Cursor、自研 Agent 等） | MCP（stdio 优先）、JSON-RPC、Rust API | 结构化输入输出、确定性、可取消、权限可判定、错误可自纠 |
| 人类工程师 | CLI、Tauri 桌面（降级维护） | 可读输出、可复核、可回滚 |
| CI / 平台 | CLI（`ci`、`fleet`） | 稳定退出码、机器可读报告、可追溯证据 |

## 5. 价值主张（必须可验证）

1. **确定性**：同一输入与同一工作区状态产生同一输出；不依赖模型、不依赖网络。
2. **可判定**：每个操作有明确的权限等级、能力边界与失败语义；能力缺失必须报告为 `unavailable`，不得静默降级为成功。
3. **可验证**：验证结果区分证据类别，不合并为单一质量分数。
4. **可审计**：每次执行产生含来源（命令、退出码、工具版本、哈希）的证据记录。
5. **可撤销**：写操作在事务内，可预览、可回滚，冲突可检测。

## 6. 明确不做的事（G0–G5 全程）

- 不开发自有 LLM，不绑定模型供应商，不内置提示词策略。
- 不引入强制云服务、强制数据库、强制向量数据库。
- 不把 Tree-sitter 当作完整语义分析方案；语义能力优先来自 LSP、语言原生工具与编译器。
- 不把 MCP 作为内部架构的强制依赖；MCP 只是外部适配器之一。
- 不引入其他个人仓库（Glyphibe、Zakruor、Purqiek 等）作为强制依赖；未来集成只能通过公开协议。
- 不重写 Tauri 桌面应用（降级为维护模式）。
- 不修改 Stable 发行身份（v1.1.1 及既有 tag、签名、发行资产）。

## 7. 成功度量（G0 阶段仅定义，不承诺交付日期）

| 维度 | 度量 | 现状 |
|---|---|---|
| Agent 可用性 | 首批 12 个工具全部具备可执行 Schema、错误类型与权限等级 | 未实现 |
| 确定性 | 同一工作区快照下工具输出可复现（除时间戳字段） | 未验证 |
| 安全 | 路径越界、符号链接逃逸、未授权写入、高危命令四类均有测试覆盖并默认拒绝 | 存在已知缺口，见 [SECURITY_MODEL.md](SECURITY_MODEL.md) |
| 证据 | 每条证据含结构化退出码、工具版本、输出哈希，可重放 | 未实现 |
| 兼容 | Stable v1.1.1 CLI 行为与发行资产不受影响 | 需在 G1 验证 |

## 8. 相关文档

- 架构分层：[ARCHITECTURE.md](ARCHITECTURE.md)
- 模块与 crate 映射：[MODULE_MAP.md](MODULE_MAP.md)
- Agent 接口：[AGENT_INTERFACE.md](AGENT_INTERFACE.md)、[PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md)
- 安全与验证：[SECURITY_MODEL.md](SECURITY_MODEL.md)、[VERIFICATION_MODEL.md](VERIFICATION_MODEL.md)、[EVIDENCE_MODEL.md](EVIDENCE_MODEL.md)
- 决策记录：[adr/ADR-0001-product-boundary.md](adr/ADR-0001-product-boundary.md)
