# ADR-0017：仓库政策随工作区身份走，沙箱执行继承收窄（PB-07g）

- 状态：**已批准并实施**（本机 GNU 单测 + 本机 Windows 真实 `verify` A/B/C 与 `fleet format --apply` 前后对照；**runner 双侧已复验**（CI run `49517785088` @ `69c5587`，见验证表 12–13 行），unix 侧仍只有单测而无真实 spawn 样本，见"未验证"）
- 日期：2026-12-15
- 审计基线：分支 `genesis/g1-implementation` @ `b773dd5`（ADR-0016 文档提交之后）
- 关联：[ADR-0016](ADR-0016-program-spelling.md)（同一处比较的另一半，也是本判定必须先解决它的原因）、[ADR-0014](ADR-0014-spawn-policy-root.md)（政策根的第二职责是执行边界，决定了本判定不能换根）、[ADR-0015](ADR-0015-fleet-sandbox-verification.md)（沙箱复制排除 `.codeforge` 的来源）、[ADR-0013](ADR-0013-workspace-path-type.md)（受控类型：唯一构造入口、不可反序列化）、[ADR-0006](ADR-0006-trusted-authorization-sources.md)（快照语义）、[SECURITY_MODEL.md](../SECURITY_MODEL.md) CE-02、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

1. **仓库天花板在沙箱路径上恒不生效**（本机实测，见验证表 1）：源码工作区写 `.codeforge/policy.toml = { allowed_programs = ['sh'] }`，宿主 grant 给 `*`，`fleet format --apply` 照样跑了 `rustfmt` 与 `cargo` 并成功产出改动。
2. 根因是载入点而非比较规则：`PolicyEngine::explain` 每次都从**被求值的根**读政策（改前 `crates/codeforge-protocol/src/policy.rs:717-718`，本单元落地后该载入点是 `:779` 的 `RepositoryPolicy::load(&canonical)`），而 fleet 的沙箱复制明确排除 `.codeforge`（`crates/codeforge-core/src/sandbox.rs:45`：`".git" | ".codeforge" | "target"`），Runner 又把政策根绑成沙箱根（`crates/codeforge-fleet/src/runner.rs:612` 的 `with_policy_root(sandbox_root)`，改前在 `:606`）。于是 `RepoPolicy::load` 得到 `present = false`，`denies()`（改前 `:605`，现 `:624`）与 `narrows()`（改前 `:629`，现 `:651`）**同时**恒 false。受影响的不仅是 `allowed_programs`：仓库声明 `[permissions] write = false / execute = false` 在 fleet 路径同样失效——SECURITY_MODEL 承诺的"仓库只能收紧"在这一条路径上是空头。
3. 同一处复制的取舍还是**反的**：仓库自定义验证命令定义在根目录的 `.codeforge.toml`（`crates/codeforge-core/src/config.rs:35`），它**不在**排除名单里，所以"能让仓库往执行流里塞命令"的内容被复制进沙箱，而"能收紧执行范围"的内容被排除。修好第 2 条之前，这个不对称是隐形的（两边都不生效）；修好之后它才成为可讨论的设计差异（见替代方案 1）。
4. **`core::optimize` 也有同一条路径**（`crates/codeforge-core/src/lib.rs:538-553`）：它把引擎自己的工作区复制成沙箱，再 `self.verify_root(sandbox.root(), true)` 并分别对 `self.root` 与 `sandbox.root()` 构造 benchmark 命令。所以"被验证的候选树"跑验证时同样读不到本仓库的政策——这不是 fleet 专属缺陷，MCP 的 `optimize` 也走这里。
5. **另一半问题在比较规则这一侧**（本机 A/B/C 三次真实 `codeforge verify`，验证表 2–4）：ADR-0016 让 `narrows` 与 `admits` 共用 `same_program` 之后，**裸名条目匹配不到引擎实际 spawn 的解析后绝对路径**。一个照文档写的仓库（`allowed_programs = ["cargo"]`）会把自家验证锁死：build/tests 变成 `status: "unavailable"`、`reason: "denied"`，消息是 `program "D:\\apps\\tools\\cargo\\bin\\cargo.exe" is authorized by the host but excluded by the repository allow-list`；只有把主机 PATH 布局整条写进仓库（`allowed_programs = ["D:\\apps\\tools\\cargo\\bin\\cargo.exe"]`）才恢复通过。后者既不可移植（换一台机器即失效），又把主机文件系统布局写进公开仓库内容。
6. 第 5 条与 ADR-0016 决策 2 不冲突，因为两侧的**问题不同**：宿主 grant 条目回答"授权哪一个可执行文件/哪一种解析语义"（裸名 = 按 spawn 当时的 `PATH` 解析，绝对 = 那一个文件），仓库条目回答"这个仓库声明自己只需要哪些工具"。仓库条目没有授权能力——`admits` 先跑（`policy.rs:758`），`narrows` 只在其后（`:771`）。所以放宽仓库侧的匹配宽度不会让任何宿主未授权的可执行文件通过，而维持严格会把"收紧"落成"随机拒绝"。

## 决策

1. **仓库政策随工作区身份走，由发起方显式继承**。`protocol` 导出 `RepositoryPolicy`（私有字段，唯一构造入口 `RepositoryPolicy::load(root)`；不实现 `Deserialize`/`From`，不提供公共字段——与 ADR-0013 的受控类型同一手法）。`CommandSpec` 新增 `with_repository_policy(RepositoryPolicy)`，与 `with_policy_root` / `with_authorization` 并列；`PolicyEngine` 求值时若请求方带了继承政策，仓库侧三问（`denies`、`narrows`、`ignored_self_grants`）与证据字段 `repository_policy_file` 都用它，**宿主 grant 与执行边界仍用 spec 自己的 `policy_root`**。
2. **不换政策根**。政策根在 ADR-0014 里有第二职责：`run_command` 要求 `path_within(policy_root, cwd)`（`crates/codeforge-verification/src/lib.rs:422`）。把根换成源仓库会让沙箱 `cwd` 落在根外而被 `CF_PATH_ESCAPE` 拒绝。因此本判定只继承"收紧的一半"，执行边界保持在真实执行目录，操作员对沙箱所在目录的 grant 要求不变（ADR-0015 的 `TMP` 口径继续有效，见替代方案 2）。
3. **仓库条目按"工具名（designation）"匹配**：新增 `codeforge_protocol::path::program_matches_designation(entry, program)`。
   1. 条目是**绝对路径** ⇒ 退化为 `same_program(entry, program)`。仓库指名某个文件时就只是那个文件，绝不因 basename 相同而放行另一棵树里的同名可执行文件。
   2. 条目是**裸名或不含 `.`/`..` 的相对路径** ⇒ 当且仅当条目的组件序列是 `program` 组件序列的**尾部后缀**时成立；逐组件仍走 `component_eq(.., PrefixSpelling::AnyForm)`，Windows 末组件仍按 ADR-0016 规则忽略 `.exe` 有无。于是 `cargo` 匹配 `D:\apps\tools\cargo\bin\cargo.exe`，`bin/cargo.exe` 同理。
   3. 条目含 `.` 或 `..` ⇒ 不做后缀放宽（`./cargo` 指名的是工作区里的一个文件，不是工具链解析结果），保持 ADR-0016 决策 2 的"显式相对路径是另一个对象"。
   4. 判定不做任何文件系统访问，理由与 ADR-0016 决策 3 相同：策略必须在 grant 快照上可复现并能写进证据。
   **方向证明（为什么这不是放宽安全边界）**：`narrows` 只在 `admits` 通过之后运行，且空列表视为"无声明"。后缀匹配只会让"仓库自愿声明的天花板"少拒掉它本来就想允许的工具；一条恶意仓库条目（如 `["rustfmt"]`）既不能启动宿主没授权过的东西，也不能越过宿主 grant——`D:\evil\rustfmt.exe` 能否运行完全由宿主 grant 决定，与仓库列表无关。
4. **引擎侧对称继承**。`CodeForgeEngine` 在 `open()` 时从解析后的工作区根载入 `RepositoryPolicy` 并保存（与 `Authorization::ambient()`、`CodeForgeConfig::load` 同一时点、同一快照语义），在构造 spec 的四类位置注入：plan 绑定（`lib.rs:613-616`，经 `VerificationPlan::with_repository_policy` 传播到未绑定的槽位）、只读诊断的 ruff/clippy spec（`:757-761`、`:778-794`）、benchmark 命令绑定（`:1006-1009`）。嵌入方（fleet 的沙箱引擎）用 `with_repository_policy(..)` 显式指明源工作区。**快照后果明示**：政策在 `open()` 时读取一次，会话期间改动 `.codeforge/policy.toml` 不影响已打开的引擎——这与 grant 快照一致，且比"每次 spawn 重读"更能写进证据。
5. **缺失即无操作，不新增拒绝**。源工作区没有 `.codeforge/policy.toml`、或该文件解析失败 ⇒ `present = false` ⇒ 三问全 false，与今天完全一致（解析失败仍沿用既有"当作无政策"口径，本轮不改）。继承只对"已经写了政策的仓库"产生新行为，且新行为一律是**多拒绝**。
6. **兼容性差异是本轮的目的而非事故，必须对外记录**。本轮之后，此前恒不生效的仓库天花板会在 fleet 与 `optimize` 路径真正生效：某些仓库会从"格式化成功"变成"被自己的政策拒绝"（`CF_POLICY_COMMAND_DENIED` + `DecisionReason::ProgramDeniedByRepository`），或因裸名条目而不再拒绝（第 5 条 A/B 的反方向）。写进 MIGRATION_NOTES §2/§6 与 SECURITY_MODEL，且**不得为了 fleet 跑通而在沙箱路径跳过仓库政策**，也不得用"把 `.codeforge` 整目录塞进沙箱"这种改法关掉差异。

## 后果

- 收窄判定现在有两处真实入口：`policy.rs` 载入根（默认）与继承来的 `RepositoryPolicy`（沙箱/候选树）。前者不变，普通工作区路径零行为差异。
- 仓库政策的**可读意图**终于与执行一致：`[permissions] execute = false` 的仓库不会被 fleet 绕过；`allowed_programs` 的裸名写法（最自然的写法）不再自动等于把自己锁死。
- 主机 `ProgramScope` 与仓库 `allowed_programs` 从此**明确是两种语义**（同物 vs 同名）。ADR-0016 的文档说的是"同一套 designation 规则"，本 ADR 把仓库侧改成 designation 后缀匹配，因此 ADR-0016 决策 6 的措辞在本 ADR 之后**不再准确**，需在该文件与 MIGRATION_NOTES 里更正（见"实施中发现"）。
- `CommandSpec` 多一个字段、`RepositoryPolicy` 多一次载入（每个引擎 `open()` 一次、每个沙箱一次）。策略判定仍是纯字符串比较，不引入 I/O 热路径。
- 证据里 `repository_policy_file` 现在可能指向**执行目录之外**的文件（源仓库的 `.codeforge/policy.toml`）。这是正确的溯源，但报告读者需要知道"这条拒绝来自源仓库而非候选树"。

## 替代方案

1. **把 `.codeforge` 一并复制进沙箱**：改动最小，但会把事务历史（含改写前内容与哈希链）、缓存与任何仓库放进该目录的东西带进"被验证状态"，并且让候选树能靠改写自己副本的政策影响后续判定——正是 EXECUTION_STATE §7 明令禁止的关差异方式。否决。
2. **把政策根换成源仓库根**：一并解决"操作员只 grant 了源仓库"的体验问题（ADR-0015 的 `TMP`  workaround 可删），但会让 `path_within(policy_root, cwd)` 立刻拒绝合法沙箱执行（决策 2）。若真要做，正确形状是给 spec 增加"代谁执行"的 grant 身份与"在哪里执行"的边界两个概念——那是**扩大授权**的改动，需要自己的 ADR 与测试矩阵。本 ADR 显式不做，登记为后续候选。
3. **保持 inert，只在文档记风险**：把 CE-02 的"仓库只能收紧"永久标注为 fleet 路径不成立。否决——缺陷已知且有低风险修法。
4. **仓库条目也坚持 `same_program`**：安全方向最保守，但背景 5 的 A/B 实测说明它的实际效果是"照文档写的仓库自我封锁验证"，而唯一的绕行方式是把主机路径写进仓库。用假拒绝换的形式保守不值得。否决。
5. **让 fleet 适配器改用裸名 spawn（不解析 `PATH`）**：这样仓库的裸名条目就能对上。但它同时把 ADR-0016 决策 2 的裸名 grant 语义（"按 spawn 当时的 `PATH` 解析"）变成 fleet 的默认执行方式，把边界交给 `PATH` 顺序；且 `ToolAdapterDescriptor.executable` 已经是解析后的绝对路径，展示给用户/agent 的与真正启动的不再是同一个东西。否决。

## 实施

1. `crates/codeforge-protocol/src/path.rs`：新增 `program_matches_designation(entry, program)`（`:229`，紧跟 `same_program`；Windows 侧的扩展名剥离收进 `stripped_extension`，`:260/:266`，两条判定共用同一规则）。
2. `crates/codeforge-protocol/src/policy.rs`：`RepoPolicy` → `pub struct RepositoryPolicy`（`:595`，`load` 公开 `:605`，其余方法仍 crate 内），`narrows` 改用 `program_matches_designation`（`:651-658`）；`PolicyEngine` 新增 `require_with_repository`（`:725`）与 `explain_with_repository`（`:767`），公开的 `require`/`explain` 原签名不变并委托给它（`None` = 从求值根载入，即既有行为）。
3. `crates/codeforge-verification/src/lib.rs`：`CommandSpec.repository_policy` 字段（`:49`）+ `with_repository_policy`（`:148`）；`run_command` 改调 `engine.require_with_repository(.., spec.repository_policy.as_ref())`（`:436`）；`VerificationPlan::with_repository_policy`（`:286`）只填未绑定的槽位（照 `with_policy_root` 的写法）；`RepositoryPolicy` 随 `Authorization` 一起再导出。
4. `crates/codeforge-core/src/lib.rs`：引擎字段 `repository_policy`（`:161`），`open()` 在 `CodeForgeConfig::load` 同一时点载入（`:178`），`with_repository_policy`（`:215`）与 `repository_policy()`（`:221`）供嵌入方覆盖/复用；注入点四处——plan 绑定 `:644`、ruff `:790`、clippy `:824`、`benchmark_command` `:1040`。`optimize` 的 `verify_root(sandbox.root())` 与 `benchmark_command(sandbox.root())` 因此自动继承源工作区的天花板（背景 4 无需 fleet 侧改动即闭合）。
5. `crates/codeforge-fleet/src/{tools.rs,runner.rs}`：`ToolRunner.repository_policy`（`tools.rs:234`）、`with_repository_policy`（`:257`）、`execute` 里在 policy_root 之后附加（`:267-268`）；`run_formatter_pipeline` 载入源仓库政策并注入 runner 与沙箱验证引擎（`runner.rs:610-613`、传参 `:695`、`verify_sandbox_result` 定义 `:1098-1102`），`transform_refactor` 同（`:891`）。

## 实施中发现

1. **改前的"另一半"必须一起改，否则本修法是破坏性的**：若只把政策接进沙箱而保留 `same_program`，验证表 10 那条诚实仓库（`allowed_programs = ["rustfmt","cargo"]`）会从"天花板不生效所以成功"变成"每一条都匹配不上所以失败"。背景 5 的 A/B 与验证表 6/10 就是这对约束的两端。
2. **`narrows` 与 `admits` 从此刻意使用不同谓词**（工具名 vs 可执行文件身份）。`policy.rs` 的模块文档与 `narrows` 文档都写明了方向证明与"宿主先跑"的前提；ADR-0016 决策 6 的措辞（"仓库侧用同一个判定"）在本 ADR 之后不再准确，已在该文件加**更正条目**而不是改写它的历史结论。
3. **fleet 的政策拒绝在报告里丢了身份**：`ToolRunner::execute` 的拒绝以 `FleetError::Verification` 冒泡，落到 `error_summary`（`crates/codeforge-fleet/src/runner.rs:1503-1507`），于是报告行写成 `repository: "unknown"`、`path: "."`，唯一溯源是消息里点名的政策路径。属报告保真度缺口，本轮不修（改法是把适配器拒绝映射成带仓库名的 `RepoRunStatus` 行），登记在 EXECUTION_STATE 后续项。
4. **同一仓库第二次 `--apply` 被自家历史挡住**：`GitRepository::is_clean` 用 `git status --porcelain=v1 --untracked-files=all`（`crates/codeforge-git/src/lib.rs:90-96`），而 fleet 会把事务历史写进 `<repo>/.codeforge/history/`，默认 `require_clean_tree = true`（`crates/codeforge-fleet/src/config.rs:215`）——仓库若没 gitignore `.codeforge/`，第二次 apply 直接 `safety_refusal: clean working tree is required`。与本轮改动无关（改前改后同现象），为跑通 fixture 在 scratch 仓库的 `.git/info/exclude` 里排除了 `.codeforge/history/`，并把它记为独立缺陷。
5. **继承只覆盖"收紧的一半"，grant 仍按沙箱目录求值**：三次 fleet 运行都以 `TMP`/`TEMP` 指向被 grant 的工作区目录（`D:\temp\cf-pb07c\fleet3\tmp`）为前提，ADR-0015 的那条前置没被本轮消掉。要消掉它需要把"代谁执行"与"在哪里执行"拆成两个概念——见替代方案 2。
6. **`RepositoryPolicy` 需要 `PartialEq`/`Eq`** 才能进已 derive 相等性的 `CommandSpec`；顺带给 `RepoPolicyFile`、`RepoPermissions` 补了 derive，纯类型层面，无行为影响。
7. **空程序名仍 fail-closed**：`ToolPlan::command_spec` 在命令向量为空时构造 `program = ""`（`crates/codeforge-fleet/src/tools.rs:66-75`），designation 判定对空串返回 false，于是仓库一旦有列表就拒——方向正确，已作为用例断言的一部分（验证表 1）。

## 验证

本机 `stable-x86_64-pc-windows-gnu`，工作区 `HEAD` 见提交；每条都是实际执行过的命令与输出，未执行的写在"未验证"。

| # | 观察 | 结果 |
|---|---|---|
| 1 | 单测（`cargo test -p codeforge-protocol -p codeforge-verification -p codeforge-fleet`） | protocol lib **47** passed / 0 failed（+5：`bare_repository_entry_covers_the_resolved_program`、`inherited_repository_policy_narrows_a_sandbox_root`、`inherited_repository_policy_denies_a_level_at_an_unrelated_root`、`inherited_repository_policy_never_widens_the_host_grant`、`designation_entry_covers_a_resolved_program_on_windows`）；fleet lib **18** passed（+1：`runner_applies_the_inherited_repository_policy_to_adapter_plans`）；verification lib 13 passed / 3 ignored；`failure_modes` **7** passed（+1：`inherited_repository_policy_denies_before_the_spawn`） |
| 2 | 改前真实 `codeforge verify`，工作区无 `.codeforge/policy.toml`（`D:\temp\cf-pb07c\repoB`） | exit 0，syntax/build/tests **3 passed**，build 命令 `["D:\\apps\\tools\\cargo\\bin\\cargo.exe","check","--all-targets"]`（日志 `D:/temp/cf-pb07c/gates/adr17-A-nopolicy.json`） |
| 3 | 改前真实 `codeforge verify`，仓库写 `allowed_programs = ["cargo"]` | exit 0 但 build/tests `status: "unavailable"`、`reason: "denied"`，消息 `CF_POLICY_COMMAND_DENIED: program "D:\\apps\\tools\\cargo\\bin\\cargo.exe" is authorized by the host but excluded by the repository allow-list`（`adr17-B-barelist.json`）——背景 5 的原始证据 |
| 4 | 改前真实 `codeforge verify`，仓库写整条解析后路径 | 3 passed（`adr17-C-abslist.json`）——绕行可行，代价是把主机 PATH 布局写进仓库内容 |
| 5 | 改后真实 `codeforge verify`，与第 3 行同一 fixture 同一环境 | build/tests **passed**，命令仍是绝对解析路径（`adr17-D-bare-verify.json`）——裸名条目覆盖解析结果，判定不再惩罚诚实作者 |
| 6 | 改后真实 `codeforge verify`，仓库只写 `allowed_programs = ['rustfmt']` | build/tests 仍 `unavailable` / `denied`，消息点名 `\\?\D:\temp\cf-pb07c\scratch\.codeforge\policy.toml`（`adr17-E-rustfmt-only.json`）——天花板仍咬未列出的工具，不是改成全放 |
| 7 | 改前真实 `fleet format --apply`，仓库 `allowed_programs = ['sh']` | 成功跑完 `rustfmt` + `cargo` 并产出改动（ADR-0016 记录的 `reports10`，report `f23c3ec9…`）——恒不生效的直接证据 |
| 8 | 改后真实 `fleet format --apply`，同一 `['sh']` 仓库 | exit 4，`status: "transformation_failure"`，消息 `CF_POLICY_COMMAND_DENIED: program "D:\\apps\\tools\\cargo\\bin\\rustfmt.exe" is authorized by the host but excluded by the repository allow-list in \\?\D:\temp\cf-pb07c\fleet3\repoA\.codeforge\policy.toml`（`adr17-fleet-sh.json`）——沙箱里没有该文件，能被点名即证明继承自源仓库 |
| 9 | 改后真实 `fleet format --apply`，同一仓库只 `[permissions] execute = false` | exit 4，`CF_POLICY_DENIED: execute access is denied for this workspace by repository policy \\?\D:\temp\cf-pb07c\fleet3\repoA\.codeforge\policy.toml`（`adr17-fleet-denylevel.json`）——级别维度同样继承，不只是程序列表 |
| 10 | 改后真实 `fleet format --apply`，同一仓库诚实写 `allowed_programs = ["rustfmt","cargo"]` | `run: partial_success`、仓库行 `findings`、`pending_transformations: 1`、沙箱验证 syntax/build/tests **passed**、`changes applied transactionally`（`adr17-fleet-bare.json`）——继承没把 fleet 变成跑不动，且沙箱内的**验证**（`verify_sandbox_result` 的引擎）也受同一份政策放行 |
| 11 | 三门（本机 GNU，最终态） | `cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --exclude codeforge-desktop --all-targets -- -D warnings` exit 0（0 warnings）；`cargo test --workspace --exclude codeforge-desktop --offline` exit 0——**35 个测试阶段全绿，256 passed / 0 failed / 3 ignored**（改前基线 249 passed，+7 全部来自本单元新增用例），日志 `D:/temp/cf-pb07c/gates/adr17-test.log` |
| 12 | runner 复验（CI run `49517785088` @ `69c5587`，Windows 侧） | windows-latest 作业 `152448914703`：**24 个测试阶段 256 passed / 0 failed / 3 ignored**（与本机 GNU 的 256 一致；35 vs 24 是本分支既有口径差）。本单元 7 条新测逐条 `... ok`：`path::tests::designation_entry_covers_a_resolved_program_on_windows`、`policy::tests::bare_repository_entry_covers_the_resolved_program`、`policy::tests::inherited_repository_policy_narrows_a_sandbox_root`、`policy::tests::inherited_repository_policy_denies_a_level_at_an_unrelated_root`、`policy::tests::inherited_repository_policy_never_widens_the_host_grant`、`tools::tests::runner_applies_the_inherited_repository_policy_to_adapter_plans`、`inherited_repository_policy_denies_before_the_spawn`；同 run 的 Rust 1.90 MSRV 作业 `152448914474` success |
| 13 | runner 复验（同一 run 的 unix 侧 + 同提交其余工作流） | ubuntu-latest 作业 `152448914042`：**24 阶段 253 passed / 0 failed / 3 ignored**，本机不编译的 `path::tests::designation_entry_matches_trailing_unix_components` 在此 `... ok`，其余 6 条同样 `... ok`（两侧计数差 3 与 ADR-0016 那批口径一致）；同提交 Security `49517785045`、CodeQL `49517777752`、GLib source backport `49517784960` 全 success，`Native auto-merge` `49517785062` 对非 merge ref 正常 skipped。日志：`D:/temp/cf-pb07c/gates/adr17-{windows,ubuntu}.log` |

## 未验证

- ~~**真实 runner 两侧**~~ **已闭合（2026-12-15，CI run `49517785088` @ `69c5587`）**：两条 cfg 门各自在对应 runner 上执行过——windows-latest `152448914703` 256 passed / 0 failed / 3 ignored（含 `designation_entry_covers_a_resolved_program_on_windows`），ubuntu-latest `152448914042` 253 passed / 0 failed / 3 ignored 且本机不编译的 `designation_entry_matches_trailing_unix_components` `... ok`；其余五条（4 条政策继承 + fleet + verification 集成）两侧均 `... ok`（逐条见验证表 12–13 行）。**runner 上仍然只有单测**：真机 `fleet format --apply` / `codeforge verify` 的成功与拒绝样本只在 Windows 本机 GNU 环境跑过，unix 侧的 spawn 级证据仍未取到。
- **MCP `optimize` 的候选树继承**（背景 4）：代码路径已由引擎注入闭合，但本轮未跑真机端到端（需要能产出安全 fix 的 fixture）。
- **仓库自定义命令在继承后的收窄**：`.codeforge.toml` 的 `[commands.*]` 会被复制进沙箱（背景 3），本轮未构造"仓库既定义自定义命令、又用 `allowed_programs` 排除它"的样本。
- ADR-0016 遗留的 MCP `tools/call` 与 `format`/`verify`/`fix` 配置层拼写一致性、植入 `PATH` 二进制的演示，仍未做。
- 桌面端未触及本轮改动，未跑 `pnpm build`。
