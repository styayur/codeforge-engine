# CodeForge Genesis — G0 架构重置

> 状态：**G0 设计提案，未实现**。本目录所有文档描述的是**目标架构与审计结论**，不是当前实现。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 本轮**零代码变更**：未改代码、未删模块、未改公共 API、未改 tag/release、未升级依赖、未改许可证。

## 1. 这套文档解决什么问题

1. 用源码与测试证据说明**现状真实能力**与**宣称能力**的差距。
2. 给出可执行、可审查的**目标架构**（六层单向分层）与**模块映射**。
3. 给出**Agent 接口**（Core API 优先、MCP 为首选外部适配器）的可实现规格。
4. 给出可转化为测试的**安全、验证、证据**模型。
5. 给出 G0–G5 **路线图、迁移计划、验收标准、风险与待决策项**。

## 2. 阅读顺序

| 顺序 | 文档 | 作用 |
|---|---|---|
| 1 | [PRODUCT_POSITIONING.md](PRODUCT_POSITIONING.md) | 定位、职责边界、非目标 |
| 2 | [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md) | 现状依赖边（实证）、死边与重复边、目标分层约束 |
| 3 | [MODULE_MAP.md](MODULE_MAP.md) | 现状 crate 清单与判定、目标模块映射、拆分依据、废弃/接入决策 |
| 4 | [ARCHITECTURE.md](ARCHITECTURE.md) | 六层架构与每个模块的职责/输入/输出/依赖/生命周期/错误 |
| 5 | [AGENT_INTERFACE.md](AGENT_INTERFACE.md) | 统一信封、权限等级、12 个工具规格、CLI/MCP 映射、阻塞缺口 |
| 6 | [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md) | MCP 协议事实（2026-07-28）、分层证明、命名与 Schema 约定、决策点 |
| 7 | [SECURITY_MODEL.md](SECURITY_MODEL.md) | 威胁模型、六级权限、路径边界、命令执行、隔离、取消、事务、并发、脱敏、注入 |
| 8 | [VERIFICATION_MODEL.md](VERIFICATION_MODEL.md) | 证据类别、验证器、计划、执行、结果、判定语义 |
| 9 | [EVIDENCE_MODEL.md](EVIDENCE_MODEL.md) | 记录模型、哈希链、来源、关联 ID、脱敏、导出校验 |
| 10 | [MIGRATION_PLAN.md](MIGRATION_PLAN.md) | 阶段化迁移动作、门禁、兼容策略、依赖图门禁 |
| 11 | [ROADMAP.md](ROADMAP.md) | G0–G5 目标/交付物/依赖/技术选择/测试/验收/风险/非目标 |
| 12 | [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) | G0 十项验收对照、本轮实际执行的验证、交叉一致性检查 |
| 13 | [RISKS.md](RISKS.md) | 风险登记、待用户决策项、未验证假设、风险处置规则 |
| 14 | [MIGRATION_NOTES.md](MIGRATION_NOTES.md) | v1.1.1 → Genesis（v2.0.0-rc 候选）对外可见行为差异、破坏性移除、数据兼容与切版清单（G1 起，随施工更新） |

决策记录（ADR）：

- [adr/ADR-0001-product-boundary.md](adr/ADR-0001-product-boundary.md) — 产品边界
- [adr/ADR-0002-core-architecture.md](adr/ADR-0002-core-architecture.md) — 六层单向分层与协议版本化
- [adr/ADR-0003-agent-interface.md](adr/ADR-0003-agent-interface.md) — Core API 优先、MCP 为适配器
- [adr/ADR-0004-security-model.md](adr/ADR-0004-security-model.md) — 权限、边界、命令执行、取消、事务
- [adr/ADR-0005-evidence-model.md](adr/ADR-0005-evidence-model.md) — 证据类别不可折叠、完整性、可追溯
- [adr/ADR-0006-trusted-authorization-sources.md](adr/ADR-0006-trusted-authorization-sources.md) — 可信授权来源、仓库策略仅作限制、Execute 两问分层
- [adr/ADR-0007-stdio-transport-concurrency.md](adr/ADR-0007-stdio-transport-concurrency.md) — stdio 传输的并发调度、在飞取消与帧完整性
- [adr/ADR-0008-mcp-protocol-version-support.md](adr/ADR-0008-mcp-protocol-version-support.md) — MCP 协议版本支持策略：本服务是 legacy-only @ `2024-11-05`、为何不实现 `server/discover`、时代判定如何被测试钉住
- [adr/ADR-0009-dependency-analysis.md](adr/ADR-0009-dependency-analysis.md) — 导入解析的语言范围、两种依赖边分层（符号名匹配不入依赖图）与覆盖率如实上报
- [adr/ADR-0010-evidence-export-correlation.md](adr/ADR-0010-evidence-export-correlation.md) — 证据导出的服务端关联账本、类别不可折叠、受控写出原语与完整性/来源/签名三分
- [adr/ADR-0011-mcp-delivery-route.md](adr/ADR-0011-mcp-delivery-route.md) — MCP 服务的独立归档投递、不做 CLI 子命令的理由与「从解压归档验证」的证据边界
- [adr/ADR-0012-supply-chain-gate.md](adr/ADR-0012-supply-chain-gate.md) — `deny.toml` 为何对 cargo-deny 0.22 是无效配置、schema 重写的语义映射、wildcard 与 yanked 的修根因方式、chrono 到期自封 ignore 的取舍
- [adr/ADR-0013-workspace-path-type.md](adr/ADR-0013-workspace-path-type.md) — 工作区路径为何必须有受控类型、类型放 `protocol` 的可达性理由（含初稿「transform 不依赖 workspace」这一错误前提的更正）、`.` 归一化与保留名的 Windows 专属边界、`bind`/`bind_pending` 之分与 TOCTOU 未闭合的诚实口径、第二阶段入口面（清单工件名、fleet 证据目录 id、`bind` 须自行解析根）与"已核验无需改动"的入口清单
- [adr/ADR-0014-spawn-policy-root.md](adr/ADR-0014-spawn-policy-root.md) — 子进程执行根为何必须显式（缺根即跳过整个策略引擎）、`CF_POLICY_ROOT_MISSING` 与级别拒绝为何要分码、根与 `cwd` 为何两侧都解析、未绑定生产构造点的**完整清单**（初稿两处 → 复核后七处）与 fleet 适配器为何绑 sandbox 根而非仓库路径、探测类站点为何取"可执行文件目录 + `Analyze`"、一条"因漏洞才绿"的断言如何暴露
- [adr/ADR-0015-fleet-sandbox-verification.md](adr/ADR-0015-fleet-sandbox-verification.md) — fleet 格式化流水线为何禁止把仓库范围的 edit 重放到已含改动的 sandbox（存在 13 天、每次 `format --apply` 都会损坏被验证状态）、验证前为何必须逐文件证明 sandbox 与 preview 一致、fleet 沙箱落在 temp 树导致环境 grant 覆盖不到的窄口径解法、两次真实 `fleet format --apply` 成功运行与 `before/after.json` 的 build/tests 口径差异
- [adr/ADR-0016-program-spelling.md](adr/ADR-0016-program-spelling.md) — 程序允许列表为何按"同一可执行文件的拼写"比对（`same_program`）、裸名与绝对路径为何是**两种授权语义**而非一个 bug、为何不在策略层做任何文件系统解析（fail-closed 的短路径名/联接代价已实测）、宿主 `admits` 与仓库 `narrows` 为何必须同一判定、以及顺带实测到的相邻缺陷：fleet 沙箱复制排除 `.codeforge` 使**仓库的 `allowed_programs` 收窄在 fleet 路径上完全不生效**（仓库侧判定已由 ADR-0017 更正为"工具名"语义）
- [adr/ADR-0017-repository-policy-inheritance.md](adr/ADR-0017-repository-policy-inheritance.md) — 仓库政策为何必须**随工作区身份走**而不是随目录走（沙箱复制排除 `.codeforge` ⇒ `denies(level)` 与 `narrows` 双双恒 false，连 `core::optimize` 的候选树也一样）、为什么不能靠"把 `.codeforge` 塞进沙箱"关掉差异（会连带事务历史/缓存/仓库自定义命令进被验证状态，而 `.codeforge.toml` 本来就已被复制进去）、为什么政策根不能换成源仓库（ADR-0014 的执行边界 `path_within(root, cwd)` 会立刻拒掉合法沙箱）、仓库条目为何必须改成"工具名"匹配（真机 A/B/C：裸名 `["cargo"]` 把自家验证锁成 `unavailable`，只有把主机 PATH 布局写进仓库才通）、以及放宽仓库侧匹配为何**不可能**越过宿主授权（`admits` 先跑 + 只能收紧）
- [adr/ADR-0018-git-spawn-hardening.md](adr/ADR-0018-git-spawn-hardening.md) — CodeForge 自己的 git 调用为何不得执行被分析仓库指定的程序（`core.fsmonitor`/`filter.*`/`diff.*`/hooks/`core.sshCommand`）、加固前缀与 `local` 作用点驱动键清空、单一环境允许列表使 `GIT_DIR`/`GIT_WORK_TREE` 重定向失效、驱动集合不可枚举时为何拒绝而非照跑
- [adr/ADR-0019-git-write-path-policy-grading.md](adr/ADR-0019-git-write-path-policy-grading.md) — git 写路径为何按 `Write`/`Publish` 分级（`create_branch`/`stage_paths`/`commit` 按 `Write`、`push_branch` 按 `Publish`）、未绑根/未授权为何即拒而非 spawn、只读方法为何不分级、fleet `pr` 流程为何把 ambient grant 传进 git handle（本 ADR 此前被 8 份文档引用为"另立/交由"但文件从未存在）
- [adr/ADR-0020-mcp-transaction-error-codes.md](adr/ADR-0020-mcp-transaction-error-codes.md) — 事务与并发路径的错误码分类为何不能让客户端分不清"按设计拒绝竞争"与"内部故障"、preview 与 apply 两入口为何共用同一映射、`CF_STALE_PREVIEW` 与 `CF_CHANGE_STALE_PREVIEW` 为何刻意不同码
- [adr/ADR-0021-server-side-success-flow-acceptance.md](adr/ADR-0021-server-side-success-flow-acceptance.md) — 第一类程序化服务端成功路径验收为何不依赖真实大模型客户端、八场景与拒绝/恢复/取消路径的线级断言、`require_verification` 经实测为空操作而非"advertised 验证没跑"
- [adr/ADR-0022-publish-level-grading.md](adr/ADR-0022-publish-level-grading.md) — 网络发布动作为何须单独授权（`gh pr create`/`gh pr list` 由 `Execute` 提到 `Publish`）、收紧的落点为何是**次序**而不只是级别（`push_branch` 在 `gh pr create` 之前）、为何拒绝给 `CommandSpec` 加 `policy_level()` getter
- [adr/ADR-0023-cli-inflight-cancellation.md](adr/ADR-0023-cli-inflight-cancellation.md) — CLI Ctrl-C 为何只接线已具备取消变体的 `verify`/`apply`（不谎称 `review`/`refactor`/`optimize`/`benchmark` 可取消）、取消为何映射为独立退出码 7 且置于 `verification`（2）分支之前、信号源为何抽象成可单测的 `cancel_token_on`、空工作区为何不触发取消（取消只在 `run_command` 子进程 spawn 前查 token）
- [adr/ADR-0024-require-verification-contract.md](adr/ADR-0024-require-verification-contract.md) — `change_apply.require_verification` 的契约处置为何是**保留为约束门、非控制**（不删除——删除会把"请求不可用验证"从显式 `CF_VERIFY_UNAVAILABLE` 变成静默忽略；不实现为控制——`apply_preview` 只有无条件语法验证）、为何只补一条 schema `description` 而不改 wire 行为、`allow_review_required` 完全惰性为何另案
- [adr/ADR-0025-sarif-relative-source-uri-link-ancestor.md](adr/ADR-0025-sarif-relative-source-uri-link-ancestor.md) — SARIF 相对源 URI 为何必须在导入点收口链接祖先逃逸（`source_path` 相对支此前只过词法 `Component::Normal`、不解析符号链接）、为何收口方式是「最深存在祖先 `canonicalize` + `strip_prefix(root)`」而非返回 canonical 绝对路径（会破坏相对标识契约与空 tempdir 下 `src/a b.rs` 的容忍）、为何本项是潜在/纵深防御而非在飞可利用（唯一磁盘读者 `read_source_within` 已被 PB-07c 加固）、以及导入门与下游读取之间残留的 TOCTOU 归 ADR-0010/0013
- [adr/ADR-0026-policy-root-typing.md](adr/ADR-0026-policy-root-typing.md) — `policy_root` 类型化的评估与处置：为何**保留**运行期 `CF_POLICY_ROOT_MISSING` fail-closed 拒绝而**不做**编译期必绑迁移（必绑会删除 `missing_policy_root_is_refused_not_unchecked`/`unbound_policy_root_binds_root_missing_reason` 两条刻意构造未绑 spec 的纵深防御测试、git 的 `Option` 是只读/写两相承重结构不可必绑、`PolicyRoot` newtype 只带来与运行期重复的提前校验并引入存在性误拒）、~27 生产调用点的破坏性代价与边际收益不成比例，与 ADR-0022/0024 同属「经评估决定不做」的处置记录
- [adr/ADR-0027-root-arg-and-fleet-workspace-root.md](adr/ADR-0027-root-arg-and-fleet-workspace-root.md) — §7 ⑤ 两余项的评估（均零代码变更）：`root_arg` 类型化为何**保留 `PathBuf`**（它是 MCP 根的唯一入口、已 `canonicalize`+`is_dir`、`require` 两侧 canonical，newtype 只增边际编译期保险却触及 ~15 调用点 + 下游，与 ADR-0026 同构）；`fleet.toml` 的 `workspace_root` 为何**澄清为非边界缺口**（`fleet.toml` 由操作员经 CLI `--config` 提供、无对仓库的自动发现，故「由文件内容决定报告树」是预期行为而非不可信劫持，真实边界——仓库 `path_within` 绑定、仓库名收敛、`atomic_write` 的 `has_symlink_ancestor`+`create_new` 守卫——已闭合，此前余项口径低估了信任边界），并明示信任假设与再议条件
- [adr/ADR-0028-cancellation-variants-for-remaining-commands.md](adr/ADR-0028-cancellation-variants-for-remaining-commands.md) — `review`/`refactor`/`optimize`/`benchmark` 的在飞取消变体为何**可补**（推翻 [ADR-0023](ADR-0023-cli-inflight-cancellation.md)「补变体属引擎层另案」的悲观假设：四条命令的外部 spawn **都已流经 `run_command`**，取消闸通用且 `CommandSpec` 早已带可选 token，故补变体是把 token 递到已过取消闸的 spec 上、非改 analysis registry 或 benchmark 采样循环内部）、落点为何是**纯增量公开 API**（新增 `review_with_cancellation`/`review_including_non_production_with_cancellation`/`benchmark_with_cancellation`/`optimize_with_cancellation`，既有四方法逐字保留并委托给永不取消 token，公开 API 只增不改、既有调用点零破坏）、为何**只接外部 spawn 路径**而不给进程内 `registry.analyze` 循环加 token 检查（无 spawn、CPU Bound、对典型仓库快，是更深的 `codeforge-engines` 改动换有界价值，记为作用域边界而非缺口）、为何不给 `optimize` 的同步沙箱 `apply` 与 `environment_at` 探测接 token（有界快操作、取消 belong 在长的异步 spawn 点）、`apply` 的内部 `review` 阶段为何也接进同一 token（否则「review 可取消、apply 的 review 阶段不可取消」自相矛盾），以及取消为何经既有 `Cancelled` 措辞 surfaced 为退出码 7 而不新立错误类型（与 ADR-0023 决策 2 同一原则）
- [adr/ADR-0029-allow-review-required-disposition.md](adr/ADR-0029-allow-review-required-disposition.md) — `change_apply.allow_review_required` 惰性属性的处置为何是**删除**（非保留、非实现）：它是 advertised 但零行为的旋钮（全仓除 schema 外零读取、连拒绝门都没有），与 `require_verification` 不同（后者至少有 fail-closed 拒绝门，故 [ADR-0024](ADR-0024-require-verification-contract.md) 保留 + 补 `description`）——删除它不损失任何门；`risk: "review_required"` 是 `change_preview` 对所有 preview 无条件输出的**客户端侧建议性免责**（`reasons` 明写「不构成安全保证」），复核决定在客户端、服务端 apply 的门是 Write + 验证 + before-hash 而非 review，故一个「允许 review_required」覆盖旋钮暗示的审批门不存在；实现为门会因 risk 恒 review_required 使每次 apply 都需该标志、升格免责为强制门（谎称能力，否决）；保留 + 写「供未来使用」的 `description` 等于 advertise 投机能力（否决）；且 MCP 二进制从未进入 rc.1–rc.4 发行资产（[ADR-0008](ADR-0008-mcp-protocol-version-support.md) 决策 7）、属性从未被读取，故删除**非已发布契约破坏**、`change_apply` 行为逐字不变

## 3. 文档约定

- **“现状缺口（已验证）”**：G0 审计基线（远端 `main` @ `9c04c55`）的快照，均附**当时**的 `crate/path:line`；标题里的「现状」指基线时点，**不指当前代码**。凡已复核的章节须自行标明复核日期、依据与状态列——目前只有 [SECURITY_MODEL.md](SECURITY_MODEL.md) §3.2 做了逐条复核（2026-12-14）并改题为「G0 基线缺口与复核状态」。其余各节的缺口**未复核**，不得被读成现状。
- **“未验证事项”**：每份文档单列；不得在验收中记为通过。
- **“待决策”**：集中在 [RISKS.md](RISKS.md) §2；未决策前文档保持待决策状态。
- 规则编号命名空间：安全 `PB/CE/CN/TX/CM/EV/SR/PI`；验证 `VC/VP/VX/VG/VR`；证据 `ER/EP/EVT`。
- 目标模块名在全部文档中保持一致（见 ACCEPTANCE_CRITERIA §4）。

## 4. 与既有 `docs/` 的关系

- 既有 `docs/`（如 `docs/ARCHITECTURE.md`、`docs/EVIDENCE_MODEL.md`、`docs/VERIFICATION.md`、`docs/SECURITY.md`、`docs/protocol.md`、`docs/FLEET.md`）描述**当前实现**；本目录为 **G0 提案**。
- 本轮**未修改**任何既有文档。审计发现的文档与代码不一致项记录在 [RISKS.md](RISKS.md) R-15，修正需授权。
- 仓库根 `agents.md` 已声明 CodeForge 集成在活跃仓库中退役；本目录不引入任何 CodeForge PR/主干/发布检查。

## 5. 本轮验证的实际状态（摘要）

| 项 | 状态 |
|---|---|
| `cargo fmt --all -- --check` | exit 0 |
| windows-gnu 目标 clippy（排除 desktop，`-D warnings`） | exit 0 |
| windows-gnu 目标 test（排除 desktop） | exit 0；84 passed / 0 failed / 1 ignored |
| MSVC 目标（含 desktop） | **未执行（本机无 MSVC 工具链）** |
| 桌面端 `pnpm install` / `pnpm build` | 均 exit 0（详见 [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) §2.1） |
| `cargo audit` / `gitleaks` / CodeQL | 未执行（属 CI 安全工作流） |

> 以上为本机证据，**不等于 CI 证据**；平台特定用例必须在对应 runner 上执行。
> 本机 `HEAD`（`b52f325`）落后基线 1 个提交；`crates/` 与基线**无差异**，工作流与 `Cargo.lock` 引用已对 `origin/main` 复核，差异与影响见 [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) §2.2。

## 6. 本轮不做的事

- 不重写核心代码、不删除现有模块、不修改公共 API。
- 不修改 Stable Tag 或 Release、不合并 PR、不发布版本。
- 不做大规模依赖升级、不改变许可证。
- **不开始 G1**：G0 完成后等待下一阶段授权。
