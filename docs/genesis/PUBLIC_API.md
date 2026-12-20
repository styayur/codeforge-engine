# Genesis 对主线 Rust 调用方的兼容说明

2.0 的 `StoredTransactionRecord.evidence` 为可选字段，旧 JSON 和旧摘要按原格式读取。新建 Rust 结构体字面量需补齐该字段。ReviewCoverage 增加 external_runs 和 cache_hits。VerificationPipeline 的 run_with_evidence 返回逐槽采集信息。SDK 使用 [外部消费示例](../../crates/ergondesu-sdk/tests/consumer.rs) 所示的宿主授权方式。

Ergondesu 的源码 SDK、兼容入口、语义查询、授权与撤销变化见[联合版迁移说明](INTEGRATION.md)。

非时间接口的兼容基线为 8e4cc1c；本次时间迁移集成基线为 main `0bd1b37`，候选分支 `genesis/timestamp-migration`。原 plugin、scheduler、禁用的 AI 提供者及对应协议类型保留，清单发现不会启动插件。已发布的 Genesis rc.5 明确将公共时间类型改为 `codeforge_protocol::Timestamp`，不承诺 Chrono 全 API 源码兼容；已发布 v1.1.1 和 rc.4 资产不变。

| 原入口 | 新能力与边界 |
|---|---|
| CommandSpec、VerificationPlan、VerificationPipeline | 原字段和返回值保留。未绑定执行根的进程请求会被拒绝。调用 with_policy_root 并绑定宿主授权后可用 run_scoped_command。 |
| VerificationCheck、VerificationResult | 需要退出码和原因的调用方使用 run_detailed 或 verify_with_cancellation。MCP 证据保留详细结果。 |
| PreparedFile、ApplyOptions、TransactionRecord | apply 重新在工作区内绑定相对路径并核对公开路径，即使 force 也不能改写目标。apply_with_cancellation 支持取消。磁盘记录保留完整性摘要，verified_history 提供摘要视图。 |
| SyntaxFacts、syntax_facts | syntax_facts_with_imports 额外报告导入与覆盖范围。 |
| FleetRunOptions、RepoExecutionContext | 默认执行器在构造时获取宿主授权。发布方法的旧入口不赋予隐式写权限，显式授权入口使用 _authorized 后缀。 |
| environment、environment_at | 同步入口提供系统及 Git 信息。工具链版本探测使用异步 environment_at_authorized。 |
| 公开错误枚举 | 保留原有变体集合。新增拒绝原因通过 Io 携带，可由 failure() 取得类型化详情。 |

除以下有意的时间类型迁移外，旧代码可以继续构造参数。进程执行、发布、路径校验和验证通过条件遵循当前安全策略，依赖旧宽松行为的调用方应显式提供可信上下文。原始路径工具只供调用方发现和显示，执行路径使用受检查的接口。

## 公共时间类型迁移

12 个字段由 `chrono::DateTime<Utc>`（或其 `Option`）改为 `Timestamp`：`TaskRecord.submitted_at/started_at/finished_at`、`Diagnostic.reviewed_at`、`BenchmarkResult.timestamp`、`ToolchainSnapshot.captured_at`、`BaselineEntry.first_seen/last_reviewed`、`FleetRunSummary.started_at/finished_at`、`TransactionRecord.created_at`、`StoredTransactionRecord.created_at`。`FleetRunSummary::from_repositories` 的 `started_at` 参数同样改型；返回这些记录的接口会传播新字段类型，返回容器及其他参数不变。

直接构造/赋值方用 `Timestamp::now()`；历史字符串用 `input.parse::<Timestamp>()?`（错误类型 `TimestampParseError`）。需要原独立 RFC3339 入口接收范围的调用方用 `Timestamp::parse_from_rfc3339(input)?`，不能用宽松 `.parse()` 替代。Chrono 专属历法、时区及运算调用需由消费者显式迁移，本项目不新增并行时间模型或隐式转换层。

JSON 仍规范化为 UTC `Z` 与 0/3/6/9 位精度；`to_rfc3339()` 和真实 CLI history 保留 `+00:00`。Option 的缺失/null/省略、必填字段拒绝缺失/null、benchmark 缺失取 now、legacy 导入失败取有界 now 均不改。`StoredTransactionRecord` 继续承担持久化摘要，`TransactionRecord` 继续提供不带摘要的公共视图；canonical JSON、固定旧 SHA-256、纳秒排序、时间篡改拒绝及无摘要历史未验证状态保持，不升级或重写旧文件。

运行 cargo test -p codeforge-core --test main_api 检查旧调用方式、未授权命令及被篡改的预览。完整验收还需执行工作区测试与 MCP 脚本。程序化服务端测试不代表外部自主客户端验收。

## 第三方诊断适配器握手（开发分支）

[Adapter v1 JSON Schema](../../crates/codeforge-protocol/adapter-v1.schema.json) 与 `codeforge_protocol::adapter_v1` 定义清单和 UTF-8 JSON 行握手，适配器程序不需要链接任何 CodeForge crate。

- `codeforge adapter discover --root <manifest-dir>`、`codeforge adapter describe --root <manifest-dir> <id>` 读取显式目录或一级子目录的 `adapter.json`，不启动进程。
- `codeforge adapter register --catalog <catalog-dir> --workspace <workspace-dir> --manifest <file>` 将经过 v1 校验的清单写入已存在、由调用者管理且位于分析工作区之外的目录。ID 按 ASCII 大小写折叠后不得重复；注册不启动程序，也不存储任何授权。`discover`、`describe`、`probe` 和 `diagnose` 可用 `--catalog` 代替 `--root`，执行仍须每次显式授权。
- 注册需要目录所在文件系统支持硬链接，以完整文件发布且不覆盖现有条目；并发发现若遇到尚未移除的暂存硬链接会拒绝读取，可在注册结束后重试。发布完成但暂存清理失败会返回「published, but staging cleanup failed」，区别于「cannot publish adapter registration」，已发布条目保留。暂存名 `.adapter-<id>-<pid>.tmp` 记录发布进程；下一次 `register` 只回收「所有者已不存活、内容解析出同一 ID、且与 `registered-<id>.json` 是同一 inode（硬链接）」的暂存名；活跃所有者、无法证明归属或 ID 不符的暂存一律不动，留给操作者按其前提处理。不要把目录交给不受信任的进程写入。
- Windows 和 Linux 上，`codeforge adapter probe --root <manifest-dir> <id> --grant-executable <absolute-local-exe>` 只启动操作者信任且明确指定的本机可执行文件（Windows 为 `.exe`），校验 ID、v1 版本和 `diagnostics` 能力声明；不从清单取执行路径，不传工作区源码。
- Windows 和 Linux 上，`codeforge adapter diagnose --root <manifest-dir> <id> --grant-executable <absolute-local-exe> --workspace <absolute-workspace> --grant-source-workspace <same-workspace> --file <relative-file>` 需要独立的程序与源工作区授权。仓库策略可进一步拒绝执行或读取；适配器须安装在工作区外。只有通过握手才发送单个 UTF-8 文件（最多 64 KiB），并在验证请求 ID、结果长度、诊断条数与 UTF-8 字节区间且进程成功退出后才输出结果。
- 进程启动目录为受信任程序的安装目录，环境默认清空。诊断会话限时 2 秒，Ctrl+C 进入取消路径，失败不返回部分结果。Windows 用 Job Object，Linux 用进程组回收后代。Windows 启动与加入 Job 之间存在窗口，主动脱离组的进程不在保证内。只运行可信程序，独立进程不提供文件、网络或身份隔离。
- [独立构建与授权示例](../../examples/adapters/todo-markers/README.md) 说明 v1 约束。宿主回归见 `cli_adapter_example.rs`，异常进程使用独立测试夹具。

## MCP 持久证据保留与协议选择

rc.5 发行包仍为 12 工具的旧版服务端。当前源码同时支持 `2024-11-05` 和 `2026-07-28` stdio，两者共享 13 个工具、同一权限和证据逻辑。参见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md) 与[迁移说明](INTEGRATION.md)。

- `evidence_export` 的 path bundle 可选 `expires_at`：严格 RFC3339 的绝对未来时刻，使用 `Timestamp`。不适用于 inline 或 share。清单 schema 2 不改，响应增加 `retention`（无规则时 null；否则含 `relative_path`、`expires_at`）。规则绑定清单完整摘要，不保存删除授权。
- `evidence_retention {root, action:"status"}` 需要 Read，返回 `observed_at`、`clock_moved_backwards`、`occupied_bytes` 与独立的引用/工件状态，不写磁盘、不恢复会话关联，也不是隔离快照。
- `evidence_retention {root, action:"cleanup", authorize_cleanup:true}` 另需宿主 Write，并持有与 path export/apply/undo 相同的工作区锁。仅删除本存储内所有有效引用均已到期的可归属工件；无期限旧引用永久固定工件。规则到期、配额不足或重启都不会自动删除。
- 清理先持久写意图，删除后追加完成记录；返回 `deleted`、`completed`、`released_bytes`、`occupied_before`、实测 `occupied_bytes`、`skipped`、`complete`。部分失败是可重试错误，详情保留实际已删除与占用；新进程读取意图重试。未完成意图阻止同工件重新导出，恢复完成后允许新引用，旧引用仍显示 `cleaned`。
- `CF_EVIDENCE_LIFECYCLE_INVALID` 保留 `conflict` 分类与拒绝行为：非法 JSON/名称/摘要、外工作区记录、链接对象、孤立规则或缺失/不一致处置关联标记 `retryable:false`，须修复或恢复后再调用；读取时记录消失、对象身份变化和暂时性 I/O 标记 `retryable:true`，条件改变后可重试。此分类不改变 `CF_WORKSPACE_BUSY`、删除授权或完整性检查。
- 回拨到持久观测高水位之前拒绝清理。篡改/缺失不记为清理成功，非法/外根/链接记录保守拒绝，不删除清单、规则、处置日志或未知文件。已清理旧引用使导出续链 `content_integrity` 为 `unverified`，重哈希不升级来源或签名。

参见 [EVIDENCE_MODEL §11](EVIDENCE_MODEL.md#11-g4-持久保留到期与可重试清理独立开发增量)。跨 sink、非协作写入竞态、所有发布崩溃恢复、默认凭据脱敏与签名不是此增量的完成声明。

## 默认凭据输出脱敏（独立开发增量）

- `codeforge_protocol::redaction::CredentialRedactor` 提供有界输出投影。识别明确凭据字段与常见命名后缀、分离或等号 argv、Authorization Bearer/Basic、Cookie/Set-Cookie、URL userinfo、常见提供者 token 前缀与私钥块；每次调用仅在内存中记住明确字段/argv/环境的值，以遮蔽原值回显。不做熵扫描，不保存凭据字典。
- MCP 对工具结果、源片段、预览 diff 与错误详情应用投影；实际工具输入、执行 argv/env、预览缓存、apply/undo 和磁盘事务记录不改。路径、关联 ID 与既有摘要作为结构身份保留，不能把脱敏后的 diff 当作可直接应用的补丁，或把原文件摘要当作显示文本的摘要。
- 详细验证结果的命令显示、stdout/stderr 与错误消息先脱敏，再截取 500 字符摘要；输出捕获已截断时省略内容，仅保留退出码、原因与截断说明。原始 `run_scoped_command`/`ProcessResult` 仍供解析与执行调用方使用，不承诺其原始数据脱敏。MCP 会话关联保存的是详细验证输出投影。
- 开发候选的 `plan_hash` 改为不透明、随机的会话关联身份，不再公开含凭据 argv 的普通 SHA-256，避免已知计划结构下对低熵值作离线候选比较。内部仍按原始 checks 摘要与工作区匹配，不用脱敏结果判断执行；同一缓存项身份稳定，凭据变化不别名化。缓存最多 64 项，闲置 30 分钟到期，按最久未使用项淘汰；进程重启、到期或淘汰后须重新获取计划，旧身份拒绝执行。账本保存对外身份，既有预览缓存、事务与磁盘证据不迁移。
- `verification_plan` 与 `verification_run` 的 `EvidenceItem.hash` 分别绑定最终脱敏后 `data` 的紧凑 JSON 字节（`serde_json::to_vec`），是显示字节摘要，不是 `plan_hash` 关联身份或原始执行摘要；随机 `plan_id` 变化也会改变计划显示摘要。这不是源代码或宿主动态环境的完整身份承诺。
- 新 JSON/SARIF 工件在结构化诊断投影之后序列化，Markdown 同样经过扫描；内容寻址、工件 SHA-256、bundle hash 与清单摘要均绑定实际写出的脱敏后字节。清单仍为 schema 2，`redaction.applied:true` 表示执行了投影，`replacements` 另报替换次数，`scanned_bytes` 为累计访问的 UTF-8 文本字节（可含重复投影），不是原始文件覆盖率。
- share 仍先裁减为允许字段，再真实扫描输出，并报告 `redaction`；字段裁减本身不是脱敏。没有命中不等于没有秘密，路径/ID、未知格式、编码/拆分/混淆或已截断的源片段、原始输入与日志等不受全部秘密识别承诺；错误输出也不构成传输层所有日志的覆盖声明。
- 识别器还会遮蔽自定义 `*_secret` 字段与 `--*-secret` argv、嵌套数值凭据及其 JSON 转义回显，并覆盖含转义引号或未闭合引号的赋值值。fleet 格式化器失败消息在成功判定之后，以该次命令 argv 投影 stderr 再写入运行摘要。
- 联合开发版在 CLI 文本、错误、结构化结果和诊断日志，桌面 IPC 返回，Fleet 报告、SARIF、展示 diff、快照，以及 benchmark/doctor 版本探测中也应用输出投影。截断的版本输出不参与展示。`patch.diff` 可能含遮罩，禁止把展示副本当成原始可应用补丁。私有事务仍保存回滚所需内容。
- 旧记录经上述展示出口读取时会投影。直接访问旧文件、第三方日志、结构路径和标识符仍可能暴露敏感信息。历史字节和摘要不改，外发前重新生成 share 并检查内容。授权范围与剩余风险见[联合开发版说明](INTEGRATION.md)。
