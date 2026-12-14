# ADR-0010：证据导出的关联、类别与受控写出

- 状态：**已接受（G1 施工中）**，设计已定，实施分批
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `40702a4`
- 关联：[ADR-0005](ADR-0005-evidence-model.md) 决策 1/2/3/7/9（D-09）、[ADR-0006](ADR-0006-trusted-authorization-sources.md) 决策 3、[ADR-0007](ADR-0007-stdio-transport-concurrency.md)、[EVIDENCE_MODEL.md](../EVIDENCE_MODEL.md)

## 背景

§7 待办 D 要求 `evidence_export` 关联真实任务的请求、变更、验证计划、结果与环境，支持多证据类别，写出复用受控工作区接口，并处理链接、重复导出、并发写与失败恢复。逐条核对源码后确认现状与要求之间的距离（全部为本轮实测行号，非推断）：

| 现状 | 证据位置 | 与要求的差距 |
|---|---|---|
| 导出内容只有 `engine.review()` 的诊断，经 `render_artifacts` 渲染 | `crates/codeforge-mcp/src/tools.rs:1100-1112`、`:1422-1450` | 无请求、无变更、无验证计划、无验证结果、无环境 |
| `request_id` 在传输层算出后**只用于信封回显**，从未进入工具 | `crates/codeforge-mcp/src/lib.rs:212-217` → `:231/:241/:249`；`handle_tool_with_cancellation(name, arguments, cancellation)` 签名无该字段（`tools.rs:111-116`） | 无法自动关联，只能靠调用方手工传入 |
| `change_apply` 返回 `transaction_id`，`verification_run` 返回 `plan_hash`/`results`/`summary`，但服务端**不保存**两者的任何关联 | `tools.rs:974`、`:1057`；`McpServer` 仅有 `policy` 与 `previews`（`tools.rs:41-44`） | 导出时既拿不到也验不了这条链 |
| 写出走裸 `std::fs::create_dir_all` + `std::fs::write` 到 `root/.codeforge/evidence/<name>` | `tools.rs:1122-1130` | 无边界校验、无符号链接/junction 检查、无原子性、无锁、无失败清理 |
| `integrity` 是单一字符串 `"unverified"`，`redaction` 恒为 `{"applied":false,"rules":[]}` | `tools.rs:1117-1121`、`:1132`、`:1149` | 内容完整性 / 来源可信 / 签名状态未区分；脱敏是占位 |
| `EvidenceLevel` 单标签仍在，`evidence_level()` 按顺序取「最高」 | `crates/codeforge-protocol/src/lib.rs:939-953`、`:1002-1009` | 正是 ADR-0005 决策 1 明令禁止的「排序后取最高」；`VerificationEvidence::levels()`（`:976-997`）已是集合但口径与 ADR-0005 的类别名不一致 |

另一项**约束性事实**决定写出接口不能直接复用事务路径：`codeforge-transform` 的 `resolve_and_validate` 对**整条候选路径**调用 `canonicalize`，失败即 `OutsideWorkspace`（`crates/codeforge-transform/src/lib.rs:349-371`），而 `preview` 随后 `fs::read_to_string` 既有文件（`:102`、`:115`）。因此事务接口**只能改既有文件，不能创建新文件**（`SECURITY_MODEL.md:86` 关于「只 canonicalize 父目录」的表述与现行代码不符，属 G0 基线快照未随 `c96f1e1` 更新）。证据工件恰恰是新文件，故必须有一个**可创建、仍受控**的写出原语。

排他锁与原子写目前都只存在于 `codeforge-transform` 私有实现里（`WorkspaceLock`，`crates/codeforge-transform/src/lib.rs:438-472`；`write_history` 的 temp+fsync+rename，`:373-`），`codeforge-workspace` 两者皆无，且 `codeforge-transform` 不依赖 `codeforge-workspace`。

## 决策

1. **证据类别不可折叠，缺失必须显式列出。** 在 `codeforge-protocol` 新增 `EvidenceCategory`，取值取 ADR-0005 决策 1 的集合：`Heuristic`、`StaticAnalysis`、`CompilerVerified`、`TestVerified`、`DifferentialVerified`、`EquivalenceVerified`、`BenchmarkEvidence`、`Unverified`。`VerificationResult` 新增 `categories()`，对**每一个**类别给出 `status`（`passed`/`failed`/`skipped`/`unavailable`/`not_run`），不因某类通过就省略其他类。`evidence_level()` 与 `EvidenceLevel` **保留但降级为兼容字段**：导出与报告不得再以它作为唯一口径，文档与验收矩阵同步标注「非结论口径」。
   类别与验证槽的映射是**显式表**而非推断：`syntax`→`StaticAnalysis`、`build`→`CompilerVerified`、`tests`→`TestVerified`、`differential`→`DifferentialVerified`、`equivalence`→`EquivalenceVerified`、`benchmark`→`BenchmarkEvidence`、`typecheck`/`fuzz`→`StaticAnalysis`。`Heuristic` **不由任何验证槽产生**：它记 `not_run` 并附理由「启发式证据来自分析工具的 provenance 标注，不经验证槽」，不得因为某个槽通过就把 `Heuristic` 一并标为通过。
   映射依据已核实而非假设：`syntax` 槽由 `codeforge_engines::analyze_source`（Tree-sitter 静态分析器）产生，见 `crates/codeforge-core/src/lib.rs:1311-1316`、`:1330-1336`；`VerificationCheck`（`crates/codeforge-protocol/src/lib.rs:812-828`）**没有**规则来源字段，因此无法按规则把同一槽拆成 `Heuristic` 与 `StaticAnalysis` 两类——本表据此只把它归入 `StaticAnalysis`，不用 `command` 是否存在当代理指标（那是猜测，不是来源）。映射写入代码注释与本文档，避免同一槽在不同导出里被折叠成不同类别。
2. **关联 ID 由服务端账本承载，不由调用方自述。** `McpServer` 新增有界 `TaskLedger`（与 `previews` 同量级的 TTL + 容量上限，超限淘汰最旧并记告警）：`change_preview` 写入 `request_id → preview_id`，`change_apply` 写入 `preview_id → transaction_id`，`verification_run` 写入 `request_id → plan_hash + 结果摘要哈希`。`request_id` 由传输层**下传**进工具（扩展 `handle_tool_with_cancellation` 的上下文参数），不再只在信封里回显。
   `evidence_export` 据此产出 `correlation: { resolved: [...], missing: [...] }`：**解析不到的环节必须出现在 `missing` 并附原因**（`no_preview`/`no_transaction`/`expired`/`ledger_overflow`），不得静默省略，也不得用占位值填充。调用方显式传入的 `preview_id`/`transaction_id`/`plan_hash` 仍要**回验**（存在、属同一 root、哈希相符），不符即 `CF_EVIDENCE_CORRELATION` 拒绝，而不是接受自述。
3. **受控写出原语落在 `codeforge-workspace`。** 新增 `WorkspaceManager::write_artifact(relative_path, bytes)`，语义固定为：
   - Windows 保留设备名拒绝（复用 `protocol::path::windows_reserved_device_name`）；
   - **词法**containment：相对路径不得含 `..`、不得为绝对路径、不得越出 root（组件级判定，复用 `path::path_within`）；
   - **符号链接/junction 改向拒绝**：向上解析最深的**存在**祖先并 `canonicalize`，若其落在 root 之外即拒绝；末段组件若已存在且为链接（`symlink_metadata`）即拒绝。这一步补上 `resolve_and_validate` 因「整路径 canonicalize 失败即拒绝」而无法覆盖的**创建**场景；
   - **原子写**：同目录 temp（`create_new` 防抢占）→ 写满 → `fsync` → `rename` → **回读比对字节** → 目录 `fsync`；任一步失败即删除 temp 并返回错误，不留下半截文件；
   - **排他锁**：写出前获取工作区排他锁，与 `change_apply`/`undo` 互斥，避免证据捕获到 apply 中途的混合快照。
   为此把 `WorkspaceLock` 从 `codeforge-transform` 私有实现**上移**到 `codeforge-workspace` 并公开，`codeforge-transform` 改为依赖 `codeforge-workspace` 并复用（`TransformError::WorkspaceBusy` 语义与错误码不变，仅由 `WorkspaceError` 映射）。上移而非复制：两份锁实现会让「谁持有工作区」出现两个答案。
4. **内容完整性 / 来源可信 / 签名状态三分，且各自可验。** 导出记录三个独立字段，不再用单一 `integrity`：
   - `content_integrity: verified | unverified | corrupted` —— `verified` 仅当**导出时重算**磁盘既有工件哈希并与清单相符；`corrupted` 当不符；首次导出（磁盘上尚无可比对内容）只能是 `unverified`，**不得**因为「刚算过哈希」就标 `verified`；
   - `provenance: trusted | repository | synthesized` —— 记来源类别与产生该内容的授权来源（`GrantSource`）、工具链快照、工作区根哈希；
   - `signature: absent` —— 显式声明未签名（ADR-0005 决策 4 把签名列为可选增强），**不得**留空或省略该字段，以免被读成「已签名」。
   清单含 `schema_version`、`codeforge_version`、束级哈希与 `prev_hash`（追加式证据目录的链头），写入只追加、不物理删除（决策 3 的撤销以新记录表达）。
5. **重复导出、并发写与失败恢复有确定语义。** 工件名含内容哈希前缀，重复导出同内容即**幂等**（回读哈希相符则不重写，记 `duplicate: true`）；不同内容不覆盖既有工件而是并列追加，由清单区分。并发写由排他锁与 temp `create_new` 双重兜底，冲突表现为显式 `WorkspaceBusy` 而非静默交错。失败恢复：写出失败即清理本次 temp 并在返回里列出**已落盘**的工件与未落盘的清单，调用方可据此重试而不必猜测。
6. **脱敏是诚实字段，不是占位。** `redaction` 必须反映**实际执行**的管道：无规则命中时记 `{"applied": true, "rules": [], "scanned": <字节数>}` 表示「扫过且无命中」，与「未扫」可区分；命中时记规则 ID 与命中计数，**原值不落盘**（ADR-0005 决策 7）。在脱敏管道真正接入前，导出一律记 `applied: false` 并附告警 `CF_EVIDENCE_UNREDACTED`，不得再输出恒假的 `{"applied": false, "rules": []}` 而不带告警。
7. **旧字段保留但不得充当结论。** `schema_version: 1` 的既有 inline/path 形状保留（读旧写新），新增字段一律可选或置于新键下；`diagnostics_count`、`path`、`hashes` 保持原义。任何消费者若只读旧字段，得到的仍是「未经验证的诊断指纹」，不会被误读为完整证据束。

## 理由

- 关联链若靠调用方自述，证据就无法防伪造：任何客户端都能声称自己跑过验证。服务端账本 + 回验把「声称」变成「可核对」。
- 类别集合与缺失显式化直接对应 ADR-0005 决策 1；`evidence_level()` 的「取最高」会把 `Unverified` 洗成 `Compiled`，这正是 §7 D 项要禁止的口径。
- 写出原语必须能**创建**新文件，否则证据只能复用事务接口、而事务接口拒绝创建——这是现状的硬约束，不是偏好。
- 锁上移到 `codeforge-workspace` 而非复制：工作区排他性的单一答案必须只有一个。
- 三分完整性/来源/签名，是因为三者可独立造假：哈希相符不证明来源可信，来源可信不证明未被篡改，两者都不证明签名。

## 后果

- `handle_tool_with_cancellation` 签名变更（新增上下文），属 crate 内部 API，非 MCP 线协议；线协议只多一个可选的 `_meta.request_id` 下传路径，客户端无需改动。
- `codeforge-transform` 新增对 `codeforge-workspace` 的依赖边（L3→L1，符合 `DEPENDENCY_GRAPH.md:81` 的允许集），但这是**新边**，需在依赖图不变量复核时确认未引入环。
- `EvidenceLevel` 保留意味着旧消费者不破，但也意味着仓库内仍存在一个「单标签」类型；必须以文档与测试锁定它不再作为结论口径，否则 ADR-0005 决策 9 只是名义上完成。
- 排他锁进入证据导出路径：若用户在 apply 进行中调用导出，将得到 `WorkspaceBusy` 而非混合快照。这是行为收紧，需要写进发行说明。
- 新增 `EvidenceCategory` 与账本会增加导出体积与内存占用；账本有界（TTL + 容量上限），不无限增长。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 由调用方在 `arguments` 里自述 `request_id`/`transaction_id`/`plan_hash`，服务端不记账 | 证据可被任意伪造；且无法发现自述与真实执行不符 |
| 复用 `TransactionManager::apply` 写证据 | 该接口拒绝创建新文件（`resolve_and_validate` 整路径 canonicalize 失败即 `OutsideWorkspace`，`transform/lib.rs:349-371`），证据工件恰是新文件 |
| 在 `codeforge-mcp` 内直接实现原子写与锁 | 适配器自带写出边界等于绕过工作区层；且会出现第二份锁实现 |
| 复制一份 `WorkspaceLock` 到 workspace 而不改 transform | 同一工作区出现两个锁所有者，互斥不再成立 |
| 首次导出即标 `content_integrity: verified`（因为哈希是刚算的） | 把「我算过」混同于「可比对」，违反三分原则；无既有清单可比对时只能是 `unverified` |
| 省略 `signature` 字段表示未签名 | 缺字段与「未签名」在消费者侧不可区分，容易被读成已签名 |
| 用 `EvidenceLevel` 排序取最高作为导出结论 | ADR-0005 决策 1 明令禁止；会把未验证洗成已编译 |
| 脱敏未接入时直接省略 `redaction` 字段 | 消费者无法区分「无命中」与「未扫」，与决策 6 相反 |

## 验证

实施分批，每批必须有回归；下表为**计划**判据，未实施项一律不得记为通过：

| 判据 | 断言位置 | 状态 |
|---|---|---|
| 类别集合含全部八类且缺失显式列出 | `protocol::tests::verification_categories_list_every_category_with_status` | **已落地**（`30 passed`，protocol 原 27） |
| 折叠口径与类别口径并存且互不冒充 | `protocol::tests::categories_keep_slots_separate_where_evidence_level_folds_them` | **已落地**：`build` 通过时 `evidence_level() == Compiled` 而 `tests` 槽仍记 `NotRun`，且此时不列 `Unverified` |
| 类别在线格式稳定 | `protocol::tests::category_evidence_serialises_with_stable_wire_names` | **已落地**：`static_analysis`/`not_run` 等 snake_case 名，无 reason 时字段缺席 |
| `evidence_level()` 不再是导出结论口径 | `mcp::tests::evidence_export_reports_categories_not_a_single_level` | 待实施 |
| 请求→预览→事务→验证链可解析 | `mcp::tests::evidence_export_correlates_preview_transaction_and_verification` | 待实施 |
| 链断裂时 `missing` 显式列出原因 | `mcp::tests::evidence_export_lists_missing_correlation_with_reason` | 待实施 |
| 自述关联 ID 与账本不符即拒绝 | `mcp::tests::evidence_export_rejects_self_reported_correlation` | 待实施 |
| 受控写出拒绝越界/保留设备名/链接改向 | `workspace::tests::write_artifact_rejects_escape_reserved_and_redirected_targets` | 待实施 |
| 原子写失败不留半截文件 | `workspace::tests::write_artifact_failure_leaves_no_partial_file` | 待实施 |
| 排他锁与 apply 互斥 | `workspace::tests::write_artifact_is_exclusive_with_apply` | 待实施 |
| 重复导出幂等、异内容不覆盖 | `mcp::tests::evidence_export_is_idempotent_for_identical_content` | 待实施 |
| 完整性/来源/签名三分且签名显式 `absent` | `mcp::tests::evidence_export_separates_integrity_provenance_and_signature` | 待实施 |
| 脱敏未接入时带告警 | `mcp::tests::evidence_export_warns_when_unredacted` | 待实施 |
| 真实 stdio 子进程上导出可被第三方重算哈希 | `mcp::tests/stdio_cancellation.rs` 扩展或新增集成测试 | 待实施 |

## 未验证

- 验证表中除已标注「已落地」的三行外，其余判据**尚未实施**；本 ADR 只固定设计，任何「已完成」表述都不得引用未落地的行。已落地的三行只覆盖决策 1（类别），决策 2–7（关联账本、受控写出、三分、脱敏、兼容）**一行都还没有实现**。
- `syntax` 槽的规则来源拆分**已核实为不可行**：`VerificationCheck` 无来源字段，故按决策 1 只归入 `StaticAnalysis`，`Heuristic` 记 `not_run`。仍未核实的是：`analyze_source` 内部哪些规则属启发式、哪些属确定性静态分析——若将来要拆分，需要 `VerificationCheck` 先携带规则来源，那是协议变更（受 ADR-0002/决策 D-06 约束）。
- 哈希链 `prev_hash` 在**只追加**目录上的并发语义未实测（锁上移后应被互斥覆盖，但跨进程的锁失效情形未验证）。
- 脱敏管道本身尚未存在，决策 6 只固定「诚实字段」契约。
- 账本淘汰（TTL/容量上限）对长会话中「先预览后导出」的真实可用性未实测。
- 未评估既有 v1.1.1 报告消费者对新增字段的兼容性（ADR-0005 未验证项仍在）。