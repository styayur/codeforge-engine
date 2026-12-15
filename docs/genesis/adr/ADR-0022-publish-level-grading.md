# ADR-0022：网络发布动作的授权分级（PB-07k，实施 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 4）

> 状态：已实施（本文件与代码同一提交）。**行为收紧一处**：进 [MIGRATION_NOTES](../MIGRATION_NOTES.md) §2 与 rc.5 发行说明必需条目。**无线协议变化**（fleet 走 CLI/库面，不经 MCP 工具），故不进 §2 的"客户端可见"清单之外的任何协议条目。
> 触发来源：ADR-0014 决策 4 明确记为"**本批未做，仅记边界**"，而 `crates/codeforge-fleet/src/pr.rs` 的调用点留着注释"Still `Execute`: the `Publish` split for network publication is ADR-0014 decision 4, deliberately left to the next batch"。本批实施它。

## 背景

1. **`Publish` 级本身早已完整可用，缺的只是使用它的 spawn**：`PermissionLevel::needs_grant()` 含 `Publish`（`crates/codeforge-protocol/src/policy.rs:89`）、宿主环境 `CODEFORGE_ALLOW_PUBLISH` 会打开它（`:986`）、拒绝码是 `CF_POLICY_PUBLISH_DENIED`（`:861`）、补救指引点名"grant publish separately (CODEFORGE_ALLOW_PUBLISH=1)"（`:876-877`）。ADR-0014 背景已记"`PermissionLevel::Publish` 已存在但无任何 spawn 使用它"。
2. **两处 `gh` spawn 都已绑根、但级别都是默认 `Execute`**：`publish()` 的 `gh pr create --title … --body … --head …`（`pr.rs:130-142`）与 `lookup_pr()` 的 `gh pr list --state all --head … --json url --limit 2`（`pr.rs:155-167`）。两者都走 `VerificationPipeline.run_command`、都以仓库根为 `policy_root`（PB-07c 已落），所以缺的**只是级别**。
3. **于是"只有执行授权的主机就能发布"**：`fleet --open-pr` 的次序是 `create_branch`（含重复 PR 守卫）→ `source_manager.apply`（事务写盘）→ `stage_paths` → `commit` → **`push_branch`** → `gh pr create`（`runner.rs:744-780` 与 `:936-975` 两处同构）。最后一步是对外可见、不可撤销的发布动作，却与前几步同级：操作员授出"能执行"就等于授出"能发布"。
4. **顺序决定了收紧必须落在哪一处**：`push_branch` 在 `gh pr create` **之前**（`pr.rs:123` vs `:130`）。若只把 `create` 提到 `Publish` 而不动 `list`，Execute-only 主机仍会走完 stage/commit/**push**，然后在创建 PR 时才被拒——分支已经上远端了，拒绝来得太晚。反过来，`lookup_pr` 在两个位置都被调用：`publish()` 的开头（`:86-99`，**在任何变更之前**）与 `create_branch` 的守卫（`:64-70`，在 `source_manager.apply` **之前**）。把 `list` 也提到 `Publish`，拒绝就自然落在事务写盘与 push 之前，**不需要新增预检**。
5. **`push_branch` 只有一个调用点**：`pr.rs:123`（`codeforge-git/src/lib.rs:406` 是定义）。因此"fleet 发布路径上的 push 被 `gh pr list` 的 `Publish` 判定传递性挡住"是一个可核对的事实，不是推测。
6. **git 写路径本身仍不在政策引擎里**：`add`/`commit`/`push` 的 `Execute`/`Publish` 分级是 ADR-0019 的余项，而该 ADR **文件从未存在**（被 5 份文档引用为"另立/交由"，见 [ADR-0021](ADR-0021-server-side-success-flow-acceptance.md) 决策 10）。本单元**不**顺手扩大或闭合那个缺口，只记录传递性挡住的那一段。
7. **`PrMode::BranchOnly` 已声明但无任何构造点**（`grep 'PrMode::'` 只命中 `Disabled` 与 `Open`；`publish()` 对它的处理是走到底部返回 `BranchCreated`）。所以把 `list` 也提到 `Publish` 不会把"只建分支、不发布"的流程耦合到发布授权上——该模式当前不可达。这一点必须写明，否则决策看起来像"给所有分支操作加发布授权"。
8. **拒绝会经既有转换透出，不需要新错误类型**：`lookup_pr`/`publish` 的返回类型是 `Result<_, FleetError>`，而 `FleetError::Verification(#[from] codeforge_verification::VerificationError)`（`crates/codeforge-fleet/src/lib.rs:64-65`）已存在，`VerificationError::Denied { code, message }` 会原样带出 `CF_POLICY_PUBLISH_DENIED` 与含补救指引的消息。

## 决策

1. **两处 `gh` spawn 都提到 `PermissionLevel::Publish`**，根与 `cwd` 逐字沿用 ADR-0014 决策 1–3 的既有绑定（仓库根），不新增授权来源、不新增错误类型、不改变调用顺序。
2. **把两个 spec 的构造抽成私有函数** `create_pr_command` / `lookup_pr_command`，**只为了能被单测钉住**；`publish()`/`lookup_pr()`/`create_branch()` 的其余逻辑与顺序一字不改。
3. **不给 `CommandSpec` 新增 `policy_level()` getter** 来"证明级别"：级别的可观察后果是**拒绝码与进程是否真的起来**，用真实 spawn 证明比读回一个字段强。读回字段再和它自己比，什么都证明不了（同一教训见 [ADR-0021](ADR-0021-server-side-success-flow-acceptance.md) 背景 6）。
4. **不在 `publish()` 里另加一次显式 `PolicyEngine::require(Publish)` 预检**：背景 4 的顺序已经让拒绝发生在 stage/commit/push 之前，再加一次就是第二套判定，会与 `run_command` 的判定漂移，而 ADR-0014 的收口目的正是"唯一入口"。
5. **测试用真实 spawn + 替换程序**：`create_pr_command`/`lookup_pr_command` 收的是 `gh: &Path`，故测试可把桩程序路径传进去，用 `with_authorization` 给出"只有 `Execute`"与"`Execute` + `Publish`"两种授权，断言前者得 `CF_POLICY_PUBLISH_DENIED`、后者被放行（进程真的起来）。这样钉住的是**pr.rs 自己构造的那个 spec**，而不是另写一份等价 spec。
6. **不要求真实 `gh`、真实远端或网络授权**：`--open-pr` 的远端运行继续记为未做（外部状态变更，须单独授权）。本单元的证据止于"级别判定在真实 spawn 上生效"。

## 后果

- **收紧（对外可见）**：`fleet --open-pr` 现在需要 `CODEFORGE_ALLOW_PUBLISH=1`（或可信政策文件里的 publish 级授权）。只有 `Execute` 的主机在 `create_branch` 的重复 PR 守卫处即被拒，**早于事务写盘、早于 commit、早于 push**；拒绝经 `FleetError::Verification` 透出，码 `CF_POLICY_PUBLISH_DENIED`，消息含 `CODEFORGE_ALLOW_PUBLISH=1` 的补救指引。
- **未变**：`gh` 缺失时仍 `PrOutcome::Unavailable`（不发布、也不拒绝）；`PrMode::Disabled` 仍提前返回；`PrMode::BranchOnly` 仍不可达；git 写路径仍未分级（归 ADR-0019）；MCP 工具面零变化。
- **代价**：既有"授 `Execute` 即可开 PR"的运维习惯会吃闭门羹。这是有意的，且拒绝消息已自带补救指引；须写进迁移说明 §2 与 rc.5 发行说明，否则读者会把它当缺陷。
- **残留的真实缺口（不因本单元而闭合）**：绕过 `PrManager` 直接调 `codeforge_git::push_branch` 的消费者不受影响——git 写路径没有政策判定。本单元只关闭 fleet 发布路径。

## 替代方案

1. **只提 `create`、不提 `list`**：否决。背景 4——push 会先发生，拒绝来得太晚，副作用不可撤销。
2. **给 git 写路径接进政策引擎**：否决。那是 ADR-0019 的范围，而该 ADR 尚不存在；在缺失的决策上顺手扩权会把"分析不可信仓库"的安全性说法扩大到我们没论证过的地方。
3. **`create` 用 `Publish`、`list` 降到 `Analyze`**：否决。`Analyze` 默认开放（`needs_grant()` 不含它），等于取消授权要求，方向与"网络发布动作与本地执行动作的授权级别必须可分"相反。
4. **在 `PrManager` 里自建一套授权检查**：否决。第二套判定会与 `run_command` 漂移（背景 4 的预检方案同理），且会让"唯一入口"重新变成两个入口。
5. **把 `--open-pr` 整个模式禁用直到 ADR-0019 落地**：否决。那是用停止功能代替分级，且 `gh` 路径的收紧本身独立成立。

## 实施

1. `crates/codeforge-fleet/src/pr.rs`：
   - 新增私有 `create_pr_command(gh, title, body, branch, repository_root) -> CommandSpec` 与 `lookup_pr_command(gh, repository_root, branch) -> CommandSpec`，两者都 `.with_policy_root(repository_root).with_policy_level(PermissionLevel::Publish)`，参数与超时逐字沿用原内联写法（create 60 s、list 30 s）。
   - `publish()` 与 `lookup_pr()` 改为调用这两个函数；删除"Still `Execute` … left to the next batch"的注释（它已不成立）。
   - 调用顺序、`PrMode` 分支、`PrOutcome` 变体、错误类型均未改。
2. 同文件 `#[cfg(test)] mod tests` 新增真实 spawn 测试（平台分支见验证）：Execute-only 授权 ⇒ `VerificationError::Denied` 且码为 `CF_POLICY_PUBLISH_DENIED`；`Execute` + `Publish` 授权 ⇒ `run_command` 返回 `Ok`（进程真的起来）。unix 侧另断言桩程序的标记文件在拒绝时不存在、在放行时存在。
3. 文档回填（**位置按实际核对后更正**："`gh pr` 未按 `Publish` 分级"这句话并不在 [MIGRATION_NOTES](../MIGRATION_NOTES.md) §6，而在 [SECURITY_MODEL](../SECURITY_MODEL.md) §4.1 的现状行与 [ACCEPTANCE_MATRIX](../ACCEPTANCE_MATRIX.md) PB-07 行的 `pending` 清单里，故两处都要改，§6 只新增本单元条目）：[MIGRATION_NOTES](../MIGRATION_NOTES.md) §2 新增一行（行为收紧）、§5 的 rc.5 必需条目增补、§6 新增 PB-07k 条目；[SECURITY_MODEL](../SECURITY_MODEL.md) §4.1 该行去掉"`gh pr` 未按 `Publish` 分级（CE-08 未落）"并写明**只闭合了 PR 半边**；[EXECUTION_STATE](../EXECUTION_STATE.md) §1/§2 新增 PB-07k；[ACCEPTANCE_MATRIX](../ACCEPTANCE_MATRIX.md) PB-07 行的 `pending` 清单去掉该项。

## 验证

本机工具链为 `stable-x86_64-pc-windows-gnu`（无 MSVC），三门于**恢复被证伪的级别之后**重跑，日志在 `D:/temp/cf-pb07k/`：

| 门 | 命令 | 结果 |
|---|---|---|
| fmt | `cargo +stable-x86_64-pc-windows-gnu fmt --all -- --check` | exit 0（`gates-fmt.log` 为空） |
| clippy | `cargo +stable-x86_64-pc-windows-gnu clippy --workspace --all-targets --exclude codeforge-desktop --offline -- -D warnings` | exit 0，**0 warning**（`gates-clippy.log`） |
| test | `cargo +stable-x86_64-pc-windows-gnu test --workspace --exclude codeforge-desktop --offline` | exit 0，**37 阶段 270 passed / 0 failed / 3 ignored**（基线 269，+1 即本单元 Windows 侧新测；`codeforge-fleet` lib 18 → 19，`gates-test.log`） |
| 桌面类型层 | `cargo +stable-x86_64-pc-windows-gnu check -p codeforge-desktop --offline` | Finished（唯一警告是 `codeforge-desktop` manifest 既有的 `unused_dependencies`：`tracing-subscriber`，与本单元无关、未触碰） |

新测在本机实跑为 `pr::tests::publication_is_refused_before_any_mutation_under_an_execution_grant ... ok`（Windows 变体）。

**非空洞性由一次刻意的证伪运行证明**：把 `create_pr_command` 的级别改回 `Execute` 后重跑，Windows 变体**失败**，断言消息带出真实进程输出（`ProcessResult { exit_code: Some(0), stdout: "Microsoft Windows [版本 10.0.26300.10251]…" }`）——即"Execute 授权下 `gh pr create` 被放行"确实会发生，测试钉住的是级别本身而非某个恒真条件。恢复 `Publish` 后三门复跑全绿。**期间还纠正了一次自己的证伪操作**：第一次改的是 `lookup_pr_command`，而 Windows 变体走的是 `create_pr_command`，那次"改级别"根本没进入被断言的路径，已回滚重做。

**两侧口径与如实标注**：

1. `#[cfg(unix)]` 变体（标记文件证据）**本机从未编译、从未运行**——本机无 unix 目标。它只能由 ubuntu-latest runner 证明；在拿到该结果之前不得声称"标记文件证据已成立"，也不得用 Windows 结果推 unix。
2. Windows 变体**不**声称标记文件（`CreateProcess` 不能直接执行 `.cmd`/`.bat` 桩），只声称拒绝码与"放行时进程真的起来"，这是决策 5 在平台能力上的下限，不是省略。
3. **`fleet --open-pr` 的真实远端运行仍未做**：需要真实 `gh` 认证、真实远端与一次对外可见的发布动作，属外部状态变更须单独授权。本单元的证据止于"级别判定在真实 spawn 上生效"。
4. **推送后 runner 结果未取**：本提交的 CI / Security / GLib 结果须在推送后回填，回填前不得记为通过。

## 未验证 / 余项

1. **真实远端样本仍未取得**：需要真实 `gh` 认证、真实远端与一次对外可见的发布动作，属外部状态变更，须单独授权；本单元只有"级别判定在真实 spawn 上生效"的证据。
2. **git 写路径仍未分级**（归 ADR-0019，该文件缺失）。绕过 `PrManager` 的 `push_branch` 调用不受本单元影响。
3. **`PrMode::BranchOnly` 仍无构造点**：本单元没有为它建立任何授权语义，因为它当前不可达；若将来启用，须先决定"只建分支"要不要发布授权。
4. **Windows 侧的桩程序限制**：`CreateProcess` 不能直接执行 `.cmd`/`.bat`，故 Windows 侧只能断言拒绝码与"放行时进程真的起来"，不能像 unix 那样断言标记文件。该不对称须在验证里如实写明，不得用 unix 结果推 Windows。