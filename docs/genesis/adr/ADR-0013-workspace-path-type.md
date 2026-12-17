# ADR-0013：工作区路径的受控类型（PB-07 第一、二阶段）

- 状态：**第一阶段已实施 + 第二阶段入口面部分已实施**（三门全绿，见"验证"；第一阶段的 Linux/Windows runner 结果已由 CI run 49333886448 补齐，**第二阶段的三条新测亦已由 CI run `49484728833` 在 windows-latest 与 ubuntu-latest 两侧复验为 `... ok`**）。第二阶段已收口 MCP 证据清单名与 fleet 证据目录 id，spawn 面已交由 [ADR-0014](ADR-0014-spawn-policy-root.md) 落地（缺根即拒 + `cwd` 包含判定，决策 8 列为 PB-07c 的那部分），CLI 信号仍列为 PB-07d；初稿中"transform 不依赖 workspace"的错误前提已在决策 1 内当场更正并留痕，决策 4 关于"调用方必须同形态传根"的假设已由第二阶段的 `bind` 实现更正。
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `38ec8ad`
- 关联：[SECURITY_MODEL.md](../SECURITY_MODEL.md) §PB-07（"所有读写 API 必须接受 `WorkspacePath` 类型，不接受裸 `Path`"）、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) PB-07 行（pending）、[RISKS.md](../RISKS.md) R-05/R-09/R-14、[ADR-0004](ADR-0004-security-model.md)、[ADR-0010](ADR-0010-evidence-export-correlation.md) 决策 3、[ADR-0006](ADR-0006-trusted-authorization-sources.md)

## 背景

PB-07 的目标不是"再多一处校验"，而是让**普通路径值无法到达汇点**。逐条核对后确认现状（本轮实测，非推断）：

| 事实 | 证据 |
|---|---|
| 边界 crate 只有三个消费者 | `grep -rn "codeforge-workspace" --include=Cargo.toml` → 仅 `codeforge-core`/`codeforge-mcp`/`codeforge-transform`。**CLI、fleet、desktop、protocol、verification、baseline、benchmark、diagnostics、git 都不依赖它**——这些面不是"绕过边界"，而是从未有边界 |
| 校验结果在类型上不可区分 | `resolve_checked` 声明为 `-> Result<PathBuf, WorkspaceError>`（`crates/codeforge-workspace/src/lib.rs:230-248`）。已校验与未校验都是 `PathBuf`，下游 `fs::write`/`Command::current_dir` 无从判断 |
| 边界判定有 **6 份实现** | ①`workspace::strip_prefix_components`（`lib.rs:307`）②`transform::path_starts_with`（`codeforge-transform/src/lib.rs:518`）③`core::context::read_source` 的 `path.starts_with(root)`（`codeforge-core/src/context.rs:308`）④`fleet::config::repositories` 的 `canonical.starts_with(...)`（`codeforge-fleet/src/config.rs:117`）⑤`protocol::path::path_within`（`codeforge-protocol/src/path.rs:57`，唯一逐组件 + Windows 大小写不敏感 + 见 `..` 即判界外的一份）⑥`fleet::runner::replace_paths` 的 `path.is_absolute() && path.starts_with(source_root)` 配 `strip_prefix(source_root).unwrap_or(path)`（`codeforge-fleet/src/runner.rs:1331-1345`）。**只有 ⑤ 被 `policy.rs:218/:226` 使用**，路径读写面与沙箱改写面一处都没用 |
| ②③④⑥ 用的 `Path::starts_with` 不是安全判定 | 它逐组件比较但 **区分大小写**，且 `E:\ws\..\evil`.starts_with(`E:\ws`) 为**真**（`..` 只是普通组件）。当前 ③④ 都先 `canonicalize` 再比较，所以今天不构成活逃逸；风险是"顺序耦合"：一旦 canonicalize 被跳过或失败回落，判定静默变宽 |
| ⑥ 的两个缺陷是**可观察**的，不只是顺序耦合 | 沙箱改写决定适配器命令参数指向副本还是指向工作树：大小写不同的同一仓库拼写（Windows 上 `%TMP%`/脚本参数常见）不改写 ⇒ 格式化器直接改**实仓**，而事后 diff 只走沙箱树，变更被静默丢弃；参数含 `..` 时被改写成 `<sandbox>\..\x` ⇒ **从沙箱里逃逸出去**写实仓或写仓库外。另有 `unwrap_or(path)` 回落：strip 失败时把整个绝对路径当相对尾巴 join，Windows 上绝对路径 join 会顶掉基目录，结果又回到实仓路径 |
| 边界 crate 自带任意路径读原语 | `pub fn hash_file(impl AsRef<Path>)`（`lib.rs:289`）、`pub fn detect_languages(impl AsRef<Path>)`（`lib.rs:341`）；`grep -rn "hash_file\|detect_languages" crates --include=*.rs` 除定义处外**零命中**——公开的、无人使用的、无边界读取面 |
| 锁的获取本身不做边界校验 | `WorkspaceLock::acquire(workspace_root: &Path)`（`artifact.rs:45-48`）直接 `join(".codeforge/workspace.lock")` 并 `create_dir_all`，可在任意目录落锁文件；调用者 = `write_artifact`（`artifact.rs:117`）与 `transform::acquire_lock`（`codeforge-transform/src/lib.rs:441-444`，transform 用到 workspace 的**仅此一处**） |
| 反序列化可达路径，但不在边界 crate | `codeforge-workspace` 无任何 serde derive（`grep -n "Serialize\|Deserialize\|serde" crates/codeforge-workspace/src/*.rs` 零命中，`Cargo.toml:13` 的 `serde` 是未使用依赖）。真正的 serde 路径面在 `codeforge-protocol/src/lib.rs`：`Diagnostic.file:576`、`FileEdit.file:731`、`Transformation.files:742`、`FilePatch.file:785`、`EngineMetadata.executable:1250`、`WorkspaceSummary.root:1314`、`ProjectProfile.root:1346`、`ToolchainEntry.path:1386`、`BaselineEntry.path:1418`、`BaselineComparisonEntry.path:1459`、`EvidenceBundle.repository:1485`/`report_dir:1500`、`RepoRunSummary.path:1536`/`report_path:1551`、`FleetRunSummary.report_dir:1573`、`TransactionFile.path:1698`——全部 pub 字段、无构造门禁、无 `FromStr` |
| 磁盘 JSON 直接决定写目标 | `.codeforge/history/*.json` → `serde_json::from_slice::<TransactionRecord>`（transform `:321`、`:413`）→ `undo` 复核后用该记录的 `path` 作 `fs::write` 目标（`:287` → `:296`）。复核走 ②（**不是** `resolve_checked`）。`TransactionFile.path` 记**相对**路径（`:208-216` 取 `file.relative_path`）；`v1.1.1` 同形，但其 `strip_prefix` 失败时回落成绝对路径（`git show v1.1.1:crates/codeforge-transform/src/lib.rs` 的 `:119-122`）⇒ 历史里可能出现绝对 `path` |
| 磁盘 JSON 也决定读目标 | 证据清单 `artifacts[].name` → `std::fs::read(evidence_dir.join(name))`（`codeforge-mcp/src/tools.rs:1836`，`name` 取自 `serde_json::from_str::<Value>` 的字段，join 前无绝对/`..` 过滤）；`evidence_dir = root.join(".codeforge").join("evidence")`（`:1224`）在管理器之外拼接 |
| 每个工具的 `root` 只做 `canonicalize + is_dir` | `fn root_arg(arguments: &Value) -> Result<PathBuf, ToolError>`（`tools.rs:1941-1956`）⇒ 机器上任意目录都能成为一个"工作区" |
| fleet 的写根可被参数替换 | `report_root(override_dir)` 在给出覆盖目录时**原样采用**（`codeforge-fleet/src/config.rs:141-151`）；`runner.rs:136-140` `create_dir_all` 后写 `run.json`/`tasks.json`/证据束（`evidence.rs:61-129`，`EvidenceWriter { root: PathBuf }` 全程不用 `write_artifact`）；`FleetCache` 从 `<report_root>/cache.json` 反序列化出 `RepoRunSummary{path, report_path}` 与 `EvidenceBundle{repository, report_dir}`（`cache.rs:44-62`）且不复校 |
| 授权判定只存在于 MCP 层 | `grep -nE "Authorization|PolicyEngine|require\(" crates/codeforge-cli crates/codeforge-fleet apps/desktop/src-tauri/src` → 无命中。桌面 `open_workspace(path: PathBuf)`（`apps/desktop/src-tauri/src/lib.rs:46-50`）、`run_fleet(config_path: PathBuf)`（`:191-206`）、baseline 读写（`:234-243`）继承 CLI 形态的无边界路径处理 |
| 取消在 CLI 侧没有来源 | 全仓 `grep -rn "SIGINT\|ctrl_c\|signal" crates/codeforge-cli/src crates/codeforge-mcp/src` 零命中；根 `Cargo.toml:44` 的 tokio features 为 `["fs","io-util","macros","process","rt-multi-thread","sync","time"]`，无 `signal`。CN-01…CN-04 的贯穿只覆盖 MCP 的 `notifications/cancelled`，`codeforge benchmark/verify/apply` 被 Ctrl-C 时不产生 `reason:"cancelled"` 记录 |

## 决策

1. **类型放 `codeforge-protocol::path`，不放 `codeforge-workspace`。** 与保留设备名检测器（`path.rs:20`）、`path_within`（`:57`）、策略引擎（`policy.rs`）同一处，理由是**可达性**而非隔离性：`[DEPENDENCY_GRAPH.md](../DEPENDENCY_GRAPH.md)` 的分层表把 `workspace` 定为 L1，把 `fleet` 的允许依赖限定为"`agent` + L0"，把 `protocol` 定为所有 crate 都可依赖的 L0。类型放 workspace，则 fleet/CLI/桌面要命名一个"已绑定路径"就得新增一条指向 L1 实现 crate 的依赖边（fleet 那条还被分层表明文禁止），或复制一份类型——复制即第 7 份边界实现；放 protocol 则**现有依赖已覆盖 14 个成员中的 12 个**（`cargo metadata --no-deps` 实测，缺的只有 `codeforge-protocol` 自身与 `codeforge-git`），且边界算法与类型不分家。
   - 诚实更正：本 ADR 初稿写的是"`codeforge-transform` 不依赖 `codeforge-workspace`"，**该前提是错的**。`crates/codeforge-transform/Cargo.toml:13` 有 `codeforge-workspace.workspace = true`，用于 `WorkspaceLock::acquire` 与 `WorkspaceError` 映射（`codeforge-transform/src/lib.rs:455-464`）。分层表也允许 `transform`（L3）依赖 L1，所以这条边合法。结论不变，理由换成上面那条可达性论证。

2. **`WorkspacePath` 只有一个构造入口**：`WorkspacePath::bind(root, candidate) -> Result<Self, PathBoundary>`，内部顺序即今天 `resolve_checked` 的顺序——保留名拒绝 → 相对则拼根 → `canonicalize`（失败记 `Unresolvable`）→ `path_within` 复核 → 记录三元组 `(root, absolute, relative)`。**不新写第二套边界算法**：包含判定复用 ⑤，相对形式复用把 `strip_prefix_components` 上移得到的 `relative_within`（同一份逐组件 + Windows 大小写不敏感实现同时替换 ①②⑥ 的"判定 + 剥离"配对）。

3. **不提供 `From<PathBuf>`、`FromStr`、`Deserialize`、公开字段、`Deref<Target = Path>`**；提供 `absolute()`/`relative()`/`root()` 访问器与 `Clone/Debug/PartialEq/Eq/Hash`。理由：`Deref` 会让 `wp.join("x")` 重新产出一个裸 `PathBuf`，"不可伪造"就退化成约定。诚实边界：调用方仍可对 `absolute()` 做 `join`，所以本轮保证的是**写/锁/undo 汇点只接受 `WorkspacePath`**，而不是"所有裸路径都消失"——后者要等 PB-07b 把入口面（`FileRecord.path`、`files_for_language`、`root_arg`、清单 `name`）一并收敛。

4. **尚不存在的目标另走 `bind_pending(root, &RelativePath)`**：只做词法与保留名校验并拼根，**不 `canonicalize`**——新工件路径 canonicalize 必失败，用它做门禁会把正常写出变成拒绝。其安全性依赖写点既有的链接祖先走查（`artifact.rs:173`）+ `create_new` + 回读比对 + rename 序列；**ADR-0010 记下的 TOCTOU 窗口不因引入类型而闭合**，本文档与验收都不得声称"竞态已处理"。

5. **`RelativePath` 承担"来自不可信文本"这一段**：`parse` 拒绝含任一 `..` 的路径、带 `RootDir`/`Prefix` 的绝对路径、归一化后为空的路径、含 NUL 的组件，以及在 **Windows 上**含 `:` 的组件与保留设备名。**`.` 按归一化处理而不是拒绝**：`Path::components` 本就丢弃内部 `.`，故前导 `.` 同样跳过——`./noisy.json` 与 `sub/./noisy.json` 都得到规范形式。理由：`.` 不是穿越，拒绝它只会把既有清单/历史里合法的拼写变成失败，换不来任何边界。
   - **Windows 专属规则不得外溢到 unix**：保留名与 `:` 检测在 unix 上编译期即为放行（`enforce_reserved_names` 的 `#[cfg(windows)]` 分支 + `parse` 里 `cfg!(windows)` 的冒号判定），否则 `CON`、`com1.c`、`a:b` 这些 unix 上的普通文件名会被无故拒绝。测试 `relative_path_keeps_unix_legal_names_on_unix`（`#[cfg(not(windows))]`）与 `relative_path_rejects_reserved_names_and_colons_on_windows`（`#[cfg(windows)]`）把这条例失分别钉在各自主机上。
   - **serde 是透明的，但不是通道**：`Serialize` 输出 `to_pathbuf().to_string_lossy()`，`Deserialize` 走 `String → parse`，所以磁盘与线格式**逐字不变**，而 `"../outside"` 这类文本**反序列化即失败**——反序列化无法铸造一个绕过约束的 `RelativePath`（`relative_path_round_trips_as_the_plain_string` 同时钉住格式与拒绝）。

6. **本轮不改 `codeforge-protocol` 契约类型的字段类型**（`Diagnostic.file`、`TransactionFile.path`、`BaselineEntry.path` 等仍为 `PathBuf`），改为在**汇点**要求 `&WorkspacePath`。理由与反证：把 15 个 serde 类型换成强类型会让既有历史/缓存/证据束文件在新版本下加载失败，需要一次性升级命令——那是数据迁移决策，与"普通路径不能绕过约束"可以分离；且汇点收口后，旧文件里的绝对 `path` 仍能用（bind 成功即在界内），只是再也无法不经 bind 抵达 `fs::write`。**保持 `undo_rejects_history_pointing_outside_workspace`（`codeforge-transform/src/lib.rs:643`）原样表达伪造**：它靠 `TransactionFile.path` 可被 serde 改写来构造攻击样本，若字段类型变更使它无法表达，就必须改构造方式（写文件）而**不是删样本**（AGENTS.md 禁止移除失败样本）。

7. **本轮收口的汇点**（顺序即实现顺序）：
   - `WorkspaceManager::resolve_checked` 返回 `WorkspacePath`；新增 `WorkspaceManager::bind()` 作为唯一"进入界内"入口。`root()` 仍返回 `&Path`（对外兼容）。
   - `WorkspaceManager::write_artifact` 返回 `WrittenArtifact { path: WorkspacePath, relative_path: PathBuf, … }`；内部 temp/rename 只用 `.absolute()`。
   - `WorkspaceLock::acquire` 改收 `&WorkspacePath`（根形态），不再接受任意 `&Path`；两个调用点（`artifact.rs:117`、`transform:444`）先 bind。**这是 pub API 破坏性变更**，须记入 `MIGRATION_NOTES.md` §3。
   - `transform::resolve_and_validate` 返回 `WorkspacePath`，`PreparedFile.path: WorkspacePath`；构造点仅 transform 内部 4 处（`grep "PreparedFile {\|PreparedChange {" crates --include=*.rs` = 4，全在 `codeforge-transform/src/lib.rs:58/68/145/167`），core/fleet/mcp/desktop 只把它当不透明值传递 ⇒ 变更面可控。
   - 删除 `hash_file`/`detect_languages` 的 `pub` 导出（零调用者）与 workspace 的未使用 `serde` 依赖。
   - `core/context.rs:308`、`fleet/config.rs:117` 的 `starts_with` 换成 `path_within`；`fleet/runner.rs` 的 `replace_paths` 改由 `relative_within` 同时给出判定与尾巴 ⇒ 六份实现收敛为 protocol 内的同源两份（⑤ `path_within` + 其上移的 `relative_within`），③④⑥消失。
   - 新增 MCP 错误映射臂：`WorkspaceError::InvalidRelative`（"这个目标无法为文件命名"）显式落 `CF_PATH_ESCAPE`/Denied，而不是继续掉进 `other => ToolError::internal`（`crates/codeforge-mcp/src/tools.rs:2018`）。这是一处**行为收紧**：空串/`.` 一类目标原先报 `CF_NOT_REGULAR_FILE`，现在报 `CF_PATH_ESCAPE`，须记入 `MIGRATION_NOTES.md` §2。

8. **分阶段推进，本 ADR 只覆盖第一阶段**：
   - **PB-07b 入口面**：`root_arg` 的目录必须同时是一个可信 grant 目标（`Authorization` 已有 `Grant::applies_to`，缺的是把结果类型化）；清单 `artifacts[].name` 改为 `RelativePath::parse` 后才 join；fleet `--report-dir` 与 `cache.json` 里的路径复校；桌面 `open_workspace`/`run_fleet` 走同一 bind。本轮审计顺带记下 **`strip_prefix` 词法剥离失败的三种回落**，它们不是包含判定，但都会把"界外/大小写不同"变成静默的错误拼写：`unwrap_or(原路径)` 直接留绝对路径 5 处（`codeforge-baseline/src/lib.rs:740`、`codeforge-fleet/src/detect.rs:340`、`runner.rs:190/:1205/:1322`；`runner.rs` 内第 6 处即 `replace_paths` 的尾巴，本轮已随 ⑥ 收口）、失败即静默跳过 2 处（`codeforge-core/src/context.rs:287`、`sandbox.rs:57`）、回落成 basename 1 处（`codeforge-fleet/src/doctor.rs:143`）。`codeforge-core/src/external.rs:297` 是 `map_err` 失败即拒（属 PB-08 的 URI 相对拼写问题，不是这组）。
   - **PB-07c spawn 绑定**：把 `codeforge-verification/src/lib.rs:338` 的 `if let Some(root) = &spec.policy_root` 改成**无 policy root 即拒绝**（默认拒绝，与 `Execute`/`Write` 一致），再逐个补齐未绑定构造点：`core::benchmark_command`（`lib.rs:1000-1030`，CLI `benchmark` 与桌面 `benchmark` 正走此路）、`fleet/tools.rs:67-74` 适配器命令、`fleet/doctor.rs:94/:122` 探测、`fleet/pr.rs:132/:158` 的 `gh pr create/list`（属**网络发布动作**，应要求 `Publish` 而非 `Execute`），以及 8 处裸 `Command::new` 中的 git 面（`codeforge-git/src/lib.rs:58/:186`、`core:1417`、`fleet/runner.rs:1391/:1404`、`benchmark:144-148`）。
   - **PB-07d CLI 取消源**：根 tokio features 加 `signal`，CLI 装 `ctrl_c` 监听并触发 `CancellationToken`，使 Ctrl-C 走"终止进程树 + 记 `reason:"cancelled"`"而非裸终止。
   - 顺序理由：先有不可伪造的类型，入口面与 spawn 面的绑定才有落点；反过来先改 sink 会逼同一提交里重写四个 crate 的入口，失去可评审性。

9. **CLI `benchmark`/fleet 沙箱的"操作者授权"口径保持不变但需缩小**：`EXECUTION_STATE.md` §5 第 5 项记录了"交互式入口视作操作者授权"。本 ADR 不推翻它，但明确它**只覆盖操作者亲手指定的目录**，不覆盖仓库内容决定的路径（`.codeforge.toml` 的 `cwd` 已有过滤，`fleet.toml` 的 `workspace_root`/`report_dir`、历史 JSON、缓存 JSON、清单 `name` 属仓库内容 ⇒ 必须走 bind）。

10. **第二阶段（PB-07b 入口面）已落地部分**：
    - **证据清单 `artifacts[].name`**（提交 `34c7a2d`）：`recheck_previous_manifest` 先 `WorkspacePath::bind(evidence_dir, name)` 再读，界外 / 保留名 / 无法解析都记为 `"error": "unusable artifact name: …"` 的 mismatch 而**不是**一次读取。改前是 `evidence_dir.join(name)`：清单是磁盘上的仓库内容而非调用方参数，于是一个字符串就成了"该进程可达任意路径"的哈希与存在性探针（`..` 向上、绝对拼写整条替换根）。新测 `manifest_artifact_names_cannot_reach_outside_the_evidence_directory` 钉住三件事：两种越界拼写各出一条 mismatch、**两条都不带 `found` 字段**（证明界外文件没被读过）、界内工件仍然零 mismatch。
    - **fleet 证据目录 id**：`EvidenceWriter::write` 把 `input.id` 先过 `RelativePath::parse` 再 `bind_pending`——id 由 `run_id` 与仓库名拼成，而仓库名在目录名非 UTF-8 时回落成配置原文，`join` 遇到绝对原文会**丢弃报告根**。配套把 `config.rs` 的回落值由"配置原文"改成"配置末段组件"，从源头去掉分隔符注入。`FleetError` 新增 `EvidencePathRejected { id, reason }`，即**第 7 项对外破坏**（非穷举匹配的消费者会编译失败）。
    - **`bind` 必须解析根**（与上一条同一提交，且由上一条的测试暴露）：见决策 4 的更正说明——第一阶段实现只在候选路径上 `canonicalize`，根用调用方原样，于是 Windows 上 plain 根 + verbatim 目标被判为界外，**每条正常路径都会被拒**；这不是收紧而是功能破坏，且在任何日志里都表现得像"边界在工作"。
    - **已复核、本轮无需改动的入口**（记下来以免重复审计）：授权比对两侧同为 canonical（`policy.rs:180`、`:377`、`:710`，`canonical_root` 定义在 `:813`，环境变量 grant 在 `:932` 也走它）；`root_arg`（`tools.rs:1964`）自己 canonicalize；`--report-dir` 只存在于 `FleetRunOptions`（`runner.rs:65`）而 fleet 配置无同名字段 ⇒ 属操作者参数而非内容驱动写点；`cache.json` 读回的 summary 在 `runner.rs:220-223` 仅被改 `message` 后返回，其 `path` / `report_path` / `evidence.report_dir` 不参与后续 I/O；桌面 `open_workspace` 得到的 `engine.root()` 已是 canonical（`core/src/lib.rs:171`），`run_fleet` 钉死 `dry_run = true` / `apply = false` / `open_pr = false`。
    - **仍未闭合**（不得计入 PB-07b 完成）：`fleet.toml` 的 `workspace_root` 仍由文件内容决定报告写到哪棵目录树——按决策 9 的口径它与 CLI 同属操作者指定的配置文件，真要收紧需要先有覆盖 fleet 的 grant 类型，归 PB-07c；~~`EvidenceWriter::latest()` 仍跟随目录项里的符号链接（读侧，非写侧）~~ **已收口（2026-12-16，PB-07b 读侧）**：`latest()` 现以 `DirEntry::file_type().is_symlink()`（不跟随链接）拒绝符号链接目录项，故不会再返回证据根并未真正包含的界外路径；**本机无法建真实符号链接验证**（Windows 建链接需管理员，os error 1314），符号链接拒绝路径须由 unix runner 用真实 symlink 复验，既有 `latest_uses_modification_time_not_lexical_order`（只用真实目录）仍绿；决策 8 列的 8 处 `strip_prefix` 词法回落已逐一审计（决策 11）：7 处为恒等剥离或展示/作用域用途、无需改动，1 处（`baseline` 指纹读源）构成读取预言机、已收口。

11. **`strip_prefix` 词法回落审计（PB-07c 收尾，2026-12-16）**：决策 8 列出的 8 处逐一定性。只有 `baseline` 指纹一处构成边界风险并已收口；其余 7 处是词法恒等剥离或展示/作用域用途，记录如下以免重复审计：
    - **恒等剥离（4 处，无需改动）**：`core/src/sandbox.rs:57`（`copy_workspace`）、`fleet/src/runner.rs` 的 `changed_files`（:1247）与 `workspace_files`（:1364）、`fleet/src/detect.rs:340`（`collect_files`）都对 `WalkDir`/`WalkBuilder` **自己的根**做 `strip_prefix`。遍历器产出的 `entry.path()` 恒以该根为词法前缀，剥离不会失败，`unwrap_or`/`continue` 回落不可达，故不构成"界外变静默错误拼写"；detect 的 `relative` 只用于排除目录过滤，真正 push 的是 `entry.path()`。
    - **展示/标识（2 处，无需改动）**：`fleet/src/doctor.rs:157`（`normalize_executable_path`，调用点 :47）把工具描述符里的可执行路径规整成 doctor 报告展示串，basename 回落对展示安全、不触发读写；`runner.rs:191` 的 task_id 把 `repository.path` 对 `resolved_workspace_root` 剥离作标识串拼进哈希，回落保留绝对路径只影响 task_id 稳定性，不构成边界。
    - **预期作用域收窄（1 处，无需改动）**：`core/src/context.rs:287`（`impact_changed`）把 git 仓库相对路径对**分析根**（可异于仓库根）剥离，界外变更被排除是有意的作用域收窄而非缺陷；两侧均已 canonicalize（:282 `root`、:283 `repository_root`），剥离不会因大小写或符号链接 spuriously 失败。
    - **边界风险（1 处，已收口）**：`baseline/src/lib.rs` 的 `fingerprint_diagnostic`（:691）经 `relative_path`（:740）派生 `diagnostic.file` 的相对形态后**读源**。风险在读侧：`diagnostic.file` 是不可信工具输出——决策 6 保持其为无类型 `PathBuf`（serde 可改写），`external: true` 时来自外部扫描器的 SARIF/URI——一个工作区外的绝对拼写或 `..` 相对拼写会让 `read_to_string` 读到界外文件，并把其内容哈希（`context_hash`）与 `source_context` 写进基线指纹，构成**文件读取预言机**（基线只消费本地 review 诊断、不经 MCP/桌面线格式，但外部工具输出仍是数据）。收口：读源前对 `repository_root` 与候选路径各自 `canonicalize`，再用 `codeforge_protocol::path::path_within` 证明包含；界外或无法解析即 `source = None`，指纹只从 `path`/`rule_id`/`message` 派生。`relative_path` 的 `path` 标签派生**保持不变**——它记录工具已上报的拼写、属数据而非新增暴露，改用 `relative_within` 会 churn 既有 `path_key`/`exact` 指纹而收益仅是 cosmetic，故不动。新测 `fingerprint_does_not_read_source_outside_the_repository_root` 钉住：绝对界外与 `..` 界外两种拼写的 `context_hash`/`structural` 均与"文件不存在"基线相同（证明未被读），而界内同内容文件仍被读（`context_hash` 不同于空上下文）。

## 后果

- `codeforge-protocol` 成为路径边界的唯一算法所有者；`resolve_checked`/`resolve_and_validate` 的返回类型变更波及 core/mcp/transform 的调用点（`FileRecord.path` 一类仍是 `PathBuf`，本轮不动）。
- 对外破坏性变更共 **6 项**，全部进 `MIGRATION_NOTES.md` §3：`WorkspaceLock::acquire(&Path)` → `acquire(&WorkspacePath)`；`WorkspaceManager::resolve_checked` 返回 `WorkspacePath`；`WrittenArtifact.path: PathBuf` → `WorkspacePath`；`PreparedFile.path: PathBuf` → `WorkspacePath`；`hash_file`/`detect_languages` 取消导出；`WorkspaceError` 新增 `InvalidRelative` 变体（非穷举匹配的外部消费者会编译失败，这是有意为之）。已发布 rc.4 资产不受影响，`rc.5` 起生效。
- 行为收紧 **1 项**进 `MIGRATION_NOTES.md` §2：空串/`.` 一类"无法为文件命名"的目标，MCP 错误码由 `CF_NOT_REGULAR_FILE` 变为 `CF_PATH_ESCAPE`。
- 磁盘格式与 MCP 线格式**不变**：`WrittenArtifact.relative_path`、`portable_relative(...)`、清单字段与 `path` 序列化都保持现有形状；`undo_rejects_history_pointing_outside_workspace` 的伪造通道仍然存在（并仍被拒绝）。
- 本轮**不**减少"裸路径可读"的面积（D3 已说明），也**不**闭合 TOCTOU；两者分别是 PB-07b 与 ADR-0010 未验证项。

## 替代方案

| 方案 | 处置 |
|---|---|
| 类型放 `codeforge-workspace` | **否决**：`workspace` 是 L1 实现 crate，而 `fleet` 的允许依赖被分层表限定为"`agent` + L0"；把类型放那里，fleet/CLI/桌面要么新增一条指向 L1 的依赖边，要么复制类型——复制即第 7 份边界实现（见决策 1 的更正） |
| 直接把 protocol 的 15 个 `PathBuf` 字段换成强类型 | **推迟到独立决策**：会让既有历史/缓存/证据束文件加载失败，需要迁移命令与兼容测试（决策 6） |
| 用 clippy/lint 约定禁止 `PathBuf` 参数 | **否决**：约定不是编译期约束，且五份边界实现照样并存，PB-07 的验收口径明确要"类型层面约束" |
| `WorkspacePath` 实现 `Deref<Target = Path>` | **否决**：`join` 立刻产出裸 `PathBuf`，不可伪造性退化为自觉 |
| 用 `bind` 同时服务"已存在"与"新建"目标（内部一律 canonicalize） | **否决**：新建工件路径 canonicalize 必失败，会把 `write_artifact` 的正常路径变成拒绝；故拆 `bind`/`bind_pending`（决策 4） |
| 一个提交做完路径 + 入口 + spawn + 信号 | **否决**：spawn 绑定会翻转 CLI `benchmark`、fleet 适配器与 `gh pr` 的成功路径（现在无门禁即可执行），需要独立验收与迁移说明，混在一起不可评审 |
| 保留 `hash_file`/`detect_languages` 并加边界参数 | **否决**：零调用者，加参数等于为一个不存在的消费者扩面；直接摘除 |

## 验证

| 条件 | 证据 | 状态 |
|---|---|---|
| 边界算法合一 | 改后 `path_within`/`relative_within` 的全部调用点：`core/context.rs:308`、`fleet/config.rs:117`、`fleet/runner.rs:replace_paths`、`workspace/src/lib.rs`（3 处 `relative_within`）、`workspace/src/artifact.rs`（2 处）、`protocol/src/policy.rs`（3 + 1 `path_might_be_within`）。①②⑥ 的定义已从源码消失（`grep -rn "strip_prefix_components\|fn path_starts_with\|path.starts_with(source_root)" crates` 零命中）。剩余 `starts_with` 命中全是**字符串前缀过滤**（`tests/` 目录名、`--output=`、分支前缀、include/exclude 选择器），不是包含判定 | done（本机 windows-gnu） |
| 类型不可伪造 | `path.rs` 的 impl 清单：`RelativePath` = 内在方法 + `Debug`/`Display`/`Serialize`/`Deserialize`（后者内部走 `parse`）；`WorkspacePath`（`:359`）只有内在 impl，字段全私有，`grep -n "Deref\|impl From<\|FromStr" path.rs` 仅命中两行**文档注释**（`:354/:355`），无实现 | done |
| 汇点只收类型 | `codeforge-transform/src/lib.rs` 生产侧 4 处 `fs::write`（`:253/:284/:309/:313`）全部取自 `WorkspacePath::absolute()`；`undo` 的目标在读取前先 bind（`:296`）；`WorkspaceLock::acquire` 形参为 `&WorkspacePath`；`write_artifact` 的 temp/rename 只用 `.absolute()` | done |
| 现有拒绝仍成立 | 未删改任何断言。为类型适配而改形的既有测试只有 3 处取路径的写法（workspace `resolved.absolute()`、`fs::read(first.path.absolute())`、transform `acquire_lock(&manager.root)`）；边界样本 `undo_rejects_history_pointing_outside_workspace`、`preview_rejects_reserved_device_name_on_windows`、workspace 的 6 条 `write_artifact_rejects_*` 全部原样通过 | done |
| 磁盘/线格式不变 | `git diff --stat crates/codeforge-protocol/src/lib.rs` 为空 ⇒ 15 个 serde 契约类型一字未动；`RelativePath` 的序列化形式由 `relative_path_round_trips_as_the_plain_string` 钉住（与 `PathBuf` 的 `to_string_lossy` 逐字相同）；MCP 侧 `evidence_export_records_workspace_relative_paths_portable`、`evidence_export_path_writes_are_content_addressed_and_idempotent` 仍绿 | done（论证见"未验证"第 5 条） |
| fleet 沙箱改写面 | 新增 `replace_paths_only_rewrites_arguments_inside_the_repository`（相对参数/仓库根本身/同前缀兄弟目录/含 `..` 的参数一律不改写）与 `replace_paths_matches_a_differently_cased_windows_spelling`（`#[cfg(windows)]`，大小写不同仍改写）；fleet 由 13 → 15 条 | done（本机 windows-gnu） |
| 桌面面类型兼容 | `cargo check -p codeforge-desktop --offline` Finished（2m30s，仅遗留的 `tracing-subscriber` 未使用告警）；桌面只持有 `PreparedChange` 与 `file.relative_path`（`apps/desktop/src-tauri/src/lib.rs:104`），不触碰变更后的字段类型 | done（类型层，非打包） |
| MCP 错误映射 | `workspace_error` 新增 `InvalidRelative → CF_PATH_ESCAPE/Denied` 臂，置于 `other => internal` 兜底之前 | done |
| 三门复验 | `cargo fmt --all -- --check` 无输出；`cargo clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings` Finished（零告警）；`cargo test --workspace --exclude codeforge-desktop --offline` = **35 个测试阶段、238 passed / 0 failed / 3 ignored**（基线 227 + 新增 11：protocol 7、workspace 2、fleet 2） | done（本机 windows-gnu） |
| 真机 runner 复验（第一阶段） | CI run 49333886448（commit `9252caf`，CI / Security / CodeQL / GLib 四流全 success）。**windows-latest** 作业 `151810234897` 日志：`relative_path_rejects_reserved_names_and_colons_on_windows`、`replace_paths_matches_a_differently_cased_windows_spelling`、`preview_rejects_reserved_device_name_on_windows`、`resolve_rejects_reserved_device_name_on_windows`、`relative_is_case_insensitive_on_windows` 全 ok，24 阶段 **238 passed / 0 failed**。**ubuntu-latest** 作业 `151810234532` 日志：`relative_path_keeps_unix_legal_names_on_unix`、`preview_rejects_symlink_escape`、`rejects_symlink_escape_from_workspace`、`bind_requires_an_existing_target_inside_the_root` 全 ok，24 阶段 **235 passed / 0 failed** | done（Linux + Windows runner 各自跑了自己那侧的测） |
| 清单名不再选择读取目标（第二阶段） | 新测 `manifest_artifact_names_cannot_reach_outside_the_evidence_directory`（mcp 由 63 → 64 条）：`../secret.txt` 与真实存在的绝对拼写各出一条 `unusable artifact name` mismatch 且**无 `found` 字段**，界内工件零 mismatch，`bundle_hash` 回读仍为 `b1` | done（本机 windows-gnu + **真机复验**：CI run `49484728833` @ `c9e1710` 的 windows-latest `152336539874` 与 ubuntu-latest `152336539380` 两侧均 `... ok`） |
| 根拼写不再是调用方的义务（第二阶段） | protocol 新测 `binding_resolves_a_root_the_caller_spelled_plainly`（37 → 38 条）：plain 根与 canonical 根绑定出**同一个** `WorkspacePath`，`root()` 返回解析后的根，`../outside.txt` 仍 `Outside`。该测同时是 fleet 侧改动的必要性证明——第一阶段的 `bind` 在 plain 根下会拒绝界内工件 | done（本机 GNU + runner 两侧 `... ok`） |
| fleet 报告根不可越（第二阶段） | 新测 `evidence_ids_cannot_name_a_directory_outside_the_report_root`（fleet 由 15 → 16 条）：`../leaked`、`..`、空串、真实绝对路径（Windows 另加 `CON`）四条 id 全为 `EvidencePathRejected` 且**报告根目录本身都没被创建**；既有 `writes_complete_evidence_bundle` / `latest_uses_modification_time_not_lexical_order` 原样通过 | done（本机 windows-gnu + runner 两侧 `... ok`） |
| 第二阶段三门 | fmt 无输出；clippy Finished 零告警；`cargo test --workspace --exclude codeforge-desktop --offline` = **35 阶段 241 passed / 0 failed / 3 ignored**（238 + protocol 1 + mcp 1 + fleet 1） | done（本机 windows-gnu；**runner 侧同提交复核已到**：windows-latest 24 阶段 241 passed / 0 failed / 3 ignored，ubuntu-latest 24 阶段 238 passed / 0 failed / 3 ignored，与本地 241 一致） |

## 未验证

- `bind` 只证明"bind 成功那一刻"路径在界内；从 bind 到 `open`/`rename` 之间父目录被改指向的窗口（ADR-0010 的 TOCTOU 项）本轮不闭合。
- **第一阶段的本地证据取自 windows-gnu 主机**；同一提交的 Linux / Windows 侧结果由 CI run 49333886448 补齐（见"验证"表"真机 runner 复验"行）。仍未覆盖的平台事实：**macOS 本轮无任何运行证据**（`ci.yml` 无 macos 作业），桌面 MSVC bundle 的构建/安装/启动只在 `release.yml` 打标签时发生，分支提交不做。
- Windows junction / UNC / 长路径未真机复验。第二阶段更正了第一阶段的一处错误假设：`bind` **不再要求调用方传同一形态的根**（它自己 canonicalize 根），混用 verbatim 与 plain 拼写不再是使用方的义务；但 `path_within` 仍是 Strict，直接调它的两处（`core/context.rs:308`、`fleet/config.rs:117`）依赖各自上游已 canonicalize（分别是 `CodeForgeEngine::open` 与 `FleetConfig::from_toml_str`），这个前提没有类型强制。
- 反序列化通道的覆盖面**未穷尽**：第二阶段收口了 MCP 证据清单的 `artifacts[].name` 与 fleet 证据目录 id；`FleetCache`/`RepoRunSummary` 仍能携带路径字段，本轮只核验了"当前消费者不拿它们做 I/O"（`runner.rs:220-223`），没有让类型本身拒绝。protocol 的 15 个 `PathBuf` 契约字段仍是裸路径（决策 6 的独立迁移）。
- ~~fleet 报告写入**不复用** workspace 的写入不变量：`evidence.rs:atomic_write` 用 `File::create`（非 `create_new`）且没有链接祖先走查，只有 temp 文件的回读比对。本轮把"id 选择写到哪棵目录"关住了，没关"目标目录里已存在符号链接"这一类。~~ **写侧链接祖先缺口已闭合（2026-12-16，PB-07b）**：此前一度判断"`bind_pending` 已在写出点绑定、故走查是多余的 DRY 项"——**该前提被推翻**。`bind_pending`（`path.rs:528-538`）是**纯词法**的（只做 `root.join` + `path_within`），其文档注释（`:518-527`）明写写点安全依赖**写入方自己的**链接祖先走查 + `create_new` + 回读比对 + rename；而 fleet `atomic_write` 当时**缺走查**且用 `File::create`（截断而非 `create_new`），故一个 planted 在报告目录的 junction/symlink 会把证据写到根外——这是真实边界缺口，不是 DRY 项。现 `atomic_write` 在 `create_dir_all(parent)` 之后增 `has_symlink_ancestor(parent)` 走查（`symlink_metadata` 不跟随链接，命中即 `FleetError::Io`）、temp 文件改 `OpenOptions::create_new`（防抢占已植入路径）。新测 `evidence_write_refuses_a_report_directory_that_is_a_link_to_outside`（fleet lib 19 → 20）以 **junction（Windows，`mklink /J` 不需管理员）/ symlink（unix）** 在报告目录植链，断言写出被拒为 `FleetError::Io` 且链接目标零字节——镜像 `workspace::tests::write_artifact_rejects_a_linked_directory_pointing_outside`。**Windows 侧本机已实跑通过**（junction 被 `is_symlink()` 检出、写出被拒），**unix 侧真实 symlink 仍待 runner 回填**（本机非 unix，`#[cfg(unix)]` 分支未编译）。fleet 依分层不依赖 `codeforge-workspace`，把走查抽成 `protocol` 共享原语属**独立的 DRY/维护决策**，与本次正确性闭合分开，本轮未做。
- "磁盘/线格式不变"是**类型与构造点层面的论证 + 相关断言仍绿**，没有做改前/改后同一链路产物的逐字节 diff。切 `rc.5` 前应在 CI 或对 HEAD 建一次 worktree，各跑一遍证据导出并比对 `manifest-*.json` 与 `.codeforge/history/*.json` 字段。

- `root()` 与 `FileRecord.path` 仍返回裸路径，"所有裸路径消失"这一更强的说法本轮不成立。
- spawn 面与 CLI 取消面未触碰（PB-07c/d），`codeforge benchmark` 现在仍可在无 `Execute` grant 下执行 PATH 上的 `cargo`/`go`/`npm`。
