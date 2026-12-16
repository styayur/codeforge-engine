# ADR-0019：git 写路径按 `Write`/`Publish` 分级，经 `GitRepository` 接入政策引擎

- 状态：**已批准并实施**（本机 GNU 单元测试 + `spawn_hardening` 既有断言全保留 + fleet `pr` 流程接 grant 后本机复验；远端 `push`/PR 真实发布仍属外部状态变更，未在本机执行，见"未验证"）
- 日期：2026-12-16
- 审计基线：分支 `genesis/g1-implementation` @ `6433ca1`；实施提交见后续 commit
- 关联：[ADR-0014](ADR-0014-spawn-policy-root.md) 决策 4/5（`gh pr` 提到 `Publish` 已由 [ADR-0022](ADR-0022-publish-level-grading.md) 实施；裸 spawn 收编列为独立重构）、[ADR-0022](ADR-0022-publish-level-grading.md)（其决策 6 与本"未验证"第 2 条把 git 写路径分级明确归入本 ADR）、[ADR-0004](ADR-0004-security-model.md)（默认拒绝）、[ADR-0006](ADR-0006-trusted-authorization-sources.md)（可信授权来源）、[ADR-0018](ADR-0018-git-spawn-hardening.md)（git spawn 加固）、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

本 ADR 此前**被 8 份文档引用为"另立/交由"但文件从未存在**（[ADR-0021](ADR-0021-server-side-success-flow-acceptance.md) 决策 10、[ADR-0022](ADR-0022-publish-level-grading.md) 决策 6/未变项、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md)、[EXECUTION_STATE.md](../EXECUTION_STATE.md)、[MIGRATION_NOTES.md](../MIGRATION_NOTES.md)、[SECURITY_MODEL.md](../SECURITY_MODEL.md) 等）。这是一处文档完整性缺陷：引用指向一个不存在的决策，使"git 写路径未分级"看起来像已有人负责，实际无人落地。

1. **缺口精确形状**。`codeforge-git` 的写路径方法 `create_branch`（`switch -c`）、`stage_paths`（`add --`）、`commit`（`commit -m`）、`push_branch`（`push -u origin`）全部经 `GitRepository::run` 直接 `Command::new("git")` 派生（`crates/codeforge-git/src/lib.rs:481-498`），**从不咨询政策引擎**。`GitRepository` 结构体只有 `root`/`timeout`/`programs` 三字段（`:313-317`），没有任何授权或级别上下文。
2. **与相邻 `gh pr` 的不对称**。同一 `publish()` 流程里，`gh pr create`/`gh pr list` 已经过 `CommandSpec::with_policy_root + with_policy_level(Publish)` 走 `VerificationPipeline::run_command`，受政策引擎与 grant 管辖（`crates/codeforge-fleet/src/pr.rs:164-178`）；而紧邻的 `repository.create_branch/stage_paths/commit/push_branch`（`pr.rs:72/:110-123`）却完全绕过政策层。**网络发布动作被分级，本地 git 写动作没有**——这正是 [ADR-0022](ADR-0022-publish-level-grading.md) 决策 4 与 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 5 显式留给本 ADR 的余项。
3. **级别语义可资利用**。政策引擎里 `Write` 与 `Publish` 都是 grant-required 级（`policy.rs:89` `requires_grant`），默认拒绝；`Analyze`/`Read`/`Prepare` 默认开放。因此"缺授权即拒"只会关掉写动作的口子，不会把只读富化（`branch`/`head_commit`/`is_clean`/`changed_files`/`diff`，均为 `read_only=true`）变成需要 grant。
4. **现有测试的迁移面**。`crates/codeforge-git/tests/spawn_hardening.rs` 的 `a_pre_commit_hook_cannot_run_through_the_commit_path` 直接对 `discover` 出的 handle 调 `stage_paths`/`commit` 并断言真实提交成功（`:229-250`）。若采用"缺授权即拒"，该测试必须显式携带授权——**断言不删，只改构造方式**，与 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 3 的迁移口径一致。

## 决策

1. **`GitRepository` 增加授权字段与 builder**。新增私有字段 `authorization: Option<Authorization>` 与 `policy_root: Option<PathBuf>`，配 `with_authorization`/`with_policy_root` 两个 builder（与 `CommandSpec` 同形）。`discover` 默认**不绑**（`None`），与 `ToolRunner::default()` 的"未绑即拒"语义对齐。
2. **写路径方法在派生前咨询政策引擎**。`create_branch`→`Write`、`stage_paths`→`Write`、`commit`→`Write`、`push_branch`→`Publish`。判定顺序与 `run_command` 对称：
   - `authorization` 为 `None` 或 `policy_root` 为 `None` ⇒ 拒绝，新增 `GitError::PolicyDenied { code, message }`（`code` 取 `CF_POLICY_ROOT_MISSING`/`CF_POLICY_DENIED`/`CF_POLICY_PUBLISH_DENIED`/`CF_POLICY_COMMAND_DENIED`，与 verification 及政策引擎同源——publish 级拒绝有专用码 `CF_POLICY_PUBLISH_DENIED`），不 spawn。
   - 绑了则 `PolicyEngine::with_authorization(auth).require(&root, level, None)`，`Err` 透传为 `GitError::PolicyDenied`。
   - `push_branch` 用 `Publish` 而非 `Execute`：发布到远端是网络发布动作，与 `gh pr create` 同级（兑现 [ADR-0022](ADR-0022-publish-level-grading.md) 决策 4 的同一原则）。
3. **只读方法不分级**。`branch`/`head_commit`/`is_clean`/`changed_files`/`diff` 保持 `read_only=true` 且不咨询引擎，`Analyze` 默认开放，任何 grant 口径下都能继续工作（与 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 3 探测类站点同口径）。
4. **fleet `pr` 流程把 grant 传进 handle**。`pr.rs` 的 `create_branch`/`publish` 在 `GitRepository::discover` 之后调用 `.with_policy_root(repository_root).with_authorization(...)`，授权来源与同一流程里 `gh` 命令用的 grant 同源（host session / trusted file），使"分析不可信仓库但已获授权发布"的成功路径与"未授权即拒"的拒绝路径都可被同一套测试覆盖。
5. **本 ADR 不覆盖**：
   - `git` 二进制的 `PATH` 解析、`env_clear` + 环境允许列表、Job Object/进程组终止——沿用 [ADR-0018](ADR-0018-git-spawn-hardening.md) 与 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 5 的既有实现，不动。
   - 把 git 的 4 处裸 `Command::new` 收编进 `VerificationPipeline::run_command`——那是 [ADR-0014](ADR-0014-spawn-policy-root.md) 决策 5 列为"独立重构"的事项，需要各自的验收；本 ADR 只在 git crate 内部就地接政策引擎，不改变派生方式。
   - `policy_root` 的类型化（`WorkspacePath` 替代 `PathBuf`）——归 [ADR-0013](ADR-0013-workspace-path-type.md) 决策 6 的数据迁移独立批次，本 ADR 沿用 `PathBuf` + 运行时 `path_within` 判定。

## 备选方案与否决理由

1. **缺授权即静默放行（fail-open）**：否决。那等于"默认拒绝只在记得绑时成立"，正是 [ADR-0014](ADR-0014-spawn-policy-root.md) 背景第 1 点批评的形态；写路径若 fail-open，未授权宿主仍可 `commit`/`push`。
2. **缺授权即拒但把只读也分级**：否决。只读富化是 `Analyze` 级默认开放动作，把它们变成需要 grant 会让"分析不可信仓库"的基本能力不可用，扩大收紧到没论证过的地方。
3. **`push_branch` 用 `Execute` 而非 `Publish`**：否决。发布到远端是网络发布动作，与 `gh pr create` 同级；用 `Execute` 会让"能本地执行"被误读为"能发布"，重演 [ADR-0022](ADR-0022-publish-level-grading.md) 决策 4 修正过的混淆。
4. **顺手把 git 裸 spawn 收编进 `run_command`**：否决。那是独立重构（[ADR-0014](ADR-0014-spawn-policy-root.md) 决策 5），混进本 ADR 会把"分级"与"改派生方式"两件事的验收混在一起；本 ADR 只补分级，派生方式不动。
5. **把 `--open-pr` 整个模式禁用直到本 ADR 落地**：否决。那是用停止功能代替分级；分级本身独立成立，且禁用会破坏已获授权宿主的成功路径。

## 实施

- `crates/codeforge-git/src/lib.rs`：`GitRepository` 增 `authorization`/`policy_root` 字段与 builder；新增 `GitError::PolicyDenied { code, message }`；`create_branch`/`stage_paths`/`commit`/`push_branch` 在 `require_enumerated_programs` 之后、`run` 之前调 `enforce_policy(level)`；只读方法不动。
- `crates/codeforge-fleet/src/pr.rs`：`create_branch`/`publish` 的 `GitRepository::discover` 后接 `.with_policy_root(repository_root).with_authorization(grant)`，grant 与同流程 `gh` 命令同源。
- 测试：`spawn_hardening.rs` 的写路径测试改为显式携带 `Authorization::for_workspace(HostSession, root, [Write], [])` + `with_policy_root`，**断言零删改**；新增"未授权 `commit`/`push` 被拒为 `PolicyDenied`"与"已授权 `commit` 成功且 hook 不运行"两条。

## 未验证

1. **远端真实发布**：`push_branch` 到真实远端、`gh pr create` 到真实仓库属外部状态变更，需显式授权，未在本机执行。本机只验到"已授权时方法通过政策层并派生 git 进程""未授权时被拒为 `PolicyDenied`"。
2. **fleet `pr` 全流程真实运行**：`--open-pr` 分支需要 `gh` 与真实远端，本机无；`pr.rs` 的 grant 接线在本机以"构造 handle + 断言拒绝/放行"覆盖，端到端发布留待有授权的环境。
3. **平台特定**：`spawn_hardening` 的 filter/hook 夹具在 Windows 与 Linux 两侧 runner 的行为差异沿用 [ADR-0018](ADR-0018-git-spawn-hardening.md) 的既有结论，本 ADR 不引入新的平台断言。