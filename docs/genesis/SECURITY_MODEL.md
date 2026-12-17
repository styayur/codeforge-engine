# 安全模型（SECURITY_MODEL）

> 状态：G0 设计提案 + G1 施工复核。**本文的「现状缺口」除 §3.2 已逐条复核外，其余均为 G0 审计基线（`9c04c55`）快照，不指当前代码**：G1 已改动路径边界、原子写与回读校验、事务完整性哈希、排他锁、进程树终止、取消令牌与可信授权来源。逐条状态见 §3.2 与 [EXECUTION_STATE.md](EXECUTION_STATE.md) §3。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. 威胁模型

| 威胁 | 说明 | 现状 |
|---|---|---|
| T1 路径越界 | 通过 `..`、绝对路径、UNC、长路径写出工作区 | **存在缺口** |
| T2 符号链接逃逸 | 工作区内符号链接指向外部，写入被跟随 | **存在缺口** |
| T3 未授权写入 | 未经授权修改工作区 | 部分（CLI 需 `--apply`，无策略层） |
| T4 高危命令执行 | 执行仓库声明或调用方指定的任意程序 | **存在缺口**（`.codeforge.toml` 任意命令、`codeql --program`） |
| T5 进程逃逸/残留 | 超时或取消后子进程/孙进程继续运行 | **存在缺口** |
| T6 事务损坏 | 崩溃或并发修改导致工作区处于中间状态 | **存在缺口** |
| T7 证据伪造/丢失 | 证据无完整性校验，可被静默修改 | **存在缺口** |
| T8 秘密泄漏 | 证据、报告、日志包含凭据 | 未验证（无脱敏机制） |
| T9 提示注入 | 源码、注释、工具输出、文件名被当作指令 | 需在协议层声明（Agent 侧不可信） |
| T10 资源耗尽 | 无上限的解析、图构建、输出采集 | 部分（有 8 MiB/16 MiB/250 条等上限，但无统一预算） |

> 上表「现状」列同为 G0 基线快照，本轮**未**逐条复核。已复核的越界写入、符号链接、事务损坏、证据伪造与进程残留类缺口见 §3.2；T8 脱敏与 T9 提示注入仍如原文所述**未闭合**（脱敏管道不存在，`evidence_export` 的 `redaction.applied: false` 是「未扫」而非「验过」）。

## 2. 操作权限等级

| 等级 | 允许动作 | 默认策略 |
|---|---|---|
| `Read` | 读取工作区文件、元数据、git 只读状态 | 允许 |
| `Analyze` | 只读分析（解析、建图、检索、内置规则） | 允许（受资源预算约束） |
| `Prepare` | 生成补丁/计划/草稿，**不写盘、不启动进程** | 允许 |
| `Write` | 经事务修改工作区文件 | **默认拒绝** |
| `Execute` | 启动外部进程 | **默认拒绝** |
| `Publish` | 工作区外可见副作用（git push、PR、导出到外部路径、网络） | **默认拒绝** |

### 2.1 判定规则

1. 每个工具声明**所需最高等级**；实际所需等级由参数决定（例如 `diagnostics_run` 启用外部引擎时升级为 `Execute`）。
2. 判定必须在**任何副作用之前**完成；拒绝时不得产生写盘、进程或证据写入。
3. 授权来源必须可追溯并写入证据（谁、何时、以何种方式授权）。
4. 授权**不跨调用继承**（无隐式会话）；句柄不是能力凭证。
5. `Publish` 必须单独授权，不得由 `Write` 或 `Execute` 隐含。

### 2.2 授权来源（已决策，见 [ADR-0006](adr/ADR-0006-trusted-authorization-sources.md)）

生效权限**只能来自可信来源**；仓库内容一律不具备授予能力。

| 来源 | 载体 | 绑工作区 | 状态 |
|---|---|---|---|
| 宿主会话环境 | `CODEFORGE_ALLOW_WRITE` / `_EXECUTE` / `_PUBLISH`、`CODEFORGE_ALLOW_PROGRAMS`、`CODEFORGE_GRANT_WORKSPACES` | 可选（未声明即会话级） | 已实现 |
| 仓库外可信配置文件 | `$CODEFORGE_POLICY_FILE`，或平台配置目录下 `codeforge/policy.toml` 的 `[[grant]]`（`workspace`/`workspaces` + `levels` + `programs`） | 必须（落在判定 root 之内则视为无效） | 已实现 |
| 嵌入宿主 API 注入 | `Authorization::with_grants` / `for_workspace`，经 `McpServer::with_authorization`、`CodeForgeEngine::with_authorization` 下传 | 必须 | 已实现 |
| 逐次审批（`input_required`） | MCP 交互回灌 | — | **未实现**，见 R-05 |
| 仓库内 `.codeforge/policy.toml` | 仅作**限制层** | — | 已实现（自 grant 被忽略并记入 `ignored_self_grants`） |

配置解析失败按 `CF_POLICY_CONFIG_INVALID` **失败即关闭**：可疑或拼错的可信文件不放行任何等级。可信文件中 `levels` 含 `execute` 而 `programs` 为空视为无效配置，需显式 `["*"]`。

「落在判定 root 之内则视为无效」这条判据本身也必须**失败即关闭**。`canonicalize` 无法解析尚未存在或已被删除的可信文档时会回落到普通拼写，而严格的 `path_within` 不认为 `\\?\` 逐字前缀与普通拼写等价（ADR-0006 决策 3），于是会把仓库内的文档判为「在 root 之外」，反而让它取得授权。该判据因此使用保守谓词 `path_might_be_within`：两者只差前缀拼写一项，其余拒绝（`..`、只共享字符串前缀的兄弟目录、祖先路径、异盘符）全部保留；grant 的**工作区匹配仍用严格谓词**，授权强度未变。详见 ADR-0006「修订记录：平台不对称缺陷」。

### 2.3 Execute 的两问分层

| 问句 | 调用点 | 判定内容 | 拒绝码 |
|---|---|---|---|
| `require(root, Execute, None)` | 工具入口（MCP `verification_run`、`diagnostics_run --include-external`、CLI） | 仅等级是否被可信授权打开 | `CF_POLICY_DENIED` |
| `require(root, Execute, Some(program))` | `VerificationPipeline::run_command` spawn 前 | 等级 ∧ 主机允许列表 ∧ 仓库收窄 | 等级问题 `CF_POLICY_DENIED`；列表问题 `CF_POLICY_COMMAND_DENIED` |
| `require(root, Analyze, Some(program))` | 只读富化（ruff/clippy/CodeQL 导入） | 默认开启；主机若就该等级声明列表则按列表 | `CF_POLICY_COMMAND_DENIED` |

`ProgramScope::admits(program, level)` 定义列表语义：需要授权的等级未声明列表即拒绝；默认开启的等级未声明列表即不设限。Listed 条目的相等判定是 `protocol::path::same_program`（[ADR-0016](adr/ADR-0016-program-spelling.md)）：同一可执行文件的分隔符、`\\?\` 前缀、Windows 大小写与末组件 `.exe` 有无都算同物，**但裸名与绝对路径是两种授权语义，永不互认，且判定期间不触碰文件系统**。仓库侧 `narrows` 用**另一条谓词** `protocol::path::program_matches_designation`（[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md) 决策 3）：绝对条目仍按同物比对，裸名或不含 `.`/`..` 的条目按"工具名"匹配解析后路径的尾部组件——因为仓库条目只能收紧、且 `admits` 先跑，放宽它不可能越过宿主授权；宿主侧列表仍严格区分两种语义。仓库配置的 `commands.*.program` 若含路径分隔符（相对、`..` 或绝对）直接丢弃，杜绝把仓库内文件当作可执行程序；`cwd` 为绝对或含 `..` 同样丢弃。

## 3. Workspace Boundary 与路径校验

### 3.1 规则（必须实现）

| 编号 | 规则 | 测试用例 |
|---|---|---|
| PB-01 | 拒绝绝对路径输入（必须为工作区相对路径） | `apply` 传入 `/etc/passwd` → `CF_PATH_ESCAPE` |
| PB-02 | 拒绝包含 `..` 组件的路径 | `../../x` → `CF_PATH_ESCAPE` |
| PB-03 | 规范化后必须位于 `root` 的规范化前缀内 | 规范化后越界 → `CF_PATH_ESCAPE` |
| PB-04 | 逐级解析符号链接后重新校验（含末段） | 工作区内 symlink 指向外部 → `CF_SYMLINK_ESCAPE` |
| PB-05 | Windows：大小写不敏感比较 + UNC/长路径处理 | `C:\WS` vs `c:\ws` 视为同一；`\\?\` 前缀处理 |
| PB-06 | 拒绝 Windows 保留设备名（`CON`、`NUL`、`COM1`…） | 写入 `NUL` → 拒绝 |
| PB-07 | 所有读写 API 必须接受 `WorkspacePath` 类型，不接受裸 `Path` | 编译期/类型层面约束 + 审计测试 |
| PB-08 | 历史/缓存/报告等落盘路径同样受边界约束 | 篡改 `.codeforge/history/*.json` 中的路径 → 拒绝 |

### 3.2 G0 基线缺口与 2026-12-14 复核状态

> 左三列是 **G0 审计基线快照**（远端 `main` @ `9c04c55`），行号指向当时的代码，**不代表现状**；本节标题原为「现状缺口（已验证）」，属失实命名，已更正。右列是本轮逐条复核结果，依据为当前源码与回归测试；未实测的组合如实标注，不以「已闭合」概括。

| G0 缺口 | G0 证据 | 严重度 | 2026-12-14 复核 |
|---|---|---|---|
| `workspace` 层 `resolve`/`read_text`/`refresh_file` 无边界校验与规范化 | `crates/codeforge-workspace/src/lib.rs:190-233` | 高 | **已闭合**：`resolve_checked`（`lib.rs:230-245`）依次做保留设备名拒绝 → 绝对/相对归一 → **整路径** `canonicalize` → 包含判定；`refresh_file` 与 `read_text` 均经它解析（`c96f1e1`）。**PB-07 第一阶段（[ADR-0013](adr/ADR-0013-workspace-path-type.md)）追加**：`resolve_checked` 现返回受控类型 `WorkspacePath`（`lib.rs:240`，另有 `bind`/`bound_root`/`relative`），包含判定不再是 workspace 内的 `strip_prefix_components` 而是 `codeforge-protocol::path::relative_within`（`path.rs:332`） |
| `transform::resolve_and_validate` 只 canonicalize **父目录**，末段符号链接可逃逸 | `crates/codeforge-transform/src/lib.rs:284-301` | 高 | **已闭合**：现对**整条候选路径** `canonicalize` 后复核包含（`resolve_and_validate` → `WorkspacePath::bind`，`transform/src/lib.rs:366`），失败一律 `OutsideWorkspace`，并接 PB-06 保留设备名拒绝。原文「只 canonicalize 父目录」与现行代码不符；`path_starts_with` 已随 PB-07 删除 |
| `undo` 直接 `workspace_root.join(&file.path)`，路径来自磁盘 JSON，`load_history` 只校验 id | `transform/src/lib.rs:229,237,312-326` | **严重** | **已闭合**：`load_history` 调 `verify_integrity`（`:401-425`），历史记录带完整性哈希；回归含 `undo_rejects_path_traversal_transaction_id`、`undo_rejects_history_pointing_outside_workspace`、`undo_rejects_tampered_history_content`（后者在**重算哈希之后**仍拒绝越界，`:687-688`，故不只靠哈希）。**PB-07 追加**：`undo` 在读取任何目标之前先 `resolve_and_validate` 绑定（`lib.rs:296`），4 处生产侧 `fs::write` 全取 `WorkspacePath::absolute()`——磁盘 JSON 不再能不经绑定抵达写调用 |
| 遍历层 `follow_links(false)` 但读取/写入层不复核 | `workspace/src/lib.rs:141` vs `:190-233` | 中 | **已闭合**：读取/写入层经 `resolve_checked` 复核；`write_artifact` 另用 `symlink_metadata` 向上走拒绝链接祖先，且刻意不用 `exists`（悬空链接会被判否而跳过，`workspace/src/artifact.rs:169-176`，`dae7eed`） |
| Windows 大小写未处理（`strip_prefix` 区分大小写） | `workspace/src/lib.rs:235-238` | 中 | **部分**：比较口径为组件级 `component_eq`（唯一实现在 `codeforge-protocol/src/path.rs:119`，workspace 内那份已随 PB-07 删除并上移），Windows 下 `eq_ignore_ascii_case` + 回归 `relative_is_case_insensitive_on_windows`（现 `lib.rs:707`），新增 `replace_paths_matches_a_differently_cased_windows_spelling` 把同一口径钉在 fleet 改写面上。**两处如实保留**：只折 ASCII 大小写、不做完整 Unicode 折叠；UNC/junction/符号链接改向的组合判定仍未实测 |
| 校验结果在类型上不可区分（`resolve_checked -> PathBuf`）且边界判定有 6 份实现 | 行号为复核时（2026-12-15）而非 G0：`workspace/src/lib.rs:230-248`、`transform/src/lib.rs:518`、`core/src/context.rs:308`、`fleet/src/config.rs:117`、`fleet/src/runner.rs:1331`、`protocol/src/path.rs:57` | 高 | **第一阶段已闭合**（[ADR-0013](adr/ADR-0013-workspace-path-type.md)）：写/锁/undo 汇点只收 `WorkspacePath`（无 `From`/`FromStr`/`Deserialize`/`Deref`/公开字段），6 份判定收敛为 protocol 内同源两份。**第二阶段已闭合**（同 ADR 决策 10）：内容驱动的两处命名——证据清单 `artifacts[].name`（旧代码 `evidence_dir.join(name)` 使清单成为任意路径的哈希 + 存在性探针）与 fleet 证据目录 id（旧代码绝对原文直接**丢弃报告根**）——也改为先绑定再动文件系统，拒绝即记 mismatch/`FleetError::EvidencePathRejected`。**仍未闭合**：~~`root_arg` 只是"存在的目录"而未类型化为可信 grant 目标（授权比对本身两侧同为 canonical，缺的是类型）~~ **已评估保留现状（2026-12-16，[ADR-0027](adr/ADR-0027-root-arg-and-fleet-workspace-root.md)，零代码变更）**：`root_arg`（`tools.rs:1959-1977`）是 MCP 根的唯一提取入口、已 `canonicalize`+`is_dir`，授权比对两侧同为 canonical（`policy.rs:813`），`WorkspaceRoot` newtype 只增边际编译期保险、不增运行时安全，触及 ~15 调用点 + 下游属破坏性仪式，与 ADR-0026 同构；`FileRecord.path`/`root()` 仍裸路径；~~`EvidenceWriter::latest()` 仍跟随目录项符号链接（读侧）~~ **已闭合（2026-12-16，`6e1b757`）**：读侧以 `DirEntry::file_type().is_symlink()`（不跟随）拒绝符号链接目录项；~~`fleet.toml` 的 `workspace_root` 仍由文件内容决定报告写到哪棵目录树（PB-07c）~~ **澄清为操作员可信配置、非边界缺口（2026-12-16，[ADR-0027](adr/ADR-0027-root-arg-and-fleet-workspace-root.md)，零代码变更）**：`fleet.toml` 由操作员经 CLI `--config` 提供（`main.rs:1494/1506/1513/1545`）、无对被分析仓库的自动发现，故「由文件内容决定报告树」是预期行为而非不可信劫持；真实边界已闭合——仓库经 `path_within` 绑定在 `workspace_root` 内（`config.rs:117`）、仓库名经 `file_name` 收敛 + `RelativePath::parse`/`bind_pending`、报告写出经 `atomic_write` 的 `has_symlink_ancestor`+`create_new` 守卫；「须在 `config_path.parent` 内」的绑定会破坏合法绝对 `workspace_root`、属错误收紧；信任假设失效时须重开，再议条件见 ADR-0027；~~fleet `atomic_write` 用 `File::create` 而非 `create_new`、无链接祖先走查~~ **已闭合（2026-12-16，`89aad0e`，PB-07b 写侧）**：`atomic_write` 现做 `has_symlink_ancestor` 走查 + temp `create_new`，新测 `evidence_write_refuses_a_report_directory_that_is_a_link_to_outside` 以 junction（Windows）/symlink（unix）植链断言写出被拒，Windows 本机实跑通过、~~unix 待 runner~~ **unix 已回填（2026-12-16，CI run `49749424298` ubuntu job `153256860712` 日志逐字含该测 `... ok`）**；spawn 面与 `strip_prefix` 词法回落归 PB-07c（已收口，见 ADR-0013 决策 11）。 **未闭合**（不得计入）：`FileRecord.path`、`WorkspaceManager::root()` 仍返回裸路径；~~`root_arg` 的结果只是"存在的目录"、未类型化为可信 grant 目标（授权比对本身已复核为两侧 canonical，缺的是类型不是正确性）~~ **已评估保留现状（2026-12-16，[ADR-0027](adr/ADR-0027-root-arg-and-fleet-workspace-root.md)，零代码变更）**：它是 MCP 根的唯一提取入口、已 `canonicalize`+`is_dir`、`require` 两侧 canonical，newtype 只增边际编译期保险却触及 ~15 调用点 + 下游，与 ADR-0026 同构；**更正一处旧表述**：本行原写"清单 `artifacts[].name` 仍先 join 后校验"，该项**已由 PB-07 第二阶段闭合**（复检前逐个 `WorkspacePath::bind`，界外一律记 mismatch 且**不读取**），而 `--report-dir`/`cache.json`/桌面 IPC 经复核属**非内容驱动**或已 canonical（无需改动，见 ADR-0013 决策 10）；`EvidenceWriter::latest()` 读侧链接与 fleet `atomic_write` 写侧链接祖先**两项均已于 2026-12-16 闭合**（读侧 `6e1b757`／写侧 `89aad0e`，见上）；~~`fleet.toml` 的 `workspace_root` 仍由文件内容决定报告写到哪棵目录树 = PB-07b/PB-07c 余项~~ **澄清为操作员可信配置、非边界缺口（2026-12-16，[ADR-0027](adr/ADR-0027-root-arg-and-fleet-workspace-root.md)）**：CLI `--config` 提供、无仓库自动发现、仓库与写出均已被真实边界收口，信任假设与再议条件见该 ADR；**PB-07c 的"无 `policy_root` 即放行"已于 2026-12-15 闭合**（[ADR-0014](adr/ADR-0014-spawn-policy-root.md)：缺根 ⇒ `CF_POLICY_ROOT_MISSING`、`cwd` 与根两侧解析后判包含、越界 ⇒ `CF_PATH_ESCAPE`；CE-05 自此为真而非仅设计意图；三条判定测的 runner 结果已在 `3463452` 回填），余项仍在：~~8 处裸 `Command::new` 仍绕开 `run_command`~~ **2026-12-16 逐点复核后生产侧只剩 2 处**——`crates/codeforge-benchmark/src/lib.rs:146` 的 `command_output`（`rustc --version`/`cargo --version` 探测，**继承全部宿主环境、无超时、无政策根、无程序允许列表**，即 CE-04/CE-06 在这条路径上不成立）与 `crates/codeforge-verification/src/lib.rs:570` 的 Windows `kill_tree`（固定程序 `taskkill`、pid 来自自家子进程，风险低但仍在 `run_command` 之外）；原记的 git ×5 已随 PB-07h 收进 `GitInvocation`（三处 `Command::new("git")` 是刻意保留的加固出口，仍不受 `PolicyEngine` 管辖）、fleet doctor ×2 走 `probe_command()`、`gh pr` ×2 走 `run_command`，另两处在 `#[cfg(test)]` 内；`strip_prefix` 回落 8 处、~~`gh pr` 未按 `Publish` 分级（CE-08 未落）~~ **CE-08 的 PR 半边已于 2026-12-16 闭合**（[ADR-0022](adr/ADR-0022-publish-level-grading.md)：`pr.rs` 的 `gh pr create` 与 `gh pr list` 都提到 `PermissionLevel::Publish`；**收紧的落点是次序**——`push_branch` 在 `gh pr create` 之前，只提 `create` 会让只有执行授权的主机先把分支推上远端再被拒，两处都提之后拒绝落在 stage/commit/push 之前，`fleet --open-pr` 因此需要 `CODEFORGE_ALLOW_PUBLISH=1`），**git push 半边仍未闭合**（归 ADR-0019，该编号被 5 份文档引用但文件从未存在）、`policy_root` 未类型化（漏绑是运行期拒绝而非编译期错误；**已评估、决策保留现状而非编译期必绑——必绑会删除两条刻意构造未绑 spec 的纵深防御测试、git 的 `Option` 是只读/写承重结构，见 [ADR-0026](adr/ADR-0026-policy-root-typing.md)**）；**fleet/benchmark 的程序允许列表拼写判定已于 2026-12-15 收口**（[ADR-0016](adr/ADR-0016-program-spelling.md)：`same_program` 只统一同一可执行文件的写法（分隔符、verbatim 前缀、Windows 大小写、`.exe` 有无），宿主 `admits` 与仓库 `narrows` 同一判定；**不做文件系统解析、不做 basename 匹配、裸名与绝对路径仍不互认**——授权语义未放宽，只消除拼写假拒绝）；**仓库政策在沙箱/候选树上的失效已于 2026-12-15 闭合**（[ADR-0017](adr/ADR-0017-repository-policy-inheritance.md)：此前 fleet 的沙箱复制排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`）而适配器与验证器都在沙箱根 spawn，仓库的 `allowed_programs` 与 `[permissions] execute = false` 双双**恒不生效**——实测仓库只写 `['sh']` 且宿主 grant 为 `*` 时 `fleet format --apply` 仍完成格式化并事务落盘（报告 `f23c3ec9…`）；改后由 `RepositoryPolicy::load(源工作区)` 经 `CommandSpec` / `CodeForgeEngine` / `ToolRunner` 显式继承，同一 fixture 立刻 `CF_POLICY_COMMAND_DENIED … excluded by the repository allow-list in \\?\…\repoA\.codeforge\policy.toml`，`[permissions] execute = false` 则 `denied for this workspace by repository policy`，而诚实写 `["rustfmt","cargo"]` 的仓库仍能跑通并在沙箱内通过 build/tests。政策根仍是**执行根**（`path_within(root, cwd)` 不变），继承的只是收紧的一半，故 ADR-0015 的"沙箱目录需被 grant 覆盖"仍是前置）；**fleet 格式化验证对象已于 2026-12-15 修正**（[ADR-0015](adr/ADR-0015-fleet-sandbox-verification.md)：不再把 edit 重放到已含改动的 sandbox，验证前逐文件比对 sandbox 与 preview，不一致即拒绝产出结论——EV/证据侧的"结论与被度量状态一致"由此成立，此前该性质在 `origin/main` 与 rc.1–rc.4 上不成立）；bind→open/rename 之间的 TOCTOU 仍归 ADR-0010；**继承落地后新记且未整改**：fleet 报告的 `error_summary`（`crates/codeforge-fleet/src/runner.rs:1503-1507`）把政策拒绝压成不带来源政策文件的一句，被哪份政策拦住对使用者不可见；`require_clean_tree` 把引擎自己写出的 `.codeforge/history/` 计为脏工作区，同一仓库的第二次 `format --apply` 会被自家产物阻塞（实测，本轮以 `.git/info/exclude` 绕开）；`RepositoryPolicy` 继承的 unix 侧行为与 MCP `optimize` 候选树端到端待 runner/真机复验 |
| SARIF 导入仅对绝对路径做符号链接校验 | `crates/codeforge-core/src/external.rs:263-325`（`source_path`） | 中（2026-12-16：原为**潜在/纵深防御**、非在飞可利用，现已在导入点收口） | **导入点已闭合（2026-12-16，[ADR-0025](adr/ADR-0025-sarif-relative-source-uri-link-ancestor.md)）**：`external.rs:292-299` 只对 `is_absolute()` 的 URI 做 `canonicalize` + `strip_prefix(root)`；相对 URI 此前只过词法——组件须全为 `Component::Normal`，故 `..`/绝对/空/含 `:` 或 `\0` 一律拒（既有测 `rejects_traversal_schemes_malformed_and_oversize_evidence` 钉住 `../secret.rs`、`%2e%2e/secret.rs` 等），**但不解析符号链接**。~~剩余逃逸面收窄为…~~ **2026-12-16 逐读者复核确认此前为潜在**：`source_path` 产出的 `diagnostic.file` / `AnalysisStep.file` 在全仓**仅一处被当作磁盘路径读取**——`baseline::fingerprint_diagnostic` → `read_source_within`（`baseline/src/lib.rs:740-751`），该函数对根与候选各 `canonicalize` 后用 `path_within` 证明包含、否则返回 `source=None`（PB-07c 已加固）；其余用途皆为展示/标识/SARIF 再导出（`protocol::path_to_sarif_uri`），故此前不存在读取预言机。~~彻底在导入点收口需先立 ADR 再实施~~ **ADR-0025 已立并实施**：相对支现走「最深存在祖先 `canonicalize` + 包含判定」——对 `root.join(path)` 上溯至首个可 `canonicalize` 的祖先（止于必存在的 `root`），越界即拒为 `invalid("source URI escapes repository through a linked ancestor")`；**返回形态仍是原始相对标识符**（不返回 canonical 绝对路径），故「拒绝穿越既有符号链接的逃逸」与「保留对**不存在**相对叶子的标识容忍」两者兼得（空 tempdir 下 `src/a b.rs` 仍导入，见 `standard_codeql_sarif_import_keeps_path_evidence_and_no_fix_authority`）。新测 `relative_source_uri_cannot_escape_through_a_linked_ancestor` 三条断言钉住：不存在叶子通过、仓库内合法链接通过、穿出去界链接拒。Windows 本机以 `mklink /J` 植联接实跑通过（workspace 284/0/3），~~unix 真实 symlink 待 runner 回填~~ **unix 已回填（2026-12-16，CI run `49749424298` @ `587effb`：ubuntu job `153256860712` 日志逐字含该测 `... ok`、281/0/3，windows job `153256860605` 284/0/3 与本机相同，三 job 全 success；两侧不互推）**。**残留 TOCTOU**：导入门与下游 `read_source_within` 读取之间的竞态归 [ADR-0010](adr/ADR-0010-evidence-export-correlation.md)/ADR-0013 决策 11，本项不闭合 |

## 4. 命令执行策略

| 编号 | 规则 | 测试用例 |
|---|---|---|
| CE-01 | 只允许参数数组执行，禁止 shell 拼接 | 命令含 `;`、`&&`、`|` 不被解释为管道 |
| CE-02 | 程序必须来自允许列表（策略配置）或显式授权 | 未授权程序 → `CF_POLICY_COMMAND_DENIED` |
| CE-03 | 禁止从工作区内发现可执行文件并执行（`node_modules/.bin`、`venv`、`tools`） | 工作区植入同名可执行文件不被执行 |
| CE-04 | 环境变量采用允许列表；默认清空 | 凭据类变量不传递给子进程 |
| CE-05 | `cwd` 必须在工作区内 | 越界 cwd → 拒绝 |
| CE-06 | 超时与输出上限必填 | 缺失时使用安全默认值并记录 |
| CE-07 | 取消必须终止**整个进程树** | 杀掉父进程后孙进程不残留 |
| CE-08 | `Execute` 与 `Publish` 分离：git push/PR 需 `Publish` | `fleet --open-pr` 未授权 → 拒绝 |

### 4.1 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| 工作区内可执行文件发现（`node_modules/.bin`、`venv`、`.venv`、`tools`） | `crates/codeforge-engines/src/tools.rs:363-382` |
| `.codeforge.toml` 任意命令被执行（来自被打开仓库） | `crates/codeforge-core/src/config.rs:34-54` → `verification/src/lib.rs:178` |
| `codeql --program` 执行调用方指定的任意程序 | `crates/codeforge-cli/src/main.rs:461` |
| git 写操作（`switch -c`/`add`/`commit`/`push`）无 dry-run、无确认、无回滚 | `crates/codeforge-git/src/lib.rs:369,376,395,406`。**部分闭合（PB-07h，[ADR-0018](adr/ADR-0018-git-spawn-hardening.md)；分级，PB-07l，[ADR-0019](adr/ADR-0019-git-write-path-policy-grading.md)）**：仓库自带的 `core.fsmonitor`/`filter.*`/`diff.*`/钩子/`core.sshCommand` 已不再被这些调用执行（见 §4.2）；`Write`/`Publish` 分级**已落地**——`create_branch`/`stage_paths`/`commit` 按 `Write`、`push_branch` 按 `Publish` 经 `PolicyEngine`，未绑根/未授权即拒为 `GitError::PolicyDenied`（`CF_POLICY_ROOT_MISSING`/`CF_POLICY_DENIED`/`CF_POLICY_PUBLISH_DENIED`），只读方法不分级；dry-run 与回滚仍是余项 |
| ~~git `discover` 同步阻塞且无超时~~ **已闭合（PB-07h）** | `crates/codeforge-git/src/lib.rs:223-273`：同步路径改为 reader 线程 + 到期 `kill()`，与异步路径同为 30 s 上界；`stdin(null)` 使 git 不会等待终端输入。原缺口位置为 `codeforge-git/src/lib.rs:58`（基线 `a787877`） |
| 超时只杀直接子进程（代码注释自认） | `crates/codeforge-verification/src/lib.rs:217-219` |
| 外部引擎失败被静默吞掉 | `crates/codeforge-core/src/lib.rs:679,710` |
| 桌面端默认启用外部引擎 | `apps/desktop/src/App.tsx:154,214`（`runReview(false, true)`） |

### 4.2 仓库指定的程序不得被执行（PB-07h，[ADR-0018](adr/ADR-0018-git-spawn-hardening.md)）

CE-01…CE-08 管的是"CodeForge 自己要跑什么程序"。这一节管的是另一件事：**被分析的仓库自己指定了程序**（`.git/config`、`include.path` 引入的文件、`.git/hooks/*`、`.gitattributes` 指派的 `filter=`/`diff=` 驱动），而 CodeForge 的 git 调用替它跑了起来。实测这是**零授权可达**的：`codeforge impact <陌生仓库>` 走 `Analyze` 层级、不需要 grant，仓库只要写 `core.fsmonitor=<命令>` 就能让那条命令在操作员机器上执行（端到端样本见 ADR-0018 验证表）。

规则（全部落在 `codeforge-git` 的唯一构造点，调用方无法绕过）：

| 规则 | 实现 | 测试用例 |
|---|---|---|
| 每次 git spawn 都带固定加固前缀，关掉仓库可控的程序通道 | `GUARD_ARGS`（`core.fsmonitor=false`、`core.hooksPath=`、`core.sshCommand=`、`credential.helper=`、`credential.interactive=false`、`protocol.ext.allow=never`、`submodule.recurse=false`、`fetch.recurseSubmodules=false`、`core.attributesFile=`、`--no-pager`），只读命令再加 `--no-optional-locks` | git `guard_arguments_precede_the_subcommand`；集成 `analyzing_a_repository_does_not_run_its_monitor_or_filters`（控制调用必须先产出 marker，故断言非空洞） |
| 仓库配置链里 `local` 作用点的驱动逐条清空，名字只来自 `git config --list --show-scope`（跟随 `include.path`） | `RepositoryPrograms::collect` + `normalize_driver_key` + `GitInvocation` 的 `-c <key>=` | git `only_repository_driver_keys_are_normalized_for_blanking`；集成两条（clean/textconv/fsmonitor/hook 四类 marker 均不得出现） |
| 宿主自己定义的驱动**保留**（git-lfs 一类合法工作流不静默降级） | 只取 `local` 作用点 | 已知残余：仓库属性文件指派宿主驱动仍会执行宿主程序（ADR-0018 未验证 5，交由 ADR-0019 的 `Execute` grant 覆盖） |
| 会转换文件内容的命令在驱动集合不可枚举时**拒绝**，不静默执行 | `require_enumerated_programs`（`diff`/`is_clean`/`changed_files`/`add`/`commit`/`switch`/`push`）与 `worktree_dirty` 的 `None` | git `commands_that_convert_content_refuse_when_drivers_are_unknown` |
| git spawn 的环境走单一允许列表，`GIT_DIR`/`GIT_WORK_TREE` 等重定向变量不存活 | `codeforge_protocol::spawn::inherited_environment_allowlist`（verification 复用同一份） | protocol `allowlist_never_carries_repository_redirection_variables`/`allowlist_keeps_the_locators_a_program_needs_to_start`；集成 `ambient_git_directory_cannot_redirect_the_probed_repository`（含 `GIT_DIR` 覆盖 `-C` 的对照样本） |
| 同步 git 调用有上界，不无限阻塞 | `spawn_sync` 的 reader 线程 + 到期 `kill()`；异步侧 `kill_on_drop` + `timeout` | 见 §4.1 已闭合行 |

**这一节不声称**"分析不可信仓库是安全的"：git 自身的攻击面（`.git/index` 结构损坏、`safe.directory`、配置引入文件越读越远）不在范围内，git 写路径的政策分级**已落地**（[ADR-0019](adr/ADR-0019-git-write-path-policy-grading.md)，PB-07l：`Write`/`Publish` 经 `PolicyEngine`，未绑/未授权即拒）。加固是纵深防御的一层。

## 5. 进程隔离适配器

设计：定义 `IsolationAdapter` 端口，按平台提供实现，**能力必须显式声明**：

| 级别 | 语义 | 平台实现 | 现状 |
|---|---|---|---|
| `none` | 仅超时 + 杀进程树 | 通用 | 当前接近此级（且杀不干净） |
| `process_group` | 进程组 / Windows Job Object | POSIX `setpgid` + `killpg`；Windows Job Object | **未实现** |
| `sandbox` | 文件系统/网络限制 | 平台相关（Windows AppContainer、Linux namespaces、macOS sandbox-exec） | **未实现** |

规则：工具输出必须声明当前隔离级别；`Execute` 级工具在 `none` 级别下必须在结果中标注 `isolation: "none"`，不得暗示沙箱保护。

## 6. 取消

| 编号 | 规则 | 测试用例 |
|---|---|---|
| CN-01 | 取消令牌贯穿 L1–L5（解析、建图、遍历、进程） | 取消后 200ms 内停止且无残留进程 |
| CN-02 | 取消后不得再产生副作用（写盘、提交、推送） | 取消与写入竞态下不产生部分写入 |
| CN-03 | 取消必须返回 `kind: "cancelled"`，不得返回成功或失败 | 断言错误类型 |
| CN-04 | 取消后仍需记录证据（已执行部分） | 证据含 `cancelled: true` 与已完成步骤 |

现状缺口：`codeforge-scheduler` 全仓零引用（已验证），其取消仅在启动前检查（`crates/codeforge-scheduler/src/lib.rs:240-241`），超时为 drop future（`:243-246`），无进程组 kill；提交通道 `mpsc::unbounded_channel()`（`:165`）无背压。

## 7. 事务完整性

| 编号 | 规则 | 测试用例 |
|---|---|---|
| TX-01 | 写入必须 `temp + fsync + rename`（原子替换） | 写入中途 kill -9 后文件为旧内容或新内容，无中间态 |
| TX-02 | 写入前校验 `before_hash`；写入后复核 | 并发修改 → `CF_CHANGE_STALE_PREVIEW` |
| TX-03 | 校验与写入之间的竞态必须最小化（先写临时文件，再复核哈希，再 rename） | 并发修改场景不覆盖用户改动 |
| TX-04 | 历史记录必须含完整性哈希（内容 + 路径 + 时间） | 篡改历史 → 检测并拒绝 |
| TX-05 | 历史记录中的路径必须重新做边界校验 | 越界路径 → `CF_PATH_ESCAPE` |
| TX-06 | 事务要么全部应用要么全部回滚；回滚失败必须报告并保留现场 | 模拟第二个文件写入失败 |
| TX-07 | 事务记录不得明文保存完整源码（或必须标注敏感度并支持脱敏） | 证据导出时按脱敏规则处理 |

现状缺口（已验证）：写入非原子（`transform/src/lib.rs:208,238`），无 `sync_all`/fsync（全仓无匹配）；仅全文件 SHA-256 比对，无 mtime、无锁（`:178-183`）；先写历史再写文件（`:205`），中途崩溃后 `undo` 因哈希不符返回 `UndoConflict`（`:231-233`），无恢复路径；历史含完整前后源码（`protocol/src/lib.rs:1544-1550`），无加密/脱敏/完整性哈希；`undo` 成功后删除历史（`:250`），无审计留痕。

## 8. 并发修改检测

| 编号 | 规则 |
|---|---|
| CM-01 | 预览时记录每个文件的 `before_hash`（内容哈希） |
| CM-02 | 应用前重新读取并比对；不一致 → `CF_CHANGE_STALE_PREVIEW` |
| CM-03 | 写入后复核 `after_hash`；不一致 → 标记事务异常并保留现场 |
| CM-04 | 同一工作区的并发事务必须串行化（工作区级锁） |
| CM-05 | 检测到外部修改时不得自动重试覆盖 |

现状：仅 CM-01/CM-02 部分实现（`transform/src/lib.rs:107,178-183`），存在 TOCTOU；无锁、无 CM-03/04/05。

## 9. 证据来源与完整性

| 编号 | 规则 |
|---|---|
| EV-01 | 每条证据含：命令 argv、cwd、env 摘要、退出码、耗时、输出哈希、工具版本、时间、`request_id` |
| EV-02 | 证据写入后不可变；追加式存储 |
| EV-03 | 证据包含前序哈希（哈希链）或清单签名 |
| EV-04 | 导出时校验完整性并标注 `verified` / `unverified` |
| EV-05 | 证据必须可关联到 `request_id` 与 `transaction_id` |

现状缺口（已验证）：`EvidenceBundle` 无哈希/签名（`protocol/src/lib.rs:1335-1355`），全仓无哈希链（grep `prev_hash|hash_chain|signature|tamper|merkle` 无匹配）；`VerificationCheck`（`:806-814`）无结构化 `exit_code`/工具版本/cwd/env/输出哈希，退出码仅以自由文本出现在 message（`verification/src/lib.rs:262-281`，截断 500 字符）；`fleet` 证据落盘为 temp+rename 但无 fsync（`crates/codeforge-fleet/src/evidence.rs:256-274`）。

## 10. 秘密脱敏

| 编号 | 规则 |
|---|---|
| SR-01 | 证据、日志、报告在落盘与导出前经过脱敏管道 |
| SR-02 | 默认脱敏：环境变量值（凭据类键名）、命令行中的 `--token`/`--password` 类参数、输出中的高熵串与已知凭据模式 |
| SR-03 | 脱敏规则与命中数必须记录在证据中（不记录原值） |
| SR-04 | 原始输出仅在显式授权（`Execute`+ 审计）下保留，且标注敏感度 |

现状：**无任何脱敏机制**（未检索到实现）。报告可包含路径、源码与工具输出（`README.md:144-146` 已声明风险）。

## 11. 提示注入与不可信数据

| 编号 | 规则 |
|---|---|
| PI-01 | 源码、注释、文件名、目录名、工具输出、SARIF 导入内容一律视为**不可信数据** |
| PI-02 | 工具描述与 `annotations` 不得由工作区内容影响 |
| PI-03 | 结果中的代码片段必须以数据形式返回，不得拼接为指令文本 |
| PI-04 | 外部 SARIF 导入必须受大小/条数/步骤上限约束（现状已实现：16 MiB / 10,000 findings / 100,000 steps） |

## 12. 可转化为测试的安全验收清单

| 类别 | 必测用例 |
|---|---|
| 路径 | PB-01…PB-08（8 条） |
| 命令 | CE-01…CE-08（8 条） |
| 取消 | CN-01…CN-04（4 条） |
| 事务 | TX-01…TX-07（7 条） |
| 并发 | CM-01…CM-05（5 条） |
| 证据 | EV-01…EV-05（5 条） |
| 脱敏 | SR-01…SR-04（4 条） |
| 注入 | PI-01…PI-04（4 条） |
| 权限 | 六等级默认拒绝 + 授权可追溯 + 拒绝无副作用（≥6 条） |

平台特定用例（符号链接、UNC、长路径、Job Object）必须在 Windows 与 Linux 各自运行，不得用单一平台结果代替。

## 13. 未验证事项

- 未构造 PoC 验证 `undo` 越界写入（基于 `Path::join` 语义与代码路径的静态判断）。
- 未实测 Windows **真实符号链接**（不带 `/J` 的 `mklink` 需管理员，本机以 os error 1314 建不出）、UNC、长路径行为。**junction 逃逸已部分实测（2026-12-16）**：工作区写点（`write_artifact` → `enforce_ancestor_boundaries`，`lib.rs:665`）与 fleet 证据写点（`atomic_write` → `has_symlink_ancestor`，`89aad0e`）均已用 `mklink /J` 植链、在本机 Windows GNU 跑绿拒绝样本；~~但 unix 侧真实 symlink 仍待 runner 回填，PB-08 的 SARIF 相对 URI 读侧植链样本尚未构造~~ **unix 侧真实 symlink 与 ADR-0025 的 SARIF 相对 URI 植链样本均已于 2026-12-16 取到 runner 证据**：CI run `49749424298` @ `587effb` 的 ubuntu job `153256860712`（unix `symlink_dir` 真实植链、非 junction）日志逐字含工作区写点 `write_artifact_rejects_a_linked_directory_pointing_outside`、`preview_rejects_symlink_escape`、`rejects_symlink_escape_from_workspace`、fleet `atomic_write` 的 `evidence_write_refuses_a_report_directory_that_is_a_link_to_outside`、SARIF 的 `relative_source_uri_cannot_escape_through_a_linked_ancestor` 五条 `... ok`（ubuntu 281/0/3、windows job `153256860605` 284/0/3 与本机相同）。**本行开头的 Windows 真实符号链接 / UNC / 长路径三项仍未实测。**
- 未验证进程树残留的实际发生率。
- 未评估 `.codeforge.toml` 任意命令在真实仓库中的触发面（需要真实仓库样本）。
- git 加固（§4.2 / [ADR-0018](adr/ADR-0018-git-spawn-hardening.md)）的三项未验证：`credential.helper` 的**执行**样本（本机对不可达 http 远端时 git 在 401 之前不查询 helper，只证明了"清空后无差异"）、unix 侧的真实 spawn 样本（CI ubuntu 只跑单测判定）、以及"仓库属性文件指派宿主驱动"的端到端残余证据。
