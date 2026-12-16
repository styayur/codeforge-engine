# ADR-0027：`root_arg` 类型化与 `fleet.toml` `workspace_root` 的评估（PB-07b/§7 ⑤ 余项，均保留现状 / 澄清非缺口）

> 状态：已评估，两项均**零代码变更**——`root_arg` 类型化决策为**保留 `PathBuf`**（与 [ADR-0026](ADR-0026-policy-root-typing.md) 对 `policy_root` 的结论同构）；`fleet.toml` 的 `workspace_root` 经信任模型核查**澄清为操作员可信配置、非边界缺口**，此前"由文件内容决定报告写到哪棵目录树"的余项口径低估了信任边界。[EXECUTION_STATE](../EXECUTION_STATE.md) §7 下一动作 ⑤ 的两子项据此改判。
> 触发来源：[EXECUTION_STATE](../EXECUTION_STATE.md) §7 ⑤「PB-07b 余项（`root_arg` 类型化、…、`fleet.toml` 的 `workspace_root`）」；[SECURITY_MODEL](../SECURITY_MODEL.md) §3 行「`root_arg` 只是"存在的目录"…缺的是类型不是正确性」「`fleet.toml` 的 `workspace_root` 仍由文件内容决定报告写到哪棵目录树（PB-07b/PB-07c）」。

## 背景

1. **`root_arg`**（`crates/codeforge-mcp/src/tools.rs:1959-1977`）是 MCP 工具 `root` 参数的**唯一提取入口**：从不可信 `arguments` 取 `root` 字符串 → `PathBuf::from(raw).canonicalize()`（`:1964`，不可解析即 `CF_WORKSPACE_NOT_FOUND`）→ `is_dir()` 校验（`:1970`）→ 返回**已 canonical、已存在、已是目录**的 `PathBuf`。全部 ~15 个 MCP 工具都经 `root_arg(arguments)?` 取得根（`tools.rs:163/:254/:379/:467/:548/:697/:760/:836/:962/:1032/:1070/:1131` 等），喂给 `PolicyEngine::require(&root, level, None)` 与下游工作区操作。
2. **`root_arg` 的授权比对已两侧 canonical**：[EXECUTION_STATE](../EXECUTION_STATE.md) §7 ⑤ 与 [SECURITY_MODEL](../SECURITY_MODEL.md) §3 均已复核记明「授权比对本身已复核为两侧 canonical（`policy.rs:180/:377/:710` + `canonical_root:813`），故本项缺的是**类型**不是正确性」。即 `root_arg` 产出的 `PathBuf` 进入 `require` 后，比对两侧都经 canonical，正确性已在。
3. **`fleet.toml` 的 `workspace_root` 解析**（`crates/codeforge-fleet/src/config.rs`）：`FleetSection.workspace_root: PathBuf`（`:167`，`#[serde(default)]`）来自文件内容；`from_toml_str`（`:74-89`）以 `source_path.parent()` 为 `base`，相对值 `base.join(workspace_root)`、绝对值直用，再 `canonicalize()` 得 `resolved_workspace_root`（`:83-89`，不可解析即 `ConfigRead` 错误）。`report_root`（`:150-159`）= `resolved_workspace_root/.codeforge/fleet`，或 CLI 覆盖 `override_dir`。
4. **`workspace_root` 下游已闭合的真实边界**：
   - `repositories()`（`config.rs:94-148`）对每个仓库 `path.canonicalize()` 后判 `path_within(&resolved_workspace_root, &canonical)`，越界即 `RepositoryOutsideWorkspace`（`:116-119`）——仓库**不能**逃出 `workspace_root`。
   - 仓库名作为报告目录片段：取 `canonical.file_name()`，非 UTF-8 时回落配置拼写的末段组件，并就地注释「该名字later成为报告根下的目录片段，`vendor/sub` 会创建/逃逸多于一级」（`config.rs:120-133`）；证据目录 id 另经 `RelativePath::parse` + `bind_pending`（[ADR-0013](ADR-0013-workspace-path-type.md) 第二阶段）。
   - 报告/证据写出全部经 `atomic_write`（`crates/codeforge-fleet/src/evidence.rs:290-323`）：`has_symlink_ancestor(parent)` 走查（`:303`，`symlink_metadata` 不跟随、命中即拒）+ temp `OpenOptions::create_new` + `sync_all` + 回读比对 + rename（`89aad0e`，unix 侧已由 CI run `49749424298` 回填）。
5. **`fleet.toml` 的信任来源**：生产侧 `FleetConfig::load` 只由 **CLI 参数**调用——`crates/codeforge-cli/src/main.rs:1494`（`&run_args.config`）、`:1513`（`&args.config`）、`:1545`（`&report_args.config`）；`report_dir` 覆盖亦为 CLI（`:1506` `options.report_dir = run_args.report_dir.clone()`）。`grep` 全仓未发现对被分析仓库的 `fleet.toml` **自动发现**，其余 `load` 调用点均在 `#[cfg(test)]`/bench（`runner.rs:1684`、`config.rs:391`、`benches/fleet.rs:18`）。

## 评估

### 子项一：`root_arg` 类型化

与 [ADR-0026](ADR-0026-policy-root-typing.md) 对 `policy_root` 的评估**同构**：

- **正确性已在**：`root_arg` 是唯一入口且已 `canonicalize` + `is_dir`（背景 1），`require` 两侧 canonical（背景 2）。一个 `WorkspaceRoot` newtype 只增**编译期**保险，不增加运行时安全性。
- **收益边际、代价不成比例**：改 `root_arg` 返回类型触及 `tools.rs` ~15 个调用点（每个 `let root = root_arg(arguments)?` 与 `.require(&root_arg(arguments)?…)`）加下游消费 `root` 的引擎/工作区调用（它们按 `PathBuf`/`AsRef<Path>` 接收根），属破坏性内部迁移；而 root 已经过验证、已被正确消费。
- **决策**：保留 `PathBuf`。`root_arg` 的 `canonicalize` + `is_dir` 已是该边界的运行期收口，类型化是纯加固仪式。

### 子项二：`fleet.toml` `workspace_root`

核查信任模型后，**澄清为非缺口**：

- **`workspace_root` 是操作员可信配置，非不可信内容**：`fleet.toml` 由操作员经 CLI `--config` 提供（背景 5），无对仓库的自动发现；`report_dir` 覆盖同为 CLI。故「`workspace_root` 决定报告写到哪棵目录树」是**操作员指定报告位置的预期行为**，不是「不可信内容劫持写出位置」。此前余项口径把操作员配置当作不可信输入，**低估了信任边界**。
- **真实边界已闭合**：仓库被 `path_within` 绑定在 `workspace_root` 内（背景 4，被分析仓库不能逃出）；仓库名作为报告片段经 `file_name` 收敛 + `RelativePath::parse`/`bind_pending`；报告/证据写出经 `atomic_write` 的 `has_symlink_ancestor` + `create_new`（背景 4，经链接无法逃逸、经截断无法破坏既有文件）。一个**恶意被分析仓库**因此既不能重定向其他仓库的报告、也不能经链接/名字逃逸报告树。
- **为何不再加绑定**：`workspace_root` 没有独立的 trusted 锚点可绑——操作员同时提供 `config` 路径与 `workspace_root`；强制「`workspace_root` 须在 `config_path.parent` 内」会**破坏合法的绝对 `workspace_root` 用法**（背景 3 的绝对支），属错误的收紧。运行期的仓库包含判定 + 写出守卫已是该面的正确收口。
- **决策**：澄清为非缺口；更新 [SECURITY_MODEL](../SECURITY_MODEL.md)/[ACCEPTANCE_MATRIX](../ACCEPTANCE_MATRIX.md)/[EXECUTION_STATE](../EXECUTION_STATE.md) 的余项口径，并**明示信任假设与再议条件**（见下）。

## 后果

- **零代码变更、零 wire 变化、零公开 API 变化**：`root_arg` 仍返回 `PathBuf`；`workspace_root` 解析、`report_root`、`repositories()` 的 `path_within`、`atomic_write` 守卫全部逐字不变。
- **能力**：§7 ⑤ 两子项改判——`root_arg` 类型化「已评估、保留现状」；`fleet.toml` `workspace_root`「澄清为操作员可信配置、非边界缺口」。不再作为未完成工程项/开放安全缺口挂着，也不得被读成「已类型化」或「已加绑定」。
- **残留（如实保留）**：
  - `root_arg` 漏绑/未验证**仍**靠运行期收口而非类型——但它是唯一入口且已 `canonicalize`+`is_dir`，不存在「另一处未验证的根入口」。
  - `fleet.toml` 的结论**依赖信任假设**：fleet 工具当前只从 CLI 加载 `fleet.toml`。若未来新增「从被分析仓库自动发现 `fleet.toml`」或「从不可信源加载 fleet 配置」的路径，`workspace_root` 的信任假设失效，本结论须重开（见再议条件）。

## 替代方案

1. **`root_arg` 返回 `WorkspaceRoot` newtype**：否决，同 ADR-0026 子项一——边际编译期保险、~15 调用点 + 下游的破坏性迁移、正确性已在。
2. **给 `workspace_root` 加「须在 `config_path.parent` 内」的绑定**：否决——破坏合法绝对 `workspace_root`（背景 3 绝对支），且操作员同时控制 config 路径与 workspace_root，绑定无独立锚点、属错误收紧。
3. **把 `workspace_root` 当不可信内容、对 `report_root` 再加一道包含判定**：否决为**缺口修复**——被分析仓库已被 `path_within` 绑定在 `workspace_root` 内、写出已被 `has_symlink_ancestor` 守卫，加判定不增加安全性，只增仪式。
4. **维持余项口径且不记录处置**：否决——§7 ⑤ 把它列为余项，不记录会让未来读者反复重开同一评估、或误把操作员可信配置读成开放安全缺口。

## 再议条件

满足任一条件时重开：

1. fleet 工具新增「从被分析仓库自动发现 / 从不可信源加载 `fleet.toml`（或 `report_dir`）」的路径——`workspace_root` 信任假设失效。
2. 出现一次真实的「恶意被分析仓库重定向报告写出 / 经名字或链接逃逸报告树」事故——届时背景 4 的收口被证明不足。
3. `root_arg` 出现第二个未经验证的根入口（当前 `grep` 显示它是 MCP 根的唯一提取点），届时类型化或新增验证才有必要。

## 未验证

- 本 ADR 是**设计评估**、零代码变更，故无测试可跑；依据均来自源码直接阅读（`root_arg` `tools.rs:1959-1977` 及其 ~15 调用点、`FleetConfig::load` 生产调用点 `main.rs:1494/1506/1513/1545`、`config.rs:74-159`、`evidence.rs:290-346`），非推断。
- 「`fleet.toml` 总是操作员经 CLI 提供」的假设基于当前 `grep`（生产侧只命中 CLI 与测试/bench）；未对**未来**调用点穷尽，故列入再议条件 1。
- `root_arg` 下游消费者对 `root` 的具体消费面（引擎/工作区如何绑定）未在本单元逐一追踪；本 ADR 只确证 `root_arg` 自身已 `canonicalize`+`is_dir` 且 `require` 两侧 canonical，下游工作区绑定的正确性归 [ADR-0013](ADR-0013-workspace-path-type.md) 的 `WorkspacePath` 汇点收口。