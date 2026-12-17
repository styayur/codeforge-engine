# ADR-0016：程序允许列表按"同一可执行文件的拼写"比对（PB-07f）

- 状态：**已批准并实施**（本机 GNU 单测 + 本机 Windows 真实 spawn 双向核对，含环境 grant 与 `.codeforge/policy.toml` 两条配置路径；**runner 双侧已于 2026-12-15 复验**，unix 侧的真实 spawn 演示与下述遗留项仍未做，见"未验证"）
- 日期：2026-12-15
- 审计基线：分支 `genesis/g1-implementation` @ `6f28604`（ADR-0015 文档提交之后）
- 关联：[ADR-0014](ADR-0014-spawn-policy-root.md)（补跑端到端两次撞上本判定）、[ADR-0006](ADR-0006-trusted-authorization-sources.md)（grant 快照语义）、[ADR-0013](ADR-0013-workspace-path-type.md)（路径拼写规则统一在 `protocol::path`）、[ADR-0015](ADR-0015-fleet-sandbox-verification.md)（本判定是其补跑端到端时撞上的第二条）、[SECURITY_MODEL.md](../SECURITY_MODEL.md) 未闭合清单、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

1. 整改前 `ProgramScope::admits` 的 Listed 分支是 `candidate == program` 的精确字符串比较（`crates/codeforge-protocol/src/policy.rs:270`，改后该分支在 `:273-275`），而 `program` 就是**最终交给 `Command::new` 的那个字符串**（`crates/codeforge-verification/src/lib.rs:395`）。
2. 同一条授权在不同构造点以**不同拼写**抵达这个比较：fleet 适配器先经 `find_executable` 解析（`crates/codeforge-fleet/src/tools.rs:94`，实现 `crates/codeforge-engines/src/tools.rs:360`）得到 `D:\apps\tools\cargo\bin\rustfmt.exe`，core 的 benchmark 探测同样传解析后的绝对路径；而仓库 `.codeforge.toml` 与仓内测试写的几乎都是裸名 `cargo` / `rustc`。
3. 两次真实运行都被这条比较挡住（本机 GNU / Windows，命令与输出逐条见"验证"）：
   - `CODEFORGE_ALLOW_PROGRAMS=rustfmt,cargo` ⇒ `CF_POLICY_COMMAND_DENIED: program "D:\\apps\\tools\\cargo\\bin\\rustfmt.exe" is not on the authorized command allow-list (scope: cargo,rustfmt)`。必须写整条解析后的路径才跑得通——ADR-0015 那两次成功的 `fleet format --apply` 用的就是整条路径。
   - 更说明问题的一条：`CODEFORGE_ALLOW_PROGRAMS='D:\apps\tools\cargo\bin\cargo'`（只是省了 `.exe`）**仍被拒**，可是同一个无扩展名拼写在同一台机器上**能直接启动同一个文件**（`"D:\apps\tools\cargo\bin\cargo" --version` → `cargo 1.100.1 (3acc79c0c 2026-11-05)`，exit 0）。判定把同一个可执行文件当成了两个不同的授权对象。
4. **同一族比较还有第二处**：仓库政策的收窄判定 `RepositoryPolicy::narrows` 也是裸 `==`（`policy.rs:629`）。本机在 `.codeforge/policy.toml` 里写 `allowed_programs = ['d:/apps/tools/cargo/bin/CARGO']`、宿主 grant 给 `*`，整改前的二进制照样拒绝——消息换了后缀（`authorized by the host but excluded by the repository allow-list`），病灶相同。因此本 ADR 的判定同时覆盖两处（决策 1、决策 6）。
5. 所以缺陷不是"太严格"，而是**严得不对**：精确字符串惩罚的是拼写差异（操作员只能猜 PATH 顺序、大小写、扩展名、verbatim 前缀），而它要防的是"名字相同但文件不同"。前者造成假拒绝和"干脆放宽一点"的压力，后者才是边界本身。
6. 已有的同类经验：PB-07 第一阶段把 6 份路径边界判定收进 `protocol::path`，其中就包含"Windows 上盘符与组件大小写不敏感"（`os_eq`，`path.rs:170-180`）与"verbatim 前缀与 plain 拼写在解析后同物"（`PrefixSpelling::AnyForm`，`:132-159`）。程序拼写是同一族规则，却仍是裸 `==`。

## 决策

1. **新增 `codeforge_protocol::path::same_program(left, right)`**，策略引擎里"某条程序条目是否指这个被请求的程序"的两处比较都改用它：宿主侧 `ProgramScope::admits` 的 Listed 分支与仓库侧 `RepositoryPolicy::narrows`。判定顺序（每一步都是"要么同物、要么 false"，不设兜底）：
   1. 完全相等 ⇒ true（保留既有快路径与全部既有通过样本）。
   2. **绝对性必须一致**：`Path::is_absolute()` 不同 ⇒ false。这一条把"裸名 vs 绝对路径"的鸿沟固化成显式语义（见决策 2），同时排除任何 basename 式匹配。
   3. **逐组件比较**，复用 `component_eq(.., PrefixSpelling::AnyForm)`：`\\?\D:\x\y.exe` 与 `D:\x\y.exe` 视为同物（解析后同一个文件），普通组件走既有 `os_eq`——Windows 大小写不敏感，unix 敏感。
   4. **仅 Windows 忽略末组件的 `.exe` 有无**（大小写无关）。依据是实测：无扩展名拼写确实启动同一个文件，`CreateProcess` 会补 `.exe`。unix 分支不做任何扩展名处理（`/usr/bin/foo` 与 `/usr/bin/foo.exe` 是两个文件）。
2. **裸名与绝对路径永不互认，且这是语义而非缺陷**。裸名 grant 授权的是"按 spawn 当时的 `PATH` 解析出来的那个程序"，绝对路径 grant 授权的是"那一个文件"。让 `rustfmt` 自动等于 `D:\…\rustfmt.exe`，等于在 `PATH` 被改指时仍复用同一份授权——那正是把边界交给 `PATH` 顺序。要授权具体文件就写具体路径；要 `PATH` 语义就写裸名，且只在 `spec.program` 本身是裸名时成立。**拒绝消息已同时给出两侧拼写**（`program "…" … (scope: …)`），操作员可直接复制可执行的那一条，因此"猜拼写"的负担是可消除的，不需要靠放宽判定消除。
3. **不做任何文件系统解析**：不 `canonicalize`、不跟随符号链接、不查 `PATH`。策略判定必须在 grant 快照上可复现并能写进证据；引入存在性检查会让同一条 grant 的含义随文件被替换/移动而改变，并把 ADR-0010 尚未闭合的 TOCTOU 面引进策略引擎。代价按 fail-closed 处理：短路径名拼写（`D:\PROGRA~1\…`）、经符号链接的目录拼写、`..` 归一化后的拼写**仍是不同的 grant**。
4. **大小写放宽不会改变实际启动的字节，但可能改变 `argv[0]`——取决于谁写 `spec.program`**。放宽后 `D:\apps\tools\cargo\bin\CARGO.EXE` 作为 **grant** 会放行 `D:\apps\tools\cargo\bin\cargo.exe`，而 spawn 用的仍是 `spec.program` 自己的拼写（本机证据：grant 写 `…CARGO.EXE`，`report.json` 里落的是 `["D:\\apps\\tools\\cargo\\bin\\cargo.exe","check","--all-targets"]` 并通过），所以**操作员换一种写法不会触发 rustup 的 `argv[0]` 反解问题**。该问题只在 `spec.program` 本身被写成大写时出现（本机 shell 直接执行 `D:/apps/tools/cargo/bin/CARGO.EXE` ⇒ 进入同一代理并报 `error: unknown proxy name: 'CARGO'`）：文件相同、安全属性不变，功能差异来自 rustup 自身。记在此处以免下一轮被当成新漏洞。
5. **不引入通配与前缀匹配**：`*` 仍只对可信来源的 `Any` 生效（仓库政策里的 `*` 永不采信，既有规则不动），不做 `D:\apps\tools\**` 之类模式；`describe()` 继续原样输出操作员写的拼写，证据不改写授权条目。
6. **仓库侧的 `allowed_programs` 用同一个判定，方向上只会少拒绝、不会越过宿主授权**。`narrows`（`policy.rs:629`）过去也是裸 `==`：仓库写 `allowed_programs = ['d:/apps/tools/cargo/bin/CARGO']` 而引擎请求 `D:\apps\tools\cargo\bin\cargo.exe` 时，本机旧二进制给出 `CF_POLICY_COMMAND_DENIED: … is authorized by the host but excluded by the repository allow-list`——同一个文件被当成两个，仓库的收窄意图落成了随机拒绝。改后它收窄的是"别的可执行文件"而不是"别的写法"；**放宽的是仓库自愿声明的天花板，不是宿主边界**，因为 `admits` 先跑，任何写法都先要过宿主 grant。仓库条目同样遵守决策 2：裸名条目不覆盖解析后的绝对路径（本机实测仍拒，见验证表）。
   **〔ADR-0017 更正〕** 本节最后一句已失效：把 `narrows` 与 `admits` 用同一谓词后，诚实仓库写 `allowed_programs = ["cargo"]` 会连自家验证一起锁死（照主机路径写才通），且 `narrows` 也管不到沙箱路径。[ADR-0017](ADR-0017-repository-policy-inheritance.md) 决策 3 把**仓库侧**比较换成 `program_matches_designation`（裸名条目按"工具名"覆盖解析后的路径，绝对条目仍按同物），决策 1 把仓库政策接进沙箱执行；**宿主侧 `admits` 继续用 `same_program`，决策 1–5 不变**。同一条更正适用于"后果"里"`RepositoryPolicy::narrows` 是私有函数"一句——该类型在 ADR-0017 之后是 `pub`（仍只能由 `RepositoryPolicy::load` 构造出有内容的实例）。

## 后果

- **一处放宽**：同一个可执行文件的合法拼写差异（分隔符、盘符/verbatim 前缀形式、Windows 大小写、`.exe` 有无）不再产生假拒绝。放宽的只是"同一文件的另一种写法"，不是"另一个文件"。
- **一处不变但过去像 bug**：裸名 grant 不覆盖解析后的绝对路径。本轮把它写成有名字的语义（决策 2）并给出可直接复制的拒绝消息口径，进 [MIGRATION_NOTES.md](../MIGRATION_NOTES.md) §2。
- **无对外 API 破坏**：`same_program` 是 `protocol::path` 新增 `pub fn`（`path.rs:192`）；`ProgramScope::admits` 签名与 `describe()` 不变，只有 Listed 分支换用该函数（`policy.rs:273-275`）；`RepositoryPolicy::narrows` 是私有函数，只换比较（`policy.rs:629`）。`Authorization`、`CommandSpec`、错误码集合均不变——`CF_POLICY_COMMAND_DENIED` 的触发条件收窄到"确实是不同文件/不同语义"，仓库收窄用的 `DecisionReason::ProgramDeniedByRepository` 也只在真正不同物时出现。
- **可用授权配方不再要求逐字符命中**：fleet/benchmark 从"猜 `find_executable` 会返回什么"变成"照拒绝消息里的 `program` 写一条同文件的任意写法"。本机三条真实运行用的拼写与 `program` 在大小写、分隔符、扩展名上都不同，全部通过（逐条见"验证"）。
- **决策 4 那条功能代价在本机实测中没有出现**：spawn 用的始终是 `spec.program` 自身的拼写，授权条目怎么写不会进入子进程的 `argv[0]`。决策 4 已按这条实测收窄，见"实施中发现"第 4 条。

## 替代方案

| 方案 | 处置 |
|---|---|
| 统一要求 `spec.program` 存"解析后的绝对路径"（比较侧就只剩一种拼写） | **否决（本批）**：要改 20+ 构造点与配置语义，抹掉"裸名 = `PATH` 语义"这一合法表达能力，并且**证据里的 command 字符串会全部变化**（属数据兼容决策，应与 ADR-0013 决策 6 的强类型化同批考虑） |
| 比较前对两侧做 `canonicalize` | **否决**：见决策 3。策略判定引入文件系统状态后既不可复现也带来新竞态窗口 |
| 允许 basename 相等（`cargo` 匹配任意目录下的 `cargo.exe`） | **否决**：`evil\cargo.exe` 满足一条 `cargo` 授权，正是本判定要挡的情形；这也是"用降低强度换绿色"的反例 |
| 要求 grant 必须是绝对路径，裸名一律拒绝 | **否决**：仓库政策与既有测试大量使用裸名，且 `PATH` 语义是真实需求；这是扩大破坏面而非收敛判定 |
| 只放宽大小写，不处理 `.exe` 与分隔符 | **否决**：决策 1.4 的实测样本（省 `.exe` 被拒而实际可执行）说明扩展名与分隔符同样会产生假拒绝，半套规则只会把猜拼写变成猜两种东西 |

## 实施中发现

1. **"改绑后端到端没跑过"的代价是连续的**：ADR-0014 写下"一次都没观察过"之后补跑，先撞上 ADR-0015 的验证对象缺陷，再两次撞上本判定。三条都不是推演出来的，是真实成功路径跑出来的——把"真实跑一次"写进验收标准比多加几条单测有效。
2. **`find_executable` 的返回拼写不是稳定契约**：它随 `PATH` 顺序与安装布局变化，把这种字符串当成授权键，等于让授权的可用性依赖安装方式。本决策不动 `find_executable`，而是把"同一文件的不同写法"这一层收敛到唯一函数，避免下一处比较又自己写一套。
3. **裸名/绝对路径的差异值得单独命名**。初稿把它写成"限制"，读起来像待办；实际是两种不同的授权语义（哪个文件 vs 哪次解析），写成决策 2 之后才能被引用、被测试钉住。
4. **授权拼写与 `argv[0]` 是两回事**，初稿把 shell 里直接打大写路径的现象当成了 grant 放宽的副作用。真实链路上只有 `spec.program` 会进 `Command::new`，所以放宽大小写只改变"这条 grant 覆盖哪次调用"，不改变"子进程看到什么名字"。教训：写"已知副作用"前先确认它出现在链路的哪一段。
5. **`.` 的处理不是本轮定的，是 `Path::components` 定的**：目录中间的 `.` 被迭代器丢掉（`D:\apps\tools\cargo\bin\.\cargo.exe` 与规范拼写同物），开头的 `.` 作为 `CurDir` 组件保留（`./cargo` 与 `cargo` 不同物）。两条都有断言。PB-07 阶段在 `significant_components` 里显式丢 `CurDir`，本函数没有复用那一步——因为程序名比较里"显式写当前目录"确实表达了另一个指定对象。
6. **决策 3 的 fail-closed 代价是可实测的**：本机 D: 卷不生成 8.3 短名（`dir /x` 的名称列为空，`fsutil 8dot3name query` 需管理员），短路径名那条写不出真实样本；改用一个指向 `D:\apps\tools\cargo\bin` 的目录联接（`mklink /J`）测同一族问题——联接拼写能真实执行同一个文件（exit 0），而把它当 grant 时解析后的规范路径仍被 `CF_POLICY_COMMAND_DENIED` 拒绝。"同物但不放宽"从推演变成了有一行证据的口径。
7. **仓库侧的 `narrows` 是同一处病灶，一开始被我漏掉**：只改 `admits` 会留下"宿主放行、仓库按写法拒绝"的组合，操作员看到的是同一类假拒绝却换了消息后缀。补上之后，本机 `.codeforge/policy.toml` 的真实运行才暴露出更值钱的一条：**fleet 的仓库收窄根本不生效**。沙箱复制显式排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`），而适配器与验证器都在沙箱根上 spawn 进程，所以 `RepositoryPolicy::load` 找不到文件、`present = false`、`narrows` 恒为 false。实测：仓库写 `allowed_programs = ['sh']`、宿主 grant `*`，`fleet format --apply` 仍然完成格式化并事务落盘（报告 `f23c3ec9614141fe88e4035f0d66b993`，事务 `525491f6-e168-4982-a40e-3a9538709c46.json`），`report.json` 里跑过的是 `["D:\\apps\\tools\\cargo\\bin\\cargo.exe","check","--all-targets"]` 与 `["…","test","--all-targets"]`（都 `passed`）。它是 ADR-0006"仓库只能收紧"的**收紧未生效**——仓库以为自己能禁止 `cargo`，实际一句话都没约束住。属能力实现与真实验收之间的差距，另案处理（见"未验证"），本轮不改沙箱复制规则来掩盖。

## 验证

本机基线 = 分支 `genesis/g1-implementation` @ `6f28604` 之上的未切版工作树；命令口径同 ADR-0014 最后一行，真实运行的工作目录 `D:\temp\cf-pb07c`。**runner 复验已于 2026-12-15 取到**（`b773dd5`，见验证表末两行）。

| 条件 | 证据 | 状态 |
|---|---|---|
| 同文件拼写不再假拒绝（单测） | 新测 `same_program_ignores_windows_spelling_variants`（`path.rs:879`）：`D:\apps\tools\cargo\bin\cargo.exe` 对 `\\?\D:\apps\tools\cargo\bin\cargo.exe`、`\\?\D:\apps\tools\cargo\bin\cargo`、`D:/apps/tools/cargo/bin/CARGO.EXE`、`D:\APPS\Tools\Cargo\Bin\cargo`、`D:\apps\tools\cargo\bin\.\cargo.exe` 一律同物；裸名 `rustfmt` 与 `RUSTFMT` 同物 | 本机 GNU 通过 |
| 不同文件仍拒绝（单测） | 同一测：对 `D:\other\cargo.exe` 与 `\\?\E:\apps\tools\cargo\bin\cargo.exe` 断言不等，`rustfmt` 对规范绝对路径断言不等，`./cargo` 对 `cargo` 断言不等；`same_program_keeps_unix_case_and_extension_meaningful`（`:911`）断言 unix 侧大小写、扩展名、目录、裸名/绝对、前导 `.` 全部敏感 | 本机 GNU 通过 windows 分支（unix 分支见"未验证"） |
| 裸名与绝对路径永不互认（单测） | 新测 `bare_and_absolute_programs_are_different_authorities`（`policy.rs:1415`）：`Listed({"rustfmt"})` 对 `rustfmt` ⇒ 通过，对 `D:\apps\tools\cargo\bin\rustfmt.exe` ⇒ 不通过；`listed_program_grant_follows_one_executable_across_spellings`（`:1430`）另断言异形同物拼写经 `engine.require` 通过、`D:\other\rustfmt.exe` 仍 `CF_POLICY_COMMAND_DENIED` | 本机 GNU 通过 |
| 无扩展名拼写确实能执行同一文件（决策 1.4 的前提） | 本机 shell：`"D:\apps\tools\cargo\bin\cargo" --version` ⇒ `cargo 1.100.1 (3acc79c0c 2026-11-05)`，exit 0；而整改前同一字符串作 grant 时被拒（`CF_POLICY_COMMAND_DENIED … program "D:\\apps\\tools\\cargo\\bin\\cargo.exe" … (scope: D:\apps\tools\cargo\bin\cargo)`） | 本机 GNU 实测 |
| 真实 spawn 正向：异形拼写放行（本轮主症状） | `codeforge benchmark` 在 `D:\temp\cf-pb07c\scratch`，`CODEFORGE_ALLOW_PROGRAMS='d:/apps/tools/cargo/bin/CARGO'`（小写盘符 + 正斜杠 + 大写词干 + 无扩展名）⇒ `Command: D:\apps\tools\cargo\bin\cargo.exe bench --quiet`，`Samples: 2  median: 65.926 milliseconds  p95: 66.753 milliseconds  variance: 0.843459`，**exit 0**。整改前同一命令同一目录以 `rustfmt,cargo` 与整条无扩展名路径两种 grant 均 exit 1 | 本机 GNU 实测 |
| 真实 spawn 正向：fleet 全流程在混合异形 grant 下跑通 | `codeforge fleet format --config fleet.toml --apply`，grant = `d:/apps/tools/cargo/bin/RUSTFMT, D:\apps\tools\cargo\bin\CARGO.EXE` ⇒ `Status: PartialSuccess` / `Execution: Complete` / 报告 `ca703410cab44ebfadd27165e2bcf523`；`repoA/src/lib.rs` 落为 rustfmt 输出，`.codeforge/history/7e20aaf4-9497-4fc1-9d2a-f40a82c878d2.json` 生成；`report.md` 的 Verification 段 `BUILD: PASSED`、`TESTS: PASSED`——沙箱内确实起过 `cargo`（`report.json`：`["D:\\apps\\tools\\cargo\\bin\\cargo.exe","check","--all-targets"]` 与 `["…cargo.exe","test","--all-targets"]`，均在 `…\fleet3\tmp\.tmp12kUyL\workspace` 里跑）。整改前同一 fleet 配置以裸名 grant 直接 `CF_POLICY_COMMAND_DENIED` | 本机 GNU 实测 |
| 真实 spawn 反例：裸名 grant 仍拒（决策 2 的口径，刻意保留） | 同一 `fleet.toml` 同一仓库，仅把 grant 换成 `rustfmt,cargo` ⇒ `Status: Failed`、`CF_POLICY_COMMAND_DENIED: program "D:\\apps\\tools\\cargo\\bin\\rustfmt.exe" is not on the authorized command allow-list (scope: cargo,rustfmt)`，exit 4，报告 `4b785948e1d442cc9d91b5792e3e2851`；`codeforge benchmark` 用裸名 `cargo` 同样 exit 1。放宽只吃"同一文件的另一种写法"，没有把 `PATH` 语义并进绝对路径授权 | 本机 GNU 实测 |
| 大写拼写放行的是同一个文件（决策 4 的前提与收窄） | `D:/apps/tools/cargo/bin/CARGO.EXE --version` 进入同一 rustup 代理并报 `error: unknown proxy name: 'CARGO'`——文件确实执行；而 grant 写大写、`spec.program` 保持解析拼写时子进程 `argv[0]` 不变（上一行 `report.json` 的 command 数组），两次真实运行都无该报错 | 本机 GNU 实测 |
| 决策 3 的 fail-closed 代价有真实样本 | `mklink /J D:\temp\cf-pb07c\linkbin D:\apps\tools\cargo\bin` 后：`D:/temp/cf-pb07c/linkbin/cargo.exe --version` ⇒ `cargo 1.100.1`，exit 0（同一个文件经联接可执行）；同一目录跑 `codeforge benchmark` 且 grant 写联接拼写 ⇒ `CF_POLICY_COMMAND_DENIED: program "D:\\apps\\tools\\cargo\\bin\\cargo.exe" … (scope: D:\temp\cf-pb07c\linkbin\cargo.exe)`，exit 1 | 本机 GNU 实测 |
| 配置层（`.codeforge/policy.toml`）同文件异形拼写不再被仓库收窄 | 新测 `repository_narrowing_follows_one_executable_across_spellings`（`policy.rs:1162`）+ 本机真实运行：`D:\temp\cf-pb07c\scratch` 写 `allowed_programs = ['d:/apps/tools/cargo/bin/CARGO']`，宿主 grant `CODEFORGE_ALLOW_PROGRAMS='*'`，`codeforge benchmark --samples 2` ⇒ `Command: D:\apps\tools\cargo\bin\cargo.exe bench --quiet`，`Samples: 2  median: 67.448 milliseconds  p95: 68.870 milliseconds  variance: 2.494978`，**exit 0**；整改前的二进制对同一条目报 `… is authorized by the host but excluded by the repository allow-list in \\?\D:\temp\cf-pb07c\scratch\.codeforge\policy.toml`（exit 1） | 本机 GNU 实测 |
| 配置层仍保留两种指定方式 | 同一目录把条目换成裸名 `'cargo'` 或无关的 `'sh'` ⇒ 均 `CF_POLICY_COMMAND_DENIED … authorized by the host but excluded by the repository allow-list`，exit 1（决策 6 末句） | 本机 GNU 实测；**裸名那一例的结论已被 [ADR-0017](ADR-0017-repository-policy-inheritance.md) 决策 3 取代**（现改为放行，无关条目仍拒，见该 ADR 验证表 5/6） |
| 相邻缺陷有实测（本轮不整改，只留证据） | 仓库 `allowed_programs = ['sh']` + 宿主 grant `*` 的 `fleet format --apply` ⇒ `repoA Success`（`PartialSuccess` 口径见"实施中发现"第 7 条），`rustfmt` 输出落盘且 `cargo check` / `cargo test` 在沙箱内 `passed`，事务文件 `.codeforge/history/525491f6-e168-4982-a40e-3a9538709c46.json`；对照组同一策略文件在 `codeforge benchmark`（非沙箱根）上直接 `CF_POLICY_COMMAND_DENIED … excluded by the repository allow-list`，exit 1 | 本机 GNU 实测 |
| 既有断言未删未改 | 允许列表与仓库收窄侧既有测原样保留并通过：`generic_execute_gate_is_not_rejected_by_the_program_list`（`policy.rs:1059`，`curl` 反例在 `:1069-1072` 仍 `CF_POLICY_COMMAND_DENIED`）、`execute_without_a_trusted_grant_denies_by_level_not_by_list`（`:1081`）、`repository_policy_only_restricts`（`:1123`，裸名 `cargo` 放行 / `sh` 仍 `ProgramDeniedByRepository`）、`program_scope_unions_across_grants`（`:1343`）、`program_list_is_level_scoped`（`:1385`）；`git diff` 显示除两处比较与文档串外全为新增 | 本机 GNU 通过 |
| 三门（本机 GNU，最终态） | `cargo +stable-x86_64-pc-windows-gnu fmt --all -- --check` exit 0；`clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings` exit 0（**0 warning**）；`test --workspace --exclude codeforge-desktop --offline` exit 0 = **35 个 phase，249 passed / 0 failed / 3 ignored**（基线 245 + 本轮 4 条生效新测；`codeforge-protocol` lib 38 → **42**，第 5 条 `same_program_keeps_unix_case_and_extension_meaningful` 只在 unix 侧编译）。**不隐瞒一次非绿结果**：首跑 `test` exit 1，fleet 的 doctest 报 `extern location for codeforge_core does not exist`——是我在同棵 `target` 上插跑 `cargo build -p codeforge-cli` 打断了构建缓存，不是断言失败；清跑后 35 阶段全绿。日志：`D:/temp/cf-pb07c/gates/adr16-{fmt,clippy,test2}.log`（`adr16-test.log` 保留那次 exit 1 原文） | 本机 GNU 全绿；**runner 已复验**（紧接的两行） |
| runner 复验（CI run `49507615690` @ `b773dd5`，2026-12-15 取） | windows-latest 作业 `152413738878`：**24 个测试阶段 249 passed / 0 failed / 3 ignored**，与本机 GNU 的 249 完全一致（本机 35 阶段 vs runner 24 阶段是本分支既有口径差，不是计数差）；`path::tests::same_program_ignores_windows_spelling_variants`、`policy::tests::bare_and_absolute_programs_are_different_authorities`、`policy::tests::listed_program_grant_follows_one_executable_across_spellings`、`policy::tests::repository_narrowing_follows_one_executable_across_spellings` 四条均 `... ok` | 真机 runner 通过（Windows 侧） |
| runner 复验（同一 run 的 unix 侧） | ubuntu-latest 作业 `152413738239`：**24 阶段 246 passed / 0 failed / 3 ignored**，本机不编译的 `path::tests::same_program_keeps_unix_case_and_extension_meaningful` 在此 `... ok`——unix 侧「大小写与 `.exe` 有意义」那一支是真被执行过的，不是只写在源码里；`bare_and_absolute_programs_are_different_authorities` 与两条 grant/narrowing 测在**两侧均** `... ok`；两侧计数差 3 与本分支既有 `#[cfg]` 口径一致。同 run 的 Rust 1.90 MSRV 作业 `152413738799` success；同提交 Security `49507615771`、CodeQL `49507607513`、GLib source backport `49507615558` 全 success，`Native auto-merge` `49507615726` 对非 merge ref 正常 skipped | 真机 runner 通过（unix 侧 + 四流全绿） |

## 未验证

- ~~**runner 未复验**~~ **已闭合（2026-12-15，CI run `49507615690` @ `b773dd5`）**：本判定含 `#[cfg(windows)]` / `#[cfg(unix)]` 两套规则，unix 侧的大小写与扩展名敏感此前只有源码可读。现在两侧真机都有结果——windows-latest 作业 `152413738878` 249 passed / 0 failed / 3 ignored（跑 `same_program_ignores_windows_spelling_variants`），ubuntu-latest 作业 `152413738239` 246 passed / 0 failed / 3 ignored 且本机不编译的 `same_program_keeps_unix_case_and_extension_meaningful` `... ok`（逐条见验证表末两行）。**仍未取到**的是 unix 侧的真实 spawn 演示：那一侧只有单测，没有 `codeforge verify` / `fleet format --apply` 的实跑样本。
- **未构造真实 PATH 攻击样本**：决策 2 的"裸名不覆盖绝对路径"有单测、语义论证和两条真实拒绝（裸名 `cargo` 的 benchmark 与 fleet 运行），但没有做一次"PATH 前置 planted binary 后裸名 grant 指向攻击体"的实机演示——那需要改写系统 `PATH` 并投放伪 `cargo.exe`，本机不宜留痕。
- **8.3 短路径名拼写未实测**：本机 D: 卷不生成短名（`dir /x` 名称列为空，`fsutil 8dot3name query` 需管理员），所以"短路径名仍是不同 grant"目前只有组件比较层面的推定；已用同族的目录联接拼写取得一条真实 fail-closed 样本替代（见验证表倒数第 3 行）。
- **`.codeforge/policy.toml` 只在本机非沙箱路径上端到端核对过**：配置层的正向（异形同物放行）与反向（裸名、无关条目仍拒）都用 `codeforge benchmark` 真跑过，`codeforge format` / `verify` / `fix` 与 MCP `tools/call` 携带的 `command` 字符串尚未同样核对；`allowed_programs` 经 MCP 的 `tools/list` 暴露口径也未复核。（其中"`codeforge verify` + 裸名条目"一条已在 ADR-0017 核对，结论改为放行，见该 ADR 验证表 5。）
- **fleet 沙箱阶段的仓库收窄不生效（本 ADR 新发现，已由 [ADR-0017](ADR-0017-repository-policy-inheritance.md) 整改）**：沙箱复制排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`），适配器与验证器都在沙箱根 spawn，所以仓库声明的 `allowed_programs` 天花板对 fleet 形同虚设。修法涉及"策略随工作区身份走还是随目录走"，是设计决策不是拼写问题，已另立 ADR-0017 实施并真机复验；本 ADR 只留当时的证据与现象。
- 桌面端未构建未运行（同 ADR-0014/0015 排除项）。

## 已排查的其他程序名比较点

全仓 grep `== program` / `candidate ==` 只找到一处同类判定（`narrows`，已并入决策 6），其余两处不是授权比较：`crates/codeforge-mcp/src/tools.rs:586-588` 比的是源文件路径与模块名前缀，`:2440` 在 `#[cfg(test)]` 里断言记录下来的命令行首元素。PB-07c 清点 8 处裸 `Command::new` 时若出现新的拼写比较，应改走 `same_program` 而不是再写一套。
