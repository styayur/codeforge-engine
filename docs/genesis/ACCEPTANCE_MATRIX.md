# 验收矩阵（ACCEPTANCE_MATRIX）

> 验收必须映射到真实行为。状态：`done`（有可运行证据）/ `impl`（已实现并经 stdio smoke，缺专用单测）/ `in-progress` / `pending` / `blocked`。
> 证据口径：绑定提交 SHA、锁文件、工具链、平台；不将「测试数变多 / 文档写完」计为通过。
> 更新于 2026-12-14（分支 `genesis/g1-implementation`，`v2.0.0-rc.4` **已发布预发布**（run `49129538554` 四 job 全绿：Release preflight / Build windows-x64 / Build linux-x64 / Publish and verify release，`gh release` 校验 6 资产含 `checksums.txt` 全过、`_x64-setup.exe` NSIS 安装器在位且无 msi，`make_latest:false` 故 v1.1.1 仍为 Latest）。历史三次空标签：rc.1 挂 Linux clippy 死 import（`5d1590e` 修）、rc.2 挂 Windows WiX msi 拒绝字母 pre-release 版本、rc.3 改用 `--bundles nsis` 但经 bash 环境变量传给默认 PowerShell 的 Windows step 未展开致 `tauri build` 回落 `targets:"all"` 仍挂 msi；rc.4 以 shell 无关的 GitHub expression 直接内联 `--bundles` 令其在每个 runner 生效，按不覆盖标签原则向前切 rc.4。rc.4 与 rc.1 相比除 release.yml 外无 Rust/桌面/CLI 源码差异）。

## 1. 安全与正确性（§5 / SECURITY_MODEL §12）

| 用例 | 状态 | 证据 |
|---|---|---|
| PB-01 拒绝绝对路径输入 | done | `codeforge-workspace` tests `rejects_absolute_path_outside_workspace`；`codeforge-transform` `undo_rejects_history_pointing_outside_workspace` |
| PB-02 拒绝 `..` 组件 | done | `rejects_escape_through_parent_dirs` |
| PB-03 规范化后必须在 root 前缀内 | done | `resolve_checked` 全套用例 |
| PB-04 逐级解析符号链接（含末段） | done | `rejects_symlink_escape_from_workspace`；`preview_rejects_symlink_escape`（unix） |
| PB-05 Windows 大小写 | done | `relative_is_case_insensitive_on_windows`（Windows CI） |
| PB-06 Windows 保留设备名 | done | `codeforge-protocol::path::windows_reserved_device_name` 识别 CON/PRN/AUX/NUL/COM0-9/LPT0-9，覆盖 `CON.txt`、`COM1.tar.gz`、尾随点/空格、跨组件 `src/CON.txt`；普通名 `config.txt`/`COM10`/`COM`/`COMA`/`COM 1` 不误伤。workspace `resolve_checked` 与 transform `resolve_and_validate` 在 Windows 拒绝并回 `ReservedDeviceName`（MCP `CF_RESERVED_NAME` Denied），Unix 视为普通文件不拦（`resolve_allows_reserved_like_name_on_unix` 本机绿）。纯检测逻辑全平台单测本机 GNU 绿（142 通过）；Windows 强制路径经分支 CI windows-latest 的 `resolve_rejects_reserved_device_name_on_windows`/`preview_rejects_reserved_device_name_on_windows`（cfg(windows)）复验——run `49134789671` 三 job 全绿，日志显式 `...reserved_device_name_on_windows ... ok`×2 + `path::tests::detects_windows_reserved_device_names ... ok`，全测 0 failed |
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
| 项目视图→查询→诊断 | in-progress | **server-side 已通**：`scripts/verify_mcp_agent_acceptance.py`（`f711055`）经真实 stdio 跑通 initialize→tools/list(12)→project_inspect/code_search/symbol_lookup/diagnostics_run/verification_plan 全 `ok:true`；真实**外部 Agent** 自主决策链仍未纳入（见 §3.1） |
| 变更预览→授权→应用 | in-progress | server-side：`change_preview`（默认 Prepare 通过）与 `change_apply` 默认拒绝（`CF_POLICY_DENIED`）已由 `f711055` harness 跑通且工作区哈希不变；「授权→应用」需真实外部 Agent 显式 Write 授权，未纳入 |
| 应用→验证→证据导出 | pending | — |
| 真实客户端交互 | blocked | 本机无外部 MCP 客户端；已提供可复现 stdio 脚本 `scripts/verify_mcp_agent_acceptance.py`（`f711055`）覆盖 server-side 条件 3–8；外部 Agent 自主条件 1–2 仍标 `blocked`，不把脚本运行记为真过 |

### 3.1 本机 stdio 验收脚本（server-side，非外部 Agent）

`scripts/verify_mcp_agent_acceptance.py`（`f711055`，离线、仅标准库）以真实子进程 stdio 驱动 `codeforge-mcp`，逐条机械验证 ROADMAP §G1 的 server-side 条件；本机 `stable-x86_64-pc-windows-gnu` 调试二进制实跑结果（exit 0）：

| G1 条件 | 脚本检查 | 结果 |
|---|---|---|
| #3 只读链 | project_inspect / code_search / symbol_lookup / diagnostics_run(builtin) / verification_plan 均 `ok:true`；tools/list = 12 | PASS |
| #4 拒绝先于副作用 | change_apply→`CF_POLICY_DENIED`(denied)、verification_run→`CF_POLICY_COMMAND_DENIED`(denied)，且工作区哈希集合前后一致 | PASS |
| #5 能力边界 | dependency_trace→`CF_ANALYSIS_UNAVAILABLE`(unavailable) | PASS |
| #6 取消可存活 | `notifications/cancelled` 后 `ping` 仍应答（顺序单管道无法抢占在飞调用） | PASS（抢占竞态见下） |
| #7 全程不写盘 | workspace 文件 sha256 集合 before == after | PASS |
| #8 验收记录 | 脚本输出结构化 JSON（调用序列 / 请求响应样本 / 错误样本 / 未验证项） | PASS |

> **不得据此宣称 G1 达成**：#1/#2（真实外部 Agent 自主选择工具并据结果调整）需外部 MCP 客户端，本机未接入，标 BLOCKED；#6 的「取消在副作用之前触发」由 Rust 单测（`cancelled_notification_fires_registered_token`、`change_apply_short_cuits_on_cancelled_token`）证明，非本脚本。

## 4. CI / 供应链（§8）

| 项 | 状态 | 备注 |
|---|---|---|
| 本机 GNU 目标 clippy/test/fmt | done | `stable-x86_64-pc-windows-gnu`，排除 desktop |
| 平台矩阵（ubuntu/windows/macOS） | in-progress | ubuntu + windows 已由 `v2.0.0-rc.4` release run `49129538554` 实构建出包（linux appimage/deb + windows NSIS）；macOS 仍缺 runner，未验证 |
| RC 发布 preflight（rc.1 clippy → rc.2 msi → rc.3 pwsh 变量 → rc.4 expression） | done | rc.1 tag ubuntu preflight 因死 import `PathBuf` 红（`5d1590e` 修，分支 CI `49116837343` 全绿）；rc.2 唯 windows-x64 挂 `tauri-bundler .../windows/msi/mod.rs`「pre-release 段须数字且 ≤65535 for msi target」；rc.3（`d5558e3`）用 bash `$TAURI_ARGS` 传 `--bundles nsis`，但 Build step 默认 PowerShell 不展开该变量 → 回落 `targets:"all"` 仍挂 msi，三空标签均未发布。**rc.4 改在 run 命令内用 shell 无关 expression `${{ matrix.platform=='windows' && (contains(env.RELEASE_TAG,'-') && '--bundles nsis' || '--bundles msi,nsis') || matrix.tauri_args }}` 内联（GitHub 在交由任何 shell 前替换）**；`gh run view 49129538554` 四 job 全 success，`gh release view v2.0.0-rc.4` 预发布在位（`prerelease:true`/`draft:false`/published 2026-12-13T16:06:36Z）、`checksums.txt` 与 6 资产经 CI 发布后回读校验全过、`CodeForge.Engine_2.0.0-rc.4_x64-setup.exe`（NSIS）在位且无 msi、`make_latest:false`（v1.1.1 仍 Latest）。除 release.yml 与版本号外无源码改动 |
| `deny.toml` 接入 CI | pending | 需用户授权（步骤 7/8） |
| CodeQL 7 条 dismissed 告警处置留痕 | pending | 需用户授权（`dismissal_reason` 处置） |
| 桌面 tauri build（CI） | done | `v2.0.0-rc.4` release run 中 Build windows-x64/linux-x64 均跑通 `beforeBuildCommand pnpm build` + `pnpm tauri build`，产出 AppImage/deb（linux）与 `setup.exe`（windows NSIS）并上传，证明桌面 **构建** 在 ubuntu/windows runner 可复现 |
| 桌面运行时启动/交互 | blocked | 本机无 Node/MSVC 侧、release runner 无 GUI，构建成功不等于应用启动/交互可用；未实机验证 |
| 发布配置（不覆盖历史资产、不改标签、预发布不抢 Latest） | done | rc.1→rc.4 依序向前切、未移动既有标签、未删历史资产；`v2.0.0-rc.4` 以 `prerelease:true`+`make_latest:!contains(tag,'-')` 发布，`overwrite_files:true` 仅作用于本次 rc.4 自身资产重传，Latest 仍 v1.1.1 |

## 5. 未验证 → 不得记为通过

- 真实 Agent 客户端交互、MRTR 审批流、Windows symlink/junction 实测、进程残留实发率、`.codeforge.toml` 真实触发面。
- 12 工具均已具备针对性行为单测（`c8f057f` + `6ebff6c`）；惟 `verification_run` 的 skipped/unavailable 不计通过属纯 helper 断言，未跑真实外部进程；真实外部 Agent 的端到端链路与下表 §3 场景仍待验（见 §5 首项），不记为完整验收通过。