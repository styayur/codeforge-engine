# 风险与决策（RISKS）

> 状态：G0。**风险等级为工程判断，证据列为已验证源码事实；未验证项单列。**
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 风险登记

| ID | 风险 | 证据 | 影响 | 等级 | 缓解 | 阶段 |
|---|---|---|---|---|---|---|
| R-01 | 事务历史被篡改可导致越界写入/删除 | `crates/codeforge-transform/src/lib.rs:229,237,250,280-281,312-326`（`undo` 直接 `workspace_root.join(&file.path)`；`history_path` 未校验 id；`load_history` 只校验 id 相等） | 工作区外文件被覆盖或删除（需目标内容哈希匹配或可预测） | **高** | 边界校验 + 历史完整性哈希 + 路径重校验（TX-04/TX-05、PB-08） | G1/G3 |
| R-02 | 末段符号链接逃逸 | `crates/codeforge-transform/src/lib.rs:284-301`（只 canonicalize 父目录）；`crates/codeforge-workspace/src/lib.rs:190-233`（读写层无边界校验） | 写入跟随符号链接到工作区外 | **高** | 逐级解析符号链接后复校（PB-04） | G1 |
| R-03 | 高危命令执行面过宽 | `.codeforge.toml` 任意命令（`crates/codeforge-core/src/config.rs:34-54` → `verification/src/lib.rs:178`）；`codeql --program`（`crates/codeforge-cli/src/main.rs:461`）；工作区内可执行文件发现（`crates/codeforge-engines/src/tools.rs:363-382`） | 打开不可信仓库即可执行任意程序 | **高** | 命令允许列表 + 禁止工作区内发现 + `Execute` 默认拒绝（CE-02/CE-03/CE-04） | G1 |
| R-04 | 进程树残留、取消缺失 | `crates/codeforge-verification/src/lib.rs:213-221`（只杀直接子进程）；`crates/codeforge-scheduler` 全仓零引用 | 超时/取消后孙进程继续运行、占用资源、产生副作用 | **高** | 进程组/Job Object + 取消令牌贯穿（CE-07、CN-01…CN-04） | G1 |
| R-05 | 事务非原子、无 fsync、无锁、无完整性哈希 | `crates/codeforge-transform/src/lib.rs:205-224,303-310`；全仓无 `sync_all` | 崩溃或并发修改导致中间态、历史不可信 | **高** | temp+fsync+rename、before/after 复核、工作区锁、历史哈希（TX-01…TX-07、CM-01…CM-05） | G1/G3 |
| R-06 | 验证判定过弱且槽位语义错配 | `accepted()` 缺失即通过（`crates/codeforge-protocol/src/lib.rs:882-887`）；Go `build` 槽位填 `go test ./...`、C `tests` 槽位填 `cmake --build`（`crates/codeforge-core/src/lib.rs:833-869`）；`format`/`lint` 覆盖 `syntax`/`typecheck`（`:719-745`）；无 grammar 语言“语法通过”为空断言（`crates/codeforge-engines/src/language.rs:21-49`） | 未验证变更被判定为通过；证据类别被错误标注 | **高** | 判定重写（VG-01…VG-06）+ 槽位语义约束（VR-12/VR-13） | G4 |
| R-07 | 证据无完整性、仅 fleet 产生、单仓库无证据 | `crates/codeforge-protocol/src/lib.rs:1335-1355`（无哈希/版本/关联 ID）；`crates/codeforge-fleet/src/evidence.rs:256-274`（无 fsync）；`EvidenceWriter` 仅在 fleet 使用；`runner.rs:1345-1357` 丢弃 `_after` | 结论不可复核；CLI/桌面端操作无审计痕迹 | **高** | 记录模型 + 哈希链 + manifest + 单仓库证据（ER-01…ER-11、EVT-01…EVT-14） | G4 |
| R-08 | 规则误改写被标为 `safe` | `GO-PERFORMANCE-001`（`crates/codeforge-engines/src/builtin.rs:880-905`）：父节点文本含 `>= 0` 即整段替换为 `strings.Contains(...)`，`safe: true`；`safe` 修复默认自动选用（`crates/codeforge-core/src/lib.rs:444,477`；`crates/codeforge-fleet/src/runner.rs:1147`；CLI 仅拦截非 safe，`crates/codeforge-cli/src/main.rs:784`） | 语义被静默改写（例如 `>= 0x10` 被改为存在性判断） | **高** | 结构化条件匹配 + 规则安全语料 + `safe` 语义重定义 | G3 |
| R-09 | 定位与元数据变更属公共契约 | `README.md:3,7-9,22` 与 `Cargo.toml:19,21`（description/keywords 含 `static-analysis`）与新定位不一致 | 修改即公共契约变更，需授权与兼容说明 | 中 | G1 单独授权后统一修改；本轮不改 | G1（需决策 D-10） |
| R-10 | 缓存复用导致来源不可追溯 | `crates/codeforge-core/src/lib.rs:229-243,560-610`（缓存含外部引擎诊断；`include_external=false` 仍复用） | 结果中出现未请求的外部引擎诊断；覆盖率 `submitted_files` 失真（`:275-286`） | 中 | 缓存来源标注 + 覆盖率如实（EP-05、VR-15、VR-16） | G2/G4 |
| R-11 | 死依赖与占位模块 | `core → plugin`/`core → scheduler` 已随 `c2f8176` 摘除；`codeforge-plugin` crate 已删（`737a99f`）；`core::ai` 已删（`e723372`）；`codeforge-scheduler` crate 已删（`c79a3c5`）；`engines/*/engine.toml` 已删（`a37666f`）；`TaskRecord`/`TaskStatus` 已删（`d591cb4`）；余 `EvidenceLevel` 单标签 | 编译面与依赖面虚高；能力被误认为已实现 | 中 | 接入或删除（ai/plugin/scheduler/engine.toml/TaskRecord 均已落地，余 EvidenceLevel） | G5 |
| R-12 | 供应链与安全流水线缺口 | vendored glib 为 path 依赖且 `Cargo.lock:1589-1607` 无 `source`/`checksum`；`deny.toml` 存在但**未被任何工作流引用**（`grep -rln deny .github/workflows/` 空）；`release.yml:200` `overwrite_files: true`；无签名/证明。**`deny.toml` 缺口比原记录更深**：该文件从未被任何工作流引用，且按 cargo-deny 0.22 的 schema **本身即无效配置**（`[advisories]` 的 `vulnerability`/`unmaintained` lint 级键在该系列被删除，工具报 `error[unexpected-value]` + `failed to deserialize config` 后直接 exit 2）——即历史上一旦接入也只会得到「零检查」而非「宽松检查」。2026-12-14 已重写并接入 `security.yml`，见 [ADR-0012](adr/ADR-0012-supply-chain-gate.md)。**CodeQL 部分原表述失实，已更正**：7 条告警全部 dismissed，且**确有处置留痕**——`dismissed_reason=false positive`、dismissing account `styayur`、`dismissed_at` 2026-12-03T04:10:31–34Z、每条均有技术注释（原文误记为 `dismissal_reason=null`）。真正缺口改记为三条：(1) 告警 1–5 共用一条注释，其内容排除的正是被标代码的类型（GObject/MyBoxed/GValue），**GitHub 记录的理由不可复核**——但 2026-12-16 已逐条追溯 `copy_into_value`/`clear_value` 调用点，#4/#5 由 plausible 升级为 **sound**，耐久 triage §3 列 4 对 7 条均给出可复核的源码理由（重写 GitHub 注释属 owner 决策，未改）；(2) CodeQL 配置**不在仓库内**（无任何工作流引用，属 GitHub 默认设置），`build-mode=none` 即未真实构建；(3) 逐条核对与可达性证据已写入 [`security/codeql-triage.md`](../../security/codeql-triage.md)；2026-12-16 于 HEAD `c4dd234` 重建实时基线——`git diff 9c04c55 c4dd234 -- vendor/glib` 为空、**0 open / 7 dismissed**、当日 `07:33–07:34Z` 分析仍 0 open | 漏洞评估存在盲区；发布资产可被覆盖；GitHub 注释理由不可复核（耐久 triage 记录已可复核）、扫描配置不可评审 | **高** | `cargo deny` 已接入并在 ubuntu runner 绿色执行两次（merge ref run `49313824001`；分支头 run `49318847230` @ `ec3042a` 经新增 `workflow_dispatch` 手动触发，四 job 全绿，deny 0 error/41 warning 与本机同数、audit 无 serde_json）、发布不可变与证明（待）、告警处置留痕（已落地）、CodeQL 配置入仓（待决策） | G1（流程）/ G5 |
| R-13 | CI 覆盖缺口 | 仅 ubuntu+windows（无 macOS）；测试为 `--lib --bins --tests`（无 benches/doctests）而 clippy 用 `--all-features`；MSRV 仅 `cargo check`；`codeforge-verification` 子进程测试被 `#[ignore]`；前端零单测且 `check_desktop_browser.py` 使用合成 `__TAURI_INTERNALS__` 夹具 | 平台与测试面覆盖不足；关键行为从未在 CI 运行 | 中 | 扩展矩阵与测试面；双平台安全用例（SECURITY_MODEL §12） | G1 |
| R-14 | 自动合并与分支规则偏宽 | `native-automerge.yml` 对 owner（`styayur`，id `49699333`）的 PR 自动启用合并；默认分支由**仓库规则集**保护（非经典 branch protection，API 返回 `Branch not protected`）：规则集 “Native CI and default branch safety”（active）含 `required_status_checks` = `ubuntu-latest` + `windows-latest`（`strict_required_status_checks_policy: false`）、`pull_request.required_approving_review_count: 0`、无 code owner 审查；规则集 “Portfolio default branch safety”（active）含 `dismiss_stale_reviews_on_push: true`、`required_review_thread_resolution: true`、仅允许 `squash`。两者均禁止删除与 force-push | 破坏性变更可能在 0 人工审批下自动合入 | 中 | 收紧自动合并条件与必需检查/审批（需授权，属仓库治理） | G1（需决策） |
| R-15 | 文档与代码不一致 | `docs/DEVELOPMENT.md:26` 链接不存在的 `codeforge-regression.yml`；`CONTRIBUTING.md:16`、`docs/DOCUMENTATION_CHECKS.md:41`、`docs/RELEASE_PREPARATION.md:11` 声称存在“CodeForge regression gate”（与 `agents.md:51-55` 退役说明冲突）；`docs/protocol.md:27,68-78` 字段描述错误；`docs/FLEET.md:75-77,94-104` 状态与退出码稳定性表述不实；`docs/baseline.md:14` 版本过期；README 未列出 `lint`/`beautify`/`optimize`/`stats` | 读者与 Agent 被误导；审计结论被污染 | 中 | 以代码为准修正文档（需授权，本轮不改） | G1 |
| R-16 | 协议枚举扩展为破坏性变更 | `VerificationStatus` 新增 `cancelled`/`inconclusive`（VERIFICATION_MODEL §6.1） | Rust 穷尽匹配与 JSON 校验消费者受影响 | 中 | 单独授权 + 兼容测试 + 版本字段 | G4（需决策 D-06） |
| R-17 | 引入 `rmcp` 的依赖与离线构建风险 | 本仓 MSRV 1.90 / edition 2024；`rmcp` 3.13.0 声明 rust_version 1.88；离线构建未验证 | 构建失败或依赖面扩大 | 中 | 先验证离线构建与许可证，再授权引入 | G1（需决策 D-02） |
| R-18 | LSP 引入成本与语言覆盖不确定 | 现状无任何 LSP 代码；语义层完全缺失（无 import 解析） | G2 目标可能延期 | 中 | 先落地 `SemanticProvider` 端口与启发式实现，LSP 按语言增量 | G2（需决策 D-12） |
| R-19 | 迁移期双实现漂移 | fleet 与 core 已存在重复实现（`fleet/src/runner.rs:1387` vs `core/src/lib.rs:1312`；`:1137` vs `:369-378,471-491`；`:1076` vs `:493-505`） | 行为分叉、闸门不一致 | 中 | 先加后减、每步删除旧路径、依赖图门禁 | G1–G5 |
| R-20 | 桌面端声明与实现不一致 | 设置页文本（“Source upload Disabled”“Telemetry Disabled”）未由代码强制；桌面端默认 `includeExternal=true`（`apps/desktop/src/App.tsx:154,214`） | 用户误判安全状态 | 中 | 能力以代码为准并在 UI 标注实际状态 | G1/G5 |
| R-21 | **安全门禁的审计对象与发行对象不是同一棵树** | G1 分支自 `b52f325` 分叉后**从未合入** `origin/main` 的 `9c04c55`，而该提交才是审计基线。后果（2026-12-14 实测）：分支 `Cargo.lock` 锁 `serde_json 1.0.154`，本机 `cargo audit` **exit 1、3 条漏洞**（RUSTSEC-2026-0649 RawValue 跳过 JSON 校验、RUSTSEC-2026-0650 解析不可信输入可栈溢出、RUSTSEC-2026-0659 bool 作 map key 产生非 UTF-8 错误，修补版本分别 ≥1.0.157/≥1.0.157/≥1.0.156）；而 `Security` 工作流的 `cargo-audit` job 在同一天**success**——因为 `pull_request` 事件审计的是 merge ref（已含 main 的 1.0.157），两侧加载的都是 1643 条告警、扫的都是 520 个依赖，差异只在 lockfile。同一提交还带来 Actions SHA 固定、`dompurify 3.4.17→3.5.1`、Monaco editor 过滤器补丁。**已发布资产受影响**：`git show v2.0.0-rc.4:Cargo.lock` 亦为 `1.0.154`，故 rc.4 的 CLI/桌面包内含上述三条已修补告警 | 「CI 绿」被误读为「分支可发行」；门禁对其未审计的树负责；已发布候选带已知可修告警 | **高** | 已合入 `origin/main`（`69147ea`，merge-tree 预检无冲突）；**部分处置（2026-12-14）**：`security.yml` 加 `workflow_dispatch`（`ec3042a`）并对分支头手动触发 run `49318847230`，四 job 全绿——首次取得 `ec3042a` 自身的 audit/deny 证据（audit 末行 `warning: 2 allowed warnings found`，无 serde_json）。**未消除**：该证据依赖人工触发，push（仅 `main`）与 schedule 无各自记录；切候选前必须先确认分支不落后主干（已写进 MIGRATION_NOTES §5 发布前清单） | G1（已处置，流程项待做） |
| R-22 | 直接依赖 `chrono` 被上游判定为不再维护 | `RUSTSEC-2026-0543`（advisory 原文：`informational = "unmaintained"`、`[versions] patched = []`、「all versions are affected」，推荐替代 jiff / time）；`Cargo.lock` 锁 `0.4.45`，crates.io 最新为 `0.4.46`（2026-12-10，同样受影响）；使用面：直接声明 `chrono.workspace = true` 的是 5 个成员（`codeforge-baseline`/`-benchmark`/`-fleet`/`-protocol`/`-transform`），根 `Cargo.toml` 以 `features = ["serde"]` 引入，即报告时间戳的序列化格式由 chrono 决定 | 无补丁版本可升，时间戳/报告日期的维护与后续告警只能自担；不加处置时 cargo-deny 的 `unmaintained = "workspace"` 会因此恒红 | 中 | 接入门禁时以**到期自封**的单条 ignore 记录（`expiry = 2027-06-30`，见 [ADR-0012](adr/ADR-0012-supply-chain-gate.md) 决策 5），迁移选择由 D-16 决定；`cargo-audit` job 继续并行告警 | G2/G5（需决策 D-16） |

## 2. 需要用户决策的问题

| ID | 决策 | 选项 | 建议 | 阻塞性 |
|---|---|---|---|---|
| D-01 | 授权来源方案（SECURITY_MODEL §2.2） | A 策略文件 / B 启动参数 / C 逐次审批 / D 组合 | **D**（默认 A，高危用 C） | 阻塞 G1 权限实现 |
| D-02 | 引入 `rmcp` 的时机（PROTOCOL_DESIGN D-1） | 立即引入 / G1 末引入 / 先自实现最小 stdio 适配器 | 先验证离线构建与协议版本，再在 G1 引入 | 阻塞 G1 MCP 适配器 |
| D-03 | 旧 `initialize` 握手兼容（PROTOCOL_DESIGN D-2） | 兼容旧握手 / 仅实现 2026-07-28 | 仅实现新规范，除非目标 Agent 客户端不支持 | 阻塞 G1 协议层 |
| D-04 | 长任务机制（PROTOCOL_DESIGN D-3） | MCP Tasks 扩展 / 本地句柄轮询 | G1 用本地句柄，Tasks 扩展延后 | 不阻塞 G1 |
| D-05 | 是否需要 Streamable HTTP（PROTOCOL_DESIGN D-4） | 需要 / 不需要 | G1 不需要（仅 stdio） | 不阻塞 |
| D-06 | 协议枚举扩展授权（`cancelled`/`inconclusive`） | 批准 / 延后 / 用附加字段替代 | 批准并附兼容测试；或先用附加字段避免破坏 | 阻塞 G4 判定重写 |
| D-07 | `codeforge-plugin` 处置 | 废弃 / 接入为工具清单声明 | **已废弃删除**（`737a99f`，G0–G5 无插件执行需求；连带孤儿化 `engine.toml`） | 已完成 |
| D-08 | `codeforge-scheduler` 处置 | 废弃 / 重写接入为取消与超时基础设施 | **已删除**（`c79a3c5`）：取消/超时基础设施由 `codeforge-protocol::CancellationToken` 承载（步骤 6 已贯穿 protocol/verification/transform/MCP）；进程内任务编排超出定位 | 已完成 |
| D-09 | `core::ai`、`TaskRecord`/`TaskStatus`、`EvidenceLevel`、`engines/*/engine.toml` 处置 | 删除 / 保留 / 接入 | `core::ai` **已删除**（`e723372`）；`engines/*/engine.toml` **已删除**（`a37666f`，元数据已在 `codeforge-engines/src/tools.rs`）；`TaskRecord`/`TaskStatus` **已删除**（`d591cb4`）；`EvidenceLevel` 替换为类别集合（待，阻塞 G4） | ai/engine.toml/TaskRecord 已完成 |
| D-10 | 定位元数据（README/Cargo.toml description、keywords）是否在 G1 修改 | 修改 / 保持 | 修改，但作为独立授权的公共契约变更 | 不阻塞 G1 |
| D-11 | 路径边界接入的破坏性窗口（M1-6） | 直接切换 / 先只读观察期 / 提供兼容开关 | 先只读观察期收集拒绝样本，再切换；兼容开关仅限回滚窗口 | 阻塞 M1-6 |
| D-12 | G2 的 LSP 语言范围 | 全部支持语言 / 仅 Rust+TypeScript / 仅 Rust | 仅 Rust + TypeScript 起步 | 不阻塞 G1 |
| D-13 | fleet 是否保留独立闸门 | 保留 / 降级为复用 `agent`+`policy` | **降级**（闸门必须唯一） | 阻塞 G5 |
| D-14 | 证据保留期与体积策略 | 永久保留 / 按期归档 / 按敏感度分级 | 分级 + 定期归档，保留期由用户定 | 不阻塞 G4 |
| D-15 | 破坏性变更的版本策略 | 语义化主版本 / 长期兼容分支 | 语义化主版本 + 迁移说明 | 不阻塞 G1 |
| D-16 | `chrono` 替代方案（R-22） | A 迁移 `jiff` / B 迁移 `time` / C 保持 chrono 并在 ignore 到期（2027-06-30）前再评估 / D 推迟到 G2 | **A 或 B，且在 G2 内完成**：5 个成员直接依赖、报告时间戳序列化随库改变，需要兼容测试；C 只是把债务推到到期日 | 不阻塞 G1（门禁已以到期 ignore 接通） |

## 3. 未验证假设

| ID | 假设 | 若不成立的后果 |
|---|---|---|
| A-01 | 外部 Agent 能正确处理结构化错误信封与 `unavailable` 能力边界 | G1 端到端验收失败；需增加适配层或提示约定 |
| A-02 | `rmcp` 3.13.0 与本仓 MSRV 1.90 / edition 2024 兼容且可离线构建 | 需自实现最小 stdio 适配器或调整 MSRV |
| A-03 | 哈希链足以满足审计与防篡改需求（无需签名） | 需引入签名与密钥管理 |
| A-04 | 工作区级锁不会引入死锁或显著性能回退 | 需改为文件级锁或乐观并发 |
| A-05 | 现有用户不依赖越界路径或工作区内可执行文件发现 | 路径边界接入会造成破坏性影响 |
| A-06 | Tree-sitter 语法层足以支撑 `parser` 模块与 provenance 标注 | 需引入更完整的语法事实提取 |
| A-07 | 本地语言服务器可在无网络环境运行（LSP 落地前提） | G2 LSP 范围需缩减 |
| A-08 | fleet 用户可接受“闸门唯一化”带来的行为变化 | 需提供迁移期兼容模式 |
| A-09 | 现有 v1.1.1 报告消费者可容忍新增字段（`schema_version` 等） | 需版本化输出或并行输出 |
| A-10 | 桌面端维持维护模式即可满足用户需求 | 需重新评估桌面端优先级 |

## 4. 风险处置规则

1. 高风险项在缓解落地前，相关能力**不得**在文档或工具描述中宣称可用。
2. 任何“未验证”不得在验收中被记为通过（见 [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md)）。
3. 涉及公共契约、发行标识、许可证、依赖升级的变更必须单独授权。
4. 安全用例必须在 Windows 与 Linux 各自运行，不得以单一平台结果代替。
5. 决策未落地时，文档保持“待决策”状态，不得默认选择。
