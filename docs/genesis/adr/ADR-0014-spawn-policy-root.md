# ADR-0014：子进程执行根必须显式（PB-07c）

- 状态：**已批准并实施第 1–3 条决策**（验证表逐条给本机证据，三条判定测的 Linux/Windows runner 结果已在 `3463452` 回填，补跑取得的真实端到端结果见"未验证"第 2 条与 [ADR-0015](ADR-0015-fleet-sandbox-verification.md)）；**决策 4 已由 [ADR-0022](ADR-0022-publish-level-grading.md) 实施**（`gh pr` 提到 `Publish`）；**决策 5 的"独立重构"裸 spawn 收编已在本批收口 benchmark `command_output`**，`kill_tree`（进程终止）按决策 5 确认为刻意豁免，其余随 ADR-0018/0022 关闭或改走 `probe_command()`/`run_command`，详见"未验证"第 1 条；决策 3 的构造点清单在实施中被复核并更正，见"背景"第 1 点与"实施中发现"
- 日期：2026-12-15
- 审计基线：分支 `genesis/g1-implementation` @ `c9e1710`
- 关联：[ADR-0004](ADR-0004-security-model.md)（默认拒绝）、[ADR-0006](ADR-0006-trusted-authorization-sources.md)（可信授权来源）、[ADR-0013](ADR-0013-workspace-path-type.md) 决策 8（本 ADR 兑现其中列为 PB-07c 的部分）、[SECURITY_MODEL.md](../SECURITY_MODEL.md)（"子进程执行边界依赖 PATH 解析与环境允许列表"行）、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

1. **缺根 = 不检查**。`codeforge-verification::CommandSpec` 把 `policy_root` 做成**私有字段 + 唯一 setter** `with_policy_root`（`crates/codeforge-verification/src/lib.rs:44/:99`），看起来像"要么绑了要么写不出来"；但 `run_command` 的判定是 `if let Some(root) = &spec.policy_root { …检查… }`（`:338`）——**字段没填就跳过整个策略引擎直接 spawn**。默认拒绝因此只在"记得绑"时成立，而"记得绑"是自觉而非约束。
   初稿按 `grep -n "CommandSpec::new"` 只记了两处未绑定的生产构造点，**实施时逐点复核 `run_command` 的全部 12 个调用方后，实际是 7 处**（行号为整改前快照）：
   - `codeforge-core/src/lib.rs` `benchmark_command()` 的三条探测分支（cargo / go / package manager）——CLI `codeforge benchmark` 与桌面 `benchmark` 共用此路。该函数唯一"看起来绑了"的分支是 `config.command(root, "benchmark")`（`codeforge-core/src/config.rs:71` 已绑），所以只 grep 配置路径会漏掉探测路径。
   - `codeforge-fleet/src/tools.rs:67 command_spec()`（外部适配器命令，实际执行在 per-run sandbox 里）。
   - `codeforge-fleet/src/tools.rs` `version()`（适配器版本探测）。
   - `codeforge-fleet/src/doctor.rs` `version_of()` 与 `psscriptanalyzer_module()`（工具链探测，`cwd` 是**可执行文件所在目录**，不在工作区内）。
   - `codeforge-fleet/src/pr.rs` `gh pr create` 与 `gh pr list`（网络发布动作）。
   另有 8 处**完全绕过** verification 执行器的裸 `Command::new`（git、fleet doctor 探测、`gh pr`；行号逐条见 ADR-0013 决策 8）。
2. **`cwd` 不参与判定**。`run_command` 直接 `.current_dir(&spec.cwd)`（`:354`），既不做包含判定也不要求它与 policy root 有关。即便根绑对了，把 `cwd` 指到界外目录仍然让工具在界外读写——绑定只剩形式意义。
3. **级别语义可资利用**：`Analyze` 默认开放、`Execute`/`Write` 默认拒绝（`:103-115` 的文档与 `policy_root_default_denies_execution` 一致）。因此"缺根即拒"不会把只读富化变成需要 grant，只会关掉那条绕过级别的口子。

## 决策

1. **无 policy root 即拒绝**：`run_command` 在 `spec.policy_root` 为 `None` 时返回 `VerificationError::Denied { code: "CF_POLICY_ROOT_MISSING" }`，不 spawn、不落产物、不留"缺根视作全允许"的兼容开关。拒绝原因与"策略没批"分开（后者是 `CF_POLICY_DENIED` / `CF_POLICY_COMMAND_DENIED`），调用方能分辨"我忘了绑根"与"宿主不给权限"。
2. **执行根与 `cwd` 都先解析再判包含**：policy root 与 `spec.cwd` 各走一次 `canonicalize`，然后 `path_within(root, cwd)`（Strict）。越界或任一侧无法解析 ⇒ `Denied { code: "CF_PATH_ESCAPE" }`。两侧解析是 ADR-0013 第二阶段的直接教训：Windows 上 `canonicalize` 产出 verbatim 前缀，而调用方常持 plain 拼写，只解析一侧会把**界内目录判成界外**。策略检查改用解析后的根（`engine.require(&root, …)`），与 grant 侧的 `canonical_root`（`policy.rs:813`）对齐。
3. **补齐全部未绑定构造点，且根取"真正承载该次执行的工作区"**（实施口径，取代初稿"两处"的估算）：
   - `codeforge-core`：`benchmark_command()` 拆成 `detect_benchmark_command()` + 一个统一出口，出口对**每条**探测分支施加 `with_policy_root(root) + with_authorization(self.authorization)`，与 `verify` 路径施加给 plan 槽位的绑定完全对称（`codeforge-core/src/lib.rs:615`）。绑在出口而不是逐分支，是为了让"新增一条探测分支就漏绑"不再可能。
   - `codeforge-fleet` 适配器：`ToolRunner` 增加 `policy_root` 字段与 `with_policy_root`，`execute()` 施加后再交给 `run_command`；调用点用 **sandbox 根**（`codeforge-fleet/src/runner.rs:606` 的 `sandbox_root`），**不是** `ResolvedRepository.path`——初稿写错了这一点：适配器实际在 per-run sandbox 副本里改写文件，`plan.cwd` 被赋成 `sandbox_root`，若根绑在仓库路径上，决策 2 的包含判定会把每一次合法执行判成越界。`ToolRunner::default()`（不绑根）保留，其语义从"跳过检查"变成"一律拒绝"。
   - 探测类站点（`version()`、`doctor::version_of()`、`doctor::psscriptanalyzer_module()`）：抽 `probe_command()`，根 = **可执行文件所在目录**、级别 = `Analyze`。探测不读工作区，把根塞进工作区既假又会因 `cwd` 越界而被决策 2 拒掉；`Analyze` 默认开放，因此工具链探测在任何 grant 口径下都能继续工作。
   - `codeforge-fleet/src/pr.rs` 的 `gh pr create` / `gh pr list`：根 = 仓库根（`cwd` 本就是仓库根）。级别暂留 `Execute`，`Publish` 拆分见决策 4。
   以上在**无 grant** 会话里从"能跑"变"拒绝"，这是有意的收紧而非回归，进 `MIGRATION_NOTES.md` §2。测试侧不允许靠"省略根"获得执行：需要真跑进程的样本改为 `with_policy_root(dir) + Authorization::for_workspace(HostSession, dir, [Execute], [program])` 且 `cwd` 落在该根内，既有断言一条不删（改动的 14 个构造点全部为构造方式，断言零删改；唯一被**加强**的断言见"实施中发现"）。
4. **`gh pr create/list` 应要求 `Publish` 而非 `Execute`**（**本批未做**，仅记边界）：`PermissionLevel::Publish` 已存在但无任何 spawn 使用它；网络发布动作与本地执行动作的授权级别必须可分。
5. **本 ADR 不覆盖**：`env_clear` + 环境允许列表、`PATH` 解析、Job Object/进程组终止（三者现有实现不动）；8 处裸 `Command::new` 收编进 `run_command`（那是独立重构，需要各自的验收）。

## 后果

- 行为收紧 2 项进 `MIGRATION_NOTES.md` §2：① 未声明 policy root 的 `CommandSpec` 不再执行任何进程；② `cwd` 越出 policy root（或无法解析）不再启动。
- **无对外 API 破坏**：`policy_root` 本就是私有字段，`with_policy_root` 签名不变；复用既有的 `VerificationError::Denied` 变体，只多两个 `code` 字符串值——不是新变体，`match` 不受影响。
- 确实需要在工作区之外执行程序 callers 的唯一通道是给它一个真实根（例如它自己的沙箱目录），不能靠省略根获得。

## 替代方案

| 方案 | 处置 |
|---|---|
| 把字段改成 `policy_root: PathBuf`（构造即必填，漏绑编译失败） | **推迟**：`CommandSpec::new(program, args, cwd)` 在工作区内有 20+ 站点（多数是 core 的验证计划构造器），改签名会波及全部且必须同批改 `cwd` 参数顺序。先把判定收在唯一 sink（`run_command`）可零破坏拿到默认拒绝；漏绑从"编译期不可见"变成"运行期固定拒绝码 + 测试暴露"。真正类型化留作独立批次（与 ADR-0013 决策 6 的"契约类型改强类型"同批考虑更经济） |
| 缺根时回落到 `cwd` 的父目录当根 | **否决**：`cwd` 本身是未校验输入，用它推根等于让被约束方自授权 |
| 只要求 `Execute`/`Write` 级带根，`Analyze`/`Read` 可缺根 | **否决**：`policy_level` 由调用方自填，"缺根 + 自填 Analyze"即绕过第 1 条；且 `Analyze` 仍会 spawn，逃逸的 `cwd` 照样可用 |
| 把 `cwd` 限定为"必须等于 policy root" | **否决**：monorepo 与 fleet 沙箱都在子目录执行，会把合法用法变成拒绝，换来的边界不比包含判定多 |

## 实施中发现

1. **有一条测试此前"因为漏洞才绿"**。`reports_missing_executable_as_unavailable` 断言 `status == Unavailable`，而缺根 spec 经 `run_optional` 的 `Denied → Unavailable` 映射（`crates/codeforge-verification/src/lib.rs:314`）也会得到同一个 status——即它在整改后**仍然通过，但通过的原因变成了"被拒绝"而不是"程序起不来"**。这不是删断言能解决的，而是断言太粗：补 `reason == Some("unavailable")` 把两者分开（`run_optional` 对 denial 记 `"denied"`，对启动失败记 `"unavailable"`）。同类粗断言若存在于别处，需要按同样方式收紧。
2. **fleet 的合法根是 sandbox，不是仓库路径**（初稿决策 3 写错，已在上面更正）。教训：包含判定的根必须取"该次执行实际工作的那个目录树的根"，否则第 2 条判定会把合法执行判成越界——探测类站点（`doctor`、`version`）同理，它们的 `cwd` 是可执行文件目录，与工作区无关。
3. **取消判定先于缺根判定**，因此预先取消的 token 得到 `Cancelled` 而非 `Denied`。`pre_cancelled_token_short_circuits_spawn` 的**第一个** spec 故意保持不绑根，用来钉住这个顺序：若将来有人把缺根检查提到取消之前，"已取消"会被误报成"被拒绝"。该意图已就地写在测试注释里。

## 验证

本机基线 = 分支 `genesis/g1-implementation` @ `c9e1710` 之上的未切版工作树；三门命令见最后一行。**runner 复验已取**（文档提交 `3463452`）：CI run `49490314191` 三作业全 success——windows-latest `152355111864` 24 阶段 **244 passed / 0 failed / 3 ignored**、ubuntu-latest `152355112197` 24 阶段 **241 passed / 0 failed / 3 ignored**、Rust 1.90 MSRV `152355112348` success；`tests::missing_policy_root_is_refused_not_unchecked`、`tests::cwd_outside_the_policy_root_is_refused`、`unbound_policy_root_binds_root_missing_reason` **在两侧日志均 `... ok`**；同提交 Security `49490314283`、CodeQL `49490308584`、GLib `49490314112` 全 success，`Native auto-merge` `49490314176` 对非 merge ref 正常 skipped。规则同 ADR-0013 决策 10。

| 条件 | 证据 | 状态 |
|---|---|---|
| 缺根即拒，且错误码与级别拒绝可分 | 新测 `missing_policy_root_is_refused_not_unchecked`（`crates/codeforge-verification/src/lib.rs:818`）：无根 + **已给 Execute grant** 的 spec ⇒ `Denied{code:"CF_POLICY_ROOT_MISSING"}`（`:349`）。程序名故意取不存在的可执行文件，因此漏检查只会得到 `Start`/`Unavailable` 而非 Denied，两条通道可分 | 本机 GNU 通过（`-p codeforge-verification` 13 passed / 0 failed / 3 ignored） |
| `cwd` 越界即拒且不依赖 grant 口径 | 新测 `cwd_outside_the_policy_root_is_refused`（`:844`）：根 = tempdir 子目录 `ws`、`cwd` = tempdir 本身（界内存在但越界）⇒ `CF_PATH_ESCAPE`（`:376`）。包含判定位于策略判定之前，故有无授权都拒 | 本机 GNU 通过 |
| 两侧拼写不同不误判 | 同一测第二段：根用 plain 拼写（`dir/ws`）、`cwd` 用其 canonical 形式，仍判界内并真实执行 `--exact tests::environment_fixture` 到 exit 0 | 本机 GNU 通过 |
| 根自身无法解析也不放行 | 缺根与不可解析共用 `CF_POLICY_ROOT_MISSING`（`:358`），不可解析 `cwd` 走 `CF_PATH_ESCAPE`（`:368`）——两者都返回拒绝而非 `Start` | 本机 GNU 通过（同上前两条覆盖"存在/不存在"两侧） |
| 对外检查点可见拒绝原因 | 新集成测 `unbound_policy_root_binds_root_missing_reason`（`crates/codeforge-verification/tests/failure_modes.rs`）：`run_optional` ⇒ `status=Unavailable`、`reason="denied"`、message 含 `CF_POLICY_ROOT_MISSING` | 本机 GNU 通过（该文件 6 passed / 0 failed） |
| 生产构造点已绑 | `grep -rn "with_policy_root" crates/codeforge-core/src/lib.rs crates/codeforge-fleet/src` 命中 10 处：core 的统一出口 `benchmark_command()`（`lib.rs:1008`）、fleet `ToolRunner::execute`（`tools.rs:249`）、`tools.rs` `version()`（`:272`）、`doctor::probe_command()`（`doctor.rs:104`）、`pr.rs` 两处（`:141`、`:169`）、调用点 sandbox 根（`runner.rs:606`），外加既有的 plan 绑定（`lib.rs:615/759/792`） | 本机 GNU 编译通过；**端到端已真实跑通**：`codeforge benchmark` 在确切程序路径 grant 下 exit 0，fleet 适配器在 `TMP/TEMP` 指向已授权工作区时 `format --apply` 跑完并事务落盘（逐条见 ADR-0015 验证表 4–5 行） |
| 既有断言未删未改 | `policy_root_default_denies_execution`、`trusted_grant_admits_listed_program_and_refuses_others`、`repository_policy_cannot_authorize_its_own_command`、`repository_allowlist_narrows_a_trusted_grant` 及 5 条集成测试断言原样保留；14 个构造点只改"根 + 授权 + `cwd`"，其中两条拒绝样本（`cargo` 系）改的是把 `cwd` 从界外移进已声明的根，断言仍要求 `CF_POLICY_DENIED` | 本机 GNU 通过 |
| 三门 | `cargo +stable-x86_64-pc-windows-gnu fmt --all -- --check` exit 0；`clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings` exit 0；`test --workspace --exclude codeforge-desktop --offline` **35 phases / 244 passed / 0 failed / 3 ignored**（基线 241，+3 条新测） | 本机 GNU 全绿 |

## 未验证

- ~~8 处裸 `Command::new`（git ×5、fleet doctor ×2、benchmark 内部 ×1、`gh pr` ×2）仍在 verification 之外自行 spawn~~ **该清单已被后续批次逐项关闭，本批再收编最后一处生产侧裸 spawn**：git ×5 随 [ADR-0018](ADR-0018-git-spawn-hardening.md) 收进 `GitInvocation`（三处 `Command::new("git")` 是刻意保留的加固出口，仍不受 `PolicyEngine` 管辖 = ADR-0019 缺口）、fleet doctor ×2 改走 `probe_command()`、`gh pr` ×2 走 `run_command` 并由 [ADR-0022](ADR-0022-publish-level-grading.md) 提到 `Publish`。**benchmark 内部 ×1（`command_output`，`rustc`/`cargo --version` 探测，经 `environment_at` 由 `core/src/lib.rs` 两条生产路径可达，旧实现继承全部宿主环境、无超时、无政策根、无程序允许列表 ⇒ CE-04/CE-06 在该路径不成立）已收编**：改为 `probe_version()` 经 `run_command` 执行，照本 ADR 决策 3 的探测口径（根＝可执行文件所在目录、级别＝`Analyze`、10 s 超时、**调用方自己的授权透传**而非读环境），解析复用 `codeforge-engines::find_executable`（不复制第二份 `PATH` 解析器）；三条新测钉住诚实口径——无 grant 下仍可记录版本（`Analyze` 默认开放）、缺失工具降级为 `None` 而非拖垮整个快照、绝对路径探测被"只点名另一程序的 `Analyze` 列表"拒绝（`CF_POLICY_COMMAND_DENIED`，[ADR-0016](ADR-0016-program-spelling.md) 决策 2 的裸名与绝对路径不互认）。**Windows `kill_tree`（进程树终止）按决策 5 确认为刻意豁免、不收编**：它是本流水线自家子进程在取消/超时路径上的清理，程序固定（`taskkill`）、pid 来自自家子进程，两者均非攻击者可操纵；若纳入政策引擎，一次拒绝就会让子进程继续运行，破坏第二类验收会话 D1 验证过的取消保证（`notifications/cancelled` → 在飞取消 → 无残留 `ping.exe`）。豁免理由已就地写入 `crates/codeforge-verification/src/lib.rs` 的注释。决策 5 的另两项（`env_clear` + 环境允许列表、`PATH` 解析）仍按"现有实现不动"。
- `gh pr` 的 `Publish` 级授权未落（决策 4），当前它随适配器命令吃 `Execute` 口径。
- 三条判定测试的 runner 结果已回填（见"验证"表上方段落），但**有 grant 会话下的成功路径本身只在**本机 GNU 验过；runner 只跑测试，不跑真实 `benchmark`/`fleet run`，macOS 无作业。**改绑后的端到端真实成功执行已在补跑中取得**：`codeforge benchmark` 以解析后的确切程序路径 grant 跑到 exit 0（3 样本，median 72.161 ms / p95 74.868 ms / variance 5.221550），`codeforge doctor` 在无任何 grant 下真实执行探针（`rustfmt 1.11.0-stable (20ddd01716 2026-11-25)`、`cargo 1.100.1 (3acc79c0c 2026-11-05)`、`gofmt` 可执行、缺失工具报 `missing` 而非拒绝，exit 0）——证实"可执行文件目录 + `Analyze`"这条探测口径可用，`fleet format --apply` 见下一行的交叉结果。本机 GNU 全绿不等于 runner 复验完成。
- **补跑端到端时暴露了一个先于本 ADR 存在的 fleet 缺陷**：格式化流水线把仓库范围的 edit 重放到已经含有该改动的 sandbox，损坏后被验证状态，导致合法改动被判 `VerificationFailure`。该缺陷及其修复、两次真实成功运行（宽/窄两种 grant 口径）逐条记在 [ADR-0015](ADR-0015-fleet-sandbox-verification.md)；本 ADR 的"适配器绑 sandbox 根"结论在其中得到正面验证（拒绝消息里的根正是 `\\?\D:\temp\…\workspace`，不是仓库路径）。
- 桌面端（`apps/desktop`）在本机未构建未运行，`benchmark` / `verify` 走新拒绝口径后的 Tauri 侧行为未观察；排除项与理由同 ADR-0013。
- `policy_root` 仍未类型化（替代方案第 1 行），"漏绑"是运行期固定拒绝而不是编译期错误。
- 未做 TOCTOU 处理：`canonicalize` 与 `Command::spawn` 之间 `cwd` 被改指向的窗口仍在（与 ADR-0010 同一未闭合项）。
