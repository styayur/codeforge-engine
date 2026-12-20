# ADR-0006：可信授权来源与执行闸门分层

2.0 增量见 [权限与工作项](../INTEGRATION.md)。工作项不授予任何权限。写验证回执也须独立获得 Write，执行程序逐次授权。

- 状态：**已接受（G1 施工中）**，本地实现已完成，远端 CI 与真实客户端未验证
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `99f9a7d`
- 关联：[ADR-0004](ADR-0004-security-model.md) 决策 1/2/4/11（D-01）、[ADR-0005](ADR-0005-evidence-model.md) 授权留痕、[SECURITY_MODEL.md](../SECURITY_MODEL.md)

## 背景

ADR-0004 把授权来源留成待决策项 D-01。G1 复核发现此前的实现把“来源”与“限制”混在同一次读取里：

- `codeforge-protocol::policy::load_policy` 直接读取工作区内 `.codeforge/policy.toml`，并把其中的 `write`/`execute`/`publish` 当作**生效权限**。仓库内容随克隆到达，等于任何第三方仓库都能自带提权说明。
- MCP 的 `verification_run` 只做 `require(root, Execute, None)` 的等级判定，具体程序名由 `codeforge-verification` 的 spawn 路径判定；而 spawn 路径读的是同一个仓库文件。结果是：**同一份不可信文件既决定放行又决定允许列表**，两道闸门之间没有信任边界。
- 允许的旁证：`.codeforge.toml` 的 `commands` 已被限制 `cwd` 不得越界（`crates/codeforge-core/src/config.rs:44-64`），说明“仓库配置只能收紧”是既有意图，但策略文件层没有落实。
- 执行面存在未绑定的 spawn：`run_external_review` 的 ruff / clippy、`verification_plan()` 里启发式探测出的 build/test/typecheck 命令都没挂 `policy_root`，主机允许列表对它们完全不生效。

## 决策

1. **信任方向单一化。** 生效权限只来自可信来源，按优先级合成：宿主会话环境（`CODEFORGE_ALLOW_WRITE/_EXECUTE/_PUBLISH`、`CODEFORGE_ALLOW_PROGRAMS`、`CODEFORGE_GRANT_WORKSPACES`）、仓库外的可信配置文件（`$CODEFORGE_POLICY_FILE` 或平台配置目录下的 `codeforge/policy.toml`）、嵌入宿主以 API 注入的 `Authorization`。仓库内 `.codeforge/policy.toml` 一律不再授予 `Write`/`Execute`/`Publish`，只作为**限制层**读取。
2. **仓库提权可见但无效。** 解析仓库策略时收集被忽略的自 grant，写入 `PolicyDecision.ignored_self_grants`，供日志与证据引用；不静默丢弃。
3. **可信授权必须绑定工作区。** `Grant.workspaces` 经 `canonicalize` 后用组件级前缀判定（`codeforge-protocol::path::path_within`）：区分大小写按平台语义、拒绝 `..`、拒绝只共享字符串前缀的兄弟目录。未绑定工作区的 grant 视为会话级，只在环境来源允许，可信文件若落在被判定 root 之内则视为无效（等同仓库内容）。**三种来源一律在构造 `Grant` 时规范化**（`Grant::new`、可信文件解析、会话环境各自调用 `canonical_root`）：`path_within` 的 `prefix_eq` 只比较同形态前缀，`\\?\` 逐字拼写与普通 `D:\` 拼写**不**视为等价，因此未规范化的工作区在 Windows 上失败即关闭。G1 实测到该约束的真实后果——会话环境 grant 曾用结构体字面量绕过 `Grant::new` 的规范化，使 `CODEFORGE_GRANT_WORKSPACES` 永远匹配不上已规范化的 root（详见「验证」末行）。
   **两个判定方向必须分开（2026-12-14 修订）。** 「工作区是否匹配」失败即关闭是正确的：`path_within` 返回 `false` 等于拒绝授权。但「可信文件是否落在被判定 root 之内」返回 `false` 的含义相反——它表示该文件不是仓库内容，于是 grant **取得**授权；同一套严格拼写规则在这里是失败即**打开**。因此该判据改用保守谓词 `path_might_be_within`：唯一差别是把 `\\?\` 逐字拼写与普通拼写视为同一位置（`canonicalize` 无法解析尚未存在或已被删除的文档时会回落到普通拼写），其余拒绝（`..`、只共享字符串前缀的兄弟目录、祖先路径、异盘符）全部保留。**grant 的工作区匹配仍用严格谓词**，本条原决策不变，授权强度未放松。
   **保守谓词不足以覆盖回落形态（2026-12-14 第二次修订）。** 前缀归一只消除了 `\\?\` 与普通盘符的差异，不消除**普通拼写之间**的差异：`%TEMP%` 可能带 8.3 短名而 `canonicalize` 报告长名，两侧同为 `Disk` 前缀但 `Normal` 组件不同，保守谓词照样判「不在之内」⇒ 仓库内容判据静默失效。因此文档路径改由 `canonical_document_path` 解析：向上走到最深的**存在**祖先、`canonicalize` 它、再把尚未存在的末段组件重新接回；只有整条链都无法解析时才回落 `normalize_fallback`。这使比较两侧携带同一种拼写，且不改变任何拒绝语义。
4. **Execute 拆成两问。**
   - 等级问句：`require(root, Execute, None)` —— 只回答“这个工作区是否允许执行任何外部程序”，由工具入口（MCP `verification_run`、`diagnostics_run --include-external`、CLI）使用。
   - 程序问句：`require(root, Execute, Some(program))` —— 等级 ∧ 主机允许列表 ∧ 仓库收窄，由 spawn 前的 `VerificationPipeline::run_command` 使用。
   两问分离使得“允许列表存在但尚未确认等级”不再提前否决合法请求，同时任何具体程序仍必须过列表。
5. **拒绝码语义固定。** `CF_POLICY_DENIED` = 等级未授予或仓库显式拒绝该等级；`CF_POLICY_COMMAND_DENIED` = 等级已授予但该具体程序不在主机允许列表内或被仓库收窄掉；`CF_POLICY_PUBLISH_DENIED` = Publish 专用；`CF_POLICY_CONFIG_INVALID` = 可信文件解析失败（**失败即关闭**，不降级为“无授权也无拒绝”）。
6. **只读富化用 `Analyze` 级，允许列表按等级生效。** 为 `CommandSpec` 增加 `policy_level`（默认 `Execute`）。为收集诊断而启动的静态分析器（ruff、clippy、CodeQL 导入）绑 `Analyze`：该等级默认开启，因此 `review`/`diagnostics_run` 不需要执行授权即可工作。允许列表的判定改为 `ProgramScope::admits(program, level)`：
   - 等级需要授权（`Write`/`Execute`/`Publish`）且主机未就该等级声明列表 ⇒ **拒绝**（调用方必须点名可运行程序）。
   - 等级默认开启且主机未声明列表 ⇒ **不设限**，保持只读检索可用。
   - 主机就该等级声明了列表 ⇒ 严格按列表，列表外为 `CF_POLICY_COMMAND_DENIED`。
   任何可能改动工作区或执行项目构建、测试、基准的步骤保持 `Execute`。
   可信文件里 `levels` 含 `execute` 而 `programs` 为空视为**配置无效**（`CF_POLICY_CONFIG_INVALID`），需要 `["*"]` 才表达“任意程序”；环境来源的 `CODEFORGE_ALLOW_EXECUTE=1` 无列表仍隐含任意程序，以保持既有 CLI 文档行为。
7. **授权沿调用链下传，不在深处重取环境。** `VerificationPlan::with_policy_root` + `with_authorization` 给计划内每条命令盖上绑定；`CodeForgeEngine` 持有 `Authorization`（默认 `Authorization::ambient()`，仅宿主可 `with_authorization` 覆盖）；MCP 通过 `McpServer::engine(root)` 把自己已判定的授权交给核心引擎。判定与执行读同一份 grant 集合。
8. **注入式授权是宿主专属。** `Authorization` 只能由 `Grant::new`（宿主）或可信文件解析产生；`CommandSpec::with_authorization` 与 `CodeForgeEngine::with_authorization` 不经由任何反序列化路径暴露，仓库配置无法构造它们。

## 理由

- 提权面必须与数据面分离，否则“克隆一个仓库”等价于“获得该工作区的执行权”，与 ADR-0004 决策 10（工作区内容是不可信数据）矛盾。
- 两问分离不是放松：等级是“能不能执行”，列表是“能执行哪些”。合并判定会让列表缺失被误读为等级缺失，也会让审计无法区分“没授权”与“授权了但程序不在名单”。
- `Analyze` 与 `Execute` 分层保留了只读检索的默认可用性。把它们也压到 `Execute` 会让 `project_inspect`/`diagnostics_run` 在未授权环境整体失效，实际后果是用户改用宽松授权，反而降低安全性。
- 下传而非重取：进程环境可能被继承链上的意外变量污染；一次判定多次复用比多处各自读环境更容易审计。

## 后果

- **行为变更（收紧）**：此前随仓库到达且能自行放行的 `.codeforge/policy.toml` 现在一律无效；依赖“仓库自带策略”的流程必须改由环境或可信文件授权。属 ADR-0004 决策 12 所述的破坏性收紧，需要观察期。
- 未挂 `policy_root` 的 spawn 路径现在会过闸门：若宿主用 `CODEFORGE_ALLOW_PROGRAMS` 收窄，之前能跑的 ruff/clippy 会被记为 `denied` 而非静默执行。
- CLI `benchmark` 与 fleet 的沙箱执行路径尚未接入 `policy_root`（见“未验证”），本次不改判定强度，只做绑定与代码归属。
- 拒绝码变化需要同步修改验收脚本与文档断言：`verification_run` 在默认无授权下现在报 `CF_POLICY_DENIED`，不再报 `CF_POLICY_COMMAND_DENIED`。这是语义纠正，不是放松。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 仓库策略继续生效，仅要求 CLI 显式 `--trust-repo-policy` | 一旦开关被写进项目脚本或 CI 模板，提权面回到不可信内容；且 MCP 侧无该开关 |
| 把策略文件搬到工作区内另一个文件名 | 换名字不改变“数据面即授权面”的本质 |
| 所有外部程序一律 `Execute` 级 | 只读检索需要执行授权，默认不可用，实际鼓励用户放宽 |
| 在 `run_command` 内直接读环境而不接收 `Authorization` | 无法支持宿主注入与测试隔离，且判定与执行可能来自不同快照 |
| 用官方 MCP SDK 承担授权判定 | SDK 不管权限模型；提权面仍在引擎侧 |
| 让 `prefix_eq` 全局把逐字与普通拼写视为等价 | 会同时放松 grant 的工作区匹配：目标目录创建前下发的授权会在目录出现后自动生效，撤销本条「失败即关闭」。保守谓词只作用于仓库内容判据，不触碰授权强度 |
| 用 `canonicalize` 文档的父目录替代保守谓词 | 父目录同样可能不存在（删除、未创建、junction 改向），单靠规范化会在回落时失败即打开；显式保守谓词让「无法判定即视为仓库内容」成为可读、可测的契约。2026-12-14 第二次修订后，**祖先解析作为补充而非替代落地**（`canonical_document_path`），保守谓词保留 |
| 只放宽 `path_might_be_within` 的前缀比较而不解析文档路径 | Windows 实测证伪：回归发生在 `Disk` 前缀相同的两侧，差异落在 `Normal` 组件（短名 vs 长名），前缀归一根本不在链路上 |

## 验证

已落地的本地断言（`cargo +stable-x86_64-pc-windows-gnu test -p codeforge-protocol -p codeforge-verification -p codeforge-mcp --offline` 全绿）：

| 判据 | 断言位置 | 观测 |
|---|---|---|
| 仓库自带 write/execute/publish=true 不能取得权限 | `policy.rs::repository_policy_cannot_self_authorize`；`tools.rs::repository_policy_cannot_escalate_the_tool_surface`；`failure_modes` 与 `lib.rs::repository_policy_cannot_authorize_its_own_command` | 等级拒绝 + `ignored_self_grants` 记录 |
| 可信且范围正确的授权成功执行 | `tools.rs::trusted_grant_runs_apply_and_absence_refuses_before_side_effect`；`lib.rs::trusted_grant_admits_listed_program_and_refuses_others` | 真实字节改变 / 真实 `rustc --version` 退出码 |
| 允许列表内通过、列表外拒绝 | `lib.rs::trusted_grant_admits_listed_program_and_refuses_others` | 列表外 `CF_POLICY_COMMAND_DENIED` |
| 授权不可复用于其他工作区 | `policy.rs::grant_is_bound_to_its_workspace`；`tools.rs::grant_does_not_reuse_across_workspaces` | 拒绝且磁盘未变 |
| 拒绝发生在副作用之前 | `tools.rs::repository_policy_cannot_escalate_the_tool_surface`、`change_apply_short_circuits_on_cancelled_token` | 拒绝后回读源文件哈希不变 |
| 通用等级闸门不被允许列表提前否决 | `policy.rs::generic_execute_gate_is_not_rejected_by_the_program_list` | `Some(None)` 通过、非列表程序仍拒 |
| 会话环境授权在真实 stdio 子进程上生效 | `codeforge-mcp/tests/stdio_cancellation.rs::cancelling_a_running_tool_call_over_stdio_terminates_it_and_keeps_serving` | 子进程仅靠 `CODEFORGE_ALLOW_EXECUTE`/`_PROGRAMS`/`_GRANT_WORKSPACES` 完成握手与 `verification_run`，不再返回 `CF_POLICY_DENIED` |
| 工作区内的可信文档不取得授权（含无法解析的情形） | `policy.rs::unresolvable_document_inside_the_workspace_carries_no_authority` | Write/Execute × {`None`, `git`, `cargo`} 全部 `NotGranted`；换回严格判据后该测试在 Windows 上失败（实测，见修订记录） |
| 严格与保守谓词只差前缀拼写 | `path.rs::only_prefix_spelling_differs_between_the_two_predicates`（`#[cfg(windows)]`） | 混合拼写：保守 `true`／严格 `false`；同形态两者 `true`；兄弟目录与异盘符两者 `false`；`\\?\UNC\` 与普通 UNC 等价 |
| 保守谓词保留其余全部拒绝 | `path.rs::conservative_containment_rejects_everything_strict_rejects` | 兄弟目录、祖先路径、`..`、异根全部 `false` |
| 文档路径解析到其目录的规范拼写 | `policy.rs::document_path_resolves_to_the_canonical_spelling_of_its_directory` | 缺失文档 == `canonical_root(dir)` 接回末段；已落盘文档 == `canonical_root(doc)`；夹具先断言文档确实不存在 |

## 修订记录：平台不对称缺陷（2026-12-14）

远端 CI 在分支 head `ea8dd55` 的 ubuntu-latest 上失败（run `49273322560`，步骤「Rust tests and language fixtures」）：`policy::tests::trusted_document_binds_workspaces_levels_and_programs` 于 `policy.rs:1130` panic，`CF_POLICY_DENIED` / "no trusted grant opens execute for /tmp/.tmpFG83WN"；同一 run 的 windows-latest 与 MSRV job 通过。head `69a02e9` 复现同一失败（run `49281945450`，ubuntu job `151626760574`，`policy.rs:1130:14`，"no trusted grant opens execute for /tmp/.tmpBhv4WP"，`test result: FAILED. 22 passed; 1 failed`），同 run **windows-latest success**、MSRV success，且 Windows 日志显式为 `test policy::tests::trusted_document_binds_workspaces_levels_and_programs ... ok`——平台不对称在真实 runner 上确证，不只是本机推断。

根因是**测试夹具与产品判据互相矛盾**，且矛盾只在一种拼写形态下暴露：

- 夹具把可信文档写到 `dir.path().join("outside.toml")`——即**它所授权的工作区之内**，与文件名 `outside.toml` 和决策 3 的仓库内容规则相反；而且从未真正落盘。
- ubuntu 上两侧都是普通拼写，`path_within` 正确判定「文档在 root 之内」，规则生效，grant 被拒 ⇒ 测试失败（**产品行为是正确的**）。
- Windows 上 `canonicalize(workspace)` 返回 `\\?\D:\...` 逐字形态，文档因不存在而走 `normalize_fallback` 得到普通形态 `D:\...`，严格 `prefix_eq` 判定「不在之内」⇒ 规则**静默不生效**，grant 取得授权 ⇒ 测试通过。

也就是说：这条测试在本仓唯一发布 Windows 安装器的平台上，是靠着一条没有生效的安全规则通过的。本机探针实测（复用同一套 `canonical_root`/`path_within` 逻辑）：

```text
workspace canonical   = \\?\D:\temp\user\wscheck
document canonicalize = Err(NotFound)
canonical_root(doc)   = D:\temp\user\wscheck\outside.toml
path_within(ws, doc)  = false        <-- 文档确实在 ws 之内
```

修复（不放松任何授权强度）：

| 变更 | 位置 |
|---|---|
| 夹具改用第二个 tempdir 存放可信文档，使其真正位于被授权工作区之外 | `policy.rs::trusted_document_binds_workspaces_levels_and_programs` |
| 新增测试覆盖「文档在工作区之内」，并刻意使用**无法解析**的路径（父目录未创建）以暴露回落形态 | `policy.rs::unresolvable_document_inside_the_workspace_carries_no_authority` |
| `applies_to` 的仓库内容判据改用保守谓词 `path_might_be_within` | `policy.rs:206-220` |
| 保守谓词与严格谓词只差前缀拼写，由单测分别锁定 | `path.rs` |

负载性验证：把 `applies_to` 临时改回严格 `path_within` 后，新测试在 Windows 上失败，断言消息为 "a document inside the workspace must not authorize write (program=None)"——证明严格判据下工作区内的文档确实能取得 Write 授权。改回保守谓词后全绿。

## 修订记录：保守谓词之后的 Windows 回归（2026-12-14）

第一次修复推上远端后，head `ef088d5` 的 CI（run `49285403135`）给出**平台反转**的结果：

| job | 结论 |
|---|---|
| ubuntu-latest（`151638634743`） | success —— 保守谓词确实修好了 Linux 侧失败即打开 |
| Rust 1.90 MSRV（`151638634767`） | success |
| windows-latest（`151638634794`） | **failure** |

windows-latest 步骤「Rust tests and language fixtures」失败：`policy::tests::unresolvable_document_inside_the_workspace_carries_no_authority` 于 `policy.rs:1175:17` panic，消息 `a document inside the workspace must not authorize write (program=None)`，`test result: FAILED. 25 passed; 1 failed`。

诊断链路（依据观测而非推断）：

1. 同一 runner 上 `path::tests::only_prefix_spelling_differs_between_the_two_predicates` **通过**，说明前缀归一本身生效，`\\?\` 与普通盘符不再是分歧点。
2. 于是分歧只能落在 `Component::Normal` 一侧：夹具的 `workspace.path()` 来自 `tempfile`（即 `%TEMP%` 展开），而 `canonical_root(workspace.path())` 走 `canonicalize`。Windows 上这两者可以同为 `D:` 前缀但**长名/8.3 短名不同**。
3. `normalize_fallback` 对**不存在**的路径保留原始拼写，于是文档侧带着短名、root 侧带着长名，`path_might_be_within` 判「不在之内」⇒ 仓库内容判据静默不生效 ⇒ grant 取得 Write 授权。
4. 该失败与上一节负载性实验的断言消息**逐字相同**。两条不同成因共用一条消息，是断言不可诊断的直接证据，因此本次一并修掉。

修复（仍是收紧方向，不放松授权）：

| 变更 | 位置 |
|---|---|
| 新增 `canonical_document_path`：向上走到最深存在祖先 → `canonicalize` → 接回尚未存在的末段组件；整链不可解析才回落 `normalize_fallback` | `policy.rs:844` |
| `applies_to` 改用 `path_might_be_within(root, &canonical_document_path(path))` | `policy.rs:206-227` |
| 断言消息打印两侧实际拼写（`root=` / `document=`），使同类回归自证成因 | `policy.rs::unresolvable_document_inside_the_workspace_carries_no_authority` |
| 新增测试锁定解析语义，并先断言夹具文档确实不存在 | `policy.rs::document_path_resolves_to_the_canonical_spelling_of_its_directory` |

**与符号链接的关系**：祖先解析会让「工作区内、但父目录是指向外部的 junction/符号链接」的文档解析到链接目标，从而被判为外部而取得授权——这正是上一节「未验证」列出的未测组合。保守谓词在该组合下同样无能为力（拼写不是分歧点），两者都不构成解决；该缺口保留为待办，不以本次修复宣称已覆盖。

## 未验证

- 未实测 Windows 上“可信文件放在工作区内被符号链接指向外部”的组合判定；仅验证了普通路径与 root 内文件两种情形。`canonical_document_path` 的祖先解析在该组合下会解析到链接目标（判为外部 ⇒ 取得授权），保守谓词亦不覆盖，**该缺口未解决**。
- 第二次修复（`canonical_document_path`）**已在远端复验通过**：head `40702a4` 的 run `49288677312` 终态 `success`，`ubuntu-latest`、`windows-latest`、`Rust 1.90 MSRV` 三 job 全绿。平台不对称缺陷（两次修复合起来）至此在两个发布平台上都有真实 runner 证据。
- 未在远端 CI（Linux/macOS/Windows runner）验证环境授权与真实 `cargo`/`rustc` 程序名差异下的允许列表。
- 严格谓词 `path_within`/`prefix_eq` **仍不**把 `\\?\` 逐字前缀与普通 `D:\` 拼写视为等价（有意的失败即关闭，2026-12-14 修订后保持不变）。后果：grant 的工作区匹配若在授权下发时目标目录尚不存在，`canonicalize` 回落到非逐字拼写，即使目录随后出现也会被拒绝；宿主应在目录存在后下发授权。仓库内容判据已改用保守谓词，不再受该回落影响。
- 真实 UNC/junction/符号链接改向的组合判定仍未在 Windows 上实测；`\\?\UNC\` 与普通 UNC 的等价性只有单测（手工构造的前缀对象），未在真实共享目录上验证。
- 保守谓词的 Windows 单测带 `#[cfg(windows)]`，因此**不在 Linux/macOS CI 上运行**：非 Windows 平台的路径解析不产生前缀组件，该差异无法跨平台断言。Linux 侧由 `unresolvable_document_inside_the_workspace_carries_no_authority` 覆盖同一安全性质（该测试在修复前的 ubuntu CI 上即失败，修复后须继续通过）。
- CLI `benchmark`、fleet 沙箱执行、`apps/desktop` 侧仍未挂 `policy_root`；PB-07 收敛。
- 未评估既有用户仓库中 `.codeforge/policy.toml` 自 grant 的实际使用面，收紧后的影响范围仅有代码层面判断。
