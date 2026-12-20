# 证据模型（EVIDENCE_MODEL）

2.0 [显式工作项](INTEGRATION.md#跨调用工作项) 以 .codeforge/history 下的事务文件为提交事实。原文及备份可能包含完整私有源码，只用于可信的恢复和撤销。每次授权验证先保存 operations/<操作标识>/*.intent，再写入对应 *.run。执行清单绑定八个逐项记录及前序摘要。意图无回执显示 unconfirmed，禁止推断结果。连续记录缺失或内容损坏会拒绝对账。没有外部锚点时无法检测完整尾段被整体移除。历史宿主关联仍限定单会话。

> 状态：§1–10 保留 G0 历史设计与当时源码事实；不表示当前实现仍有全部历史缺口。§11 记录独立 G4 持久保留增量，不宣称整个 G4 完成。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 相关：[VERIFICATION_MODEL.md](VERIFICATION_MODEL.md)、[SECURITY_MODEL.md](SECURITY_MODEL.md) §9/§10。

## 1. 目标

证据层（L5）回答：**这个结论是怎么得出的，能否被第三方复核，是否被改动过**。

原则：

1. **证据不可折叠**：不同证据类别并存，不合并为单一等级/分数（见 VERIFICATION_MODEL VC-01…VC-05）。
2. **证据不可变**：写入后只追加，不覆盖、不静默删除；撤销操作也必须留痕。
3. **证据可校验**：每条记录含内容哈希，集合含哈希链或清单签名；导出时标注 `verified` / `unverified`。
4. **证据可追溯**：每条记录可反查 `request_id`、`transaction_id`、`plan_hash`、工具版本与实际命令。
5. **证据可重放**：记录足以在等价环境中重放；不可重放项必须显式标注。
6. **证据最小化**：默认脱敏；原始输出仅在显式授权下保留。

## 2. 证据记录模型（目标）

| 字段 | 说明 | 必填 |
|---|---|---|
| `evidence_id` | 稳定唯一 ID | 是 |
| `schema_version` | 记录格式版本 | 是 |
| `codeforge_version` | 产生方版本 | 是 |
| `request_id` | 关联请求 | 是 |
| `transaction_id` | 关联变更事务（无变更时为 `null`） | 是 |
| `plan_hash` | 关联验证计划（无验证时为 `null`） | 是 |
| `category` | 证据类别（Heuristic / StaticAnalysis / CompilerVerified / TestVerified / DifferentialVerified / EquivalenceVerified / BenchmarkEvidence） | 是 |
| `verifier_id` | 产生该证据的验证器 | 是 |
| `command` | 完整 argv 数组 | 是 |
| `cwd` | 实际工作目录 | 是 |
| `env_digest` | 传入环境变量键集合 + 值哈希（不落原值） | 是 |
| `exit_code` | 结构化退出码 | 是 |
| `duration_ms` | 耗时 | 是 |
| `stdout_hash` / `stderr_hash` | 输出内容哈希 | 是 |
| `output_truncated` | 截断标志 | 是 |
| `tool_version` | 工具版本 | 是 |
| `isolation` | 实际隔离级别 | 是 |
| `status` | `passed`/`failed`/`unavailable`/`skipped`/`not_run`/`cancelled`/`inconclusive` | 是 |
| `created_at` | 时间戳（UTC） | 是 |
| `content_hash` | 本记录规范化后的哈希 | 是 |
| `prev_hash` | 前序记录哈希（哈希链） | 是 |
| `redaction` | 脱敏规则 ID 与命中计数（不含原值） | 是 |
| `sensitivity` | `public` / `internal` / `sensitive` | 是 |

## 3. 完整性与存储

| 编号 | 规则 |
|---|---|
| ER-01 | 每条记录写入前计算 `content_hash`（规范化 JSON 的 SHA-256） |
| ER-02 | 记录按追加顺序组成哈希链（`prev_hash` 指向同链上一条） |
| ER-03 | 每个证据束（bundle）含 `manifest`，列出全部记录 ID 与哈希，并含束级哈希 |
| ER-04 | 写入必须原子（temp + fsync + rename），且对目录 fsync |
| ER-05 | 证据目录只追加；不得覆盖既有记录；重复 ID 必须报错而非静默替换 |
| ER-06 | 删除/撤销必须以**新记录**表达（`kind: "revoked"`），不得物理删除原记录 |
| ER-07 | 导出时重算全部哈希并与 manifest 比对，输出 `integrity: "verified" | "unverified" | "corrupted"` |
| ER-08 | 校验失败必须报告首个不匹配记录 ID 与链断裂位置 |

> 签名（公钥/离线签名）为可选增强，不作为 G1 必需项；哈希链为必需项。

## 4. 来源（Provenance）

| 编号 | 规则 |
|---|---|
| EP-01 | 证据必须记录输入快照标识：工作区根、相关文件内容哈希集合、git commit/branch |
| EP-02 | 证据必须记录工具链快照（工具名 + 版本 + 路径来源：系统 / 工作区 / 显式指定） |
| EP-03 | 证据必须记录策略与授权来源（谁、以何种方式授权、策略版本） |
| EP-04 | 证据必须记录实际隔离级别；`none` 必须显式标注，不得暗示沙箱 |
| EP-05 | 缓存命中必须记录：证据来自本次执行还是缓存复用，缓存键与内容哈希 |
| EP-06 | 启发式/静态结果必须携带 `provenance: heuristic | static_analysis`，不得表述为语义事实 |

## 5. 类别与记录的映射

- 一个验证器一次执行 → 一条记录（`category` 单一）。
- 一个结论可引用多条记录；结论中**不得**出现“证据等级”单值字段。
- 缺失类别以 `missing: [category...]` 显式表达，不以“未提及”表达。
- `BenchmarkEvidence` 记录必须额外包含环境信息（CPU 型号、内存、负载、采样数、预热数、方差定义）。

## 6. 关联 ID

| ID | 生命周期 | 说明 |
|---|---|---|
| `request_id` | 每次工具调用 | 贯穿 L2→L5 |
| `transaction_id` | 每次变更事务 | 关联预览/应用/回滚 |
| `plan_hash` | 每次验证计划 | 关联计划与结果 |
| `evidence_id` | 每条证据记录 | 可被结果引用 |
| `task_id` | 长任务（若启用） | 显式句柄，不作为能力凭证 |

## 7. 脱敏

沿用 [SECURITY_MODEL.md](SECURITY_MODEL.md) §10 的 SR-01…SR-04，并补充：

| 编号 | 规则 |
|---|---|
| ER-09 | 事务历史不得明文保存完整源码；必须保存补丁 + 前后哈希 + 可选压缩内容，并标注敏感度 |
| ER-10 | 证据导出默认脱敏；保留原始输出需 `Execute` 级授权并在记录中标注 |
| ER-11 | 脱敏规则版本与命中计数写入记录，原值不落盘 |

## 8. 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| `EvidenceBundle` 无 `schema_version`、无 `codeforge_version`、无哈希、无签名、无 `request_id`/`transaction_id`、无时间戳 | `crates/codeforge-protocol/src/lib.rs:1335-1355`（全仓仅 `BaselineFile` 有 `schema_version`，`:1291`） |
| 全仓无哈希链/签名/防篡改实现 | grep `prev_hash\|hash_chain\|signature\|tamper\|merkle` 无匹配 |
| 证据落盘为 temp + rename，**无 fsync**（文件与目录均无） | `crates/codeforge-fleet/src/evidence.rs:256-274` |
| **只有 fleet 产生证据**；CLI 单仓库路径（review/verify/fix/apply/undo）与桌面端不写任何证据 | `EvidenceWriter` 仅在 `crates/codeforge-fleet/src/runner.rs:382,475,526,707,895,1357` 使用；`apps/desktop/src-tauri/src/lib.rs` 无 evidence 引用 |
| `write_evidence` 存在被丢弃的参数 `_after`，调用方传入的 `after` 被静默忽略；`verify`/`optimize` 路径中 `baseline` 与 `after` 为同一对象，无法区分变更前后 | `crates/codeforge-fleet/src/runner.rs:1345-1357,475-489,526-540` |
| 证据中的验证信息丢弃 `typecheck`/`fuzz`/`differential` 三项 | `crates/codeforge-protocol/src/lib.rs:906-921` |
| 报告把 `syntax` 渲染为 “Format”，且只渲染 8 项中的 6 项 | `crates/codeforge-fleet/src/evidence.rs:228-245` |
| 报告中的“证据”小节直接渲染 `levels()` 的调试字符串，无记录引用、无哈希 | `crates/codeforge-fleet/src/evidence.rs:196-224` |
| `latest()` 以目录名字典序取最大，而目录名含随机 UUID，**不是时间序** | `crates/codeforge-fleet/src/evidence.rs:143-155` + `runner.rs:135` |
| 事务历史明文保存完整前后源码，且 `undo` 成功后物理删除历史文件，无审计留痕 | `crates/codeforge-protocol/src/lib.rs:1544-1550`；`crates/codeforge-transform/src/lib.rs:250` |
| 事务历史无完整性哈希，`load_history` 仅校验 `record.id == transaction_id` | `crates/codeforge-transform/src/lib.rs:312-326` |
| 工具链快照由 `Doctor::scan` 一次性采集，不与具体命令绑定 | `crates/codeforge-fleet/src/runner.rs:143-145` |
| 证据目录可通过 `--report-dir` 指定到工作区外，无边界校验 | `crates/codeforge-fleet/src/config.rs:141-147` |
| fleet 三条命令使用三套不同判定语义（`verification_passes` / `verification_status` / `accepted()`），证据中不记录所用判定函数 | `runner.rs:688,723,1095-1114,1116-1140,526-531` |
| 无脱敏机制；报告与证据可包含路径、源码与工具输出 | 全仓无脱敏实现；`README.md:144-146` 已声明风险 |

## 9. 可转化为测试的证据规则清单

| 编号 | 用例 |
|---|---|
| EVT-01 | 记录必填字段齐备：缺任一必填字段 → 写入失败 |
| EVT-02 | 哈希链：篡改中间任一记录 → 校验报告链断裂位置与记录 ID |
| EVT-03 | 束级 manifest 与记录集合一致：增删记录 → `integrity: "corrupted"` |
| EVT-04 | 原子写入：写入中途 kill -9 → 目录中无半写文件，链保持一致 |
| EVT-05 | 不可覆盖：重复 `evidence_id` 写入 → 报错 |
| EVT-06 | 撤销留痕：撤销后原记录仍存在，且新增 `revoked` 记录 |
| EVT-07 | 关联可反查：由 `evidence_id` 可得 `request_id`/`transaction_id`/`plan_hash` |
| EVT-08 | 类别不折叠：同时存在 Compiler 与 Benchmark 记录时，结论中无单一等级字段 |
| EVT-09 | 缺失显式：未执行 TestVerified → 结论含 `missing: ["TestVerified"]` |
| EVT-10 | 脱敏：含凭据的输出落盘后不含原值，记录含规则 ID 与命中数 |
| EVT-11 | 隔离标注：`isolation: none` 的记录不得出现在任何“已沙箱化”表述中 |
| EVT-12 | 缓存来源：复用缓存产生的记录标注 `cached: true` 与缓存内容哈希 |
| EVT-13 | 导出校验：导出时重算哈希并输出 `verified`/`unverified` |
| EVT-14 | 单仓库路径也产生证据：CLI `change_apply` 成功后存在对应 `transaction_id` 的证据记录 |

## 10. 未验证事项

- 未验证 `latest()` 字典序在真实多次运行下的错误选中率（基于 UUID 目录名的静态判断）。
- 未评估历史证据目录的体积增长与保留策略需求（无现网数据）。
- 未验证 `_after` 参数被忽略对既有报告消费者造成的实际影响（未检索外部消费者）。
- 未评估引入哈希链对现有 v1.1.1 报告格式的兼容影响（需 G1 兼容测试）。

## 11. G4 持久保留、到期与可重试清理（独立开发增量）

本增量依赖 #104；使用已有 `.codeforge/evidence`、schema 2 manifest、内容寻址工件和工作区锁，不引入数据库或并行时间模型。正式 rc.5 的二进制、12 工具与发行身份不变。当前开发服务端新增第 13 个工具 `evidence_retention`。

### 三种生命周期

- 会话关联索引仍是内存中的 30 分钟 idle TTL，进程重启不恢复；已取出的快照保持原意义。关联到期不授权磁盘删除。
- 路径导出可指定绝对 `expires_at`（`codeforge_protocol::Timestamp`，严格 RFC3339）；必须晚于本次观测时刻。每次导出追加 `retention-<manifest完整SHA256>.json`，绑定工作区根、清单完整字节摘要、工件名/完整摘要/字节数、观测时刻与到期时刻。清单本身及 schema 2 不改。未指定到期的旧清单永久固定其引用；后来的导出不修改旧规则。
- 清单、保留规则与处置日志始终保留。只有支持的内容寻址 JSON/SARIF/Markdown 工件可物理删除，而且其所有未处置引用均须到期；未到期或无到期规则的共享引用固定同名工件。

### 按次授权与恢复

`evidence_retention` 的 `status` 只读、不创建目录，也不是隔离快照；`cleanup` 必须同时有宿主 Write 权限和本次 `authorize_cleanup:true`。规则文件不是权限凭据，不触发后台/自动清理。清理与导出、apply、undo 使用同一工作区锁；占锁返回可重试忙碌，不等待并删除正在导出的工件。

清理先写内容寻址的 `disposal-<完整SHA256>.json` 意图，绑定工件完整身份和全部被处置清单完整摘要，再核对文件并删除，最后追加完成记录。删除失败返回错误与已删除列表、实际释放字节和当前实测占用；未完成意图在新进程中可重试。删除成功但完成记录失败时，缺失工件显示 `cleanup_pending`；恢复只补完成记录，不再次计入释放空间。未完成意图阻止该工件的新发布，避免把后来重建的文件误归属于旧处置。恢复完成后可以重新导出相同内容，旧引用仍为 `cleaned`，新引用独立为 `present`。

占用按磁盘文件实际字节重读，包含清单、规则、意图、完成记录和未知普通文件；日志增加可能抵消工件释放，不能从「删除成功」推算净腾出的配额。`max_retained_bytes` 仍是每次导出的上限，计入新增规则；不会因为超限自动清理。

### 状态与安全拒绝

- `reference_status`：`valid` / `expired` / `retained`；到期边界为 `now >= expires_at`。
- `artifact_status`：`present` / `corrupted` / `missing` / `unreadable` / `cleanup_pending` / `cleaned`。处置状态绑定旧清单完整摘要，不因同名同字节文件重建而改变。
- 保留规则和处置日志中的观测时刻建立持久高水位；清理拒绝回拨到其之前。冻结时钟的重复清理幂等；只读状态观察不会持久写时钟。
- 损坏或无意图的缺失工件不删除，返回 `skipped` 与 `complete:false`，不伪称已清理；未知普通文件保留并计入占用。不支持、非法、外工作区、冲突身份、符号/重解析链接、多硬链接记录使清理保守拒绝。
- 已有持久规则时，导出禁止覆盖同名不同字节；重哈希不提升来源可信度。已清理的历史导致续链完整性为 `unverified`，不是 `verified` 或伪装成普通篡改。

### 验收与剩余边界

真实 stdio 子进程测试覆盖生成→规则持久化→新进程读→到期前/恰好/之后→失败→新进程重试→引用与文件一致、共享有效/无期限引用、部分删除失败后的实际占用、删除后完成前失败、回拨/冻结时钟、篡改/缺失/硬链接/外根规则拒绝，以及导出持锁暂停时另一个进程清理拒绝、放行后有效导出固定工件。时钟和故障钩子只在 debug 构建生效；这是程序化服务端验收，不是真实自主 Agent 会话。

单文件发布仍不是多文件事务：规则先于清单发布，若进程在二者之间崩溃，缺失清单会使后续清理保守拒绝，需要操作者确认，不宣称自动恢复所有发布崩溃。非协作写入者的路径竞态、断电目录持久性、不可归属残留的人工恢复、跨所有证据 sink 的清理、默认凭据脱敏和发行签名仍未闭合。原生 runner 的具体源 SHA、实际 merge checkout、job 与结果只在观测后写入 EXECUTION_STATE。
