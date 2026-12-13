# 验收矩阵（ACCEPTANCE_MATRIX）

> 验收必须映射到真实行为。状态：`done`（有可运行证据）/ `impl`（已实现并经 stdio smoke，缺专用单测）/ `in-progress` / `pending` / `blocked`。
> 证据口径：绑定提交 SHA、锁文件、工具链、平台；不将「测试数变多 / 文档写完」计为通过。
> 更新于 2026-12-13（HEAD `6ebff6c`，分支 `genesis/g1-implementation`）。

## 1. 安全与正确性（§5 / SECURITY_MODEL §12）

| 用例 | 状态 | 证据 |
|---|---|---|
| PB-01 拒绝绝对路径输入 | done | `codeforge-workspace` tests `rejects_absolute_path_outside_workspace`；`codeforge-transform` `undo_rejects_history_pointing_outside_workspace` |
| PB-02 拒绝 `..` 组件 | done | `rejects_escape_through_parent_dirs` |
| PB-03 规范化后必须在 root 前缀内 | done | `resolve_checked` 全套用例 |
| PB-04 逐级解析符号链接（含末段） | done | `rejects_symlink_escape_from_workspace`；`preview_rejects_symlink_escape`（unix） |
| PB-05 Windows 大小写 | done | `relative_is_case_insensitive_on_windows`（Windows CI） |
| PB-06 Windows 保留设备名 | pending | — |
| PB-07 所有读写走 `WorkspacePath` 类型 | pending | 现状仍以 PathBuf + 运行时校验为主 |
| PB-08 历史/缓存路径受边界约束 | done | `undo_rejects_history_pointing_outside_workspace` |
| TX-01 temp+fsync+rename 原子写 | done（部分） | `write_history`/`atomic_write(evidence)` 已 fsync |
| TX-02 写入前校验 before_hash | done | transform `apply` |
| TX-03 复核哈希后 rename | done | transform `write_history` 与 fleet `atomic_write` 均 fsync 后回读并比对字节，不匹配则丢弃 temp 文件并返回 `CorruptTransaction` / `FleetError::Io`（`f498c1c`） |
| TX-04 历史完整性哈希 | done | `TransactionRecord.integrity` = 去除自身字段后的规范 JSON 的 SHA-256；`undo`/`history` 加载时校验；单测 `undo_rejects_tampered_history_content`（越界路径 + 合法完整性哈希仍被 `OutsideWorkspace` 拒绝） |
| TX-05 历史路径重校验 | done | transform `undo` |
| TX-06 多文件部分失败回滚 | done | `apply_rolls_back_preceding_files_when_later_write_fails`（故障注入：将第二目标改为目录 → 断言首文件字节回原、历史目录无残留 `.json`） |
| CE-01 参数数组、无 shell | done | `Command::new` 设计；verification 从不调用 shell |
| CE-02 程序允许列表/显式授权 | done | 政策引擎唯一化至 `codeforge-protocol`；`VerificationPipeline::run_command` 按 `policy_root` 校验 `Execute`+允许列表；`.codeforge.toml` 自定义命令绑定仓库政策；单测 `policy_root_default_denies_execution`、`policy_root_enforces_program_allowlist` |
| CE-03 禁止工作区内可执行发现 | done | `discover_tools`/`ToolAdapter::discover` 仅 PATH |
| CE-04 环境允许列表、默认清空 | done | `run_command` `env_clear` + `inherited_environment_allowlist`；测试 `child_environment_is_limited_to_allowlist_and_explicit_entries` |
| CE-05 cwd 必须工作区内 | done（config 层） | `config::command` 拒绝绝对/父级 cwd |
| CE-06 超时/输出上限必填 | done | `CommandSpec` 默认 300s/2MiB |
| CE-07 取消终止整个进程树 | done（超时路径） | `timeout_terminates_descendant_process_tree`；取消令牌路径步骤 6 |
| CN-01…CN-04 取消贯穿 | done | 验证层：`pre_cancelled_token_short_circuits_spawn`、`cancellation_kills_child_and_marks_reason`（CN-01/03/04）；事务层：`apply_refuses_to_touch_disk_when_cancellation_is_already_fired`（CN-02）；MCP：`cancelled_notification_fires_registered_token`、`change_apply_short_circuits_on_cancelled_token`（贯穿 L1 请求表 → L3 事务/进程） |
| VG/VR 验证判定与槽位 | done | `accepted_requires_positive_evidence_for_required_slots`、`format_and_lint_config_do_not_impersonate_other_slots`、Go/C 槽位修正 |
| R-08 误改写反例 | done | `go_presence_check_does_not_rewrite_index_threshold`（含 `>= 0x10`） |
| CM-01…CM-05 并发修改 | done | `.codeforge/workspace.lock` 排他锁（`create_new` + `Drop` 按持有者令牌释放）；单测 `workspace_lock_excludes_concurrent_holders_and_releases`、`apply_refuses_a_workspace_already_locked` |
| EV-01 证据写出丢弃 `_after` | done | `write_evidence` 单一 `after` 参数；fleet 测试全绿 |
| EV-02 最新证据按修改时间而非字典序 | done | `evidence::tests::latest_uses_modification_time_not_lexical_order` |
| EV-03 证据绑定执行（结构化退出码/取消理由） | done | `VerificationCheck` 增 `exit_code`/`reason`；`run_optional` 记录退出码与 `timeout`/`denied`/`unavailable` 理由；单测 `compile_failure_is_failed`、`timeout_binds_timeout_reason_and_executes_via_failed_status`、`policy_denial_binds_denied_reason` |
| VH-01 验证计划防调包（plan_hash） | done | `tools::tests::verification_run_rejects_mismatched_plan_hash` |

## 2. 12 工具能力矩阵（§6）

> 全部 12 工具已于 `a3485b5` 登录 `codeforge-mcp`。`done` = 有单测/端到端证据；`impl` = 业务实现完整、经 stdio smoke 验证但缺专用单测。`dependency_trace` 按设计返回 `unavailable`（无编译器级 import 解析）。经 `c8f057f`（六工具）与 `6ebff6c`（`symbol_lookup`/`verification_run`）补齐针对性行为单测后，12 工具全部为 `done`；`verification_run` 的「skipped/unavailable 不计通过」以纯 `verification_results`/`accepted()` 断言验证，未依赖真实进程执行。

| 工具 | 状态 | 说明 |
|---|---|---|
| project_inspect | done | 单测 `project_inspect_reports_languages`；stdio smoke 实数据（语言/工具链/VCS） |
| project_map | done | 单测 `project_map_groups_modules_without_import_edges`：目录分组 + 空边 + `CF_NO_IMPORT_RESOLUTION` 告警 |
| code_search | done | 单测 `code_search_finds_literal_match`；文本/正则均可 |
| symbol_lookup | done | 单测 `symbol_lookup_honors_language_filter`、`symbol_lookup_labels_heuristic_and_flags_ambiguity`（`heuristic`/`definition` provenance + 跨文件命中 `CF_ANALYSIS_AMBIGUOUS`） |
| dependency_trace | done | 单测 `dependency_trace_reports_unavailable_honestly`（`CF_ANALYSIS_UNAVAILABLE`） |
| impact_analyze | done | 单测 `impact_analyze_requires_targets`、`impact_analyze_returns_heuristic_envelope`（符号名精确边 + `related_tests`/`partial` + `heuristic` provenance） |
| diagnostics_run | done | 单测 `diagnostics_run_reports_builtin_findings_envelope`、`diagnostics_run_denies_external_engine_without_execute_grant`（不可信仓库经 `include_external` 触发的 `CF_POLICY_COMMAND_DENIED`） |
| change_preview | done | 单测 `change_preview_returns_hashed_edit_preview`、`change_preview_rejects_unknown_source_kind`（before≠after 哈希 + preview_id TTL/容量 + `requires_approval`） |
| change_apply | done | 单测 `change_apply_is_denied_by_default_policy`；事务 via `apply_preview` + before/after 哈希 |
| verification_plan | done | 单测 `verification_plan_binds_deterministic_plan_hash`：`plan_hash` 稳定而 `plan_id` 每次不同 + 每项 `available` PATH 探测（不声称未装编译器） |
| verification_run | done | 单测 `verification_run_rejects_mismatched_plan_hash`、`verification_summary_never_counts_skipped_or_unavailable_as_passed`（`Execute` 门控 + skipped/unavailable 不计通过、必填槽 unavailable 时 `accepted()` 为假） |
| evidence_export | done | 单测 `evidence_export_inline_labels_integrity_unverified`、`evidence_export_rejects_unknown_format`（JSON/SARIF/Markdown + `CF_EVIDENCE_UNVERIFIED` 告警，指纹≠签名） |

## 3. 端到端 Agent 验收（§8 8 场景）

| 场景 | 状态 | 备注 |
|---|---|---|
| 项目视图→查询→诊断 | in-progress | 单元层已覆盖 project_inspect/code_search/diagnostics_run/project_map（`c8f057f`）；stdio smoke 已跑 initialize/tools/list/project_inspect + 策略拒绝；真实外部 Agent 的全链调用仍未纳入 |
| 变更预览→授权→应用 | in-progress | `change_apply` 默认拒绝已验证；预览→授权→应用全链未跑 |
| 应用→验证→证据导出 | pending | — |
| 真实客户端交互 | blocked | 本地无真实 MCP 客户端时，提供可复现脚本并标 `blocked`；不把模拟调用记为通过 |

## 4. CI / 供应链（§8）

| 项 | 状态 | 备注 |
|---|---|---|
| 本机 GNU 目标 clippy/test/fmt | done | `stable-x86_64-pc-windows-gnu`，排除 desktop |
| 平台矩阵（ubuntu/windows/macOS） | pending | 需 CI 验证（Mac 缺 runner） |
| `deny.toml` 接入 CI | pending | 步骤 7/8 |
| CodeQL 7 条 dismissed 告警处置留痕 | pending | 需用户授权（`dismissal_reason` 处置） |
| 桌面 pnpm build/启动 | blocked | 本机未复验（需 Node/MSVC 侧；本轮 GNU 排除） |
| 发布配置（不覆盖历史资产、不改标签） | pending | 步骤 8 |

## 5. 未验证 → 不得记为通过

- 真实 Agent 客户端交互、MRTR 审批流、Windows symlink/junction 实测、进程残留实发率、`.codeforge.toml` 真实触发面。
- 12 工具均已具备针对性行为单测（`c8f057f` + `6ebff6c`）；惟 `verification_run` 的 skipped/unavailable 不计通过属纯 helper 断言，未跑真实外部进程；真实外部 Agent 的端到端链路与下表 §3 场景仍待验（见 §5 首项），不记为完整验收通过。