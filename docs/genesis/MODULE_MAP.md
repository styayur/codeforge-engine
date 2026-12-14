# 模块映射（MODULE_MAP）

> 状态：G0 提案。**本轮不执行任何代码变更**，仅给出保留/合并/拆分/废弃方案与依据。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 现状 crate 清单（已验证）

| Crate | 行数 | 内部依赖 | 消费者 | 判定 |
|---|---|---|---|---|
| `codeforge-protocol` | 2115 | 无 | 全部 | **保留并拆分** |
| `codeforge-core` | 2896 | 10 个 | fleet, cli, desktop | **拆分** |
| `codeforge-engines` | 2166 | protocol | core, fleet | **拆分** |
| `codeforge-fleet` | 4512 | core+4 | cli, desktop | **拆分** |
| `codeforge-cli` | 1846 | core, baseline, fleet, protocol | 终端 | **保留为适配器** |
| `codeforge-baseline` | 1211 | protocol | cli, desktop | **保留（移入 L5）** |
| `codeforge-transform` | 421 | protocol | core, fleet, desktop | **保留并加固** |
| `codeforge-verification` | 399 | protocol | core, fleet, benchmark | **保留并重写语义** |
| `codeforge-workspace` | 361 | protocol | core | **保留并加固** |
| `codeforge-scheduler` | 348 | 无 | **无（零引用）** | **废弃或接入** |
| `codeforge-git` | 242 | protocol | core, fleet | **拆分（读写分离）** |
| `codeforge-plugin` | 240 | protocol | **无（零引用）** | **废弃或接入** |
| `codeforge-benchmark` | 186 | protocol, verification | core | **保留（移入 L5）** |
| `codeforge-diagnostics` | 138 | protocol | core | **合并** |
| `codeforge-desktop`（Tauri） | Rust 277 + TS 1524 | baseline, core, fleet, protocol, transform | 终端 | **维护模式** |

## 2. 目标模块与来源映射

| 目标模块 | 层 | 来源 | 处置 |
|---|---|---|---|
| `foundation` | L0 | 新增 + `workspace` 的路径/哈希逻辑 + `transform` 的原子写 | **新建**（现状无等价物） |
| `protocol` | L0 | `codeforge-protocol` | 保留；新增版本字段、错误信封、证据类别；移除未使用类型 |
| `observability` | L0 | 新增（现状直接用 `tracing`） | **新建** |
| `workspace` | L1 | `codeforge-workspace` | 保留；路径边界下沉到 `foundation` |
| `git`（只读） | L1 | `codeforge-git` 的查询部分 | 拆分 |
| `parser` | L1 | `codeforge-engines` 的 grammar/解析部分 | 拆分 |
| `semantic` | L1 | `codeforge-engines::context` + `codeforge-core::context` 的符号/引用 | 拆分 + 新增 LSP 端口 |
| `graph` | L1 | `codeforge-core::context` 的图与影响分析 | 拆分 |
| `project` | L1 | 新增（现状散落在 `core` 的语言/工具链探测与 `workspace` 的 profile） | **新建** |
| `agent` | L2 | 新增 | **新建（Core API）** |
| `mcp` | L2 | 新增 | **新建（适配器）** |
| `cli` | L2 | `codeforge-cli` | 保留为适配器；行为兼容 v1.1.1 |
| `jsonrpc` | L2 | 新增 | **新建（适配器）** |
| `execution` | L3 | `codeforge-verification` 的进程执行部分 + `codeforge-scheduler`（若接入） | 拆分 |
| `transform` | L3 | `codeforge-transform` | 保留并加固（原子写、边界校验、历史完整性） |
| `verification` | L4 | `codeforge-verification` 的编排部分 + `codeforge-core` 的验证计划启发式 | 拆分 + 重写判定语义 |
| `policy` | L4 | 新增（现状散落在 CLI 参数与 fleet 策略） | **新建** |
| `evidence` | L5 | 新增 + `codeforge-fleet::evidence` + `protocol::EvidenceBundle` | **新建** |
| `baseline` | L5 | `codeforge-baseline` | 保留；指纹算法需修复 |
| `benchmark` | L5 | `codeforge-benchmark` | 保留；补环境与统计 |
| — | — | `codeforge-diagnostics`（138 行聚合） | **合并入 `parser`/`semantic` 输出层** |
| — | — | `codeforge-plugin` | **废弃或接入**（见 §4） |
| — | — | `codeforge-scheduler` | **废弃或接入**（见 §4） |
| `fleet` | L2/L3 编排 | `codeforge-fleet` | **降级为 CLI/适配器之上的批量编排**，必须复用 `agent` 与 `policy`，不得自带闸门 |

> 说明：目标模块是**逻辑模块**，不强制一模块一 crate。实际 crate 划分建议见 §5。

## 3. 关键拆分依据（已验证）

### 3.1 `codeforge-core` 必须拆分

证据：`crates/codeforge-core/src/lib.rs`（1426 行）同时容纳：门面 API、ruff/clippy 进程编排（`:645-717`）、两套 JSON 解析器（`:953-1180`）、9 语言验证计划启发式（`:719-910`）、基准命令探测（`:912-940`）、语法校验（`:1209-1288`）、git 分支同步（`:1312`）。

拆分去向：

| 现有职责 | 去向 |
|---|---|
| 门面 API（`CodeForgeEngine` 14 方法） | `agent`（Core API）+ 各层服务 |
| 外部工具编排与 JSON 解析 | `execution` + `verification`（工具适配器） |
| 语言验证计划启发式 | `project`（项目模型）+ `verification`（计划生成） |
| 语法校验 | `parser` |
| git 分支同步 | `git`（只读）与 `execution`（写，受 Publish 管控） |
| `ai` 模块（占位） | **删除**（见 §4） |
| `sandbox` | `execution` |

### 3.2 `codeforge-engines` 必须拆分

证据：

- 语言枚举 15 种，仅 9 种有 grammar；Markdown/JSON/YAML/TOML/HTML/CSS 直接 `return None`（`crates/codeforge-engines/src/language.rs:21-49`）。
- Dart 与 PowerShell 的 AST 规则返回 `None`（`src/builtin.rs:250`），其规则是原文子串扫描（`:375-467`）。
- `ExternalToolAdapter` 只实现 `metadata`/`status`，`analyze`/`transform`/`verify`/`benchmark` 全部落 trait 默认 `Unsupported`（`src/lib.rs:96-125,230-260`）；注册表对 `Unsupported` **静默吞掉**（`src/lib.rs:324`），但 core 仍把其 `status` 当作可用引擎上报（`core/src/lib.rs:293-304`）。
- 该 crate 内**不存在任何子进程调用**；真实 ruff/clippy 执行在 core 抽象之外另写一套。

拆分去向：grammar/解析 → `parser`；规则/诊断 → `semantic`（标注为启发式）；工具发现 → `project`；工具执行 → `execution`。

### 3.3 `codeforge-fleet` 必须降级

证据：fleet 绕过 core 门面直接使用 `TransactionManager`、`VerificationPipeline`、`CommandSpec`（`fleet/src/runner.rs:635,829,868,1081`；`doctor.rs:5`；`pr.rs:1`；`tools.rs:9`），并重复实现 git 分支同步（`runner.rs:1387` vs `core/src/lib.rs:1312`）、诊断→变换转换（`runner.rs:1137` vs `core/src/lib.rs:369-378,471-491`）、sandbox→preview→apply→verify 流程（`runner.rs:1076` vs `core/src/lib.rs:493-505`）。

目标：fleet 只负责“多仓库调度 + 报告汇总”，单仓库操作必须经 `agent` + `policy`，闸门不得在 fleet 内另立一套。

### 3.4 `codeforge-git` 必须读写分离

证据：写操作 `switch -c`（`crates/codeforge-git/src/lib.rs:100`）、`add`（`:117`）、`commit`（`:127`）、`push -u origin`（`:133`）无 dry-run、无确认、无回滚；`discover` 用同步阻塞命令且**无超时**（`:58`）；分支名校验为黑名单（`:208-219`），未禁 `@{`、`.lock` 结尾、控制字符。

目标：L1 `git` 只读；写操作移入 L3 并要求 Publish 权限 + 预演 + 证据。

## 4. 废弃与接入决策（需用户确认）

| 对象 | 现状证据 | 选项 |
|---|---|---|
| `codeforge-plugin` | 全仓 `.rs` 零引用（已验证）；`engines/*/engine.toml` 仅被其自身单元测试读取（`plugin/src/lib.rs:228-239`）；`permissions` 不作用于任何运行时；无加载、无执行、无沙箱 | ✅ **已删除**（`737a99f`，选 A 废弃）；`engines/*/engine.toml` 转为孤儿，留待 D-09 处置 |
| `codeforge-scheduler` | 全仓 `.rs` 零引用（已验证）；其取消语义仅在启动前检查（`scheduler/src/lib.rs:240-241`），超时为 drop future（`:243-246`），无进程组 kill | ✅ **已删除**（`c79a3c5`）；取消/超时改由 `codeforge-protocol::CancellationToken` 承载（步骤 6 已贯穿四层） |
| `core::ai` 模块 | `AiProvider` 仅 1 个实现 `DisabledAiProvider`（`core/src/ai.rs:37,58`），6 个 AI 类型除再导出外零外部引用，引擎从不调用 | ✅ **已删除**（`e723372`，与“不开发自有 LLM”一致；连带 `async-trait` 依赖） |
| `protocol::TaskRecord` / `TaskStatus` | 全仓仅定义处命中，无任何构造/读取/序列化（scheduler 删除后长任务句柄无消费者） | ✅ **已删除**（`d591cb4`）；`EngineMetadata`/`PluginPermission` 保留（`project_inspect` 经适配器返回） |
| `protocol::EvidenceLevel` | 仅 protocol 内部使用；且是“单一质量标签”的来源（`:889-903`） | **替换**为证据类别集合（见 EVIDENCE_MODEL） |
| `engines/*/engine.toml` | 6 个目录仅含 manifest + README，无可执行物；运行时完全不生效；元数据已在 `codeforge-engines/src/tools.rs` 内实现 | ✅ **已删除**（`a37666f`，选删除；随插件系统一并清理，PLUGINS/SECURITY/README 失实表述已修正） |

## 5. 建议的 crate 划分（逻辑模块 → 物理 crate）

原则：不机械一模块一 crate；优先减少编译单元与依赖面。

| 建议 crate | 包含模块 | 说明 |
|---|---|---|
| `codeforge-foundation` | `foundation` | 路径、哈希、原子写、取消、配置 |
| `codeforge-protocol` | `protocol` | 保持现有 crate 名与兼容性 |
| `codeforge-observability` | `observability` | 可与 foundation 合并为单 crate 的两个模块 |
| `codeforge-workspace` | `workspace` + `git`（只读） | 保留现有 crate 名 |
| `codeforge-intelligence` | `parser` + `semantic` + `graph` + `project` | 初期单 crate 多模块；G2 引入 LSP 后可拆出 `semantic` |
| `codeforge-agent` | `agent`（Core API） | 新建 |
| `codeforge-mcp` | `mcp` | 已建（`a3485b5`）；**手写 stdio JSON-RPC 适配器，无 `rmcp` 依赖**——D-02 决定 G1 先自实现最小适配器，`crates/codeforge-mcp/Cargo.toml` 与 `Cargo.lock` 中均无 `rmcp`。原表述「唯一依赖 `rmcp`」失实，已更正；`rmcp` 引入时机仍待决（D-01）。协议修订为 legacy-only @ `2024-11-05`，见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md) |
| `codeforge-cli` | `cli` | 保留 crate 名与 v1.1.1 行为 |
| `codeforge-execution` | `execution` + `transform` | 事务与进程执行同属执行层 |
| `codeforge-verification` | `verification` + `policy` | 保留 crate 名；policy 可独立 crate |
| `codeforge-evidence` | `evidence` + `baseline` + `benchmark` | 证据层 |
| `codeforge-fleet` | 批量编排 | 保留 crate 名；内部改为调用 `agent` |

> 该划分是**建议**，不是 G0 结论。实际拆分必须在 G1 以“编译通过 + 行为等价 + 依赖图检查”为门禁逐步进行。

## 6. 迁移顺序（详见 [MIGRATION_PLAN.md](MIGRATION_PLAN.md)）

1. 先建 `foundation`（路径边界、原子写、取消），不改变对外行为。
2. 再建 `agent` Core API，把现有 `CodeForgeEngine` 方法包装为工具。
3. 适配器层（MCP/CLI/JSON-RPC）接入。
4. L1 拆分（parser/semantic/graph/project），保持输出等价。
5. L4/L5 重写（policy、verification 判定、evidence）。
6. 最后处理 fleet 降级与死依赖清理。

## 7. 未验证事项

- 未验证拆分后各 crate 的编译边界与循环风险（未实现）。
- 未验证 `codeforge-diagnostics` 合并后的行为等价性。
- 未验证删除 `core::ai`、`TaskRecord`、`EvidenceLevel` 是否影响外部消费者（仅确认 crates 内零引用；未检索 docs/、scripts/、benchmarks/、apps/ 全部非 Rust 引用——已检索 `apps/desktop/src` 的 Rust 侧，未见引用）。
