# 迁移说明（MIGRATION_NOTES）：v1.1.1 → Genesis（v2.0.0-rc 候选）

> 状态：**候选（candidate），未发布**。本文件描述 `genesis/g1-implementation` 分支相对已发布的 `v1.1.1`（`aaf1e13`）在**对外可见行为**上的差异，供评审与后续切版参考。
> 分支尚未合并 `main`、未打 tag、未发布 release；下述条目以「已落地并测试」与「候选待决」两类标注。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。相关：[ACCEPTANCE_MATRIX.md](ACCEPTANCE_MATRIX.md)、[EXECUTION_STATE.md](EXECUTION_STATE.md)、[../ARCHITECTURE.md](../ARCHITECTURE.md)。

## 0. 阅读前提：什么算「对外契约」

本仓的对外契约有三类，迁移影响按类区分：

1. **CLI 行为**（`codeforge` 子命令、参数、退出码、`--json` 字段）——对脚本/CI 消费者。
2. **Rust 公共 API**（`codeforge-*` crate 的 `pub` 项）——对以库形式集成的消费者。
3. **落盘数据格式**（`.codeforge/history`、`baseline`、`fleet` 报告）——对已产生的历史文件与外部读取器。

新增 MCP/JSON 协议面属于**新增能力**（非破坏），但同样在此列出，因为它改变了「Agent 如何调用 CodeForge」这一对外接口。

## 1. 新增能力（非破坏，仅追加）

| 变更 | 对外面 | 落地 | 说明 |
|---|---|---|---|
| MCP stdio 适配器 `codeforge-mcp` | 新协议面 | `a3485b5` | 换行分隔 JSON-RPC 2.0；12 工具；统一信封 `{schema_version, request_id, tool, ok, data \| error{code, kind, retryable, message}}`。协议版本 `2024-11-05`，按官方规格属 **legacy** 修订（`2025-11-25` 及更早使用 `initialize` 握手），故本服务是 **legacy-only**：dual-era 客户端可经 `server/discover` 探测得 `-32601` 回落到 `initialize` 连上，**只讲 `2026-07-28` 且不回落的客户端连不上**。原表述「D-03：仅新握手」有误，已按 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md) 更正。这是**新增**，不影响既有 CLI。 |
| Core API 工具面 | 新增 `pub` 方法 | `a3485b5` | `build_verification_plan` 公开；`CodeForgeEngine::verify_with_cancellation`、`ApplyOptions.cancellation`。仅追加。 |
| 验证计划防调包 | 新输入字段 | `8804a45` | `verification_run` 可带 `plan_hash`；不匹配 → `CF_VERIFY_PLAN_MISMATCH`(conflict)。不带则不校验（向后兼容）。 |
| 证据结构化 | 新字段 | `8de1294` | `VerificationCheck` 增可选 `exit_code`/`reason`（`timeout`/`denied`/`unavailable`/`cancelled`）；旧读取器按缺省忽略即可。 |
| 适配器执行根（PB-07c） | 新增 `pub` 方法 | 本批（[ADR-0014](adr/ADR-0014-spawn-policy-root.md)） | `codeforge_fleet::ToolRunner::with_policy_root(root)`：把适配器命令的执行根交给调用方（fleet 内部传 per-run sandbox 根）。`ToolRunner::default()` 签名不变、仍可用，但其语义由"跳过策略检查"变为"一律拒绝"——见 §2 同名行。仅追加，无签名破坏。 |
| 仓库政策的显式继承面（PB-07g） | 新增 `pub` 类型与方法 | 本批（[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md)） | 原 crate 内私有的 `RepoPolicy` 以 `codeforge_protocol::policy::RepositoryPolicy` 公开（`load` 亦 `pub`；旧名不存在过，故非重命名破坏），并再导出为 `codeforge_verification::RepositoryPolicy`；新增 `CommandSpec::with_repository_policy`、`VerificationPlan::with_repository_policy`、`CodeForgeEngine::with_repository_policy`/`repository_policy`、`ToolRunner::with_repository_policy`、`PolicyEngine::require_with_repository`/`explain_with_repository`、`path::program_matches_designation`。全部为追加：既有 `require`/`explain`/`open` 签名与默认行为不变（不传政策即从被求值根载入，即旧语义）。 |

## 2. 行为收紧（可能破坏依赖旧宽松行为的消费者）

> 这些是**有意的安全/正确性收紧**。若既有工作流依赖旧的宽松行为，需要显式授权后调整。逐条给出触发条件与判定依据。

| 变更 | 旧行为（≤v1.1.1） | 新行为 | 依据/测试 |
|---|---|---|---|
| **路径边界**（M1-6，D-11 直接切换） | 越界绝对路径/`..`/符号链接目标可被读写 | 越界一律 `OutsideWorkspace` 拒绝；逐级解析符号链接（含末段）后再复校 | `codeforge-workspace` `resolve_checked` 全套；`rejects_symlink_escape_from_workspace`；`undo_rejects_history_pointing_outside_workspace`（见 [ACCEPTANCE_MATRIX](ACCEPTANCE_MATRIX.md) PB-01…PB-08） |
| **执行默认拒绝** | `.codeforge.toml` 自定义命令、外部引擎可按配置执行 | 政策引擎唯一化至 `codeforge-protocol::policy`；`Execute`/`Write` **默认拒绝**；不可信仓库经 `.codeforge.toml` **无法自授权**执行；外部程序须在允许列表 | `policy_root_default_denies_execution`、`policy_root_enforces_program_allowlist`；MCP `diagnostics_run_denies_external_engine_without_execute_grant`（`c58b8fa`） |
| **历史完整性** | `.codeforge/history` 仅按 id 匹配即信任 | 记录携带 `integrity`（去除自身字段后规范 JSON 的 SHA-256）；`undo`/`history` 加载校验，篡改即拒 | TX-04 `undo_rejects_tampered_history_content`（`0dd599e`） |
| **原子写 + 回读** | 无 fsync、无 rename 前复核 | temp+fsync+rename；rename 前回读比对字节，不匹配丢弃 temp | TX-01/TX-03（`f498c1c`） |
| **工作区排他锁** | 并发 apply/undo 竞争 | `.codeforge/workspace.lock` 排他；已占用 → 快速失败(Conflict)，不再静默竞写 | CM-01…CM-05 `workspace_lock_excludes_concurrent_holders_and_releases`（`66ac4e7`） |
| **取消贯穿** | 超时仅杀直接子进程 | `CancellationToken` 贯穿 protocol→verification→transform→MCP；超时/取消终止**整个进程树**（Job Object/进程组） | CN-01…CN-04、CE-07 `timeout_terminates_descendant_process_tree`（`b6d485f`/`2412483`/`32f337d`） |
| **验证判定** | 缺失必填槽位可被判通过；format/lint 冒充 syntax/typecheck | `accepted()` 要求必填证据为正证据；槽位语义约束；skipped/unavailable **不计通过** | VG/VR `accepted_requires_positive_evidence_for_required_slots`、`format_and_lint_config_do_not_impersonate_other_slots`（`f0cb7a9`） |
| **规则误改写** | `GO-PERFORMANCE-001` 对含 `>= 0` 的父节点整体重写（含 `>= 0x10`）且标 `safe` | 仅精确 `>= 0` 才重写；带反例回归 | R-08 `go_presence_check_does_not_rewrite_index_threshold`（`ecf227f`） |
| **证据取最新** | fleet `latest()` 按 UUID 字典序 | 按修改时间；被丢弃的 `_after` 写出修复 | EV-01/EV-02 `latest_uses_modification_time_not_lexical_order`（`c7a4770`） |
| **证据哈希语义** | 指纹易被误读为签名 | 明确标注为指纹；MCP `evidence_export` 附 `CF_EVIDENCE_UNVERIFIED`，integrity=`unverified` | `evidence_export_inline_labels_integrity_unverified`（`a3485b5`+`c8f057f`） |
| **路径边界改为类型强制**（PB-07 第一阶段，[ADR-0013](adr/ADR-0013-workspace-path-type.md)） | 校验通过后返回**裸 `PathBuf`**，已校验与未校验在类型上不可区分；边界判定有 6 份实现并存，fleet 沙箱改写用的是字节精确 `Path::starts_with` + `strip_prefix(..).unwrap_or(path)` | 写/锁/undo 汇点只接受 `WorkspacePath`（唯一构造入口 `bind`/`bind_pending`），包含判定收敛到 `codeforge-protocol::path` 一份。两处**可观察**收紧：① 空串/`.` 这类"无法为文件命名"的目标，MCP 错误码由旧 `CF_NOT_REGULAR_FILE` 改报 `CF_PATH_ESCAPE`（Denied，不可重试）；② fleet 适配器命令里含 `..` 的绝对参数**不再**被改写成 `<sandbox>\..\x`（旧写法会把工具从沙箱里指回实仓），大小写不同的同一仓库拼写现在会正确改写 | protocol `bind_*`/`relative_*` 7 条、workspace `write_artifact_rejects_targets_that_cannot_name_a_file`/`resolve_checked_returns_a_path_bound_to_this_workspace`、fleet `replace_paths_*` 2 条；既有拒绝样本（`undo_rejects_history_pointing_outside_workspace` 等）断言未改仍绿 |
| **供应链门禁与 crate 元数据**（[ADR-0012](adr/ADR-0012-supply-chain-gate.md)） | 14 个成员不声明 `publish`（事实上 crates.io 全 404）；`Cargo.lock` 锁 `serde/serde_core/serde_derive 1.0.229` 与 `pin-project-lite 0.2.18`，四者上游**已 yank**；`deny.toml` 存在但从未被任何工作流引用，且对 cargo-deny 0.22 是无效配置 | 成员显式 `publish = false`（根 `[workspace.package]` + 成员 `publish.workspace = true`），配合 `allow-wildcard-paths` 使工作区 path 依赖不再被记为通配版本；`wildcards = "deny"`、`yanked = "deny"` **均未放宽**，lockfile 升到未 yank 的 `1.0.230`/`0.2.19`（semver 兼容位版本）。影响面：若有人想 `cargo publish` 这些 crate，现在必须先移除该声明 | `cargo deny check` exit 0（0 error / 41 warning）、`cargo audit` exit 0（allowed warnings 6 → 2）、三门复验、`security.yml` 的 `cargo-deny` job 已在 ubuntu-latest 绿色执行一次（run `49313824001`，`pull_request`/merge ref） |
| **内容驱动的路径不再决定读写目标**（PB-07 第二阶段，[ADR-0013](adr/ADR-0013-workspace-path-type.md) 决策 10） | ① MCP 证据复检按清单 `artifacts[].name` 直接 `join` 读取，磁盘上的清单字符串因此成为"该进程可达任意路径"的哈希 + 存在性探针；② fleet 证据目录名（`run_id-仓库名`）直接 join，绝对原文会**丢弃报告根**、`..` 向上走；③ `WorkspacePath::bind` 只解析候选不解析根 | ① 名称先 `WorkspacePath::bind(evidence_dir, …)`，界外/保留名/无法解析一律记为 `unusable artifact name` 的 mismatch 且**不做读取**（错误面不变，仍走 `integrity_mismatches`）；② id 先过 `RelativePath::parse` 再 `bind_pending`，拒绝即 `FleetError::EvidencePathRejected`，配置回落名只取末段组件；③ `bind` 现在也 canonicalize 根：**根不存在时由"照样接受、事后判界外"改为返回 `PathBoundary::Unresolvable`**——这是本阶段唯一新增的失败面，也是 Windows 上 plain 根误判为越界的修复 | mcp `manifest_artifact_names_cannot_reach_outside_the_evidence_directory`（界外两条 mismatch 且无 `found` 字段）、protocol `binding_resolves_a_root_the_caller_spelled_plainly`、fleet `evidence_ids_cannot_name_a_directory_outside_the_report_root`（拒绝时报告根都没被创建） |
| **子进程执行必须有显式执行根**（PB-07c，[ADR-0014](adr/ADR-0014-spawn-policy-root.md)） | `CommandSpec` 未调 `with_policy_root` 时，`run_command` 走 `if let Some(root)` 的**假分支**：整个策略引擎被跳过，进程直接 spawn；`cwd` 从不参与判定，可指向工作区之外 | 两条新判定，都返回既有的 `VerificationError::Denied` 变体、只多两个 `code` 值：① 无根 ⇒ `CF_POLICY_ROOT_MISSING`（与"策略没批"的 `CF_POLICY_DENIED`/`CF_POLICY_COMMAND_DENIED` 可分）；② 根与 `cwd` 各 `canonicalize` 后做包含判定，越界或任一侧不可解析 ⇒ `CF_PATH_ESCAPE`。**调用方影响**：`codeforge benchmark`（CLI 与桌面共用）、fleet 适配器执行 / `doctor` 工具链探测 / `gh pr` 此前都不绑根，在无 grant 会话里从"能跑"变"拒绝"；第三方 Rust 消费者直接构造 `CommandSpec` 时同样必须绑根。探测类站点改绑"可执行文件所在目录 + `Analyze`"，fleet 适配器绑 **per-run sandbox 根**（不是仓库路径） | verification `missing_policy_root_is_refused_not_unchecked`、`cwd_outside_the_policy_root_is_refused`（含 plain 根 + canonical `cwd` 不误判）、集成 `unbound_policy_root_binds_root_missing_reason`；既有拒绝样本断言未删改，14 个测试构造点仅补根/授权/`cwd` |
| **fleet 格式化不再重放 edit 到沙箱**（[ADR-0015](adr/ADR-0015-fleet-sandbox-verification.md)） | `run_formatter_pipeline` 已在 sandbox 内跑适配器，sandbox 即"改动后"状态；旧 `verify_sandbox_with_transformations` 仍对同一 sandbox `preview + apply(force:true)`，文件变长时把整段结果接到已含它的文本前面留下残尾，**`--apply` 的放行依据据此失真**（合法改动被判 `VerificationFailure`，反向也可能放行不健康改动） | 直接验证 sandbox 现况，但验证前逐文件 `WorkspacePath::bind` → 读取 → 与 `PreparedFile::after` 比对；**不一致或无法解析 ⇒ `FleetError::TransformationFailed` 拒绝产出验证结论**（新增失败面：沙箱在探测后被改写时 `fleet format` 由"照样出结论"变为显式失败） | fleet `sandbox_verification_refuses_a_replayed_formatter_edit`（钉住"重放必可见地损坏" + `drifted`/`unusable` 两类拒绝）；本机 GNU 真实 `fleet format --apply --report-dir` 两条口径已通过（报告 `209db1f7…`/`b132b104…`，见 ADR-0015 验证表），Linux runner 复验待取 |
| **程序允许列表按"同一可执行文件"比对**（[ADR-0016](adr/ADR-0016-program-spelling.md)） | `ProgramScope::admits` 与仓库侧 `narrows` 都是裸 `==`：fleet/core 把 `find_executable` 解析后的 `D:\apps\tools\cargo\bin\cargo.exe` 交给比较，而 grant 常写成 `cargo`、`D:\…\cargo`（省扩展名）或另一种大小写/分隔符 ⇒ 同一个文件被当成两个授权对象，真实运行报 `CF_POLICY_COMMAND_DENIED` | 两处比较改走 `protocol::path::same_program`：**只统一同一文件的不同写法**（分隔符、盘符/`\\?\` verbatim 形式、Windows 大小写、末组件 `.exe` 有无），不做任何文件系统解析、不跟随联接、不做 basename 或通配。**仍不互认裸名与绝对路径**——裸名授权"`PATH` 当时解析出的那个程序"，绝对路径授权"那一个文件"；需要哪种就写哪种。操作员可从拒绝消息里成对出现的两侧拼写直接改写出可执行的那条 | protocol `same_program_ignores_windows_spelling_variants` / `same_program_keeps_unix_case_and_extension_meaningful` / `bare_and_absolute_programs_are_different_authorities` / `listed_program_grant_follows_one_executable_across_spellings` / `repository_narrowing_follows_one_executable_across_spellings`；本机 GNU 真实 `codeforge benchmark`（异形 grant exit 0）与 `fleet format --apply`（混合异形 grant，沙箱内 `cargo check`/`test` passed）+ 两条反例（裸名 grant、`['sh']` 仓库条目仍拒）〔**仓库侧半边已由 [ADR-0017](adr/ADR-0017-repository-policy-inheritance.md) 更正**：`narrows` 不再用 `same_program`，改为"工具名"匹配；宿主 `admits` 的两种授权语义与"裸名 ≠ 绝对路径"结论不变〕 |
| **仓库政策随工作区身份继承到沙箱**（PB-07g，[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md)） | `.codeforge/policy.toml` 只在**被求值的根**上读取，而 `Sandbox::create` 复制工作区时排除 `.codeforge`、fleet 适配器与沙箱验证都在沙箱根 spawn ⇒ 仓库的 `allowed_programs` 与 `[permissions] execute = false` 对 `fleet format --apply`、`transform_refactor`、`core::optimize` 候选树**恒不生效**（实测仓库 `['sh']` + 宿主 `*` 仍跑完 cargo 并事务落盘），同时"诚实写 `["cargo"]`"在沙箱外的路径上又因绝对解析而自我封锁 | 两条一起改：① 政策由**源工作区**载入并沿 `CommandSpec.repository_policy` → `VerificationPlan` → `CodeForgeEngine` → fleet `ToolRunner` 显式继承（沙箱/候选树的执行边界仍是**沙箱根**，`path_within(root, cwd)` 与操作员对临时目录的 grant 要求不变）；② 仓库条目改为**工具名**匹配 `program_matches_designation`——裸名/相对条目覆盖解析后路径的尾组件（`cargo` ⇒ `D:\apps\tools\cargo\bin\cargo.exe`），绝对条目仍按"同一文件"，含 `.`/`..` 的条目永不放宽。**方向只有收紧**：宿主 `admits` 先跑且继承只带入仓库的拒绝列表，仓库不能自授权也不能越过宿主。**对外可见差异**：以前能在 fleet 上跑的"仓库写了不含所需工具的 `allowed_programs`"的工作流，现在会在 spawn 前 `CF_POLICY_COMMAND_DENIED`/`CF_POLICY_DENIED` 并点名**源仓库**政策文件；反过来裸名条目的误拒消失。拒绝消息新增"in .codeforge\\policy.toml"来源标注，脚本按消息文本断言者需同步 | protocol `bare_repository_entry_covers_the_resolved_program` / `designation_entry_covers_a_resolved_program_on_windows`（unix 侧另有 `designation_entry_matches_trailing_unix_components`，本机不编译）/ `inherited_repository_policy_narrows_a_sandbox_root` / `inherited_repository_policy_denies_a_level_at_an_unrelated_root` / `inherited_repository_policy_never_widens_the_host_grant`，fleet `runner_applies_the_inherited_repository_policy_to_adapter_plans`，verification 集成 `inherited_repository_policy_denies_before_the_spawn`；本机 GNU 真机五条（fleet `['sh']` 拒 + fleet 级别拒 + fleet 诚实条目成功并沙箱验证 passed + 直连 verify 裸名 3 passed + 直连 `['rustfmt']` 仍拒，日志 `D:/temp/cf-pb07c/gates/adr17-*.json`） |

## 3. Rust 公共 API 破坏性移除（死代码清理，D-07/D-08/D-09）

以下 `pub` 项已删除。删除前已用 ripgrep 证实 **crates 内 `.rs` 零引用**；**未在 crates 之外穷尽核验外部 Rust 消费者**（诚实标注为待决风险，见 [RISKS.md](RISKS.md) §3）。若存在外部消费者，这属破坏性变更，需要主版本号迁移。

| 移除对象 | crate | 提交 | 备注 |
|---|---|---|---|
| `codeforge-plugin`（`PluginManager`/`PluginManifest`/`discover_engine_manifests` 等） | 整 crate | `737a99f` | 仅被自身单测引用；无加载/执行/沙箱 |
| `codeforge-scheduler`（`TaskScheduler` 等） | 整 crate | `c79a3c5` | 全仓零引用；取消/超时改由 `codeforge-protocol::CancellationToken` 承载 |
| `core::ai`（`AiProvider`/`AiPolicy`/`DisabledAiProvider` 等 6 类型） | `codeforge-core` | `e723372` | 恒 Disabled/Unsupported，引擎从不调用；连带去 `async-trait` |
| `protocol::TaskRecord`/`TaskStatus` | `codeforge-protocol` | `d591cb4` | scheduler 删除后无构造/读取/序列化；**保留** `EngineMetadata`/`PluginPermission`（`project_inspect` 经适配器实际返回） |
| `engines/*/engine.toml`（6 份 manifest + 6 README） | 数据文件 | `a37666f` | 仅被已删 plugin 读取；工具元数据已在 `codeforge-engines/src/tools.rs` |
| `[workspace.package]` 的 `authors`/`homepage`/`keywords`/`categories` | `Cargo.toml` | `c2f8176` | 从未被任何成员 crate 以 `field.workspace = true` 消费（cargo 报 unused-field 警告） |

### 3.1 签名与类型破坏性变更（PB-07 第一、二阶段，非死代码清理）

以下项**有消费者**，变更是为了让"未绑定的路径"在编译期不可表达。外部 Rust 消费者若直接调用会编译失败；`codeforge` 的 CLI/MCP/HTTP 面不受影响（仅类型签名变化，无字段与线格式变化）。

| 变更对象 | crate | 旧 → 新 | 迁移方式 |
|---|---|---|---|
| `WorkspaceLock::acquire` | `codeforge-workspace` | `(&Path)` → `(&WorkspacePath)` | 先 `WorkspaceManager::bound_root()` 或 `WorkspacePath::bind(root, root)`，再取锁 |
| `WorkspaceManager::resolve_checked` | `codeforge-workspace` | `Result<PathBuf, _>` → `Result<WorkspacePath, _>` | 需要裸路径时用 `.absolute()`；需要相对名时用 `.relative()` |
| `WrittenArtifact.path` | `codeforge-workspace` | `PathBuf` → `WorkspacePath` | 同上（MCP 侧序列化仍取绝对路径字符串，输出逐字不变） |
| `PreparedFile.path` | `codeforge-transform` | `PathBuf` → `WorkspacePath` | 字段对 crate 外只读；桌面取的是 `relative_path`，无需改 |
| `WorkspaceError::InvalidRelative(PathBuf)` | `codeforge-workspace` | 新增变体 | **非穷举 `match`** 的外部消费者会编译失败；MCP 已显式映射到 `CF_PATH_ESCAPE` |
| `hash_file` / `detect_languages` | `codeforge-workspace` | `pub` → 删除 | 二者为无边界校验的任意路径读原语且 crates 内零引用；改用 `WorkspaceManager::records()`/`refresh_file()` |
| `serde` 依赖 | `codeforge-workspace` | 移除 | 该 crate 无任何 serde derive（`Cargo.toml` 里是未使用依赖）；`Cargo.lock` 相应少一条边 |
| `FleetError::EvidencePathRejected { id, reason }` | `codeforge-fleet` | 新增变体 | **非穷举 `match`** 的外部消费者会编译失败；CLI/桌面侧只取 `to_string()`，工作区内无结构化匹配依赖。旧行为是静默按内容拼路径写出去，没有对应错误 |

## 4. 数据格式兼容性

| 文件 | 变更 | 读旧/写新策略 | 状态 |
|---|---|---|---|
| `.codeforge/history/*.json` | 新增 `integrity` 字段 | 加载时校验完整性 | **待核验**：旧版无 `integrity` 的历史文件在加载时的确切行为（拒绝 vs 视为可信重建）需实测确认，见 §6；未确认前不得声称「旧历史无缝兼容」 |
| `baseline` / `fleet` 报告 | 本轮未改 schema | — | 引入 `schema_version` 属 M3/M4 计划（[MIGRATION_PLAN.md](MIGRATION_PLAN.md) §5），候选未落地 |

## 5. 版本标识与切版清单（下一个候选 = `v2.0.0-rc.5`，未执行）

`v2.0.0-rc.1` … `v2.0.0-rc.4` 的 tag 均已存在（rc.1–rc.3 的 tag 在但发行页从未发布，rc.4 已发布预发布）。按用户指令**保留全部旧 tag、不移动、不覆盖旧发行资产**，因此下一个候选从 `rc.5` 起切，不为单个小修复切一版。

切 `rc.5` 前，按 `scripts/check_release_metadata.py` 的校验，以下必须一致到 `2.0.0-rc.5`：

1. `Cargo.toml` → `[workspace.package] version`（级联全部 `codeforge-*` crate）。
2. `Cargo.lock` 中所有 `codeforge-*` 包版本（`cargo build`/`cargo metadata` 重算）。
3. `apps/desktop/package.json` 与 `apps/desktop/src-tauri/tauri.conf.json` 的 `version`。
4. 新建 `docs/releases/v2.0.0-rc.5.md`（`release.yml` 的 `body_path` 需要）。
5. `CHANGELOG.md` 增 `## v2.0.0-rc.5` 小节。
6. CLI `codeforge --version` 输出须等于 `codeforge 2.0.0-rc.5`（`release.yml` build 阶段冒烟断言）。
7. tag `v2.0.0-rc.5` 与 `--tag` 传入值一致。
8. 发布前用**显式的必需资产清单**核对产出（[ADR-0011](adr/ADR-0011-mcp-delivery-route.md)：CLI 归档 ×2 平台、MCP 归档 ×2 平台、桌面安装器 ×3、`checksums.txt`），缺项即不得发布。

除以上 8 项元数据一致性外，切候选前还须**对分支头本身**手动触发一次 `Security`（`workflow_dispatch`，[ADR-0012](adr/ADR-0012-supply-chain-gate.md) 决策 8）并在台账/发行说明引用该 run id：`pull_request` 审的是 merge ref，主干修补会掩盖分支自身的 lockfile 回归，二者不可互替（R-21 的实证即在此）。基线样例——run `49318847230` @ `ec3042a` 四 job 全绿。

`rc.5` 的发行说明**必须**包含以下条目（缺任一项即视为发行说明不合格）：

- **MCP 服务的启动路径**：归档内可执行文件名、stdio 传输、握手顺序，以及本服务是 **legacy-only @ `2024-11-05`** 的事实与三类客户端（legacy / dual-era / 只讲 modern）的可连性——照抄 [AGENT_INTERFACE.md](AGENT_INTERFACE.md) §6.1，不得简化成「支持 MCP」。
- **MCP 客户端配置示例**：`mcpServers` 片段，并说明 `CODEFORGE_ALLOW_*` 是宿主会话级授权、仓库内容不能自提权（[ADR-0006](adr/ADR-0006-trusted-authorization-sources.md)）。
- **自 rc.4 起的累计修复**：PB-06 Windows 保留设备名拒绝、PB-07 第一阶段路径边界类型化 + 第二阶段入口面收口（证据清单 `artifacts[].name`、fleet 证据目录 id、`bind` 自行解析根；**含 §3.1 的 8 项签名/依赖变更**，对外部 Rust 消费者是破坏性的）、授权来源门禁、在飞取消、依赖分析、证据关联导出、发行链 MCP 归档、**程序拼写判定**（[ADR-0016](adr/ADR-0016-program-spelling.md)：同一可执行文件的异形写法不再被当成两个 grant）、**仓库政策继承到沙箱**（[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md)：`fleet format --apply`/重构/`optimize` 现在真的受仓库 `allowed_programs` 与 `[permissions]` 约束，且仓库裸名条目不再误拒）——rc.4 的资产里**没有** MCP 二进制，这一点必须在说明里写明，否则用户会去找一个不存在的文件。
- **合入主干带来的安全修复**（`69147ea` 吸收 `origin/main@9c04c55`，见 [RISKS.md](RISKS.md) R-21）：`serde_json 1.0.154 → 1.0.157`（RUSTSEC-2026-0649/0650/0659 三条已修补告警）、四个工作流的 action 全部 SHA 固定、`dompurify 3.4.17 → 3.5.1`、Monaco editor 过滤器补丁。**必须写明已发布的 rc.4 资产仍含这三条告警**（`git show v2.0.0-rc.4:Cargo.lock` 实测为 `1.0.154`），否则读者会把「rc.4 CI 绿」误读成「rc.4 无已知可修告警」。
- **供应链门禁**（[ADR-0012](adr/ADR-0012-supply-chain-gate.md)）：`cargo deny check` 首次真正在 CI 里执行，且 `security.yml` 新增 `workflow_dispatch` 使门禁能审分支头本身（不再只有 merge ref）；成员 crate 声明 `publish = false`（若要发布需先移除）；`serde`/`pin-project-lite` 升到未 yank 版本；chrono 的 `unmaintained` 走**到期自封** ignore（`2027-06-30`），迁移未决项为 D-16/R-22。
- **未验证项如实列出**：Linux/tar 投递路线、代码签名、真实外部 Agent 验收（BLOCKED 及其确切前置条件）。

> 触发链：`release.yml` 对 `push: tags: ["v*"]` 立即在 windows/linux 上全量构建并 `softprops/action-gh-release` 发布资产（`prerelease` = tag 含 `-`，`overwrite_files: true`）。因此 **push 该 tag 即等于对外发布一个 GitHub 预发布版本**，属不可逆/公开动作，须单独确认后再执行；本文件与上述 1–8 的落地可在分支上先行准备并复验（`python scripts/check_release_metadata.py --tag v2.0.0-rc.5`）。
>
> 已发布的 `v2.0.0-rc.4` 发行页正文**不得**回头编辑（[ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md) 决策 7）：其资产不含 MCP 二进制，改仓库副本只会让仓库与发布页漂移。

## 6. 未验证 / 待决（不得记为通过）

- 外部 Rust crate 是否引用第 3 节移除的符号（仅证 crates 内零引用，见 [RISKS.md](RISKS.md) §3）。
- 旧 `.codeforge/history` 文件在无 `integrity` 字段时的确切加载行为（拒绝 / 静默通过 / 需一次性升级命令）。
- Windows 平台符号链接/junction/长路径/UNC、进程树残留实发率——须在 Windows runner 实测（本机 GNU 目标未覆盖，见 [ACCEPTANCE_MATRIX](ACCEPTANCE_MATRIX.md) §4）。
- PB-07 第一阶段的跨平台测试口径**已由真机 runner 闭合**：CI run 49333886448（commit `9252caf`）windows-latest 作业 `151810234897` 跑绿 `relative_path_rejects_reserved_names_and_colons_on_windows`、`replace_paths_matches_a_differently_cased_windows_spelling`、`preview_rejects_reserved_device_name_on_windows`、`relative_is_case_insensitive_on_windows`（24 阶段 238 passed / 0 failed），ubuntu-latest 作业 `151810234532` 跑绿 `relative_path_keeps_unix_legal_names_on_unix`、`preview_rejects_symlink_escape`、`rejects_symlink_escape_from_workspace`（24 阶段 235 passed / 0 failed）。**仍未做**的是同一条链路的逐字节产物比对："磁盘/线格式不变"目前仍是类型与构造点层面的论证 + 既有断言仍绿，须对 `9252caf^` 与 HEAD 各建一次 worktree 跑证据导出，比对 `manifest-*.json` 与 `.codeforge/history/*.json`。macOS 侧本轮无任何运行证据（`ci.yml` 无 macos 作业）。第二阶段的三条新测**已取到真机 runner 结果**：CI run `49484728833`（commit `c9e1710`）windows-latest 作业 `152336539874`（24 阶段 241 passed / 0 failed / 3 ignored）与 ubuntu-latest 作业 `152336539380`（24 阶段 238 passed / 0 failed / 3 ignored）两侧均见 `binding_resolves_a_root_the_caller_spelled_plainly`、`manifest_artifact_names_cannot_reach_outside_the_evidence_directory`、`evidence_ids_cannot_name_a_directory_outside_the_report_root` 三条 `... ok`；同一提交的 Security `49484728758`、CodeQL `49484722658`、GLib `49484728706` 全 success。
- PB-07c（[ADR-0014](adr/ADR-0014-spawn-policy-root.md)）的执行根两条判定**真机结果已回填**：CI run `49490314191` @ `3463452` 三作业全 success——windows-latest `152355111864` 24 阶段 **244 passed / 0 failed / 3 ignored**、ubuntu-latest `152355112197` 24 阶段 **241 passed / 0 failed / 3 ignored**（两侧平台专属 `#[cfg]` 测数量差 3 与本分支既有口径一致）、Rust 1.90 MSRV `152355112348` success；三条新测 `missing_policy_root_is_refused_not_unchecked`、`cwd_outside_the_policy_root_is_refused`、`unbound_policy_root_binds_root_missing_reason` **在两侧均 `... ok`**；同提交 Security `49490314283`、CodeQL `49490308584`、GLib `49490314112` 全 success。
- PB-07c 要求的**改绑后端到端真实执行已跑通**（此前"一次都没观察过"的缺口已关闭）：`codeforge benchmark` 在宿主 grant 下 exit 0（3 样本，median 72.161 ms / p95 74.868 ms / variance 5.221550）；无 grant 时先得到 `CF_POLICY_DENIED … no trusted grant opens execute for \\?\D:\temp\…`，说明新绑定确实生效而非形式；`codeforge doctor` 在**零 grant** 会话里真实执行探针（`rustfmt 1.11.0-stable (20ddd01716 2026-11-25)`、`cargo 1.100.1 (3acc79c0c 2026-11-05)`、`gofmt` 可执行、缺失工具报 `missing` 而非拒绝，exit 0）——验证"可执行文件目录 + `Analyze`"这条探测口径在任何 grant 下都可用。
- 补跑端到端时暴露并已修复一处**先于 Genesis、且已进入 rc.1–rc.4 的 fleet 缺陷**（[ADR-0015](adr/ADR-0015-fleet-sandbox-verification.md)）：`fleet format --apply` 把"仓库原文全字节 → 格式化全文"的 edit 重放到**已经含有该格式化结果**的 sandbox 上，文件变长时留下残尾，而被 `--apply` 当作放行依据的 `sandbox_verification` 度量的正是这个被自己损坏的状态（本机看到合法改动被判 `VerificationFailure`，反向漏放行同样可能）。现改为验证前逐文件证明 sandbox 与 preview 结果一致、不一致即 `TransformationFailed` 拒绝产出结论。**行为变化**：sandbox 在探测后被其他进程改写时，`fleet format` 由"照样给出验证结论"变为显式失败；`git blame`/`git log -S` 指向 `b52f325`（`git merge-base --is-ancestor` 实测在 `origin/main` 与四个 rc 标签历史内）。**runner 复验已取**：CI run `49497279517` @ `6f28604`（源码同 `98a20a9`）两侧 fleet lib 均绿——windows 作业 `152378401824` 24 阶段 245 passed / 3 ignored（fleet 17），ubuntu 作业 `152378402102` 24 阶段 242 passed / 3 ignored（fleet 16），新测 `sandbox_verification_refuses_a_replayed_formatter_edit` 两侧 `... ok`；同提交 Security `49497279667`、GLib `49497279436` 与 Rust 1.90 MSRV 全 success。
- fleet 授权口径的两条**运维事实**（非 API 破坏，但会让旧习惯吃闭门羹）：① fleet 的 per-run sandbox 是引擎自建的 temp 目录，**不是**已授权工作区的后代，因此 `CODEFORGE_GRANT_WORKSPACES` 只写仓库路径时适配器会得到 `CF_POLICY_DENIED`——窄做法是把 `TMP`/`TEMP` 指进已授权工作区（本机两次成功运行即用此法），而不是授予整棵 temp；② `--apply` 仍要求干净工作树，上次运行留下的 `target/`、`Cargo.lock`、`.codeforge/` 会触发 `SafetyRefusal: clean working tree is required before apply`（exit 6）。程序允许列表**仍要求与 `spec.program` 逐字节相同**（`rustfmt` 与 `D:\apps\tools\cargo\bin\rustfmt.exe` 永不互认），归一化另立 ADR。
- **程序允许列表改为"同一可执行文件的拼写"比对**（[ADR-0016](adr/ADR-0016-program-spelling.md)，PB-07f；行为放宽一处、语义保留一处）：`ProgramScope::admits` 与仓库侧 `RepositoryPolicy::narrows` 原先都是裸 `==`，fleet/core 交给比较的又是 `find_executable` 解析后的绝对拼写，于是 `rustfmt` / `D:\apps\tools\cargo\bin\cargo`（省扩展名）/ 另一种大小写都可能被拒——**同一个文件被当成两个授权对象**。现由 `protocol::path::same_program` 统一：分隔符、`\\?\` verbatim 前缀、Windows 盘符与组件大小写、末组件 `.exe` 有无都算同一程序；**仍不互认的是裸名与绝对路径**（裸名 = "`PATH` 当时解析出的那个程序"，绝对路径 = "那一个文件"，两者是不同授权语义，非缺陷），也**不做任何文件系统解析**，故短路径名、经联接的目录拼写、`..` 归一化后的拼写依旧是不同 grant（本机已用 `mklink /J` 实测一条拒绝样本）。**迁移动作**：既有 grant 条目不需要改写即可覆盖同文件的其它写法；若原来靠"整条解析路径逐字符相同"绕过，可继续有效。拒绝消息同时给出被请求的拼写与 scope 内容，照抄其中可执行的一条即可。**本轮顺带实测但未整改**：fleet 的沙箱复制排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`），所以仓库 `allowed_programs` 的收窄对 fleet 的适配器与验证器**完全不生效**（实测整份清单只写 `['sh']` 条目下 cargo 仍照常跑通并落盘）；这是"仓库只能收紧"的收紧未生效，**已于 2026-12-15 由 [ADR-0017](adr/ADR-0017-repository-policy-inheritance.md) 实施闭合**（见下一条）。
- **ADR-0016 的拼写判定已取到真机 runner 双侧结果**（CI run `49507615690` @ `b773dd5`，2026-12-15）：windows-latest 作业 `152413738878` **24 阶段 249 passed / 0 failed / 3 ignored**，ubuntu-latest 作业 `152413738239` **24 阶段 246 passed / 0 failed / 3 ignored**——本机不编译的 `path::tests::same_program_keeps_unix_case_and_extension_meaningful` 在 ubuntu 侧 `... ok`，unix 分支不再只是源码可读；`bare_and_absolute_programs_are_different_authorities`、`listed_program_grant_follows_one_executable_across_spellings`、`repository_narrowing_follows_one_executable_across_spellings` **两侧均** `... ok`（两侧计数差 3 与本分支既有 `#[cfg]` 口径一致，非漏跑）。同 run 的 Rust 1.90 MSRV `152413738799` success；同提交 Security `49507615771`、CodeQL `49507607513`、GLib source backport `49507615558` 全 success，`Native auto-merge` `49507615726` 对非 merge ref 正常 skipped。**仍未取到**：unix 侧的真实 spawn 演示（`codeforge verify` / `fleet format --apply` 实跑样本只在 Windows 本机跑过），以及植入 `PATH` 二进制的攻击样本。
- **仓库政策继承到沙箱 + 仓库条目改为"工具名"匹配**（PB-07g，[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md)；行为收紧一处、误拒放宽一处）：`.codeforge/policy.toml` 过去只在**被求值的根**上读取，而 `Sandbox::create` 复制工作区时排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`），fleet 的适配器与沙箱验证都在沙箱根 spawn ⇒ 仓库的 `allowed_programs` 与 `[permissions] write/execute = false` 对 `fleet format --apply`、`fleet` 重构与 `core::optimize` 候选树**恒不生效**（实测整份清单只写 `['sh']` 仍跑完 cargo 并事务落盘）。现在政策由**源工作区**载入并沿 `CommandSpec.repository_policy` 显式继承，**执行边界仍是沙箱根**（`path_within(root, cwd)` 不变，操作员对临时目录所在树的 grant 要求照旧，ADR-0015 的 `TMP`/`TEMP` 口径继续有效）；同时仓库条目按**工具名**匹配（`program_matches_designation`）：裸名/相对条目覆盖解析后路径的尾组件，绝对条目仍要求"同一文件"，含 `.`/`..` 的条目永不放宽。**迁移动作**：① 原先在 fleet 上"写了也没用"的仓库政策现在会真的拦下工作流——需要工具的仓库必须把工具名补进 `allowed_programs`（写 `cargo` 即可，不必再写主机路径）；② 只用 `codeforge verify`/`benchmark` 的消费者会看到相反方向的变化：以前裸名 `["cargo"]` 被误拒，现在能跑通；③ 政策文件缺失或 TOML 解析失败仍按"无仓库政策"处理（不因此放宽宿主授权），故不会因策略文件损坏而全量拒绝。**新记未整改的产品事实**：fleet 报告的 `error_summary`（`crates/codeforge-fleet/src/runner.rs:1503-1507`）会把政策拒绝压成不带来源文件的一句，脚本若依赖消息里的政策路径需知悉；`require_clean_tree` 会把引擎自己写出的 `.codeforge/history/` 算作脏工作区，导致同一沙箱的第二次 apply 被拒。**runner 复验（2026-12-15，CI run `49517785088` @ `69c5587`）**：windows-latest `152448914703` 24 阶段 256 passed / 0 failed / 3 ignored，ubuntu-latest `152448914042` 24 阶段 253/0/3（本机 `cfg(unix)` 不编译的 `designation_entry_matches_trailing_unix_components` 在 unix 侧 `... ok`），同 run MSRV/Security/CodeQL/GLib 全绿——runner 覆盖的是单测判定，上述 fleet/verify 的真机 spawn 样本仍只有 Windows 本机 GNU 一份。
- 真实外部 MCP 客户端驱动的 8 场景端到端（本机无客户端，server-side 已由 `scripts/verify_mcp_agent_acceptance.py` 验证，外部 Agent 自主性标 BLOCKED）。
- 桌面端 pnpm 构建/`tauri build`/`check_desktop_browser.py`（本轮 GNU 排除，未在等价环境复验）。
