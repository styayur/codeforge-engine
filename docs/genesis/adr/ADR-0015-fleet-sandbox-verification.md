# ADR-0015：fleet 格式化流水线必须验证"将被落盘的最终状态"

- 状态：**已批准并实施**（本机 GNU 单元测试 + 两次真实 `fleet format --apply` 成功运行 + CI run `49497279517` 两侧 runner 复验；`--open-pr` 分支仍未跑，见"未验证"）
- 日期：2026-12-15
- 审计基线：分支 `genesis/g1-implementation` @ `3463452`（PB-07c 实现 `ac65ab6` 之后）；实施提交 `98a20a9`
- 关联：[ADR-0014](ADR-0014-spawn-policy-root.md)（本 ADR 是其为关闭"改绑后端到端未观察"而跑真实 fleet 流水线时暴露的缺陷）、[ADR-0005](ADR-0005-evidence-model.md)（证据可信性）、[ADR-0013](ADR-0013-workspace-path-type.md) 决策 3（一致性判定复用 `WorkspacePath::bind`）、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

缺陷由 PB-07c 的验收要求逼出：策略根改绑之后必须**真实跑一次** fleet 流水线，否则"绑定正确"只是编译期结论。第一次真实运行（`fleet format --apply`）没有成功，`report.md` 显示 `BUILD: FAILED` / `TESTS: FAILED`，失败原因是 sandbox 里的 `src/lib.rs` 语法错误——**而 rustfmt 的产物本身是干净的**。

1. **sandbox 已经是"改动后"状态**。`run_formatter_pipeline` 把适配器直接跑在 sandbox 副本内并把 `plan.cwd` 指向它（`crates/codeforge-fleet/src/runner.rs:604-616`），rustfmt 就地改写文件。随后 `transformations_for_changed_files` 从"仓库原文 → sandbox 现文"生成 edit：**每条 edit 的字节范围是仓库原文的 `0..before_len`，`replacement` 是 sandbox 全文**（`:1277-1291`）。把这条 edit 施加到**仓库**上正是我们要落盘的改动（`source_preview`，用于 `--apply`）。
2. **却又把它施加到 sandbox 上**。`verify_sandbox_with_transformations` 对同一个 sandbox 再做一次 `preview + apply(force:true)`（原 `:1077-1097`）。格式化让文件**变长**时（rustfmt 把 `fn f()->T{…}` 单行拆成三行就是这种），`0..before_len` 在 sandbox 里仍然**在界内**，`validate_edits` 不会拒绝，于是"整段格式化文本"被接到"已经包含这段文本的文件"前面，尾部残留原文件的后半段。现场逐字节快照：

   ```rust
   pub fn messy(a: i32, b: i32) -> i32 {
       a + b
   }

   pub fn other() -> bool {
       true
   }
    {          // ← 二次施加留下的残尾
       true
   }
   ```
3. **危害不是"报错难看"，而是证据失真**。`--apply` 只在 `verification_passes(&sandbox_verification)` 时执行（`:720`），而这个 `sandbox_verification` 度量的是被二次写入损坏后的状态。本机观察到它把一次**合法且健康**的格式化判成 `VerificationFailure`（exit 2）；反方向同样成立——若残尾恰好不影响 build/tests（只在注释或字符串里加长），一个真正不健康的 sandbox 也会被放行并写进 `after.json`。两个方向都不可信。
4. **对照：refactor 流水线是对的**。它的 sandbox 是**未改动**副本，`preview + apply` 才有意义（`:865-878`）。两条流水线共用"verify sandbox"这个词，前置条件却相反——这正是把逻辑抽成一个函数复用时没核对前提造成的。
5. **缺陷早于 PB-07**：`git blame` 显示 `:1077-1096` 全部落在 `b52f325`（2026-12-02），`git show b52f325:…` 里 `ApplyOptions { force: true }` 已存在；`2412483` 只把该行改写成 `force: true, ..ApplyOptions::default()`。即**PB-07 之前每次 `fleet format --apply` 都在验证一个被自己损坏的工作区**，只是此前无 grant 时更早就在策略层失败，没人看到后半段。

## 决策

1. **格式化流水线不再对 sandbox 重放 edit**。改为直接验证 sandbox 现况：sandbox 就是将被落盘的状态，验证它即验证结果。函数改名 `verify_sandbox_result`。
2. **验证前逐文件证明 sandbox 与 preview 结果一致**（`ensure_sandbox_matches_preview`）。判定顺序：`WorkspacePath::bind(sandbox_root, relative_path)`（含 Windows 保留名与越界拒绝）→ 读取 → 与 `PreparedFile::after` 逐字符比较。**任一步失败 ⇒ `FleetError::TransformationFailed`，整条流水线拒绝产出验证结论**，不降级、不"照样 verify 一下看看"。理由：不一致意味着工具在探测之后又动了文件、或 sandbox 目录被别处写入，此时的 `after.json` 一旦发布就是在给一个没度量过的状态背书。
3. **refactor 路径原样保留** `preview + apply`（前提不同，不在本 ADR 范围）。
4. **不引入 `ToolRunner::with_authorization`**。fleet 至今只依赖环境 grant（`CODEFORGE_ALLOW_*`）而不自建授权，本 ADR 不改这个口径；由此产生的两条运维事实进"后果"。

## 后果

- **`fleet` 的执行根在 temp 树里，环境 grant 默认覆盖不到**。第一次真实运行得到 `CF_POLICY_DENIED: … no trusted grant opens execute for \\?\D:\temp\user\.tmpXXXX\workspace`——沙箱是引擎自己创建的临时目录，不是仓库工作区的后代，所以对它的包含判定（`applies_to`，`crates/codeforge-protocol/src/policy.rs:226`）永远不成立。窄口径做法（本 ADR 采纳并已实测）：**把 `TMP`/`TEMP` 指进已授权工作区**，让沙箱天然落在 grant 覆盖范围内，而不是把整棵 temp 树加进 `CODEFORGE_GRANT_WORKSPACES`。宽口径（授予 temp 父目录）同样能跑通但边界更松，只适合排障。
- **`--apply` 要求干净工作树**：上一次运行留下的 `target/`、`Cargo.lock`、`.codeforge/` 会让本次直接 `SafetyRefusal: clean working tree is required before apply`（本机复现，exit 6）。这是既有策略而非本 ADR 引入，但记录在此以免与策略拒绝混淆。
- 无对外 API 破坏：`verify_sandbox_result` / `ensure_sandbox_matches_preview` 都是模块私有函数；`FleetError` 未新增变体（复用 `TransformationFailed`）。
- `after.json` 现在度量的是真正会被写入仓库的字节序列；`report.md` 的 `BUILD/TESTS` 结论与 `--apply` 落地后的 `cargo check` 结果开始一致（见验证表第 4 行）。

## 替代方案

| 方案 | 处置 |
|---|---|
| 把 edit 范围改成以 sandbox 为基准（`0..sandbox_len`）再重放 | **否决**：重放本身多余；且范围基准一旦从"仓库原文"漂移，`before_hash`/`patch`/history 记录与实际写入不再对应，等于换一种方式伪造证据 |
| 直接无条件 `verify` sandbox，不做一致性判定 | **否决**：等于假设"工具跑完后没人再动过 sandbox"。sandbox 是可被并发写的世界可读目录，ADR-0010 的 TOCTOU 项尚未闭合，这里不能再白送一个 |
| 再建一个干净 sandbox，`apply` 后验证它 | **推迟**：多一倍拷贝与冷构建成本，收益只是"再走一遍 transform 写入路径"，而该路径在仓库侧 `source_manager.apply` 已真实执行并留下 history 记录 |
| 顺手把 baseline 也改成 `verify(true)` 以便前后对比 | **否决（本批）**：会在**真仓库**里跑 cargo 并写入 `target/`，与 `require_clean_tree` 直接冲突，且把引擎副作用带进用户工作区。口径差异改为显式记录（验证表第 6 行） |

## 实施中发现

1. **"改绑之后没跑过端到端"这件事本身就是漏检的证明**。ADR-0014 的未验证清单写下"一次都没观察过"之后才去补跑，才暴露出一个存在 13 天、影响每次 `fleet format --apply` 的损坏。教训：策略改绑的验收标准必须是"真实成功路径 + 落盘结果"，不是"拒绝路径变绿"。
2. **同一份代码里的两条 sandbox 路径前提相反**，命名相同（都叫 sandbox_verification）。任何"把 A 的写法抽出来给 B 复用"的改动都要先核对 A 的前提（sandbox 是否已含改动），否则复用即缺陷。
3. **拒绝消息里必须带上是哪一步失败**。第一版把 bind 失败与内容不一致合并成同一条 message，测试只能断言"出错了"；拆成 `unusable` / `drifted` 两种措辞后，运维能从 `report.md` 直接分辨"沙箱文件不见了"与"沙箱内容变了"。

## 验证

本机基线 = 分支 `genesis/g1-implementation` @ `3463452` 之上的未切版工作树；命令与口径同 ADR-0014 最后一行。**runner 复验已取**：CI run `49497279517` @ `6f28604`（本 ADR 的文档提交，Rust 源与 `98a20a9` 相同）——windows-latest 作业 `152378401824` 24 阶段 **245 passed / 0 failed / 3 ignored**（protocol lib 38、fleet lib 17），ubuntu-latest 作业 `152378402102` 24 阶段 **242 passed / 0 failed / 3 ignored**（protocol lib 37、fleet lib 16），Rust 1.90 MSRV 作业 success；两侧日志里 `sandbox_verification_refuses_a_replayed_formatter_edit` 均 `... ok`。同提交 Security `49497279667`、GLib source backport `49497279436` 全 success，`Native auto-merge` `49497279425` 对非 merge ref 正常 skipped。

| 条件 | 证据 | 状态 |
|---|---|---|
| 重放确实会损坏 sandbox（缺陷机制在当前代码可复现） | 新测 `sandbox_verification_refuses_a_replayed_formatter_edit` 第 2 段：对已含格式化结果的 sandbox 再 `preview` 同一批 edit，断言 `replay.files[0].after != formatted`（"重放必须可见地损坏"）——旧实现正是把这个结果送去验证 | 本机 GNU 通过 |
| 一致的 sandbox 被接受；被重放/被删的 sandbox 被拒 | 同一测：干净 sandbox ⇒ `Ok`；写入 replay 内容后 ⇒ `TransformationFailed{repository:"fixture"}` 且 message 含 `drifted`；删除该文件后 ⇒ message 含 `unusable`（`crates/codeforge-fleet/src/runner.rs:1079-1120`） | 本机 GNU 通过 |
| 缺陷早于 PB-07，非本轮改绑引入 | `git blame -L 1077,1096` 全落在 `b52f325`（2026-12-02）；`git show b52f325:crates/codeforge-fleet/src/runner.rs` 内已含 `ApplyOptions { force: true }` | 已核对 |
| fleet 端到端真实成功（宽 grant 口径） | run `209db1f7f74345758a774cb51386d8f6`：`Status: PartialSuccess`、`Execution: Complete`、`repoA Findings pending=1`、"formatter completed in an isolated workspace; changes applied transactionally"，exit 1（findings 而非失败）；落地文件为 7 行规范格式**无残尾**，`git diff --stat` = 6 insertions / 4 deletions，仓库内 `cargo check` exit 0 | 本机 GNU 观察 |
| fleet 端到端真实成功（窄 grant 口径） | run `b132b1045a064a14b4236fe37bff643b`：`TMP/TEMP=D:\temp\cf-pb07c\fleet3\tmp`、`CODEFORGE_GRANT_WORKSPACES=D:/temp/cf-pb07c/fleet3` 单根，结果同上（同文件、同 diff） | 本机 GNU 观察 |
| 前后证据口径已核对 | `after.json`：syntax/build/tests = passed；`before.json`：build/tests = skipped——因为 baseline 走 `verify(false)`，检测类 build/test 槽位只在 `full` 分支填充（`crates/codeforge-core/src/lib.rs:838-841`）。`.codeforge/history/d2ca1e77-….json` 内 `verification.build/tests = passed`、`files = ["src\\lib.rs"]` | 本机 GNU 观察（口径差异按决策记入"未验证"） |
| 新测在真实 runner 两侧均通过（原「本机未验」项已关闭） | 上一段的 CI 计数：windows 作业 fleet lib 17 passed、ubuntu 作业 fleet lib 16 passed，两侧 `... ok` 均命中 `sandbox_verification_refuses_a_replayed_formatter_edit`；本机 GNU 同测通过（fleet 17/0/0） | 真机已验（2026-12-15） |
| 三门 | `cargo +stable-x86_64-pc-windows-gnu fmt --all -- --check` exit 0；`clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings` exit 0；`test --workspace --exclude codeforge-desktop --offline` **35 phases / 245 passed / 0 failed / 3 ignored**（前值 244，+1 条 fleet 新测；`-p codeforge-fleet` 17 passed / 0 failed） | 本机 GNU 全绿 |

## 未验证

- ~~runner 未复验~~ **已关闭（2026-12-15）**：CI run `49497279517` @ `6f28604` 两侧 fleet lib 均绿（windows 作业 `152378401824` fleet 17 passed / ubuntu 作业 `152378402102` fleet 16 passed，新测名在两份日志里都 `... ok`），差额全部来自既有 `#[cfg]` 门（protocol 38/37、fleet 17/16）。本 ADR 涉及的 `canonicalize`、`WorkspacePath::bind` 与真实读写不再属"本机未验"。
- **`--open-pr` 分支未跑**：只观察到本地事务式 `--apply`；建分支、`gh pr create` 与远端可见结果需要真实远端与认证。
- **`before.json` 的 build/tests 恒为 skipped**：证据包的"前后对比"只有 after 侧含真实构建/测试。本批按替代方案第 4 行**未改**该口径，需要单独的验证口径决策。
- **sandbox 与仓库环境不同构**：`Sandbox::create` 排除 `.git`/`.codeforge`/`target`（`crates/codeforge-core/src/sandbox.rs:21-32`），因此仓库自定义验证命令在 sandbox 里读不到，`after.json` 只反映内置检测计划；这一差异未被测量。**2026-12-15 追加实测**：同一条排除让仓库的 `allowed_programs` 收窄在 fleet 路径上也失效——fixture 仓库写 `allowed_programs = ['sh']`、宿主 grant `*`，`fleet format --apply` 仍完成格式化并事务落盘（报告 `f23c3ec9614141fe88e4035f0d66b993`，事务 `525491f6-e168-4982-a40e-3a9538709c46.json`），沙箱内 `cargo check` 与 `cargo test` 均 `passed`；同一策略文件在 `codeforge benchmark`（非沙箱根）上则直接 `ProgramDeniedByRepository`。修法属"策略随工作区身份走还是随目录走"的设计决策，另案（ADR-0016 未验证清单已记）。
- ~~程序允许列表仍要求逐字节相同~~ **已另立 [ADR-0016](ADR-0016-program-spelling.md) 并实施**：`same_program` 只统一同一可执行文件的写法（分隔符、verbatim 前缀、Windows 大小写、`.exe` 有无），本机三条真实运行改用异形拼写仍通过；裸名与绝对路径仍是两种授权语义（拒绝有意保留）。本 ADR 那两次成功运行写的整条路径 grant 依旧有效。
- 桌面端 `apps/desktop` 未构建未运行；fleet 流水线不经桌面路径，故不作为本 ADR 的阻塞项，但 `benchmark`/`verify` 的 Tauri 侧仍未观察（同 ADR-0014）。
