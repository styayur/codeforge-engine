# ADR-0004：安全模型（权限等级、边界、命令执行、取消、事务）

- 状态：**提议（G0）**，未生效
- 日期：2026-12-12
- 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`
- 关联：[SECURITY_MODEL.md](../SECURITY_MODEL.md)、[VERIFICATION_MODEL.md](../VERIFICATION_MODEL.md)、[RISKS.md](../RISKS.md) R-01…R-05、D-01、D-08、D-11

## 背景

已验证的现状缺口：

- **路径边界**：`workspace` 层 `resolve`/`read_text`/`refresh_file` 无边界校验与规范化（`crates/codeforge-workspace/src/lib.rs:190-233`）；`transform::resolve_and_validate` 只规范化父目录（`crates/codeforge-transform/src/lib.rs:284-301`）；`undo` 直接 `workspace_root.join(&file.path)`，路径来自磁盘 JSON，`load_history` 只校验 id（`:229,237,312-326`）。
- **命令执行**：`.codeforge.toml` 任意命令被执行；`codeql --program` 执行调用方指定程序；工作区内可执行文件发现（`node_modules/.bin`、`venv`、`.venv`、`tools`）；子进程继承父进程全部环境变量（无 `env_clear`）。
- **取消与进程**：超时只杀直接子进程（`crates/codeforge-verification/src/lib.rs:213-221`）；`codeforge-scheduler` 零引用。
- **事务**：写入非原子、无 fsync、无锁、无完整性哈希；历史明文保存完整源码；`undo` 成功后删除历史，无审计留痕。
- **权限**：判定分散在 CLI 参数（`--apply`、`--allow-unsafe`、`--force`）与 fleet 策略；`--force` 可完全绕过验证闸门；fleet 另立一套闸门且沙箱路径用 `force: true`。

## 决策

1. 采用六级权限：**Read / Analyze / Prepare / Write / Execute / Publish**；`Write`、`Execute`、`Publish` **默认拒绝**；`Publish` 必须单独授权，不得由 `Write`/`Execute` 隐含。
2. 判定必须发生在**任何副作用之前**；拒绝时不得产生写盘、进程或证据写入；授权来源必须可追溯并写入证据；授权不跨调用继承。
3. **所有**读写必须经已校验的 `WorkspacePath`；校验顺序：拒绝绝对路径 → 拒绝 `..` → 规范化 → 逐级解析符号链接（含末段）→ 断言位于 root 规范化前缀内 → Windows 大小写与 UNC/长路径处理 → 拒绝保留设备名。历史/缓存/报告落盘路径同样受约束。
4. 命令执行：只允许参数数组（禁止 shell）；程序来自允许列表或显式授权；**禁止从工作区内发现可执行文件**；环境变量允许列表且默认清空；`cwd` 必须在工作区内；超时与输出上限必填；取消必须终止**整个进程树**。
5. 进程隔离适配器必须**显式声明级别**（`none` / `process_group` / `sandbox`）；`none` 级别必须在结果中标注，不得暗示沙箱保护。
6. 取消令牌贯穿 L1–L5；取消必须返回 `kind: "cancelled"`；取消后不得产生副作用；取消后仍需记录证据。
7. 事务完整性：写入必须 `temp + fsync + rename`；写入前校验 `before_hash`、写入后复核；历史记录必须含完整性哈希并重新做边界校验；事务要么全部应用要么全部回滚，回滚失败必须报告并保留现场；事务记录不得明文保存完整源码。
8. 并发修改检测：预览记录 `before_hash`；应用前重读比对；写入后复核；同一工作区事务串行化；检测到外部修改不得自动重试覆盖。
9. 秘密脱敏：证据、日志、报告落盘与导出前经过脱敏管道；脱敏规则与命中数写入证据（不记录原值）；原始输出仅在显式授权下保留。
10. 提示注入：源码、注释、文件名、目录名、工具输出、SARIF 导入内容一律视为**不可信数据**；工具描述与 annotations 不得由工作区内容影响。
11. 授权来源方案待决策（策略文件 / 启动参数 / 逐次审批 / 组合），建议组合（决策 D-01）。
12. 路径边界接入属**行为变更**（越界由允许变拒绝），需单独授权并设观察期（决策 D-11）。

## 理由

- 现状缺口集中在“边界、命令、取消、事务”四处，且均可由不可信仓库内容触发，属于必须先于功能扩展解决的问题。
- 默认拒绝 + 单一判定点是可测试、可审计的最小充分设计。
- 类型层面约束（`WorkspacePath`）比约定更难被绕过。
- 隔离级别显式声明可避免“看起来有沙箱”的误解。

## 后果

- 需要新增 `foundation`（路径/哈希/原子写/取消）与 `policy`；`transform`、`workspace`、`verification`、`git` 需接入。
- 接入边界校验会拒绝此前被允许的越界路径，属破坏性变更，需观察期与回滚窗口。
- 进程组/Job Object 终止必须在 Windows 与 Linux 各自验证。
- 环境变量默认清空可能破坏依赖隐式环境的验证器，需逐个验证器补齐允许列表。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 仅靠 CLI 参数控制权限 | 无法覆盖 MCP/JSON-RPC 适配器，且不可审计 |
| 依赖操作系统沙箱作为唯一防线 | 跨平台实现成本高、不可移植；必须保留 `none` 级别并显式声明 |
| 先做功能后补安全 | 越界写入与任意命令执行属高危，且已可由不可信仓库触发 |
| 允许工作区内可执行文件发现 | 不可信仓库可植入同名可执行文件 |

## 未验证

- 未构造 PoC 验证 `undo` 越界写入（基于 `Path::join` 语义与代码路径的静态判断）。
- 未实测 Windows 符号链接/junction 逃逸、UNC、长路径行为。
- 未验证进程树残留的实际发生率。
- 未评估 `.codeforge.toml` 任意命令在真实仓库中的触发面。
