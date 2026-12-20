# ADR-0010：证据导出的关联、类别与受控写出

2.0 增量决策见 [显式工作项](../INTEGRATION.md#跨调用工作项)。未提供 operation_id 的旧调用继续采用以下会话语义。新接口采用服务端签发的句柄，单请求身份只用于响应、取消和记录。宿主提示与显式句柄互斥。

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
   **条目以槽为单位而非以类别为单位**，这一点必须写明以免读者按「八类＝八个条目」实现或断言：八个槽各占一条（`syntax`/`typecheck`/`fuzz` 三条同属 `StaticAnalysis`，各自带独立 `status`，不折叠），加上不由槽产生的 `Heuristic`，以及仅在所有槽都未通过时才追加的 `Unverified`，因此 `categories()` 的长度是 **9 或 10**，而八个类别名全部出现。槽条目带 `slot` 字段，`Heuristic` 与 `Unverified` 不带。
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
5. **重复导出、并发写与失败恢复有确定语义。** 工件名含内容哈希前缀，重复导出同内容即**幂等**（回读哈希相符则不重写，记 `duplicate: true`）；不同内容不覆盖既有工件而是并列追加，由清单区分。`duplicate` 只描述**工件**，不描述 manifest：manifest 是「本次导出」的记录，按决策 4 只追加，因此重复导出必然新增一个 manifest，目录只增不减。并发写由排他锁与 temp `create_new` 双重兜底，冲突表现为显式 `WorkspaceBusy` 而非静默交错。失败恢复的语义是「**报告并修复**」：写出失败即清理本次 temp，并在返回里列出**已落盘**的工件与未落盘的清单，调用方可据此重试而不必猜测；下一次导出会重新校验上一份 manifest 记录的哈希，篡改以 `content_integrity: corrupted` 与逐条 `integrity_mismatches` 显式上报，篡改副本的 SHA-256 被保留供事后比对。
6. **脱敏是诚实字段，不是占位。** `redaction` 必须反映**实际执行**的管道：无规则命中时记 `{"applied": true, "rules": [], "scanned_bytes": <字节数>}` 表示「扫过且无命中」，与「未扫」可区分；命中时记规则 ID 与命中计数，**原值不落盘**（ADR-0005 决策 7）。在脱敏管道真正接入前，导出一律记 `applied: false`、`rules: []`、`scanned_bytes: 0` 并附告警 `CF_EVIDENCE_UNREDACTED`，不得再输出恒假的 `{"applied": false, "rules": []}` 而不带告警。键名统一为 `scanned_bytes`，避免文档与载荷各写一个名字。
7. **旧字段保留但不得充当结论；载荷版本升为 2。** 既有 inline/path 形状保留（读旧写新），新增字段一律可选或置于新键下；`diagnostics_count`、`path`、`hashes`、`integrity` 保持原义——其中 `integrity` 只表示「束未签名」，永远不再充当等级结论。**`schema_version` 由 1 升为 2**：载荷形状发生了实质变化（新增 `correlation`/`categories`/`content_integrity`/`provenance`/`signature`/`redaction`/`environment` 与清单链），版本号是唯一可被消费者发现的形状信号，静默扩展 v1 会让「读旧字段」的消费者误以为自己读到了完整证据。`evidence_level` **不进入导出载荷**——它在旧导出里也不存在，把它加进来才会造成「单等级结论」的回潮。**同名键不得指两件事**：`evidence.json` 工件内部本就有自己的 `schema_version: 1`（诊断文档形状），与束级 `schema_version: 2` 同名不同义，故该工件加 `document: "diagnostics"` 作判别键，避免读者同时打开两者时以为版本自相矛盾。
8. **束内路径记为可移植形式，不记宿主分隔符。** `artifacts[].relative_path`、`hashes[].written_as` 与 `manifest.relative_path` 一律以 `/` 连接（`.codeforge/evidence/<name>`），**不**直接序列化 `PathBuf`。理由有两条，第二条是决定性的：
   - 证据束是跨平台可查验的物件。`Path::join` 用宿主分隔符，Windows 上会写出 `.codeforge\evidence\...`，Linux 上写出 `.codeforge/evidence/...`，同一逻辑位置得到两个字符串，按字符串比对清单的消费者会看到虚假差异。
   - **`bundle_hash` 覆盖整个工件索引**（决策 4），因此 `relative_path` 进入哈希。宿主分隔符泄漏会让**同一份内容在不同平台产生不同的 `bundle_hash`**，直接推翻决策 4「同字节同束哈希」的承诺。这一条是实测发现的：stdio 验收跑出的真实清单里 `relative_path` 带着反斜杠，而该字段本应是可移植标识。
   代价与边界：`/` 在 Windows 上同样是合法路径分隔符，故可移植形式**不损失可解析性**，验收测试据此断言「按记录路径能真正打开磁盘上的工件且字节数相符」。宿主专属信息（`path` 的绝对路径、`manifest.path`、`environment.workspace_root`、`repository`）**仍按宿主原样记录**——它们描述的是产生证据的那台机器，不是束内位置，抹掉反而会丢失来源信息。本仓已有同样口径的先例（`codeforge-transform` 的 patch 路径、`codeforge-core::context` 的文件标识、`codeforge-mcp` 的指纹），本决策只是把证据束对齐到该口径。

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
| `evidence_level()` 不再是导出结论口径 | `mcp::tests::evidence_export_reports_categories_not_a_single_level` | **已落地**：导出载荷含 `categories` 且八个类别名全覆盖（条目按槽展开，共 9 或 10 条，见决策 1），且断言 `evidence_level` 键**不存在**；`integrity` 仅作兼容字段 |
| 请求→预览→事务→验证链可解析 | `mcp::tests::evidence_export_correlates_preview_transaction_and_verification` | **部分落地**：preview 与 transaction 由真实 `change_preview`/`change_apply` 产生并经账本回读（含 `files` 数与 apply 报告一致）；**verification 环节未跑真实验证**，该测试只断言它落在 `missing` 且理由为 `no_verification`。账本侧的 verification 记录由 `ledger::tests::a_recorded_verification_supplies_the_categories_the_export_reports` 覆盖 |
| 真实 stdio 链路与第三方重算 | `codeforge-mcp/tests/stdio_evidence_export.rs::a_chain_exported_over_stdio_can_be_rehashed_by_a_third_party` | **已落地**：派生真实 `codeforge-mcp` 子进程走完 preview→apply→plan→run→export，`verification.plan_hash` 由真实 `verification_run` 解析（不再落 `missing`）；落盘清单由测试用 `sha2` **独立**重算哈希、字节数与 `bundle_hash` 后与磁盘比对，不复用产出方的 `hash_bytes` |
| 链断裂时 `missing` 显式列出原因 | `mcp::tests::evidence_export_lists_missing_correlation_with_reason`、`ledger::tests::an_unrecorded_request_reports_no_record_for_every_stage`、`ledger::tests::a_missing_request_id_is_distinguished_from_an_empty_record` | **已落地**：四环节全部列出；「有 request_id 但无记录」记 `no_record`，「无 request_id」记 `no_request_id`，两者不混同 |
| 自述关联 ID 与账本不符即拒绝 | `mcp::tests::evidence_export_rejects_self_reported_correlation` | **已落地**：伪造 `transaction_id` 得 `CF_EVIDENCE_CORRELATION`/`Conflict` 且 `.codeforge/evidence` 不存在；**同一测试的后半段**用真实产生的 id 断言被接受，避免「一律拒绝」也能通过 |
| 账本按请求隔离，不因同 root 而串链 | `ledger::tests::records_are_keyed_by_request_and_never_joined_by_root` | **已落地** |
| 账本淘汰被报为候选原因而非确证原因 | `ledger::tests::capacity_eviction_is_reported_as_a_candidate_not_a_confirmed_cause` | **已落地**：容量淘汰记 `ledger_overflow`，且断言**不**声称 `expired` |
| 受控写出拒绝越界/保留设备名/链接改向 | `workspace::tests::write_artifact_rejects_lexical_escapes_and_leaves_nothing_behind`、`write_artifact_rejects_an_absolute_target`、`write_artifact_rejects_reserved_device_name`（`#[cfg(windows)]`）、`write_artifact_rejects_a_linked_directory_pointing_outside`（Windows 用 `mklink /J` junction、unix 用 `symlink`，建链失败即 panic 不空过） | **已落地**（workspace 14 passed） |
| 原子写失败不留半截文件 | 既有拒绝测试；新增 `artifact::tests::corrupted_readback_cleans_temporary_and_preserves_previous_artifact`、`unreadable_temporary_preserves_previous_artifact_and_releases_lock`、`failed_rename_cleans_temporary_and_releases_lock_for_retry` | **本机 Windows GNU 已验证（2026-12-16），run `49819450264` @ `1420c8c` 已在 Windows/Linux 原生测试中逐名通过（job `153497525510` / `153497525547`）**：三测均 passed/exit 0；私有阶段钩子触发真实回读不一致、读失败与文件替换目录失败；临时文件 RAII 清理守卫在成功 `create_new` 后才取得所有权，文件关闭后清理，断言旧工件保留、无 temp、锁释放及重试成功。不是模拟成功，不再以「不可移植触发」免测 |
| 排他锁与 apply 互斥 | `workspace::tests::write_artifact_is_exclusive_with_other_workspace_writes`（持锁写出得 `WorkspaceBusy`）；`transform::tests::apply_refuses_a_workspace_already_locked` 现用**同一个**已上移的锁，故 apply 侧互斥由该测试覆盖 | **已落地** |
| 重复导出幂等、异内容不覆盖 | `workspace::tests::write_artifact_creates_new_files_and_is_idempotent`；导出层 `mcp::tests::evidence_export_path_writes_are_content_addressed_and_idempotent` | **已落地**：同字节 `duplicate == true` 且路径不变、重复导出只追加一个 manifest、三种 format 的三代工件并列共存且互不覆盖 |
| 束内路径记为可移植形式（决策 8） | `mcp::tests::evidence_export_records_workspace_relative_paths_portably` | **已落地**：`relative_path` 等于 `.codeforge/evidence/<name>` 且不含反斜杠，`written_as` 与之一致，`manifest.relative_path` 同形；并按记录路径真正打开磁盘工件、字节数与记录相符，故可移植形式未损失可解析性 |
| 独立验收脚本覆盖 v2 形状 | `scripts/verify_mcp_agent_acceptance.py` 的 ADR-0010 阶段（20 项检查，全脚本 41 项） | **已落地**：真实子进程 + 仅授权临时目录走完链，清单由脚本自己的 `hashlib` 重算（含对工件索引紧凑序列化的 `bundle_hash` 复现），不依赖服务端实现；脚本自身的 `unverified` 列表记下 `full: false`、脱敏管道缺失与 `trusted`/`synthesized` 不可达三条边界 |
| 完整性/来源/签名三分且签名显式 `absent` | `mcp::tests::evidence_export_separates_integrity_provenance_and_signature` | **已落地**：首次导出 `content_integrity == "unverified"` 且 `prev_hash` 为 null；二次导出对既有 manifest 回算得 `verified`；篡改工件后三次导出得 `corrupted` + `CF_EVIDENCE_CORRUPTED` 告警 + `integrity_mismatches` 指名工件与实测哈希 |
| 脱敏未接入时带告警 | `mcp::tests::evidence_export_warns_when_unredacted` | **已落地**：`applied == false`、`scanned_bytes == 0`、`rules` 为空，并带 `CF_EVIDENCE_UNREDACTED` |
| 无关 `request_id` 不串链，且自述真实 id 仍被回验 | `codeforge-mcp/tests/stdio_evidence_export.rs::an_export_under_an_unrelated_request_id_is_not_treated_as_correlated` | **已落地**：真实 stdio 子进程下，用无关 id 导出得四环节全 `missing`（理由 `no_record`）而非误配到同 root 的真实链；再以该无关 id 携带真实 `preview_id`/`transaction_id` 导出得 `CF_EVIDENCE_CORRELATION` 且 `.codeforge/evidence` 不存在 |

## 可选分享摘要

开发分支支持 `evidence_export` 的 `mode: "share"`：需要 Read，仅允许 inline JSON，仍拒绝账本无法证实的关联声明。只复制 `data.share_summary`，不要分享 MCP 原始交互记录（传输仍可能回显请求 ID）。摘要 `schema_version: 1` 只列出诊断严重度计数、验证类别/槽位/状态及已关联或缺失的阶段；路径、自由文本、请求与工件标识、哈希和环境元数据不在摘要中。计数和状态仍可能敏感。

早期实现未接入凭据扫描。当前实现会扫描摘要并报告脱敏元数据，覆盖范围见[公共接口](../PUBLIC_API.md)。摘要模式不写文件、不检验磁盘工件，也无法证明证据完整性或可信度。历史工件保留原始字节。

## 磁盘发布锁范围

路径导出在回读上一代前取得与 apply/undo 共用的工作区锁，持有至当次清单发布完成或报错退出。占锁时报告 `CF_WORKSPACE_BUSY` 且不发布工件，可待锁释放后重试。锁只串行化遵守该锁的持久写入；源码分析在取锁前执行，不是文件系统快照。工件仍逐个发布、清单最后追加，中途失败可留下已发布的工件，不是多文件原子事务。找不到任何清单的空目录可初始化新链；存在无法读取的清单或非 JSON 对象时，导出在写工件前分别以 `CF_EVIDENCE_HISTORY_UNREADABLE` 和 `CF_EVIDENCE_HISTORY_INVALID` 拒绝，不猜测前驱，不以较早的可读清单替代。新清单的 `generated_at` 至少比前驱大一微秒：主机时钟停滞或回拨时，它用于稳定续链顺序，不是独立可信的实时时间戳。

路径导出可选 `max_retained_bytes`（非负整数）：在同一把锁下，根据磁盘现有普通文件和当次待写字节计算总量，包含待写清单，完全相同的已有工件不重复计费。超限在发布前返回 `CF_EVIDENCE_QUOTA_EXCEEDED`；同名但字节不同则拒绝覆盖。该上限按次提供，不是服务端强制全局上限，不自动删除文件，也不覆盖外部进程绕过工作区锁的变更。

历史工件的 `integrity_mismatches[].status` 区分 `incomplete`（引用字段不全）、`missing`（目标不存在）、`unusable`（路径或实体不适合作为工件）、`unreadable`（读操作失败）、`hash_mismatch`（读到字节但与已记录指纹不符）。这些状态与来源信任、签名、会话关联的 TTL 分开；并不把哈希相符当作可信。

## 未验证

- 决策 1—7 现在**都有代码**，但覆盖深度不齐：决策 2 的 verification 环节在**进程内**导出测试里没有跑过真实验证（只断言它落在 `missing`），真实 stdio 验收（`tests/stdio_evidence_export.rs`）已让该环节由真实 `verification_run` 解析，但进程内那条测试仍是弱证据；决策 4 的 `provenance.category` 只会是 `repository`，`trusted` 与 `synthesized` **本构建中不可能出现**，因为没有可信外部内容来源；决策 6 的脱敏管道本身尚不存在。任何「已完成」表述都不得把这三点说成已验证。
- 关联账本的作用域是**单个服务端实例/进程**（`correlation.scope == "single_session"`），不把同实例重新 `initialize` 当作新账本。新增真实 stdio 集成测 `a_new_server_does_not_restore_correlation_from_workspace_history`：A 完成链并导出后退出，B 使用相同 root/request_id，分别自述 A 的 preview/transaction/plan 均应在新增写入前拒绝；无自述导出四阶段 `no_record`、槽 `not_run`，但磁盘 `prev_hash` 继续链接且旧清单字节不变，本机 Windows GNU 三条 stdio 测 passed/exit 0，run `49819450264` @ `1420c8c` 已在 Windows/Linux 原生测试中逐名通过（job `153497525510` / `153497525547`）。新增跨工作区拒绝与混合根标记：记录最初 root，跨根写入账本后不可再作为任一 root 的有效导出链；未记录请求仍允许导出明确缺失，不按 root 拼链。根检查、correlation 和 verification 在同一账本锁内形成固定快照，自述 ID 回验同一快照，避免 review 等待期间另一次记录串入；最终版本本机 Windows GNU 复验 exit 0：fmt check、scoped clippy `-D warnings`、MCP 76 passed / workspace 19 passed / stdio 3 passed，包含固定快照与新磁盘清单续链断言；后续 run `49819450264` @ `1420c8c` 的 Windows/Linux 原生测试已逐名通过：MCP 两侧均 76、stdio 均 3、workspace Windows 19 / Linux 18，完整范围见 ACCEPTANCE_MATRIX §3.8，不以 MSRV check 冒充测试。
- `missing` 中的 `expired` 与 `ledger_overflow` 只是**候选原因**：账本只能观测到「记录已不在且此前发生过淘汰」，无法确证某一条记录为何消失。新增 `ttl_eviction_on_write_reports_expiry_without_waiting` 通过直接将 `touched` 设为 TTL 之前，无睡眠地测试既有写触发清理，本机 Windows GNU passed/exit 0，run `49819450264` @ `1420c8c` 已在 Windows/Linux 原生测试中逐名通过（job `153497525510` / `153497525547`）。这是 rc.5 时的历史行为：仅时间流逝仍可读到旧记录。收尾开发分支改为读写均清理，达到 30 分钟无更新的记录不再供新读取使用。已取得的导出快照由读取方持有，不受后续内存清理影响。仅为已观测到淘汰的请求回报 `expired`/`ledger_overflow`；删除标记最多保留 64 条、30 分钟，标记不在时只报告 `no_record`。此 TTL 不删除磁盘工件或历史清单，也不承诺多文件导出的原子性。
- 原子写新增三条确定性失败测试与统一临时文件清理，本机 Windows GNU 三测已通过（见验证表），run `49819450264` @ `1420c8c` 已在 Windows/Linux 原生测试中逐名通过（job `153497525510` / `153497525547`）。未覆盖实际磁盘写满/写入中断/`sync_all` 故障，也未改变 unix 目录 `sync_all` 失败被忽略的现行语义，不将三条测试等同于全部 I/O 故障已验。
- 受控写出存在一处**未闭合的 TOCTOU**：`enforce_ancestor_boundaries` 用 `symlink_metadata` 检查既有祖先后，`create_dir_all` 与 temp 文件的 `create_new` 之间，目录组件仍可被替换为链接。Rust std 不暴露 `openat` 类 dirfd 接口，可移植闭合需要平台 API；当前只做到「既有链接拒绝 + 末段 `create_new` 防抢占」，**该窗口未测也未闭合**。
- 未指定 `max_retained_bytes` 时，证据目录仍无强制增长上限。按次配额是拒绝新写入的控制，不是磁盘过期、归档或清理策略；历史文件不会因启用配额而消失。
- 篡改检测的语义是「**报告并修复**」：`recheck_previous_manifest` 在写出前回算，随后 `write_artifact` 用正确字节替换被篡改的同名文件。被篡改的原始字节**不落盘保留**，只有其 SHA-256 记入 `integrity_mismatches.found`。若要求保留篡改副本，需要改为拒绝写出，那是不同的语义决策，本文档未做。
- ~~`evidence_export` 的工具注解仍是 `readOnlyHint: true`（`registry.rs`），而 `destination.kind == "path"` 会写盘……**未在本轮修改**，因为改动注解是线协议可见变化，需单独授权与说明。~~ → **已处置（注解改为 `readOnlyHint: false`）**：`registry.rs` 的 `evidence_export` 注解从 `read_only.clone()`（`readOnlyHint: true`）改为 `json!({ "readOnlyHint": false })`，与其 `destination.kind == "path"` 写 `.codeforge/evidence/` 的行为一致（inline 只读模式亦不谎称 readOnly，因静态注解不能随调用变化）。新增回归测 `registry::tests::evidence_export_is_not_annotated_read_only`（断言 `readOnlyHint` 不为 `Some(true)`，对 false-or-absent 均通过、能捕获回退为 true）。**线协议可见变化但非已发布契约破坏**：MCP 二进制从未进入 rc.1–rc.4 发行资产（[ADR-0008](ADR-0008-mcp-protocol-version-support.md) 决策 7），已在 [MIGRATION_NOTES](../MIGRATION_NOTES.md) §5 的 rc.5 客户端可见变化中登记。**残留（本 ADR 不处置，仅登记观察）**：`diagnostics_run` 注解仍为 `readOnlyHint: true`（`AGENT_INTERFACE.md:272` 附「外部引擎时为 false」的措辞），但 diagnostics_run 无 workspace 写入（外部分析器只读源码、输出 findings），注解值本身可辩护，ADR-0010 未将其 Flag 为行为不一致，故不改其注解值；其「外部引擎时为 false」的措辞与静态注解不符属另一文档准确性观察，登记于 EXECUTION_STATE 而不在此扩 scope。
- 锁上移后 `codeforge-transform` 新增对 `codeforge-workspace` 的依赖边；`cargo tree` 的 DAG/无环复核结果见 `EXECUTION_STATE.md` 对应账本行。
- `syntax` 槽的规则来源拆分**已核实为不可行**：`VerificationCheck` 无来源字段，故按决策 1 只归入 `StaticAnalysis`，`Heuristic` 记 `not_run`。仍未核实的是：`analyze_source` 内部哪些规则属启发式、哪些属确定性静态分析——若将来要拆分，需要 `VerificationCheck` 先携带规则来源，那是协议变更（受 ADR-0002/决策 D-06 约束）。
- 真实 stdio 子进程上的导出与第三方重算哈希**已测**（`tests/stdio_evidence_export.rs`，两条用例），但覆盖有边界：验证阶段用 `full: false` 加一条配置里的平凡命令，因此解析到的是**计划与运行记录**的关联，不代表完整验证套件；重算只针对当次选中的一份 manifest，三代 manifest 的链头选择依赖微秒时间戳，**未对时间戳同值竞争做测试**；子进程以继承的 stderr 运行，未断言服务端日志内容。
- 决策 8 的边界（2026-12-16）：`bundle_hash` 是实际工件索引的内容指纹，覆盖 `name`、portable `relative_path`、`logical_name`、`sha256`、`bytes`。**同一份已生成的证据束搬到 Windows/Linux 后应按相同规则重算**；宿主绝对路径留在工件内容中并不妨碍搬运后验证原字节。**分别在不同宿主重新生成**时，工件内的 `repository`、诊断绝对路径可能变化，不承诺两次导出的哈希相等。现有 `evidence_export_records_workspace_relative_paths_portably` 与 `portable_relative_collapses_host_separators_before_hashing` 证明记录路径可打开及宿主分隔符归一，**不等于同一证据束的跨平台搬运验收**。保留既有 runner 证据：run `49760582865` @ `4b05b49` 的 ubuntu job `153294213289` 通过 portable-path 测；run `49780548279` @ `8bc6aab` 的 windows job `153362397741`（288 passed / 0 failed / 3 ignored）与 ubuntu job `153362397864`（285 passed / 0 failed / 3 ignored）均通过 host-separator 测，详见 [ACCEPTANCE_MATRIX](../ACCEPTANCE_MATRIX.md) §4。**同一原束搬运已于 2026-12-16 取到真实双平台证据**：run `49819450264` @ `1420c8c` 的 Linux/Windows archive 实构建、独立解压并运行三个 harness，各 42/91/43 项全过；Linux/Windows transfer 各下载同两份原 ZIP，不重新生成，逐文件与实际索引重算均通过，每一原束的 ZIP SHA-256 与 bundle_hash 两侧一致。完整哈希、job/artifact ID 与边界见 [ACCEPTANCE_MATRIX](../ACCEPTANCE_MATRIX.md) §3.8；原两组路径单测证据保留，未拿单测代替搬运，也不承诺不同宿主分别生成的两束哈希相同。
- 未评估既有 v1.1.1 报告消费者对新增字段的兼容性（ADR-0005 未验证项仍在）。