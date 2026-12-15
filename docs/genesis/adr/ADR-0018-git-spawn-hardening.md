# ADR-0018：不可信仓库的 git 调用去程序执行化（PB-07h）

- 状态：**已批准，本提交实施**（背景与决策依据均为本机 git 2.56.1.windows.2 上的可复现样本；实施与验证表在代码同一提交内回填）
- 日期：2026-12-15
- 审计基线：分支 `genesis/g1-implementation` @ `a787877`（ADR-0017 的 runner 回填之后）
- 关联：[ADR-0013](ADR-0013-workspace-path-type.md)（受控类型与"唯一入口"手法）、[ADR-0014](ADR-0014-spawn-policy-root.md)（政策根/执行边界）、[ADR-0016](ADR-0016-program-spelling.md) 与 [ADR-0017](ADR-0017-repository-policy-inheritance.md)（程序允许列表与仓库收窄；本 ADR 的 git 调用**完全绕过了**这两层，见背景 7）、[SECURITY_MODEL.md](../SECURITY_MODEL.md) CE-01/CE-02/CE-04、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行

## 背景

1. **零授权可达的任意程序执行**（本机端到端样本，验证表 1）：一个陌生仓库只要在自己的 `.git/config` 里写 `core.fsmonitor = <命令>`，任何人用 `codeforge impact <该仓库>` 就会让那条命令在他机器上跑起来。`impact` 走 `crates/codeforge-core/src/context.rs:281-285` → `GitRepository::discover` + `changed_files()` → `git status --porcelain=v1 -z --untracked-files=all`（`crates/codeforge-git/src/lib.rs:139`）。MCP 的 `impact_analyze` 与上下文工具的 `vcs` 段（`crates/codeforge-mcp/src/tools.rs:201-209`）走同一函数。
2. **为什么这是"零授权"**：`status`/`rev-parse` 这些调用**根本不进政策引擎**（背景 7），而即使进，`Analyze` 层级也不要求 grant（`needs_grant() == false`，判定顺序见 `crates/codeforge-protocol/src/policy.rs:767-846`）——默认打开。也就是说 SECURITY_MODEL 的"程序允许列表 + 显式授权"对本路径既没被询问，也没有天花板。
3. **git 侧的真实攻击面（本机逐条实测）**：仓库可控的内容分三类——`.git/config`（含 `include.path` 引入的任意 `.git/` 内文件）、`.git/hooks/*`、`.gitattributes`（把路径指派给 `filter=` / `diff=` 驱动）。实测矩阵：
   | CodeForge 调用 | 仓库里被执行的程序 | 有效缓解（实测） | 无效（实测） |
   |---|---|---|---|
   | `rev-parse --show-toplevel` / `HEAD` / `--abbrev-ref HEAD`（`git/src/lib.rs:61/:81/:86`、`core/src/lib.rs:1464`、`fleet/src/runner.rs:1448/:1461`、`benchmark/src/lib.rs:126`） | 无 | 不需要 | — |
   | `status --porcelain=v1 [-z] --untracked-files=all`（`:92/:139`、`benchmark/src/lib.rs:129`） | `core.fsmonitor`；**内容脏的路径还会跑 `filter.<n>.clean`**（初稿曾记为"未触发"，是夹具索引 stat 缓存造成的假阴性，已按 `D:/temp/cf-pb07g/probe2.sh` 更正：`git -c core.fsmonitor=false status --porcelain=v1` 产出 clean marker） | `-c core.fsmonitor=false`（porcelain 文本逐条相同）+ 逐驱动 `-c filter.<n>.clean=` | `--no-optional-locks` 不拦（也不改变 porcelain 输出） |
   | `diff --no-ext-diff --no-color --unified=3`（`:169`） | `filter.<n>.clean` **和** `diff.<n>.textconv` | `-c filter.<n>.clean=` + `-c diff.<n>.textconv=` | **`--no-ext-diff` 不拦 textconv/clean**；`--no-textconv` 只拦 textconv；连 `diff --name-only` 都跑 clean |
   | `add -- <paths>`（`:108-117`） | `filter.<n>.clean` | `-c filter.<n>.clean=` | 无名字无关开关 |
   | `checkout -- <path>` / 恢复（本仓未调用，`switch` 同族） | `filter.<n>.smudge` | `-c filter.<n>.smudge=` | `git switch -c`（`:100`）本身未触发 |
   | `commit -m <msg>`（`:127`） | `pre-commit`/`commit-msg`/`post-commit` 钩子 + `core.fsmonitor` | `-c core.hooksPath=`（空值；commit 仍成功） | `--no-verify` 只覆盖 pre-commit/commit-msg |
   | `push -u origin <branch>`（`:133`） | `.git/hooks/pre-push`、`core.sshCommand` | `-c core.hooksPath=`（推送成功且无 marker）、`-c core.sshCommand=` | 只靠 `--no-verify` 不覆盖 pre-push |
4. **没有"名字无关"的总开关能关掉 filter/textconv**（这是本 ADR 的设计约束）：`--no-textconv` 只压 textconv；`-c core.attributesFile=` 只替换"额外"的属性文件，树内 `.gitattributes` 照旧生效；`--no-optional-locks` 不影响是否转换。唯一可行的机制是**逐驱动名清空** `-c filter.<n>.clean=` / `-c diff.<n>.textconv=`，实测有效（验证表 4）。另外，驱动键里有三个本身就是"程序说明符"而非开关：`filter.<n>.process`（实测未加固 `status`/`diff` 会把它当子进程执行，见验证 1 的 `drvprobe2`）、`diff.<n>.command`（实测普通 `git diff` 即执行，`--no-ext-diff` 不拦）、`diff.<n>.gui`（只有 git-gui 路径用，实测未触发）；三者都必须在清空集合里，否则"清空 clean/smudge"会留下第二条执行通道。
5. **枚举生效值要选对命令**（验证表 5）：`git config --local --get-regexp '^filter\.'` **不跟随 `include.path`**，而引入文件里的驱动在真正跑过滤器时是生效的（实测：`git config --get filter.f.clean` 返回引入文件里的值，`--list --local` 仍只显示本文件那份）。`git config --list --show-scope` 既跟随引入、又逐行标出作用点（`system` / `local` / `global`），实测只在引入文件里定义的 `filter.g.clean` 与覆盖用的第二份 `filter.f.clean` 都以 `local` 出现——这正是"仓库自带的配置链"。该命令本身实测不执行任何程序。
6. **宿主环境变量能把 VCS 事实指向另一个仓库**（验证表 6）：`GIT_DIR`/`GIT_WORK_TREE` 优先于 `-C`。实测 `GIT_DIR=<f1>/.git git -C <f2> rev-parse HEAD` 返回的是 f1 的 `b837d617…` 而不是 f2 的 `a1a153e2…`。CodeForge 把这些值写进证据（commit/branch/dirty），所以现在一条宿主环境就能让"绑定提交"的证据属于错误的仓库。
7. **五处复制、零处管控**：`git/src/lib.rs:58`（同步 `discover`，无 stdin 关闭、无超时、无环境控制）、`git/src/lib.rs:181-205`（异步 `run`，有 stdin null + `kill_on_drop` + 30 s 超时，**无环境控制**）、`core/src/lib.rs:1460-1467`、`fleet/src/runner.rs:1444-1464`（两条 `rev-parse` 复制）、`benchmark/src/lib.rs:143-155`（`command_output` 直接继承全部环境、无超时）。五处都是裸 `Command::new("git")`：既不过 `PolicyEngine`，也不过 verification 的 `env_clear()` + 允许列表（`crates/codeforge-verification/src/lib.rs:594`）。
8. **仓库还能让"脏/干净"这个事实说谎**：`core.fsmonitor` 的 stdout 就是"变更文件列表"。实测把 fsmonitor 写成 `echo`（返回空列表）时，git 会跳过对已改文件的比对——即 `is_clean()`/`changed_files()` 的判定完全由被分析仓库提供。这不只是执行问题：fleet 的 `require_clean_tree`（`fleet/src/pr.rs:58`、`fleet/src/runner.rs:1269`）和 impact 的输入集合都可被伪造。关掉 fsmonitor 同时修掉执行与伪造两面。

## 决策

1. **收口到 `codeforge-git` 的唯一构造点**。新增内部 `GitInvocation`（固定前缀 + 该仓库的驱动清空项，产出 argv 数组）与 `ConfigureGit`（环境、stdin、超时，std 与 tokio 两份实现），**所有** git 调用必须经它；删掉 `core`/`fleet`/`benchmark` 里 4 处私有复制，改为 `codeforge-git` 公开的 `branch_sync(root)` / `head_sync(root)` / `worktree_dirty(root)`。理由：加固点一旦有旁路就等于没有（背景 7 的五处复制就是既成事实）。
2. **固定加固前缀**（每一项对应背景 3 的一行实测）：`--no-pager`、`-c core.fsmonitor=false`、`-c core.hooksPath=`、`-c core.sshCommand=`、`-c credential.helper=`、`-c credential.interactive=false`、`-c protocol.ext.allow=never`、`-c submodule.recurse=false`、`-c fetch.recurseSubmodules=false`、`-c core.attributesFile=`；只读命令再带 `--no-optional-locks`（实测不改变 porcelain 输出，只避免一次读操作顺手写 `.git/index`）。参数一律以 argv 数组传入，绝不做字符串拼接（CE-01 不变）。
3. **逐驱动清空，名字只来自"仓库自己那条配置链的生效值"**。对每个仓库根执行一次 `git <加固前缀> config --list --show-scope`（本身实测不执行任何程序），取**作用点标为 `local`** 的行，把 `filter.<n>.{clean,smudge,process,required}` 与 `diff.<n>.{textconv,command,gui}` 原样变成 `-c <key>=`。为什么是这条命令而不是 `--local --get-regexp`：后者**不跟随 `include.path`**，而前者跟随（实测：只在引入文件里定义的 `filter.g.clean` 与覆盖用的第二份 `filter.f.clean` 都以 `local` 出现在 `--list --show-scope` 里，`--local --get-regexp` 两条都看不见），而 `.git/config` 的引入文件正是攻击者可自带的文件。为什么只取 `local`：驱动命令串只在配置里定义，清空全部"仓库定义"的驱动就已切断执行，不需要再去解析 `.gitattributes` 拿名字；同时**保留宿主自己定义的驱动**（实测本机 `system` 作用点有 `filter.lfs.*`），否则 git-lfs 仓库会被静默改成存原始内容。按 `-c` 的解析规则，段名/键名小写、子段名原样保留。枚举结果在 `GitRepository::discover` 时取一次并存进句柄的 `programs` 字段（**不是**按仓库根的全局缓存：模块级 `worktree_dirty` 每次调用都重新枚举，见未验证 8）。**失败即收紧**：枚举 spawn 失败或超时 ⇒ **所有会转换文件内容的命令**直接返回新错误 `GitError::RepositoryProgramsUnenumerable`：`diff()` / `is_clean()` / `changed_files()` / `stage_paths()` / `commit()` / `create_branch()` / `push_branch()`，以及模块级 `worktree_dirty()`（返回 `None`，调用方不得据此报"干净"）。判据是背景 3 的实测：`status` 与 `diff` 都会跑 `filter.<n>.clean`，`add`/`commit`/`switch` 同族，`push` 跑钩子与 `core.sshCommand`。只有 `rev-parse` 家族（`--show-toplevel`/`HEAD`/`--abbrev-ref HEAD`）实测不转换内容，可以继续走 `RepositoryPrograms::UNNEEDED`。
4. **环境一律 `env_clear()` + 允许列表，并显式剔除 `GIT_*`**。把 verification 私有的 `inherited_environment_allowlist`（`codeforge-verification/src/lib.rs:594-627`）上移到 `codeforge_protocol::spawn`（公开、单一清单，verification 再导出复用），`codeforge-git` 用同一清单——理由与 ADR-0006/0014 一致：判定与执行环境必须只有一份实现，否则"证据里写的环境"与"真的环境"会分叉。允许列表天然不含 `GIT_DIR`/`GIT_WORK_TREE`/`GIT_INDEX_FILE`/`GIT_CONFIG_GLOBAL`/`GIT_SSH_COMMAND`/`GIT_ASKPASS`/`GIT_EXTERNAL_DIFF`/`GIT_EDITOR`，即背景 6 的注入面被关掉；`PATH`/`SystemRoot`/`USERPROFILE`/`TEMP`/`HOME` 等保留，因为 git 需要它们定位自身与用户身份（本机 `env -i` 实测子集可正常 `status`/`commit`）。
5. **`discover()` 补超时与 stdin**。同步 API 不能异步化（fleet/core 多处同步调用），用"reader 线程 + `recv_timeout` + `kill()`"实现有界等待，不新增依赖；`rev-parse` 本身实测 inert，超时是针对"目标目录不是仓库/git 卡在宿主凭据提示"这类外部条件。
6. **`diff()` 追加 `--no-textconv`**（实测只压 textconv，成本为零，与决策 3 的清空互为冗余），保留既有 `--no-ext-diff --no-color`。
7. **本单元不把 git 写路径接进政策引擎**，而是把它作为**必须显式承认的余项**登记：`add`/`commit`/`push` 即便按本 ADR 加固，仍然是"由仓库内容驱动的仓库写操作 + 网络写"，正确形状是 `Execute`/`Publish` 分级（CE-08 已有 pending 项：`gh pr` 归 `Publish`）。当前这些调用只在 fleet 的显式 PR 流程可达（`fleet/src/pr.rs:51-123`，入口需 `--open-pr`），风险等级低于背景 1 的零授权读路径，因此先关"仓库塞程序"，分级另立 ADR-0019。同理，`run()` 的输出目前无字节上限（`diff` 可返回任意大文本）——截断语义要进证据模型（D-09），本单元不动。
8. **诚实口径**：本 ADR 声称的是"CodeForge 自己的 git 调用不再执行仓库指定的程序、也不再被宿主 `GIT_*` 重定向"，**不是**"分析不可信仓库是安全的"。git 本身的攻击面（`.git/index` 结构损坏、`safe.directory`、`git config` 引入的文件越读越远）不在范围内；加固是纵深防御的一层，政策分级（余项 7）才是天花板。

## 后果

- 五处 spawn 变成一处的调用面，加固参数与允许列表成为可单测的纯函数；代价是 `codeforge-git` 新增对 `codeforge-protocol` 的依赖（protocol 无内部依赖，无环），`codeforge-benchmark` 新增对 `codeforge-git` 的依赖（git 无内部依赖，无环）。
- 只读 VCS 事实的可信度提高：`is_clean`/`changed_files` 不再接受仓库自报的变更列表（背景 8），impact 与 `require_clean_tree` 的输入恢复为 git 自行比对的结果。
- 行为差异（对外可见，需写进 MIGRATION_NOTES）：① 宿主环境里设置了 `GIT_DIR`/`GIT_WORK_TREE` 的用户，此前 `codeforge impact` 会被悄悄带到别的仓库，现在按目标目录为准；② 依赖全局 `diff.<drv>.textconv` 的用户会看到 `diff()` 输出变成原始内容（这是刻意的：工具不做人类友好的转换）；③ `core.sshCommand`/`credential.helper` 被清空后，`fleet --open-pr` 的推送只能使用 git 默认的凭据路径（`credential.interactive=false` 下不再弹提示），无凭据即失败——原先可能弹出交互提示并挂到 30 s 超时。
- 枚举驱动是额外 spawn（`git config --list --show-scope`）：`GitRepository` 在 `discover` 时取一次并存进句柄的 `programs` 字段，故对 `impact` 这类只读命令是常数级开销；模块级 `worktree_dirty` **每次调用都重新枚举**（它没有句柄可寄存），`branch_sync`/`head_sync` 仍走 `RepositoryPrograms::UNNEEDED` 不枚举。代价是 `worktree_dirty` 由一次 spawn 变两次——这是被测试逼出来的（见返工小节），不得以"多一次 spawn"为理由退回不枚举。
- 若某仓库的驱动集合枚举失败，`diff`/`is_clean`/`changed_files`/`add`/`commit`/`switch`/`push` 会**新增失败**、`worktree_dirty` 会**新增 `None`**，而不是静默放宽或静默执行仓库程序——这是"宁可拒也不执行"方向的兼容性问题，必须写进迁移说明。

## 替代方案

1. **把 git 调用整体接进 `VerificationPipeline::run_command`**：立刻拿到政策判定、输出上限、进程组与超时，`status`/`diff` 也要 `Analyze`+grant。否决（本单元）：`run_command` 的边界要求 `path_within(policy_root, cwd)` 且 spawn 的是"程序 + 参数"，fleet 的 PR 流程与只读富化需要的是同步/异步混合 API 与"仓库根即工作目录"的语义；把两件事一起改会让"仓库塞程序"的修复被政策分级的设计争论拖住。留作 ADR-0019。
2. **只加 `core.fsmonitor=false` 一条**：修掉当前唯一能端到端证明的执行向量。否决：背景 3 的矩阵显示 `diff`/`add`/`commit`/`push` 四条路径各有独立的程序执行通道，只堵一条会让"加固过了"这个说法变成假的。
3. **同时清空 `system`/`global` 作用点的驱动**：能挡"仓库属性文件指派宿主驱动"（如 `.gitattributes` 写 `filter=lfs`）。否决：那会让 git-lfs 一类合法工作流静默降级（`add` 存原始指针而非清洗内容），而宿主驱动是宿主自己装的程序，不属于"仓库塞进来的程序"。登记为已知残余，交由 ADR-0019 的政策分级（`Execute` grant）覆盖；见"未验证"第 5 条。
4. **在沙箱/临时副本里分析仓库，不碰原 `.git`**：`impact`/`is_clean` 的语义就变成"副本的状态"，与"绑定被分析仓库的提交/脏状态"的证据口径冲突（ADR-0011/0015 的可追溯性），代价过大。否决。
5. **拒绝分析任何带 `core.fsmonitor`/自定义驱动/`.gitattributes` 驱动的仓库**：最保守，但会把"仓库用了 git-lfs 之类的正常 filter"一并拒掉，且判断本身又要先读配置（可用 `git config --list`，inert）。折中：本 ADR 选择"清空并继续"，仅在无法枚举时收紧。
6. **要求操作员 grant `git`**：`Analyze` 层级不要求 grant 是既有契约（doctor/只读富化全靠它），改成要求会打断 MCP/CLI 的默认只读体验，且 grant 的是"git 这个程序"，并不解决"git 去执行仓库指定的程序"。否决。

## 实施

行号为本提交后 `genesis/g1-implementation` 工作树的实际位置（基线 `a787877` 的行号见"背景"）。

- **环境允许列表上移**：新文件 `crates/codeforge-protocol/src/spawn.rs`（99 行）公开 `inherited_environment_allowlist()`，清单逐键搬自 verification 的私有实现；`crates/codeforge-protocol/src/lib.rs:19` 导出 `pub mod spawn`；`crates/codeforge-verification/src/lib.rs:15` 改为 `use codeforge_protocol::spawn::inherited_environment_allowlist;`，私有副本删除，`:68`/`:716` 两个调用点与清单内容不变。
- **`crates/codeforge-git/src/lib.rs`（基线 242 行 → 644 行）**：
  - `GUARD_ARGS`:27-47（决策 2 的十项）、`READ_ONLY_ARGS`:50、`DRIVER_PROPERTIES`:55-58；
  - `GitError::RepositoryProgramsUnenumerable(PathBuf)`:74；
  - `RepositoryPrograms`:109-156——`UNNEEDED`:115-118、`collect`:120-155 用 `git config --list --show-scope`，按 `split_once('\t')` 取作用点、只留 `local`、`BTreeSet` 去重排序；
  - `normalize_driver_key`:160-176（段名/键名小写、子段名原样、空子段返回 `None`）；
  - `GitInvocation`:178-198——argv 顺序固定为 加固前缀 → 只读项 → 逐驱动 `-c <key>=` → `-C <root>` → 子命令；
  - `ConfigureGit`:201-220（std 与 tokio 两份实现：`args` + `env_clear()` + 允许列表 + `stdin(null)`）；
  - `spawn_sync`:223-267——stdout/stderr 管道 + reader 线程 + 20 ms `try_wait` 轮询 + 到期 `kill()`，超时返回 `CommandFailed("git command timed out")`；
  - `single_line`:270、`branch_sync`:286、`head_sync`:291（`rev-parse` 家族，实测不转换内容，走 `UNNEEDED`）；
  - `worktree_dirty`:299-311——**先枚举驱动再跑 `status`**，枚举失败返回 `None`；
  - `GitRepository`:313-499——`discover`:320（先定根、再 `collect` 缓存进 `programs` 字段）、`is_clean`:360、`changed_files`:413、`diff`:448（追加 `--no-textconv`）、`require_enumerated_programs`:473 门住 `create_branch`:369 / `stage_paths`:376 / `commit`:395 / `push_branch`:406 / `is_clean`:360 / `changed_files`:413 / `diff`:448、异步 `run`:481；
  - 单测 5 条：`discovers_repository_and_lists_changes`:519、`guard_arguments_precede_the_subcommand`:537、`read_only_commands_ask_git_not_to_lock_the_index`:578、`only_repository_driver_keys_are_normalized_for_blanking`:595、`commands_that_convert_content_refuse_when_drivers_are_unknown`:610。
- **删掉的四处私有复制**：`codeforge-core/src/lib.rs` 的 `git_branch_sync`（现 `:232` 调 `codeforge_git::branch_sync`）、`codeforge-fleet/src/runner.rs` 的 `git_branch`/`git_commit`（现 `:373-374`、`:1417-1418`）、`codeforge-benchmark/src/lib.rs` 的 git 分支（现 `:6` 导入、`:127`/`:130` 调用；`command_output` 只留给 rustc/cargo）。生产代码里 `Command::new("git")` 只剩 `codeforge-git/src/lib.rs:232`（同步）与 `:481` 所在的 `run`（异步）两处，均经 `GitInvocation` + `ConfigureGit`；其余出现点都在 `#[cfg(test)]` 夹具或集成测试内（`core/src/context.rs:405` 是测试夹具的 `git init`）。
- **依赖**：`crates/codeforge-git/Cargo.toml:12` 加 `codeforge-protocol.workspace = true`；`crates/codeforge-benchmark/Cargo.toml:12` 加 `codeforge-git.workspace = true`；`Cargo.lock` 相应 +2 行。protocol 无内部依赖、git 无内部依赖 ⇒ 无环。
- **新集成测试**：`crates/codeforge-git/tests/spawn_hardening.rs`（248 行，`analyzing_a_repository_does_not_run_its_monitor_or_filters`、`a_pre_commit_hook_cannot_run_through_the_commit_path`）与 `crates/codeforge-git/tests/git_environment.rs`（92 行，`ambient_git_directory_cannot_redirect_the_probed_repository`）。夹具把仓库放在 `workspace/repo`、marker 放在同级的 `workspace/markers`，控制阶段的 marker 清理不会删掉仓库。

### 实施期间被测试逼出的一处返工（如实记录）

初版把模块级 `worktree_dirty` 与 `GitRepository::is_clean`/`changed_files` 当成"不转换内容"的只读查询，走 `UNNEEDED`（不逐驱动清空）且不设枚举门禁。`a_pre_commit_hook_cannot_run_through_the_commit_path` 在连续运行中 5 次失败 4 次（`worktree_dirty` 在加固提交后返回 `Some(true)`），据此定位：`status` **确实**会跑 `filter.<n>.clean`（背景 3 第一行的更正即来自同一测量），而夹具的 clean 命令只 `touch` 不 `cat`，转换结果为空 ⇒ 文件被当成已修改；同时这条路径也在**执行仓库指定的程序**，与决策 3 的 fail-closed 原则冲突。修法是让所有会转换内容的命令都先枚举驱动、枚举失败即拒绝（`worktree_dirty` 返回 `None`），并在两条集成测试里各加一条 marker 断言钉住该路径。返工后 `cargo test -p codeforge-git` 连续 6 次运行均 8 passed / 0 failed。

## 验证

1. **本机测量**（git 2.56.1.windows.2，夹具 `D:/temp/cf-pb07f/{f1,f2,f3}`、`D:/temp/cf-pb07g/{probe.sh,probe2.sh,hook.sh,drvprobe2}`）：
   - 零授权端到端：`codeforge impact <陌生仓库>` 执行了仓库 `core.fsmonitor` 命名的程序（背景 1 的现场样本）。
   - 通道矩阵（`probe2.sh`，每步先清 marker 再跑）：未加固 `status` → `[clean fsmonitor]`；未加固 `diff` → `[clean textconv]`；未加固 `add` → `[clean]`；未加固 `checkout` → smudge 通道；加固形状的 `status`/`diff`（固定前缀 + 逐驱动清空 + `--no-textconv`）→ `[]`，且 porcelain 文本与 diff 内容逐条相同（` M k.txt` / ` M w.flt` 仍可见）。
   - 枚举源：`git config --list --show-scope` 跟随 `include.path` 并把引入文件里的键标为 `local`；`--local --get-regexp` 两者都看不见（背景 5）。
   - `GIT_DIR` 重定向：`env -i … GIT_DIR=<f1>/.git git -C <f2> rev-parse HEAD` 返回 f1 的提交而非 f2 的（背景 6）。
   - 本机 `system` 作用点确有 `filter.lfs.{clean,smudge,process,required}`（Git for Windows 自带），故"保留宿主驱动"不是空谈（未验证 5 的残余即由此而来）。
   - `filter.<n>.process` 与 `diff.<n>.command`（`drvprobe2`，每步先清 marker）：`filter.f.process` **不是布尔开关而是程序说明符**——写成 `true` 时未加固 `git status` 直接把它当子进程拉起并失败（`error: could not read greeting from subprocess 'true'`，exit 128）；写成 `sh -c 'touch …; cat'` 时未加固 `status` 产出 process marker，未加固 `diff` 也产出 process marker（diff 同样跑 clean 族）。`diff.drv.command` 在**不带 `--ext-diff`** 的普通 `git diff` 上被执行（marker `difccmd`），而 `diff.drv.gui` 未被触发（只有 git-gui 用）。加固形状（清空 `process`/`required`/`command`/`gui`/`textconv`/`clean`）下 `status` 与 `diff` 均 exit 0、输出逐条正确、marker 为空 ⇒ 决策 3 的键集合既堵住了这两条通道，也没有把合法仓库弄坏。
2. **集成测试即活夹具证明**：两条加固测试都先跑未加固的控制调用并**断言 marker 必须出现**，再跑加固调用并断言 marker 不得出现；因此"加固后没有 marker"不可能空洞成立。`git_environment.rs` 同样先证明 `GIT_DIR` 能覆盖 `-C`，再证明加固后 `head_sync`/`branch_sync`/`worktree_dirty` 仍描述目标仓库。
3. **本机三门**（`stable-x86_64-pc-windows-gnu`，`--offline`，排除 `codeforge-desktop`；日志 `D:/temp/cf-pb07g/gates-{clippy,test2}.log`）：`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0（**0 warning**）；`cargo test --workspace` exit 0 —— **37 阶段 265 passed / 0 failed / 3 ignored**（基线 35 阶段 256/0/3，+9 条全部来自本单元：`codeforge-git` lib 1 → **5**、新增 `git_environment` **1**、新增 `spawn_hardening` **2**，`codeforge-protocol` lib 47 → **49**（`spawn.rs` 两条）；阶段 +2 即两个新集成测试二进制）。`cargo test -p codeforge-git` 单独连跑 6 次均 8 passed / 0 failed（返工后）。
4. **runner 三 job**（CI run `49566572930`，提交 `867c482`，日志 `D:/temp/cf-pb07i/ci-867c482.log`）：
   - `Rust 1.90 MSRV`（job `152620326986`）**success**；该 job 只跑 `cargo check --workspace --all-targets --locked`，不跑测试。
   - `ubuntu-latest`（job `152620327593`）**success**：26 个测试阶段 **262 passed / 0 failed**，本单新增的 `ambient_git_directory_cannot_redirect_the_probed_repository`、`a_pre_commit_hook_cannot_run_through_the_commit_path`、`analyzing_a_repository_does_not_run_its_monitor_or_filters` 均 ok。
   - `windows-latest`（job `152620327748`）**failure**：失败点不是加固逻辑，而是本单新增测试自己的一行路径拼写断言。`spawn_hardening.rs:180` 把 `GitRepository::discover` 返回的 root 与夹具 root 直接比较，而 git 的 `rev-parse --show-toplevel` 给出长名形式 `C:/Users/runneradmin/AppData/Local/Temp/.tmpgYJgm4/repo`、`tempfile::tempdir()` 在 runner 上给出 8.3 短名 `C:\Users\RUNNER~1\AppData\Local\Temp\.tmpgYJgm4\repo`——同一目录、字面不等。同 job 的 `a_pre_commit_hook_cannot_run_through_the_commit_path` 与 `ambient_git_directory_…` 均 ok。
   - **处置（源码侧，未改远端状态）**：改为两侧都经 `std::fs::canonicalize` 再比较（`spawn_hardening.rs:185`），因为 `discover` 的 root 本来就不是调用方的拼写。**生产侧无此缺陷**：`crates/codeforge-core/src/context.rs:283` 早已对 `repository.root()` 与入参 root 各自 `canonicalize` 后才做 `strip_prefix`。
   - **本机制造不出该差异**：本机 `D:\temp\user` 的 8.3 短名与长名相同（实测 `Scripting.FileSystemObject.GetFolder(...).ShortPath`），所以修复只能由 runner 复跑证明。本机复跑 `cargo test -p codeforge-git` 8 passed / 0 failed，三门全绿（fmt exit 0、clippy exit 0 且 0 warning、test exit 0，**37 阶段 269 passed / 0 failed / 3 ignored**，日志 `D:/temp/cf-pb07i/gates-{fmt,clippy,test}.log`）。
   - ubuntu 的 262 与本机 269 未逐条核对差额来源（平台门控用例与 windows job 提前失败都可能参与），且 ubuntu 结果**不得**当作 Windows 侧证据。

## 未验证 / 余项

1. `credential.helper` 的**执行**未取得样本：本机对不可达 http 远端时 git 在收到 401 之前不查询 helper，因此只证明了"清空后无差异"，没证明"不清空会执行"。仍照决策 2 清空（成本为零），但不得写成已验证的攻击。
2. unix 侧（CI ubuntu runner）只有单测层面的加固断言，git 版本与 Windows 侧不同；两侧各自的 `core.fsmonitor`/filter 行为差异未在真 unix 机器上人工复核。
3. `git switch -c`（`create_branch`）实测未触发 smudge，但那是"新建分支不重写工作区"的特例；`switch` 到已存在分支的恢复路径未覆盖（CodeForge 当前不调用）。
4. `submodule.recurse=false` 只关掉递归开关；真实子模块仓库的 `.gitmodules` 驱动链未构造样本。
5. **残余：仓库属性文件指派"宿主定义的驱动"**。只清空 `local` 链（决策 3），所以 `.gitattributes` 写 `*.bin filter=lfs` 仍会让宿主自己的 `filter.lfs.*` 程序跑起来。本机 `system` 作用点确实有 `filter.lfs.{clean,smudge,process,required}`（验证表 5），但那是 Git for Windows 自带配置，未构造"恶意仓库触发宿主驱动"的端到端证据 ⇒ 记为已知残余，交由 ADR-0019 的政策分级（`Execute` grant）覆盖。
6. `core.attributesFile=`（空值）在本机被 git 接受且未改变 `status` 输出，但只测了 Windows 侧；unix 侧的空值语义只有 CI 单测覆盖。
7. 政策分级（决策 7 登记的余项）与 `run()` 输出上限未做，故本 ADR **不**声称 git 路径已受 `PolicyEngine` 管辖。
8. **枚举快照的时间窗**：`GitRepository` 的驱动集合在 `discover` 时定格，之后对 `.git/config`（或其 `include.path` 引入文件）的改写不会被同一句柄的后续命令重新读到；即"discover 之后由另一进程写入的新驱动"不在清空集合内。未构造端到端样本，也未决定是否改为每次命令重新枚举（那会把只读路径的 spawn 数翻倍）。模块级 `worktree_dirty` 每次枚举，不存在这个窗口。
9. ~~**8.3 短名拼写修复尚无 runner 证据**~~ **已取得 runner 证据，本项闭合**：验证 4 的处置把 `spawn_hardening.rs` 的 root 断言改为按文件系统解析比较，随后 CI run `49572709300` @ `4ee7597` 的 `windows-latest`（job `152642288587`）**success**，`tests\spawn_hardening.rs` 在该 job 内实跑，其中 `analyzing_a_repository_does_not_run_its_monitor_or_filters`（含 `:185` 的断言）与 `a_pre_commit_hook_cannot_run_through_the_commit_path` 均 `... ok`，该阶段 `2 passed / 0 failed`；整个 windows 侧 26 阶段 **269 passed / 0 failed / 3 ignored**，与本机 GNU 工具链的 269 逐字相同（ubuntu 侧为 266；逐名比对为 windows 侧独有 9 条 `#[cfg(windows)]` 用例、ubuntu 侧独有 6 条 `#[cfg(unix)]` 用例，净差 3，两侧各有 3 条 ignored）。**但本机仍造不出短名差异**（实测 `D:\temp\user` 的 `ShortPath` 与 `Path` 相同），所以闭合的是"修复在 windows runner 上有效"，不是"该差异在本机可复现"；8.3 短名与长名并存的环境仍无本机样本。
