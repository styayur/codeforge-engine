# ADR-0026：`policy_root` 类型化的评估与处置（保留运行期 fail-closed，不做编译期必绑迁移）

> 状态：已评估，决策为**保留现状**——三个持有者继续用 `policy_root: Option<PathBuf>` + 运行期 `CF_POLICY_ROOT_MISSING` fail-closed 拒绝；**不做**「必绑 / 类型化」迁移。**零代码变更、零 wire 变化、零公开 API 变化**。本 ADR 记录评估依据与再议条件；[EXECUTION_STATE](../EXECUTION_STATE.md) §7 下一动作 ③「余 `policy_root` 类型化」据此由「待做」改判为「已评估、决策保留现状」。
> 触发来源：[EXECUTION_STATE](../EXECUTION_STATE.md) §7 ③ 与 PB-07c 余项「`policy_root` 未类型化 ⇒ 漏绑只是运行期固定拒绝而非编译期错误」；本项被授权为「PB-07 public-interface migration and compatibility handling」的一部分，故须先评估其价值与代价、再决定是否实施，而非默认实施。

## 背景

1. **三个持有者各自的 `policy_root: Option<PathBuf>`，语义并不对称**：
   - `codeforge-verification` `CommandSpec`（`crates/codeforge-verification/src/lib.rs:47`）：`run_command`（`:394-403`）对**每一条**命令都要求根，缺根即 `CF_POLICY_ROOT_MISSING` 拒绝；`:99` 文档明写「**Required**」。verification 没有「只读未绑」模式——任何 spawn 都需要根。构造器 `CommandSpec::new`（`:55-75`）刻意把 `policy_root` 留为 `None`，根经 `with_policy_root`（`:106-109`）后绑。
   - `codeforge-fleet` `ToolRunner`（`crates/codeforge-fleet/src/tools.rs:233`）：`execute`（`:262-266`）把根传给 command_spec；`ToolRunner::default()` 是**刻意的拒绝构造**（`:240-242` 文档：default 的 runner 把每条 adapter 命令记为 denied 而非 unchecked 运行）。每次真实 execute 都需要根。
   - `codeforge-git` `GitRepository`（`crates/codeforge-git/src/lib.rs:321`）：Option 是**承重的**——只读方法（`branch`/`head_commit`/`is_clean`/`changed_files`/`diff`）在未绑根时正常工作，只有写方法经 `enforce_policy`（`:515-539`）才要求根 + 授权；`discover`（`:342-348`）刻意留 `policy_root: None`，对应「discover 后只读、绑定后可写」的两相模型（[ADR-0019](ADR-0019-git-write-path-policy-grading.md)）。
2. **运行期 fail-closed 已被两条测试钉住，且测试刻意构造未绑 spec**：`missing_policy_root_is_refused_not_unchecked`（verification `lib.rs:844-865`，程序名故意选一个不可能启动的，使「泄漏的 `None` 根分支」表现为拒绝码而非 spawn 错误）与 `unbound_policy_root_binds_root_missing_reason`（`crates/codeforge-verification/tests/failure_modes.rs:99`）。这是**纵深防御**：即便未绑 spec 以某种方式到达 `run_command`，也会被拒为独立码而非 unchecked 执行。
3. **运行期已做完整校验，绑定一个无效根不会导致 unchecked 执行**：`run_command`（`:404-432`）对根与 `cwd` 各自 `canonicalize` 后判 `path_within`，越界/不可解析即 `CF_POLICY_ROOT_MISSING`/`CF_PATH_ESCAPE`。故「根是否有效」在运行期已闭合。
4. **迁移面（实测枚举，2026-12-16）**：`CommandSpec::new` 生产调用点约 **27** 处（`core/src/lib.rs` 的验证计划构造 `:792/:814/:885/:891/:899/:911/:923/:934/:947/:953/:960/:963/:973/:987/:999/:1004/:1011/:1018/:1057/:1062/:1076`、`core/src/config.rs:69`、`core/src/external.rs:201`、`benchmark/src/lib.rs:195/:289`、`fleet/src/tools.rs:73/:289`、`fleet/src/pr.rs:163/:176`、`fleet/src/doctor.rs:102`），另测试点约 **20** 处；公开构造器三处 `with_policy_root(impl Into<PathBuf>)`（verification `:106`、fleet `tools.rs:243`、git `:364`）加 `VerificationPlan::with_policy_root`（`:259-264`）。把根变为构造必填即破坏 `CommandSpec::new` 这一 `pub fn` 签名，触及全部上述点。

## 评估

把「漏绑」从运行期拒绝变为**编译期错误**，唯一可行的形态是让根成为构造的必填参数（`policy_root` 非 `Option`）。逐形态评估其价值与代价：

1. **verification `CommandSpec` 必绑（`new(program, args, cwd, root)`）**：能让漏绑变编译期错误，但
   - **删除已测试的纵深防御**：背景 2 的两条测试**无法再写**——构造不出未绑 spec，就无法再断言「未绑即拒」。等于用一个编译期检查换掉一条运行期 + 测试双重闭合的安全属性。fail-closed 拒绝本身是有价值的安全行为，不应为了「编译期更早」而删除其可测试性。
   - **破坏公开 API**：`CommandSpec::new` 签名变更触及 ~27 生产点 + ~20 测试点，属破坏性迁移。
   - **收益边际**：运行期已 fail-closed 且已测试；编译期保证只「更早」发现一个**已经被运行期安全拒绝**的漏绑，不增加安全性，只增加开发期便利。
2. **fleet `ToolRunner` 必绑**：同 verification，但 `default()` 的「拒绝构造」是文档化的合法语义（`:240-242`），必绑会移除它；收益同样边际。
3. **git `GitRepository` 必绑**：**不可行且不应**——Option 是只读/写两相模型的承重结构（背景 1），强行必绑会破坏「discover 后只读、绑定后可写」。若要编译期区分只读/写，需引入两个类型（如 `ReadOnlyGit`/`WriteGit`），这是更大的重构，而运行期 `enforce_policy` 已对写路径 fail-closed，收益不抵代价。
4. **引入 `PolicyRoot` newtype（保留 `Option<PolicyRoot>`，不必绑）**：构造时 `canonicalize` + 校验是目录。价值仅是**把根校验从运行期提前到绑定期**；但背景 3 显示运行期已完整校验，提前校验只让无效根**更早**被拒（仍是拒绝，不是新保证），且 `canonicalize` 要求路径存在，对「尚未创建的根」会误拒（部分测试用 tempdir 在绑定前创建根，绑定语义会被存在性要求绑死）。属边际收益 + 新增类型仪式 + 三处构造器签名变更。

## 决策

**保留现状**：三个持有者继续用 `policy_root: Option<PathBuf>` + 运行期 `CF_POLICY_ROOT_MISSING` fail-closed 拒绝；**不做**必绑/类型化迁移。理由：

- 安全不变量（未绑即拒、根与 `cwd` 双侧 canonical 校验、越界即拒）**今天已闭合且已测试**；类型化不增加安全性。
- 必绑形态会**删除已测试的纵深防御**（未绑拒绝路径的可测试性），用编译期检查换运行期 + 测试双重保证，净价值为负。
- 新类型形态只带来「提前校验」的边际收益，且与运行期校验重复，并引入存在性要求与三处构造器签名变更，属仪式。
- 迁移代价（破坏公开 API、触及 ~47 点、git 承重 Option 不可必绑）与收益不成比例。

这与项目 ADR 惯例一致——记录一个**经评估后决定不做**的设计处置，使未来读者能查到「为何 `policy_root` 没有类型化」，而非留一个看似遗漏的余项：如 [ADR-0022](ADR-0022-publish-level-grading.md)「为何拒绝给 `CommandSpec` 加 `policy_level()` getter」、[ADR-0024](ADR-0024-require-verification-contract.md)「`require_verification` 保留为约束门、非控制（不删除、不实现为控制）」。同 [EXECUTION_STATE](../EXECUTION_STATE.md) §7 ⑤ 对 `root_arg` 的如实口径「缺的是**类型**不是正确性」——本项同样承认正确性已在，故类型化是纯加固仪式而非缺口修复。

## 后果

- **不变**：三处 `policy_root: Option<PathBuf>`、三处 `with_policy_root(impl Into<PathBuf>)` 公开构造器、`run_command`/`enforce_policy` 的运行期 fail-closed 拒绝、两条未绑拒绝测试（`missing_policy_root_is_refused_not_unchecked`、`unbound_policy_root_binds_root_missing_reason`）、`CommandSpec::policy_root()` getter（`:174-176`）全部逐字不变。
- **能力**：§7 余项 ③ 由「待做」改判为「已评估、决策保留现状」，附本 ADR 为依据；不再作为未完成工程项挂着，也不得被读成「已类型化」。
- **残留（如实保留）**：漏绑**仍**是运行期拒绝而非编译期错误。若未来出现「新生产路径漏绑、且无测试覆盖、导致生产静默拒绝（fail-closed 但功能坏）」的真实事故，本决策应被重新评估——届时编译期必绑的价值才显现（见再议条件）。

## 替代方案

1. **verification/fleet 必绑、git 保留 Option 的两形态混合**：否决。git 的承重 Option 已迫使「只读/写」要么必绑要么分型；混合形态下 verification/fleet 必绑仍删除其未绑拒绝测试的可测试性，且三处构造器签名不一致增加认知负担，收益仍是边际。
2. **`PolicyRoot` newtype（不必绑）**：否决，见评估 4——提前校验边际、与运行期重复、存在性要求误拒未创建根、三处构造器签名变更。
3. **`BoundCommandSpec` 两类型（`run_command` 只收已绑类型）**：否决。这能在编译期阻止「运行未绑 spec」而不删除未绑构造（供检查/测试），但 `run_command` 的运行期 fail-closed 已阻止同一事；新增类型让运行期检查变为死代码，属比 newtype 更重的仪式，收益不抵。
4. **维持现状且不记录**：否决。§7 把 ③ 列为余项，若不记录处置，未来读者会反复重开同一评估；ADR 使决策可查、可逆。

## 再议条件

满足任一条件时重开本决策：

1. 发生一次真实的「漏绑导致生产路径静默失效」事故（运行期拒绝但无测试捕获、且该路径无单测覆盖）——届时编译期必绑的价值才从「边际」变为「必要」。
2. policy 绑定面稳定，且 `CommandSpec::new` 等构造器计划做不兼容大版本迁移（rc.5 → Stable 的破坏性窗口），届时必绑可搭车迁移而不额外破坏既有调用点。
3. 引入 git 只读/写两类型（或其他 `BoundXxx` 类型）的需求由其他决策触发，可顺带统一 `policy_root` 形态，避免单独立项。

## 未验证

- 本 ADR 是**设计评估**、零代码变更，故无测试可跑；其依据均来自对当前源码的直接阅读（`verification/src/lib.rs:47/:55-75/:99/:106-109/:174-176/:259-264/:394-432/:844-865`、`fleet/src/tools.rs:233/:240-266`、`git/src/lib.rs:321/:342-348/:364/:515-539`、`tests/failure_modes.rs:99`，以及 `CommandSpec::new` 生产调用点的 `grep` 枚举），非推断。
- 「漏绑导致生产静默失效」的事故发生率未统计（属再议条件 1 的触发证据，当前无样本）。
- 本决策不改变任何既有验证状态；§7 ③ 之外的余项（`root_arg` 类型化、`fleet.toml` 的 `workspace_root`、取消变体、`allow_review_required` 惰性属性）不受影响。**〔2026-12-16 更新：上述四项已分别由 [ADR-0027](ADR-0027-root-arg-and-fleet-workspace-root.md)（`root_arg`/`workspace_root`）、[ADR-0028](ADR-0028-cancellation-variants-for-remaining-commands.md)（取消变体）、[ADR-0029](ADR-0029-allow-review-required-disposition.md)（`allow_review_required`）处置，不再待决。〕**