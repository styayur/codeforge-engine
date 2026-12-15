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
| PB-07 所有读写走 `WorkspacePath` 类型 | done（第一阶段汇点收口 + 第二阶段清单名与 fleet 证据 id）/ pending（grant 类型化、spawn 面、CLI 信号面） | [ADR-0013](adr/ADR-0013-workspace-path-type.md)。已落：`codeforge-protocol::path` 新增 `PathBoundary`/`RelativePath`/`WorkspacePath`/`relative_within`，`WorkspacePath` 无 `From`/`FromStr`/`Deserialize`/`Deref`/公开字段（`grep` 仅命中文档注释）；`resolve_checked`→`WorkspacePath`、`write_artifact`→`WrittenArtifact.path: WorkspacePath`、`WorkspaceLock::acquire(&WorkspacePath)`、transform `PreparedFile.path: WorkspacePath` 且 4 处 `fs::write` 全取 `.absolute()`、undo 目标先 bind；6 份边界判定收敛为 protocol 同源两份（core `context.rs:308`、fleet `config.rs:117`、fleet `replace_paths` 已改）。本机三门 **241 passed / 0 failed / 3 ignored**（新增 14 条），另 `cargo check -p codeforge-desktop --offline` Finished（类型层）。**第二阶段（`34c7a2d`+`7701f3f`）已落**：清单 `artifacts[].name` 先 `WorkspacePath::bind` 再读、界外一律 mismatch 且**不读取**（新测证明两条越界记录均无 `found` 字段）；fleet 证据目录 id 先 `RelativePath::parse` + `bind_pending`、配置回落名只取末段组件、新增 `FleetError::EvidencePathRejected`；`bind` 改为自行解析根（修掉第一阶段"plain 根 ⇒ 界内工件被判越界"的真实回归）。**已核验无需改动**：`--report-dir` 非内容驱动（只存在于 `FleetRunOptions`）、`cache.json` 的 summary 不参与 I/O（`runner.rs:220-223`）、授权比对两侧同为 canonical（`policy.rs:180/:377/:710`）、桌面 `engine.root()` canonical 且 `run_fleet` 钉死 dry-run。**跨平台复验已取到真机证据**：CI run `49333886448`（CI/Security/CodeQL/GLib 四流全 success），windows-latest 作业 `151810234897` 24 阶段 238 passed、ubuntu-latest 作业 `151810234532` 24 阶段 235 passed，两侧 `#[cfg]` 测各自跑绿（逐条名见 MIGRATION_NOTES §6）。**未落**（不得计入本行）：`FileRecord.path`/`root()` 仍裸路径、`root_arg` 未类型化为可信 grant 目标（缺的是类型不是正确性）、`EvidenceWriter::latest()` 仍跟随目录项符号链接、`fleet.toml` 的 `workspace_root` 仍由内容选目录树、fleet `atomic_write` 不复用 workspace 的 `create_new` + 链接祖先走查 = PB-07b 余项；verification 无 policy root 即拒绝与 8 处裸 `Command::new` + 8 处 `strip_prefix` 词法回落 = PB-07c；CLI Ctrl-C = PB-07d；TOCTOU 仍归 ADR-0010；macOS 无任何运行证据；第二阶段 3 条新测的 runner 结果待推送后回填 |
| PB-08 历史/缓存路径受边界约束 | done | `undo_rejects_history_pointing_outside_workspace` |
| TX-01 temp+fsync+rename 原子写 | done（部分） | `write_history`/`atomic_write(evidence)` 已 fsync |
| TX-02 写入前校验 before_hash | done | transform `apply` |
| TX-03 复核哈希后 rename | done | transform `write_history` 与 fleet `atomic_write` 均 fsync 后回读并比对字节，不匹配则丢弃 temp 文件并返回 `CorruptTransaction` / `FleetError::Io`（`f498c1c`） |
| TX-04 历史完整性哈希 | done | `TransactionRecord.integrity` = 去除自身字段后的规范 JSON 的 SHA-256；`undo`/`history` 加载时校验；单测 `undo_rejects_tampered_history_content`（越界路径 + 合法完整性哈希仍被 `OutsideWorkspace` 拒绝） |
| TX-05 历史路径重校验 | done | transform `undo` |
| TX-06 多文件部分失败回滚 | done | `apply_rolls_back_preceding_files_when_later_write_fails`（故障注入：将第二目标改为目录 → 断言首文件字节回原、历史目录无残留 `.json`） |
| CE-01 参数数组、无 shell | done | `Command::new` 设计；verification 从不调用 shell |
| CE-02 程序允许列表/显式授权 | done | 政策引擎唯一化至 `codeforge-protocol`；`VerificationPipeline::run_command` 按 `policy_root` 校验**具体程序**（`CommandSpec::policy_level` 默认 `Execute`，只读富化用 `Analyze`）；`.codeforge.toml` 命令绑定仓库政策；单测 `policy_root_default_denies_execution`、`trusted_grant_admits_listed_program_and_refuses_others`（原 `policy_root_enforces_program_allowlist` 依赖仓库自 grant，已随 ADR-0006 删除） |
| CE-02b 仓库不得自授权（可信来源分层） | done | 见 AU-01…AU-06 与 [ADR-0006](adr/ADR-0006-trusted-authorization-sources.md) |
| CE-03 禁止工作区内可执行发现 | done | `discover_tools`/`ToolAdapter::discover` 仅 PATH；`.codeforge.toml` 的 `commands.*.program` 含路径分隔符直接丢弃（`config::ignores_repository_designated_program_paths`）。注：`ExternalToolAdapter` 未覆写 `analyze`，发现的工具仅登记状态、**不会被 spawn** |
| CE-04 环境允许列表、默认清空 | done | `run_command` `env_clear` + `inherited_environment_allowlist`；测试 `child_environment_is_limited_to_allowlist_and_explicit_entries` |
| CE-05 cwd 必须工作区内 | done（config 层） | `config::command` 拒绝绝对/父级 cwd |
| CE-06 超时/输出上限必填 | done | `CommandSpec` 默认 300s/2MiB |
| CE-07 取消终止整个进程树 | done（超时路径） | `timeout_terminates_descendant_process_tree`；取消令牌路径步骤 6 |
| CN-01…CN-04 取消贯穿 | done | 验证层：`pre_cancelled_token_short_circuits_spawn`、`cancellation_kills_child_and_marks_reason`（CN-01/03/04）；事务层：`apply_refuses_to_touch_disk_when_cancellation_is_already_fired`（CN-02）；MCP：`cancelled_notification_fires_registered_token`、`change_apply_short_circuits_on_cancelled_token`、`a_cancellation_earlier_than_registration_is_not_lost`（贯穿 L1 请求表 → L3 事务/进程）；**传输层**：[ADR-0007](adr/ADR-0007-stdio-transport-concurrency.md) 的并发调度使取消通知在请求执行期间可达，进程内 `jsonrpc::tests::a_long_request_does_not_block_later_requests` 等 5 例 + 真实子进程 `stdio_cancellation.rs`（§3.2） |
| VG/VR 验证判定与槽位 | done | `accepted_requires_positive_evidence_for_required_slots`、`format_and_lint_config_do_not_impersonate_other_slots`、Go/C 槽位修正 |
| R-08 误改写反例 | done | `go_presence_check_does_not_rewrite_index_threshold`（含 `>= 0x10`） |
| CM-01…CM-05 并发修改 | done | `.codeforge/workspace.lock` 排他锁（`create_new` + `Drop` 按持有者令牌释放）；单测 `workspace_lock_excludes_concurrent_holders_and_releases`、`apply_refuses_a_workspace_already_locked` |
| EV-01 证据写出丢弃 `_after` | done | `write_evidence` 单一 `after` 参数；fleet 测试全绿 |
| EV-02 最新证据按修改时间而非字典序 | done | `evidence::tests::latest_uses_modification_time_not_lexical_order` |
| EV-03 证据绑定执行（结构化退出码/取消理由） | done | `VerificationCheck` 增 `exit_code`/`reason`；`run_optional` 记录退出码与 `timeout`/`denied`/`unavailable` 理由；单测 `compile_failure_is_failed`、`timeout_binds_timeout_reason_and_executes_via_failed_status`、`policy_denial_binds_denied_reason` |
| VH-01 验证计划防调包（plan_hash） | done | `tools::tests::verification_run_rejects_mismatched_plan_hash`（改在可信授权下到达该分支：`McpServer::authorized_for(root,[Execute],["*"])`） |
| AU-01 仓库自带 write/execute/publish=true 不能取得权限 | done | `policy::tests::repository_policy_cannot_self_authorize`、`verification::tests::repository_policy_cannot_authorize_its_own_command`、`tools::tests::repository_policy_cannot_escalate_the_tool_surface`（拒绝码 `CF_POLICY_DENIED`，`ignored_self_grants` 记录被忽略的自 grant） |
| AU-02 可信且范围正确的授权成功执行 | done | `tools::tests::trusted_grant_runs_apply_and_absence_refuses_before_side_effect`（真实字节改写）、`trusted_grant_executes_configured_verification_command`（真实 `rustc --version` 退出码 0） |
| AU-03 允许列表内通过、列表外拒绝 | done | `policy::tests::program_scope_unions_across_grants`、`program_list_is_level_scoped`；`tools::tests::grant_without_the_program_denies_the_spawn`（`reason=denied` + `CF_POLICY_COMMAND_DENIED`） |
| AU-04 授权不可复用于其他工作区 | done | `path::tests::path_within_requires_component_boundaries`（拒绝 `/ws-evil` 字符串前缀命中与 `..`）；`policy::tests::grant_is_bound_to_its_workspace`；`tools::tests::grant_does_not_reuse_across_workspaces`；`path::tests::conservative_containment_rejects_everything_strict_rejects` 与 `only_prefix_spelling_differs_between_the_two_predicates`（`#[cfg(windows)]`，锁定严格/保守两谓词只差前缀拼写） |
| AU-05 拒绝发生在副作用之前 | done | AU-01/AU-02 用例在拒绝后回读源文件字节不变；CN 系列取消用例同口径 |
| AU-06 通用 Execute 闸门不被允许列表提前否决 | done | `policy::tests::generic_execute_gate_is_not_rejected_by_the_program_list`、`execute_without_a_trusted_grant_denies_by_level_not_by_list` |
| AU-07 可信配置文件解析失败与越权声明失败即关闭 | done（部分） | `policy::tests::malformed_trusted_documents_fail_closed`（未知等级、未知键、`execute` 无 `programs` 均 `CF_POLICY_CONFIG_INVALID`）；`policy_file_inside_the_repository_carries_no_authority`；`unresolvable_document_inside_the_workspace_carries_no_authority`（文档位于工作区内且 `canonicalize` 无法解析时，Write/Execute × {`None`,`git`,`cargo`} 全部 `NotGranted`；把判据换回严格 `path_within` 后该测试在 Windows 上失败，实测见 ADR-0006「修订记录」）；`document_path_resolves_to_the_canonical_spelling_of_its_directory`（锁定 `canonical_document_path` 把缺失文档解析到其目录的规范拼写并接回末段）。**未验**：符号链接/junction 指向仓库外的“可信”文件——祖先解析会解析到链接目标从而判为外部，保守谓词不覆盖，缺口未解决；保守谓词的 Windows 单测带 `#[cfg(windows)]`，不在 Linux/macOS CI 上运行。2026-12-14 追加：保守谓词修好后 windows-latest 仍回归（head `ef088d5`，run `49285403135`，job `151638634794`，`policy.rs:1175:17`，`25 passed; 1 failed`，同 run ubuntu 与 MSRV success）——分歧不在 `\\?\` 前缀而在 `Normal` 组件的 8.3 短名 vs 长名，`normalize_fallback` 对不存在路径保留原始拼写；现由 `canonical_document_path` 归一两侧拼写，断言消息同时打印 `root=`/`document=` 以便自证成因 |
| AU-08 真实外部宿主注入授权的端到端 | in-progress | **会话环境来源已通**：`codeforge-mcp/tests/stdio_cancellation.rs` 以真实子进程 + `CODEFORGE_ALLOW_EXECUTE`/`_ALLOW_PROGRAMS`/`_GRANT_WORKSPACES` 跑通握手与 `verification_run`（在飞取消，见 §3.2），不再是单测级注入；`apps/desktop`/CLI 以 `Authorization::for_workspace` 注入的全链仍 pending |
| AU-09 会话环境 grant 的工作区绑定在 Windows 上真实生效 | done | `session_grant_from_env` 曾以结构体字面量绕过 `Grant::new` 的 `canonical_root`，使 `CODEFORGE_GRANT_WORKSPACES` 的原始拼写永远匹配不上 `canonicalize` 后的 `\\?\` root（`path_within` 的 `prefix_eq` 不跨前缀形态等价），子进程实测返回 `CF_POLICY_DENIED`。现三来源统一规范化；回归即 §3.2 的真实子进程用例。**未验**：授权先于目录创建下发时回落为非逐字拼写，之后仍被拒绝（失败即关闭，见 ADR-0006 决策 3）。2026-12-14 追加：同一回落曾使 `Grant::applies_to` 的**仓库内容判据**在 Windows 上失败即打开——工作区内的可信文档反而取得授权——并让 `trusted_document_binds_workspaces_levels_and_programs` 在 Windows 通过、ubuntu 失败（run `49273322560`）。现仓库内容判据改用保守谓词 `path_might_be_within`，grant 的工作区匹配仍用严格谓词，授权强度未放松；详见 ADR-0006「修订记录：平台不对称缺陷」。同族第二次回归（保守谓词之后 windows-latest 仍失败，`Normal` 组件的 8.3 短名 vs 长名分歧）由 `canonical_document_path` 归一两侧拼写解决，见 AU-07 与 ADR-0006「修订记录：保守谓词之后的 Windows 回归」 |

## 2. 12 工具能力矩阵（§6）

> 五层口径必须分开记录，不得互相顶替：**发行流程**（能否打出候选包）≠ **接口存在**（工具已登录、入参出参成形）≠ **能力实现**（返回真实结果而非固定降级）≠ **服务端成功路径验收**（在受控授权下真实跑通并留下可核对证据）≠ **真实 Agent 验收**（外部客户端自主选择并据结果调整）。工具恒返回 `unavailable` 只能记为「接口存在」，不得记为能力完成；只测默认拒绝路径不得记为授权后成功流程已验证。

| 工具 | 接口存在 | 能力实现 | 服务端成功路径验收 | 真实 Agent | 证据 / 缺口 |
|---|---|---|---|---|---|
| project_inspect | ✓ | ✓ | ✓ | ✗ blocked | `project_inspect_reports_languages`；stdio harness `ok:true`（语言/工具链/VCS） |
| project_map | ✓ | ✓（启发式模块边界 + 语法解析边，已标注） | ✓ | ✗ blocked | `project_map_groups_modules_and_emits_resolved_import_edges`（Go 夹具：`cmd` → `internal` 真实聚合边 + 无 `CF_NO_IMPORT_RESOLUTION`）、`project_map_warns_only_when_nothing_was_declared`（告警是条件性的）；stdio harness `readonly_project_map` + `project_map_emits_resolved_edges` + `project_map_no_resolution_warning_is_conditional`。模块边界仍是**一级目录启发式**，`capability.level: heuristic`，不是语义事实。ADR-0009 |
| code_search | ✓ | ✓ | ✓ | ✗ blocked | `code_search_finds_literal_match`、`code_search_honors_language_filter`；harness `ok:true` |
| symbol_lookup | ✓ | ✓（启发式，已标注） | ✓ | ✗ blocked | `symbol_lookup_labels_heuristic_and_flags_ambiguity`（`heuristic`/`definition` provenance + 跨文件 `CF_ANALYSIS_AMBIGUOUS`） |
| dependency_trace | ✓ | ✓（`syntax` 级导入解析 + 清单包依赖，已标注） | ✓ | ✗ blocked | 核心解析器 `crates/codeforge-core/src/dependencies.rs`（14 夹具测试：Rust `mod`/`use`、嵌套模块 `super::`/`crate::`、唯一命中才成边、歧义不择一、裸包名不猜路径、越界说明符丢弃、Go 包目录、C 本地/系统头、Java 单根布局、清单包名、确定性/只读/限制、文件预算 `partial`）；工具层 `dependency_trace_resolves_imports_and_reports_what_it_cannot`、`dependency_trace_reports_two_matching_candidates_as_ambiguous`、`dependency_trace_refuses_a_symbol_name_and_an_escaping_selector`；stdio harness `dependency_trace_resolves_real_edge`（`src/main.rs` → `src/lib.rs`，`provenance: syntax`）、`dependency_trace_never_claims_semantic`、`dependency_trace_reports_limits`、`unsupported_language_counted`、三条边界拒绝。**边界如实保留**：Dart/PowerShell 与非代码语言计入 `coverage.unsupported_files`；多 crate workspace、tsconfig 别名、再导出链、宏与构建期生成代码记入 `limits`（10 条）。ADR-0009 |
| impact_analyze | ✓ | 部分（启发式） | ✓ | ✗ blocked | `impact_analyze_returns_heuristic_envelope`：符号名精确边 + `related_tests`/`partial` + `heuristic` provenance |
| diagnostics_run | ✓ | ✓（内置规则） | 部分 | ✗ blocked | `diagnostics_run_reports_builtin_findings_envelope`；`diagnostics_run_denies_external_engine_without_execute_grant` 证明等级闸门（`CF_POLICY_DENIED`，且 Analyze 级内置仍可运行）。外部引擎（ruff/clippy）在受控授权下的真实成功流程未验 |
| change_preview | ✓ | ✓ | ✓ | ✗ blocked | `change_preview_returns_hashed_edit_preview`（before≠after 哈希 + preview_id TTL/容量 + `requires_approval`） |
| change_apply | ✓ | ✓ | ✓ | ✗ blocked | 授权后成功路径：`trusted_grant_runs_apply_and_absence_refuses_before_side_effect`（可信 Write 授权 → 文件字节真实改变 → 无授权时拒绝且字节不变）；取消路径 `change_apply_short_circuits_on_cancelled_token` |
| verification_plan | ✓ | ✓ | ✓ | ✗ blocked | `verification_plan_binds_deterministic_plan_hash`（`plan_hash` 稳定、`plan_id` 每次不同、逐项 PATH 探测） |
| verification_run | ✓ | ✓ | ✓ | ✗ blocked | 授权后成功执行：`trusted_grant_executes_configured_verification_command`（真实 `rustc --version`、`status=passed`、`exit_code=0`、命令行与 `verification` 证据哈希在位）；列表外拒绝：`grant_without_the_program_denies_the_spawn`（`reason=denied` + `CF_POLICY_COMMAND_DENIED`）；防调包 `verification_run_rejects_mismatched_plan_hash`；`verification_summary_never_counts_skipped_or_unavailable_as_passed` |
| evidence_export | ✓ | ✓（关联账本 + 类别按槽展开 + 受控写出） | ✓ | ✗ blocked | 内联路径 `evidence_export_inline_labels_integrity_unverified`、`evidence_export_rejects_unknown_format`（JSON/SARIF/Markdown + `CF_EVIDENCE_UNVERIFIED`）。**此前三项缺口已闭合**（`d1aca50`/`dae7eed`/`d242746`/`924186f`，[ADR-0010](adr/ADR-0010-evidence-export-correlation.md)）：request→preview→apply→verification 由服务端 `TaskLedger` 关联、调用方自述 id 逐项回验（不符即 `CF_EVIDENCE_CORRELATION` 且**在任何工件写出之前**拒绝）；落盘全部改走 `WorkspaceManager::write_artifact`（保留设备名/词法越界/目录目标/链接祖先拒绝 + temp `create_new` + fsync + 回读比对 + rename）；`categories` 八类按**槽**展开取代单一等级。**真实 stdio 子进程**验收 `crates/codeforge-mcp/tests/stdio_evidence_export.rs` 2 例（含 `sha2` 第三方重算、无关 request_id 隔离）；harness 另以 `hashlib` 独立重算。**仍未闭合**：verification 环节只跑 `full: false` + 一条平凡命令；`provenance.category` 本构建只可能 `repository`；脱敏管道不存在（`applied:false` 是「未扫」而非「验过」）；受控写出有一处未闭合 TOCTOU、证据目录无配额、TTL 淘汰未测、原子写两条失败路径不可移植触发、`readOnlyHint: true` 与 path 模式写盘不一致、跨平台 `bundle_hash` 只在 Windows 实测。见 D 项 |

> 上表替代此前把 12 工具一律记为 `done` 的口径。`a3485b5` 的登录与 `c8f057f`/`6ebff6c` 的单测补齐只支撑「接口存在」与部分「能力实现」，不足以支撑「服务端成功路径验收」。

## 3. 端到端 Agent 验收（§8 8 场景）

| 场景 | 状态 | 备注 |
|---|---|---|
| 项目视图→查询→诊断 | in-progress | **server-side 已通**：`scripts/verify_mcp_agent_acceptance.py`（`f711055`，条件 5 已按 ADR-0009 决策 11 迁移）经真实 stdio 跑通 initialize→tools/list(12)→project_inspect/project_map/code_search/symbol_lookup/diagnostics_run/dependency_trace/verification_plan 全 `ok:true`；真实**外部 Agent** 自主决策链仍未纳入（见 §3.1） |
| 变更预览→授权→应用 | impl（服务端已通，外部 Agent 未通） | **服务端成功路径已验**：`change_preview`（Read 级）→ 宿主注入可信 Write 授权 → `change_apply` 真实改写字节并返回 before/after 哈希（`tools::tests::trusted_grant_runs_apply_and_absence_refuses_before_side_effect`）。此前把「需真实外部 Agent 授权」当作该流程的阻塞条件是口径错误：授权由宿主注入即可测，与是否有大模型客户端无关。`f711055` harness 只覆盖默认拒绝分支。真实 Agent 自主决定申请授权并复核结果，仍标 blocked |
| 应用→验证→证据导出 | impl（服务端第一类已通，外部 Agent 未通） | **服务端成功路径已验**：`crates/codeforge-mcp/tests/stdio_evidence_export.rs` 以真实子进程走 preview→apply（断言 `a.py` 真被改成 `x = 11`）→`verification_plan(full:false)`→`verification_run`→三次导出，四环节全部 `resolved`、`missing` 为空、调用方自述 id 被回验；篡改工件后第三次导出报 `corrupted` 并指名该工件。harness 另以 `hashlib` 独立重算全部哈希（含 `bundle_hash`）。**边界如实保留**：verification 只跑 `full: false` + 一条配置内平凡命令，**不是完整验证套件**，故「验证结论已关联」不得读成完整达成；真实外部 Agent 自主链仍 blocked |
| 真实客户端交互 | blocked | 本机无外部 MCP 客户端；已提供可复现 stdio 脚本 `scripts/verify_mcp_agent_acceptance.py`（`f711055`）覆盖 server-side 条件 3–8；外部 Agent 自主条件 1–2 仍标 `blocked`，不把脚本运行记为真过 |

### 3.1 本机 stdio 验收脚本（server-side，非外部 Agent）

`scripts/verify_mcp_agent_acceptance.py`（`f711055` 引入，条件 3/5 已按 ADR-0009 决策 11 迁移、`46f1732` 增 ADR-0010 证据阶段、ADR-0011 增协议版本**断言**与跨盘符修复，离线、仅标准库）以真实子进程 stdio 驱动 `codeforge-mcp`，逐条机械验证 ROADMAP §G1 的 server-side 条件。本机 `stable-x86_64-pc-windows-gnu` 实跑：构建目录二进制 **exit 0、41 项全 PASS**；`b2d92fe` 产出的**真实归档解压后**的二进制 **exit 0、42 项全 PASS**——只有后者算发行物证据（ADR-0011 决策 4），构建目录那次不算：

| G1 条件 | 脚本检查 | 结果 |
|---|---|---|
| #3 只读链 | project_inspect / project_map / code_search / symbol_lookup / diagnostics_run(builtin) / dependency_trace / verification_plan 均 `ok:true`；tools/list = 12 | PASS |
| #4 拒绝先于副作用 | change_apply→`CF_POLICY_DENIED`(denied)、verification_run→`CF_POLICY_DENIED`(denied)（ADR-0006 后等级闸门先于程序列表，故两者同为等级拒绝码），且工作区哈希集合前后一致 | PASS |
| #5 能力边界 | **已迁移**（不再依赖 `dependency_trace` 恒 `unavailable`）：`dependency_trace_resolves_real_edge`（`src/main.rs` → `src/lib.rs`，`kind: import`，`provenance: syntax`，`line: 1`）、`dependency_trace_never_claims_semantic`（`capability.level == "syntax"`）、`dependency_trace_reports_limits`（10 条）、`unsupported_language_counted`（README.md → `coverage.unsupported_files == 1`）、`project_map_emits_resolved_edges`、`project_map_no_resolution_warning_is_conditional`（无 `CF_NO_IMPORT_RESOLUTION` 且有 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE`），以及三条边界拒绝：`from:{name}`→`CF_ANALYSIS_INVALID_QUERY`(invalid_input)、`from:{path:"../escape"}`→`CF_PATH_ESCAPE`(denied)、`edge_kinds:["semantic"]`→`CF_INVALID_INPUT`(invalid_input) | PASS |
| #6 取消可存活 | `notifications/cancelled` 后 `ping` 仍应答 | PASS（脚本是顺序单管道，无法抢占在飞调用；抢占路径见 §3.2） |
| #7 全程不写盘 | workspace 文件 sha256 集合 before == after | PASS |
| #8 验收记录 | 脚本输出结构化 JSON（调用序列 / 请求响应样本 / 错误样本 / 未验证项 / 依赖图样本 / 边界样本） | PASS |
| 握手协议版本被**断言** | `initialize` 应答的 `protocolVersion` 须等于 `EXPECTED_PROTOCOL_VERSION = "2024-11-05"`（`protocol_version_matches_server`）。此前只记录不断言，故记录可以声称任何版本仍 exit 0。字面量**刻意不**从 `crates/codeforge-mcp/src/lib.rs:20` 读回——读回就等于让实现自证协议版本 | PASS（实跑 `2024-11-05`） |
| ADR-0010 证据关联 | 20 项：四环节解析、类别按**槽**展开（8 条槽条目 + `heuristic`，`unverified` 缺席）、`evidence_level` 键缺席、三分完整性、清单落盘并由脚本自身 `hashlib` 独立重算 `sha256`/`bytes`/内容寻址前缀/`bundle_hash`、首份 `prev_hash` 为 null、自述 id 回验且拒绝先于写出、二次导出幂等且链验证、manifest 只追加、篡改被上报而非重新盖章、无关请求不串链 | PASS |

> **不得据此宣称 G1 达成**：#1/#2（真实外部 Agent 自主选择工具并据结果调整）需外部 MCP 客户端，本机未接入，标 BLOCKED；#6 的「取消在副作用之前触发」与「取消打断在飞执行」分别由 Rust 单测与 §3.2 的真实子进程用例证明，非本脚本。

### 3.2 真实 stdio 子进程取消验收（第一类：程序化服务端验收，不依赖外部 Agent）

`crates/codeforge-mcp/tests/stdio_cancellation.rs` 用 `env!("CARGO_BIN_EXE_codeforge-mcp")` 启动真实服务进程，授权只来自宿主会话环境变量（`CODEFORGE_ALLOW_EXECUTE`/`CODEFORGE_ALLOW_PROGRAMS`/`CODEFORGE_GRANT_WORKSPACES`），对一条约 20s 的验证命令做在飞取消。本机 `stable-x86_64-pc-windows-gnu` 实跑（3.64s，exit 0）：

| 判据 | 观测 | 本机结果 |
|---|---|---|
| 握手版本一致 | `initialize` 应答 `protocolVersion: "2024-11-05"`。**依据写明**：只与自身常量 `crates/codeforge-mcp/src/lib.rs:20` 一致，并由两条回归钉住——客户端声明 `2024-11-05`/`2025-06-18`/`2025-11-25`/`2026-07-28`/未知串/缺失 六种版本均应答同一修订且不报错；`server/discover` → `-32601` 钉住 legacy 时代判定。**不代表符合当前规范修订 `2026-07-28`**（本服务 legacy-only，见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)） | PASS（仅指与自身声明一致） |
| 长任务在飞时 intake 不阻塞 | `verification_run` 未返回期间 `tools/list` 应答 12 工具 | PASS |
| 取消及时终止 | 运行 3s 后发 `notifications/cancelled`，10s 预算内收到应答，且 `_meta.duration_ms >= 1000` 证明确实在飞 | PASS |
| 取消如实上报 | 槽位 `reason == "cancelled"`、`summary.passed == 0`，不计为通过 | PASS |
| 后续请求仍可工作 | 取消后 `project_inspect` 返回 `ok:true` | PASS |
| 客户端断线后服务退出 | 关闭 stdin 写端后 30s 内进程正常退出 | PASS |
| 后代进程清理 | 心跳行数在取消后不再增长 | **本机未执行**（`#[cfg(unix)]`；Windows 用 `ping`，无后代）——由 `codeforge-verification` 的 `timeout_terminates_descendant_process_tree`/`cancellation_kills_child_and_marks_reason` 覆盖同一 `run_command` 杀死路径，Linux/macOS runner 仍待验 |

> Windows 实测教训：断线信号必须是**关闭写端句柄**，`ChildStdin::shutdown` 在 Windows 是空操作（`Blocking::poll_shutdown` 直接 `Ready(Ok(()))`），只调 `shutdown` 会让服务端永远等输入而不退出。详见 [ADR-0007](adr/ADR-0007-stdio-transport-concurrency.md)。

## 4. CI / 供应链（§8）

| 项 | 状态 | 备注 |
|---|---|---|
| 本机 GNU 目标 clippy/test/fmt | done | `stable-x86_64-pc-windows-gnu`，排除 desktop |
| 平台矩阵（ubuntu/windows/macOS） | in-progress | ubuntu + windows 已由 `v2.0.0-rc.4` release run `49129538554` 实构建出包（linux appimage/deb + windows NSIS）；macOS 仍缺 runner，未验证 |
| RC 发布 preflight（rc.1 clippy → rc.2 msi → rc.3 pwsh 变量 → rc.4 expression） | done | rc.1 tag ubuntu preflight 因死 import `PathBuf` 红（`5d1590e` 修，分支 CI `49116837343` 全绿）；rc.2 唯 windows-x64 挂 `tauri-bundler .../windows/msi/mod.rs`「pre-release 段须数字且 ≤65535 for msi target」；rc.3（`d5558e3`）用 bash `$TAURI_ARGS` 传 `--bundles nsis`，但 Build step 默认 PowerShell 不展开该变量 → 回落 `targets:"all"` 仍挂 msi，三空标签均未发布。**rc.4 改在 run 命令内用 shell 无关 expression `${{ matrix.platform=='windows' && (contains(env.RELEASE_TAG,'-') && '--bundles nsis' || '--bundles msi,nsis') || matrix.tauri_args }}` 内联（GitHub 在交由任何 shell 前替换）**；`gh run view 49129538554` 四 job 全 success，`gh release view v2.0.0-rc.4` 预发布在位（`prerelease:true`/`draft:false`/published 2026-12-13T16:06:36Z）、`checksums.txt` 与 6 资产经 CI 发布后回读校验全过、`CodeForge.Engine_2.0.0-rc.4_x64-setup.exe`（NSIS）在位且无 msi、`make_latest:false`（v1.1.1 仍 Latest）。除 release.yml 与版本号外无源码改动 |
| `deny.toml` 接入 CI | done（merge ref + 分支头各一次 runner 证据） | 2026-12-14 接入 `security.yml` 新 `cargo-deny` job（`cargo install cargo-deny --version 0.22.3 --locked`，版本必须钉：配置按 0.22 schema 书写）。**原文件对 0.22 是无效配置**：`[advisories] vulnerability`/`unmaintained` 的 lint 级键在该系列被删，工具报 `error[unexpected-value]` + `failed to deserialize config` 后 exit 2，故历史状态是「零检查」而非「宽松检查」。本地实测 `cargo deny check` **exit 0 / 0 error / 41 warning**，取绿方式均非放宽：4 条 `yanked` 用 lockfile 升级修（serde/serde_core/serde_derive `1.0.230`、pin-project-lite `0.2.19`），12 条 `wildcard` 用 `publish = false` + `allow-wildcard-paths` 修（`wildcards = "deny"` 未动；两组反证实验见 ADR-0012 验证表：关掉 flag → 12 error 复现，registry `*` 在私有 crate 里仍报错），chrono `unmaintained` 因上游 `patched = []` 只能记到期自封 ignore（2027-06-30）。**runner 证据已取两次**：merge ref run `49313824001` / job `151738268170`（`7630dbd`，ubuntu-latest）`cargo-deny` **success**，0 条 `error[`、39 `duplicate` + 2 `license-not-encountered`（与本机逐类同数），`publish.workspace = true` 在 stable/Linux 解析正常；**分支头** run `49318847230` @ `ec3042a`——为闭合「门禁审不到分支头」给 `security.yml` 加 `workflow_dispatch`（`ec3042a`，ADR-0012 决策 8）后手动触发，`cargo-audit`/`cargo-deny`/`frontend-audit`/`secret-scan` **四 job 全 success**（deny job `151756195927` 0 `error[`/39+2 与本机同数；audit job `151756195059` 末行 `warning: 2 allowed warnings found`，无 serde_json）。**仍缺**：分支头证据靠人工触发，push（仅 `main`）与 schedule 两条路径无各自记录、亦未自动化（R-21）（[ADR-0012](adr/ADR-0012-supply-chain-gate.md)） |
| CodeQL 7 条 dismissed 告警处置留痕 | done（留痕）/ blocked（远端） | 逐条核对完成并落盘 [`security/codeql-triage.md`](../../security/codeql-triage.md)：RISKS R-12 原「`dismissal_reason=null`、无处置留痕」表述**失实**——7 条均有 `false positive` 理由、dismissing account `styayur`、`2026-12-03T04:10:31–34Z` 时间戳与技术注释。真实缺口三条：(1) 告警 1–5 共用一条注释，其排除的 GObject/MyBoxed/GValue 恰是被标代码所属类型，理由不可复核；(2) CodeQL 配置不在仓库（无工作流引用，GitHub 默认设置）且 `build-mode: none` 即未真实构建；(3) 唯一能编译 glib 的 Linux 桌面目标不在扫描矩阵内。可达性实测：`cargo tree -i glib` 主机（Windows）图**无匹配**，仅 Linux 下经 `atk ← gtk ← tauri ← codeforge-desktop` 进入，故 6 条 error 级告警不涉及任何 CLI/MCP 发行物。**远端处置未改**（改安全处置属外部状态变更，不在本轮授权内），3 项待owner决策记于该文件 §6 |
| 桌面 tauri build（CI） | done | `v2.0.0-rc.4` release run 中 Build windows-x64/linux-x64 均跑通 `beforeBuildCommand pnpm build` + `pnpm tauri build`，产出 AppImage/deb（linux）与 `setup.exe`（windows NSIS）并上传，证明桌面 **构建** 在 ubuntu/windows runner 可复现 |
| 桌面运行时启动/交互 | blocked | 本机无 Node/MSVC 侧、release runner 无 GUI，构建成功不等于应用启动/交互可用；未实机验证 |
| 发布配置（不覆盖历史资产、不改标签、预发布不抢 Latest） | done | rc.1→rc.4 依序向前切、未移动既有标签、未删历史资产；`v2.0.0-rc.4` 以 `prerelease:true`+`make_latest:!contains(tag,'-')` 发布，`overwrite_files:true` 仅作用于本次 rc.4 自身资产重传，Latest 仍 v1.1.1 |

## 5. 未验证 → 不得记为通过

- 真实 Agent 客户端交互、MRTR 审批流、Windows symlink/junction 实测、进程残留实发率、`.codeforge.toml` 真实触发面。
- 12 工具均已具备针对性行为单测（`c8f057f` + `6ebff6c`）；惟 `verification_run` 的 skipped/unavailable 不计通过属纯 helper 断言，未跑真实外部进程；真实外部 Agent 的端到端链路与下表 §3 场景仍待验（见 §5 首项），不记为完整验收通过。
- `cargo-deny` job 与 `publish.workspace = true`：**只有本机 Windows（windows-gnu 工具链）证据**。`cargo install cargo-deny --version 0.22.3 --locked` 的编译耗时、ubuntu 上 advisory DB 的拉取、以及 stable 工具链对 `publish` 继承字段的解析，均未在 runner 上验证；按 AGENTS.md，本地绿灯不等于 CI 绿灯，须在下一轮 push 后取 `Security` 工作流结论。
- CodeQL 的 7 条告警只完成**留痕与逐条技术核对**（`security/codeql-triage.md`），未做本地 CodeQL 运行、未追溯 `copy_into_value`/`clear_value` 的调用点（该两条记为 plausible 而非 sound），远端处置亦未变更；因此「扫描配置可评审」「告警理由可复核」两条仍不成立。