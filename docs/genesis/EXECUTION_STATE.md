# 执行状态（EXECUTION_STATE）

> 本文件是施工期恢复点。每次阶段性提交后更新，不得依赖聊天记录作为唯一进度来源。
> 分支：`genesis/g1-implementation`。审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 本地工具链：`cargo +stable-x86_64-pc-windows-gnu`（排除 `codeforge-desktop`；无 MSVC）。

## 1. 当前状态

- 阶段：G1（§10 施工序步骤 1–6 已 ✅ 完成；步骤 7 死代码清理已全部落地——依赖边+工作区元数据（`c2f8176`）、`core::ai`（`e723372`）、`codeforge-plugin` crate（`737a99f`）、`codeforge-scheduler` crate（`c79a3c5`）、孤儿 `engines/*/engine.toml`（`a37666f`）、`protocol::TaskRecord`/`TaskStatus`（`d591cb4`）。步骤 7 仅余 D-09 的 `EvidenceLevel`→类别集合（阻塞 G4，建议与证据模型同批落地）；步骤 8：12 个 MCP 工具全部补齐针对性行为单测（`c8f057f`/`6ebff6c`），新增可复现 stdio 验收脚本 `scripts/verify_mcp_agent_acceptance.py`（`f711055`，server-side 条件 3–8 全 PASS、外部 Agent 条件 1–2 标 BLOCKED），迁移说明 `docs/genesis/MIGRATION_NOTES.md`（`c78bb95`）。**RC 发布链已跑通并达成「可评审已发布预发布」目标**：经 rc.1（Linux clippy 死 import）→rc.2（Windows msi 字母版本）→rc.3（PowerShell 未展开 `--bundles` 变量）三次空标签诊断后，`442f53d`/`v2.0.0-rc.4` 以 shell 无关 expression 内联 NSIS bundling，release run `49129538554` 四 job 全绿，预发布已上线（6 资产发布后回读 checksum 全过、NSIS `setup.exe` 无 msi、`make_latest:false`）；Draft PR #89 `MERGEABLE/CLEAN` 待评审。真实外部客户端 8 场景、macOS runner、桌面运行期启动、`deny.toml`/CodeQL 处置仍属持续/待授权项）。
- **G1 施工续作（A/B 两项）已落地**：A 授权来源——生效权限只来自可信来源（会话环境 / 仓库外可信 TOML / 宿主注入），仓库 `.codeforge/policy.toml` 仅作限制层；`Execute` 拆成「等级问句」与「程序问句」两级（`CF_POLICY_DENIED` vs `CF_POLICY_COMMAND_DENIED`）；用户要求的 5 项最小验证逐条有回归（仓库自授权无效、可信 grant 成功执行、列表内通过/列表外拒绝、grant 不跨工作区复用、拒绝发生在副作用之前）。本轮另修复**会话环境 grant 未规范化**的真实缺陷（`CODEFORGE_GRANT_WORKSPACES` 原样存路径，Windows 上永远匹配不上 `\\?\` root）。B 运行中取消——stdio 传输由串行循环改为「读取/派发 + 每请求任务（并发 8、排队 64、超限 `-32000`）+ 单写任务」三段调度，帧上限 1 MiB，通知内联执行故取消在长任务执行期间真实可达；取消先于注册由 tombstone 兜底。新增**真实 stdio 子进程**验收 `crates/codeforge-mcp/tests/stdio_cancellation.rs`（不依赖任何大模型客户端），Windows 实跑通过。两份设计分别写入 [ADR-0006](adr/ADR-0006-trusted-authorization-sources.md)、[ADR-0007](adr/ADR-0007-stdio-transport-concurrency.md)）。
- 工作树：`a49e32e` 之后仅剩本文件的台账更新；`apps/desktop/src-tauri/gen/schemas/*.json` 存在纯行尾差异，未纳入提交。
- 验证基线：`cargo +stable-x86_64-pc-windows-gnu test --workspace --exclude codeforge-desktop --offline` 全绿（**171 passed / 0 failed**，较 rc.4 的 142 增加 29；其中 `codeforge-mcp` 45 lib + 1 真实子进程集成、`codeforge-protocol` 23）；clippy `--workspace --all-targets --offline -- -D warnings` exit 0（仅 desktop manifest 既有 `tracing-subscriber` unused 警告，非本轮引入）；`scripts/verify_mcp_agent_acceptance.py` 对本机调试二进制重跑 exit 0，server-side 条件 3–8 全 PASS。

## 2. 已落地提交

| 提交 | 内容 | 对应风险 |
|---|---|---|
| `04c0017` | G0 架构重置 19 份文档 | — |
| `c96f1e1` | 工作区读写与事务历史边界校验、符号链接逃逸、条件回滚、fsync、历史 id 校验 | R-01/R-02/R-05 部分 |
| `f0cb7a9` | 验证闸门收紧（`accepted()`）、槽位语义修正、进程树终止 | R-06/R-04 部分 |
| `ecf227f` | GO-PERFORMANCE-001 仅精确 `>= 0` 才重写 + 反例回归 | R-08 |
| `d6d0db1` | 子进程环境允许列表（默认清空继承）、禁用工作区内可执行发现、拒绝越界 cwd | R-03 |
| `a3485b5` | `codeforge-mcp` crate：stdio JSON-RPC 传输、统一信封、策略闸门、12 工具 schema 与业务实现、`build_verification_plan` 公开方法 | §6 十二工具 |
| `c7a4770` | fleet 证据修复：删除被丢弃的 `_after`、`latest()` 改为按修改时间而非 UUID 字典序 | §7 证据 |
| `8804a45` | MCP `verification_run` 绑定 `plan_hash`（防计划调包）+ 回归测试 | §7 验证 |
| `c58b8fa` | 政策层唯一化：政策引擎迁至 `codeforge-protocol`，`run_command` 接入 `Execute`/程序允许列表闸门，`.codeforge.toml` 自定义命令绑定 `policy_root` | §5 CE-02 步骤 5 |
| `0dd599e` | 事务历史完整性哈希（TX-04）：记录内规范 JSON SHA-256，`undo`/`history` 加载校验，越界路径仍由路径边界兜底 | §5 TX-04 步骤 6 |
| `8de1294` | 验证证据绑定执行：`VerificationCheck` 新增 `exit_code`/`reason`，`run_optional` 填入 `timeout`/`denied`/`unavailable` 标记 + 回归测试 | §7 EV-03 步骤 6 |
| `66ac4e7` | 工作区排他锁：`.codeforge/workspace.lock` + `create_new` + 持有者令牌 Drop；apply/undo 抢锁 + 回归测试 | §5 CM-04 步骤 6 |
| `411a728` | 多文件部分失败回滚故障注入回归：将第二目标改为目录后 apply 失败，首文件字节回到原状、历史目录无残留 | §5 TX-06 步骤 6 |
| `b6d485f` | 取消令牌接入验证：`CancellationToken` 进入 `codeforge-protocol`；`CommandSpec::with_cancellation` + `run_command` 观察；`VerificationError::Cancelled` + `run_optional` 记 `reason: "cancelled"` | §5 CN-01/03/04 步骤 6 |
| `2412483` | 取消令牌接入事务：`ApplyOptions.cancellation` + 前置检查 + 每文件写前检查 + 写完后终检，触发即回滚；回归测试证明 token 已 fire 时不产生任何磁盘副作用 | §5 CN-02 步骤 6 |
| `32f337d` | MCP `notifications/cancelled` 接入在飞请求表并将 `CancellationToken` 传入 `change_apply`/`verification_run`；`VerificationPlan::with_cancellation` 把令牌贴到每条 `CommandSpec`；`core_error` 映射 `ErrorKind::Cancelled` | §5 CN-01/03 步骤 6 |
| `f498c1c` | fsync 后回读校验（TX-03）：`write_history` 与 fleet `atomic_write` 在 rename 前对比字节，不匹配则丢弃 temp 文件；`apply_preview_inner` 移除多余的 `..default` | §5 TX-03 步骤 6 |
| `c2f8176` | 依赖清理（步骤 7 首项）：删除已核实无引用的依赖边（benchmark/plugin/git 的 `tracing`、core 的 `codeforge-plugin`/`codeforge-scheduler`、git 的 `codeforge-protocol`、scheduler 的 `tokio-util`、engines 的 `tokio` 移入 dev-dependencies）；`[workspace.dependencies]` 去掉随之失效的三项；`rust-version` 贴到每个成员 crate，删除从未被消费的 `authors`/`homepage`/`keywords`/`categories`。build/clippy/test 全绿、manifest 警告归零 | D-07/D-09 步骤 7 |
| `e723372` | 删除 `core::ai`（D-09）：`ai.rs` 仅有恒返回 Disabled/Unsupported 的 `DisabledAiProvider`，六个 AI 类型除再导出外零消费者，引擎从不调用；移除 `mod ai`+再导出+随之失效的 `async-trait` 依赖。131 测试全绿 | D-09 步骤 7 |
| `737a99f` | 删除 `codeforge-plugin` crate（D-07）：core 掉依赖后全仓零 `.rs`/零 manifest 引用，仅有仅被自身单测调用的 `PluginManager`/`PluginManifest`，无加载/执行/沙箱；移除 workspace 成员、随之失效的 `semver` 工作区依赖，并删 ARCHITECTURE 行。`engines/*/engine.toml` 转为孤儿，留待 D-09。128 测试全绿 | D-07 步骤 7 |
| `c79a3c5` | 删除 `codeforge-scheduler` crate（D-08）：`TaskScheduler`（优先级/键控去抖/有界并发）零引用，其 `CancellationToken` 与 `codeforge-protocol` 版本重复；进程内任务编排超出定位（外部 Agent 驱动）。移除 workspace 成员与 ARCHITECTURE 行；取消/超时仍由 `protocol::CancellationToken` 覆盖。126 测试全绿 | D-08 步骤 7 |
| `a37666f` | 删除孤儿 `engines/*/engine.toml`（6 份 + 6 README，D-09）：仅被已删的 `codeforge-plugin` 读取，工具元数据已在 `codeforge-engines/src/tools.rs` 内实现；连带把 `docs/PLUGINS.md` 从「manifest 契约」改写为引擎扩展/适配器说明，修正 `docs/SECURITY.md`/`README.md` 里「manifest 权限校验」失实表述与残留 Plugins 链接文案。无 crate 变更，build/clippy(-D warnings)/fmt 全绿，126 测试 | D-09 步骤 7 |
| `d591cb4` | 删除 `protocol::TaskRecord`/`TaskStatus`（D-09）：长任务句柄脚手架，scheduler 删除后无任何构造/读取/序列化，属死协议面；保留 `EngineMetadata`/`PluginPermission`（`project_inspect` 经适配器实际返回，engine.toml 元数据以代码形态存续）。clippy(-D warnings)/126 测试全绿 | D-09 步骤 7 |
| `c8f057f` | 六个 MCP 工具补针对性行为单测（+10，136 全绿）：`project_map`（空边 + `CF_NO_IMPORT_RESOLUTION`）、`impact_analyze`（缺 targets 拒绝 + heuristic provenance/partial）、`diagnostics_run`（内置 `Analyze` 通过 + `include_external` 经 Execute 触发 `CF_POLICY_COMMAND_DENIED`）、`change_preview`（before≠after 哈希 + preview_id + 未知 source kind 拒绝）、`verification_plan`（`plan_hash` 稳定 / `plan_id` 唯一 / `available` 探测）、`evidence_export`（inline `unverified` + `CF_EVIDENCE_UNVERIFIED` + 未知格式 `CF_EVIDENCE_FORMAT`）。矩阵 §2 六工具 `impl`→`done`；`symbol_lookup`/`verification_run` 仍 `impl` | §8 步骤 8 |
| `6ebff6c` | 补齐最后两工具单测（+2，138 全绿）：`symbol_lookup_labels_heuristic_and_flags_ambiguity`（exact 命中跨两文件 → `heuristic`/`definition` + `CF_ANALYSIS_AMBIGUOUS`，不静默择一）；`verification_summary_never_counts_skipped_or_unavailable_as_passed`（纯 `verification_results` 断言 passed 不含 skipped/unavailable、必填槽 unavailable 时 `accepted()` 为假，不依赖真实进程）。矩阵 §2 十二工具全部 `done` | §8 步骤 8 |
| `f711055` | 新增可复现 stdio 验收脚本 `scripts/verify_mcp_agent_acceptance.py`（离线、仅标准库），以真实子进程 JSON-RPC 驱动 `codeforge-mcp`：本机调试二进制实跑 exit 0，server-side 条件 3–8 全 PASS（12 工具列举、只读链 `ok:true`、change_apply `CF_POLICY_DENIED` + verification_run `CF_POLICY_COMMAND_DENIED` 拒绝且工作区哈希不变、dependency_trace `CF_ANALYSIS_UNAVAILABLE`、取消通知后可存活、全程不写盘、结构化验收记录）；外部 Agent 条件 1–2 与 #6 抢占竞态如实标 BLOCKED，不计为真过 | §8 步骤 8 |
| `v2.0.0-rc.1` 候选 | 切版：`[workspace.package] version` 1.1.1→2.0.0-rc.1（级联全 `codeforge-*`）、`Cargo.lock` 重算（14 包同步，`--locked` 无漂移）、`apps/desktop/package.json` + `src-tauri/tauri.conf.json` 版本、新建 `docs/releases/v2.0.0-rc.1.md`、CHANGELOG `## v2.0.0-rc.1` 小节。`check_release_metadata.py --tag v2.0.0-rc.1` 通过；fmt/clippy(-D warnings)/test `--locked` 全绿（138）；`codeforge --version` = `codeforge 2.0.0-rc.1`。经用户明确授权后打 tag 并推送触发 `release.yml` 预发布 | §11 步骤 8 |
| `5d1590e` | 修复 `v2.0.0-rc.1` tag 首跑 `release.yml` 的 **Release preflight（ubuntu）失败**：`codeforge-workspace` 测试模块无条件 `use std::path::{Path, PathBuf}`，而 `PathBuf` 仅被 `#[cfg(windows)] relative_is_case_insensitive_on_windows` 消费，Linux 上成死 import 触发 `-D unused-imports`（Build/Publish 被跳过、**未产出任何预发布或资产**）。将 `PathBuf` 收敛为 `#[cfg(windows)] use std::path::PathBuf;`（`Path` 各平台仍无条件用）。已逐一复核全仓 `#[cfg(windows)]`/`#[cfg(unix)]` 站点均为受控语句/带对偶的函数，无同类模块级死 import。本机 GNU fmt/clippy `--locked -D warnings`/test 全绿（138）；待分支 CI 在 ubuntu 复验 | §8 步骤 8 CI |
| `v2.0.0-rc.2` 候选 | 因 rc.1 tag 的 release preflight 在 ubuntu 挂于死 import 且**从未产出预发布**，经用户授权按「不覆盖历史标签」原则向前切版：`[workspace.package]`/`Cargo.lock`/桌面 `package.json`/`tauri.conf.json` 版本 1.1.1→…→2.0.0-rc.2、新建 `docs/releases/v2.0.0-rc.2.md`、CHANGELOG 增 rc.2 小节并把 rc.1 标注「unpublished」。`check_release_metadata.py --tag v2.0.0-rc.2` 通过；fmt/clippy `--locked -D warnings`/test `--locked` 全绿（138）；`codeforge --version` = `codeforge 2.0.0-rc.2`（贴住 CI 冒烟断言）。分支 CI `49116837343` ubuntu+windows+MSRV 全绿已复验 | §11 步骤 8 |
| `v2.0.0-rc.3` tag 复验失败 → `v2.0.0-rc.4` 候选 | rc.3 tag `release.yml`（7d11b89）终态：Release preflight + Build linux-x64 success，**Build windows-x64 仍挂于同一 `... for msi target` 报错、Publish 跳过**——根因是「Build release bundles」step 未声明 `shell:`，Windows runner 默认 PowerShell，`${{ }}` 外层虽是 expression 但真正传参走 bash step 写入的 `$TAURI_ARGS` 环境变量在 PowerShell 不展开，`tauri build` 收不到 `--bundles` 而回落 `tauri.conf.json` 的 `targets:"all"`，故 msi 照跑。rc.4 删除 `$TAURI_ARGS` 两段式方案，改在 run 命令内用 **shell 无关的 GitHub expression** `${{ matrix.platform == 'windows' && (contains(env.RELEASE_TAG, '-') && '--bundles nsis' || '--bundles msi,nsis') || matrix.tauri_args }}` 直接内联（GitHub 在交由任何 shell 前完成替换，pwsh/bash 均生效）。除 release.yml 与版本号外**无 Rust/桌面/CLI 源码改动**（rc.4 代码 == rc.1 代码）。按「不覆盖标签」原则向前切 **rc.4**（rc.3 亦标 unpublished）：`[workspace.package]`/`Cargo.lock`(14)/`package.json`/`tauri.conf.json`→2.0.0-rc.4、新建 `docs/releases/v2.0.0-rc.4.md`、CHANGELOG 增 rc.4 小节并补 rc.3「unpublished」留痕。待本机 fmt/clippy/test `--locked` + `check_release_metadata.py --tag v2.0.0-rc.4` 复验后打 tag 推 CI | §11 步骤 8 |
| `442f53d` + `v2.0.0-rc.4` **已发布** | rc.4 本机三门复验通过（fmt `--check` OK、clippy `--workspace --exclude codeforge-desktop --all-targets --offline --locked -D warnings` exit 0、`cargo test` **138 passed / 0 failed** PIPE_EXIT=0）、`check_release_metadata.py --tag v2.0.0-rc.4` 一致。提交 `442f53d`、切 tag `v2.0.0-rc.4` 并推 branch+tag 触发 `release.yml`。run `49129538554`（event=push，head 442f53d）终态 **conclusion=success，四 job 全绿**：Release preflight / Build linux-x64 / **Build windows-x64**（NSIS expression 生效，不再挂 msi）/ Publish and verify release。`gh release view v2.0.0-rc.4`：`prerelease:true`/`draft:false`/published 2026-12-13T16:06:36Z、6 资产 `checksums.txt`+`codeforge-cli-v2.0.0-rc.4-x86_64-pc-windows-msvc.zip`+`...-x86_64-unknown-linux-gnu.tar.gz`+`CodeForge.Engine_2.0.0-rc.4_amd64.AppImage`+`_amd64.deb`+**`_x64-setup.exe`（NSIS，无 msi）**；发布 job 内 `gh release download`+`checksum_release_assets.py verify` 全过（=发布后真实回读校验）。`make_latest:false` 故仓库 Latest 仍 v1.1.1。**Genesis §8 步骤 8「可评审已发布 RC」达成**；Draft PR #89（base main，head genesis/g1-implementation）随分支推送更新、`mergeable:MERGEABLE`/`mergeStateStatus:CLEAN`、仍 draft 待评审。剩余：真实外部 MCP 客户端 8 场景（BLOCKED）、macOS runner、桌面运行期启动交互（blocked）、`deny.toml`/CodeQL dismissed 处置（需授权）、D-09 `EvidenceLevel`、PB-06/07、CE-08 等 §5 pending | §11 步骤 8 |
| `d5558e3` + `v2.0.0-rc.3` 候选 | rc.2 tag 的 `release.yml`：**Release preflight + Build linux-x64 均 success，唯 Build windows-x64 挂于 Tauri WiX `.msi` bundler 报 `optional pre-release identifier in app version must be numeric-only ... for msi target`**（`2.0.0-rc.N` 含字母 pre-release 段），Publish 跳过、仍未产出预发布。经 `gh search code` 定位该报错仅在 `tauri-bundler/src/bundle/windows/msi/mod.rs`，属 msi 专属，NSIS 不受限；`package_release_assets.py` 本已接受 `.exe` 安装器。修 `release.yml`：新增 Resolve 步骤——Windows **预发布** `--bundles nsis`、稳定版 `--bundles msi,nsis`、Linux 不变；并放宽 publish `fail_on_unmatched_files:false`（缺 msi glob 不再中止，仍由 checksum 生成/校验与 upload-artifact `if-no-files-found:error` 兜底）。因发布只能跑 tag 上的 workflow 版本，按「不覆盖标签」原则向前切 **rc.3**（rc.2 亦标 unpublished）：版本/`Cargo.lock`(14)/桌面 manifest→2.0.0-rc.3、新建 `docs/releases/v2.0.0-rc.3.md`、CHANGELOG 增 rc.3 小节。`check_release_metadata.py --tag v2.0.0-rc.3` 通过；本机 fmt/clippy `--locked -D warnings`/test `--locked`（138）复验中（注：此 NSIS 方案在 rc.3 tag 实测未生效，见上两行） | §11 步骤 8 |
| `a49e32e` 可信授权来源 + stdio 在飞取消（A/B） | **A 授权来源**：政策层唯一化后新增三类可信来源（宿主会话环境 `CODEFORGE_ALLOW_{WRITE,EXECUTE,PUBLISH}`/`CODEFORGE_ALLOW_PROGRAMS`/`CODEFORGE_GRANT_WORKSPACES`、仓库外 `$CODEFORGE_POLICY_FILE`/平台配置目录 `[[grant]]`、宿主注入 `Authorization::with_grants`），仓库内 `.codeforge/policy.toml` 降级为**仅限制层**并把自授权记入 `ignored_self_grants`；`Execute` 拆两问（等级 `CF_POLICY_DENIED` / 程序列表 `CF_POLICY_COMMAND_DENIED`），只读富化降到 `Analyze`；解析失败按 `CF_POLICY_CONFIG_INVALID` 失败即关闭。用户要求的 5 项最小验证逐条有回归：仓库自授权无效、可信 grant 成功执行、列表内通过/列表外拒绝、grant 不跨工作区复用、拒绝先于副作用（`crates/codeforge-mcp/src/tools.rs` 5 测 + `codeforge-protocol/src/policy.rs` 10 测 + `codeforge-verification` 2 测）。**并修复真实缺陷**：`session_grant_from_env` 以结构体字面量存原始路径、绕过 `Grant::new` 的 `canonical_root`，致 Windows 上 `\\?\` root 永远匹配不上（`prefix_eq` 跨形态判否，刻意不放宽以免削弱失败即关闭）——由真实子进程测试暴露。**B 运行中取消**：`jsonrpc.rs` 串行循环改三段调度（intake 内联执行通知且永不回信 / 每请求任务经 `Semaphore(8)` + 排队上限 64 超限显式 `-32000` / 单写任务独占 `BufWriter` 与唯一 `watch::Sender`），帧上限 1 MiB 超限拒绝后流继续，`"id": null` 归一为通知，取消先于注册由 tombstone（上限 128）兜底，断线 + `SHUTDOWN_GRACE(10s)` 有界收尾，序列化失败降级为固定 `-32603` 不再 `unwrap` panic。新增 `crates/codeforge-mcp/tests/stdio_cancellation.rs`：以 `CARGO_BIN_EXE_codeforge-mcp` 起真实服务进程、授权只来自会话环境变量，对约 20s 验证命令在飞 3s 后取消，断言及时终止（`_meta.duration_ms >= 1000`）、`reason:"cancelled"` 且 `summary.passed==0` 不计通过、后续 `project_inspect` 仍 `ok:true`、断线后进程退出；**不依赖任何外部大模型客户端**。设计写入 ADR-0006/ADR-0007（新建），README ADR 索引、SECURITY_MODEL §2.2/§2.3、AGENT_INTERFACE §3.5/§7（并如实记 CLI `SIGINT` 仍未接取消）、ACCEPTANCE_MATRIX 新增 §3.2 与 AU-08/AU-09 同步。本机 GNU fmt `--check` OK、clippy `--workspace --all-targets --offline -D warnings` exit 0、`cargo test --workspace --exclude codeforge-desktop --offline` **171 passed / 0 failed**（mcp 45 lib + 1 集成、protocol 23）；`scripts/verify_mcp_agent_acceptance.py` 重跑 exit 0（条件 3–8 PASS）。未打 tag；PB-06 与本提交均**不在任何已发布资产内**，随下一候选一并交付，并随分支更新 Draft PR #89 | §5 授权/取消、§6 ADR |
| PB-06 Windows 保留设备名（§5 安全） | 新增共享检测器 `codeforge_protocol::path::windows_reserved_device_name`（`crates/codeforge-protocol/src/path.rs`，全平台可单测）：识别 CON/PRN/AUX/NUL/COM0-9/LPT0-9，覆盖 `CON.txt`/`COM1.tar.gz`/尾随点空格/跨组件 `src/CON.txt`，不误伤 `config.txt`/`COM10`/`COM`/`COMA`。接入两处边界：workspace `resolve_checked`（读，经 `enforce_reserved_names` 仅在 Windows 抛 `WorkspaceError::ReservedDeviceName`，Unix 视作普通文件仍运行检测器不留 dead code）与 transform `resolve_and_validate`（写，cfg(windows) 抛 `TransformError::ReservedDeviceName`）；MCP 新增 `transform_error` 映射并给 `workspace_error` 补 `CF_RESERVED_NAME`(Denied) 臂。本机 GNU fmt/clippy `--locked -D warnings`/test 全绿（**142 通过**，protocol 检测 2 测 + workspace unix 放行测本机跑）；**分支 CI `49134789671` 三 job（MSRV/ubuntu/windows-latest）全绿**，windows 日志显式 `resolve_rejects_reserved_device_name_on_windows`/`preview_rejects_reserved_device_name_on_windows`/`path::tests::detects_windows_reserved_device_names` 均 ok、全测 0 failed。未打 tag、未切版，仅推进 §5 待办，随分支更新 Draft PR #89 | §11 步骤 8 |

## 3. §5 修复清单状态

| 项 | 状态 | 说明 |
|---|---|---|
| undo/路径边界 | ✅ 完成 | workspace `resolve_checked`；transform `resolve_and_validate` 全路径规范化；末段 symlink；历史 id/路径重校验 |
| 变更/事务 | ✅ 完成 | temp+fsync+rename、条件回滚、**历史完整性哈希（TX-04）**、**工作区排他锁（CM-04）**、**多文件部分失败回滚（TX-06）**、**rename 前回读校验（TX-03）** 全部落地并有回归测试 |
| 命令执行与授权 | ✅ 部分 | CE-01/03/04/05 已做；政策引擎已唯一化（迁至 `codeforge-protocol`），`VerificationPipeline::run_command` 现按 `policy_root` 重新校验 `Execute` 与程序允许列表；`.codeforge.toml` 自定义命令默认绑定仓库政策（拒绝自授权）。**ADR-0006 已落地**：生效权限只来自可信来源（会话环境 / 仓库外可信文件 / 宿主注入），仓库 `.codeforge/policy.toml` 仅作限制层并记入 `ignored_self_grants`；`Execute` 拆成等级问句与程序问句（`CF_POLICY_DENIED` vs `CF_POLICY_COMMAND_DENIED`）；只读富化降到 `Analyze` 级并按等级生效允许列表；本轮复核并修复**会话环境 grant 未规范化**缺陷（`session_grant_from_env` 绕过 `canonical_root`，致 `CODEFORGE_GRANT_WORKSPACES` 在 Windows 上永远匹配不上 `\\?\` root，真实子进程实测 `CF_POLICY_DENIED`），回归由 `stdio_cancellation.rs` 承担。**未做**：`codeql --program` 收紧、CE-08 发布分离、CLI `benchmark`/fleet 沙箱/桌面侧 `policy_root` 绑定（PB-07） |
| 进程生命周期 | ✅ 完成 | 进程树终止已做；取消令牌 CN-01…CN-04 贯穿 protocol/verification/transform/MCP 四层并有回归测试；`notifications/cancelled` → 在飞请求表 → `VerificationPlan::with_cancellation` 端到端接通。**ADR-0007 已落地**：stdio 传输由串行循环改为「读取/派发 + 每请求任务 + 单写任务」三段调度，并发（8）/排队（64）有界且超限显式 `-32000`，帧上限 1 MiB，通知内联执行故取消在长任务执行期间真实可达；取消先于注册由 tombstone 兜底；断线与 `SHUTDOWN_GRACE` 收尾有界。真实子进程验收 `crates/codeforge-mcp/tests/stdio_cancellation.rs` 在 Windows 实跑通过（握手、在飞取消、`reason:"cancelled"` 且不计通过、后续请求可用、断线后退出）；unix 后代心跳断言与 macOS/远端 runner 仍待验 |
| 验证判定与误改写 | ✅ 完成 | `accepted()`、Go/C 槽位、format/lint 冒充、GO-PERFORMANCE-001 反例 |
| 证据（§7） | ✅ 完成 | 丢弃的 `_after`、UUID 字典序 `latest()`、`verification_run` 绑定 `plan_hash`、结构化退出码/取消理由（EV-03 + CN-04 `reason: "cancelled"`）、多文件部分失败恢复（TX-06）、MCP 端取消通知 → 工具消费（CN-01/02/03）全部落地并有回归测试 |

## 4. 关键决策（D-01…D-15 已由施工接管）

| 决策 | 选择 | 理由/备注 |
|---|---|---|
| D-01 授权来源 | D（策略文件默认 + 高危逐次审批） | 步骤 3 先落地 `Execute`/`Write` 默认拒绝与策略文件；MRTR 审批留待真实客户端验证 |
| D-02 MCP 依赖 | 先自实现最小 stdio 适配器，不引入 `rmcp` | 避免离线构建与 MSRV 风险；协议稳定后再评估 |
| D-03 握手 | 仅实现 2026-07-28 `initialize` | 旧握手兼容仅在目标客户端不支持时回退 |
| D-04 长任务 | 本地句柄轮询 | Tasks 扩展延后 |
| D-05 传输 | 仅 stdio | 不实现 Streamable HTTP |
| D-06 枚举扩展 | 暂用附加字段，不新增枚举值 | 避免破坏性变更 |
| D-07 plugin | 废弃（后续删除迁移路径） | 步骤 7 |
| D-08 scheduler | 重写为取消/超时基础设施 | 步骤 6 |
| D-09 core::ai 等 | `core::ai` ✅ 删除（`e723372`）；孤儿 `engines/*/engine.toml` ✅ 删除（`a37666f`，元数据已在 `codeforge-engines/src/tools.rs`）；`TaskRecord`/`TaskStatus` ✅ 删除（`d591cb4`）；`EvidenceLevel` 改为类别集合（待，阻塞 G4） | 步骤 7 |
| D-10 定位元数据 | 暂不改（公共契约，需单独授权） | 记录为「待用户授权」 |
| D-11 路径边界 | 直接切换（已提交）+ 回归测试 | 与原「观察期」建议的偏差：破坏面由回归测试与错误信封兜底 |
| D-12 LSP | Rust + TypeScript 起步 | G2 |
| D-13 fleet 闸门 | 降级为复用统一政策层 | 步骤 5 |
| D-14 证据保留 | 分级 + 归档，保留期用户可配 | G4 |
| D-15 版本 | 语义化主版本（v2.0.0-rc.1 候选）+ 迁移说明 | 步骤 8 |

## 5. 待办（按 §10 施工序）

1. ✅ 恢复基线/关键决策
2. ✅ 修复越界写入/误改写/误判验证/失控执行
3. ✅ Core API + MCP 工作流（`codeforge-mcp` crate 已落地：传输、信封、策略、12 工具、端到端 smoke）
4. **✅ 完成**：12 工具行为单测全覆盖（`dependency_trace` 已诚实返回 unavailable；provenance 标注；`symbol_lookup`/`verification_run` 于 `6ebff6c` 补齐）。语言矩阵（Rust/TS-JS/Python 优先）为持续项。
5. **进行中**：CLI/fleet/desktop 统一业务路径（政策层唯一）——政策引擎已迁至 `codeforge-protocol` 并接入 `run_command` 与 `.codeforge.toml` 命令；交互式入口（CLI 显式命令、fleet `--apply`）视作操作者授权，不重复叠加授权
6. **✅ 完成**：验证/证据/取消/恢复（TX-03/04/06、EV-03、CM-04、CN-01…CN-04 全部落地并有回归测试）
7. **进行中**：删除迁移后重复路径与无用依赖（unused-dependency 警告清单）——已清 ✅：benchmark/plugin/git 的 `tracing`、core 的 `codeforge-plugin`/`codeforge-scheduler`、git 的 `codeforge-protocol`、scheduler 的 `tokio-util`、engines 的 `tokio`→dev-deps，并去掉随之失效的 `[workspace.dependencies]` 项与 `authors`/`homepage`/`keywords`/`categories`（`c2f8176`）；`core::ai` 删除（D-09，含 `async-trait`）（`e723372`）；`codeforge-plugin` crate 删除（D-07，连带 `semver` 工作区依赖）（`737a99f`）；`codeforge-scheduler` crate 删除（D-08，取消/超时由 `protocol::CancellationToken` 承载）（`c79a3c5`）；孤儿 `engines/*/engine.toml` 删除 + PLUGINS/SECURITY/README 失实文档修正（D-09）（`a37666f`）；`protocol::TaskRecord`/`TaskStatus` 删除（D-09，保留 `EngineMetadata`/`PluginPermission`）（`d591cb4`）；**待做（D-09 末项）**：`EvidenceLevel`→类别集合（阻塞 G4，可与证据模型同批）。
8. 真实客户端验收 + 迁移文档 + RC 交付：rc.1—rc.4 依「不覆盖历史标签、向前切」处置，`v2.0.0-rc.4` 预发布已上线（run `49129538554` 四 job 全绿、6 资产发布后回读 checksum 全过、`make_latest:false`）。**余项**：下一个候选须合入 PB-06 与其后的授权来源（A）/传输并发与在飞取消（B）修复；真实外部 Agent 8 场景仍 BLOCKED（§7 第 7 项），第一类程序化验收已具备真实子进程基础（§3.2）。

## 6. 阻塞与未受影响工作

- 阻塞：无硬阻塞。外部真实 Agent 客户端（§8 验收 8 场景）尚未接入；若不可用按「BLOCKED + 可复现脚本」记录，不伪造。
- 不影响推进的前提下：桌面端 pnpm 构建未在本机复验（无 Node/MSVC 该轮未跑）。

## 7. 下一具体动作

1. **C 依赖分析真实能力**：`dependency_trace` 恒返回 `CF_ANALYSIS_UNAVAILABLE`、`project_map` 依赖边为空。按已约定的语言范围实现有意义结果，标注关系类型、来源、覆盖率与限制；项目级依赖 / 文件 import / 符号引用不得互相冒充；补成功、歧义与不支持三类验收。降级行为可以保留，但不得记为依赖分析能力完成。
2. **D 证据关联与写出边界**：`evidence_export` 关联真实任务的请求→变更→验证计划→结果→环境，支持多证据类别（D-09 末项 `EvidenceLevel`→类别集合）；旧字段可留，单一等级不可再作为唯一口径；写出全部复用受控工作区接口；处理 `.codeforge` 或证据子目录为链接时的边界、重复导出、并发写与失败恢复；区分内容完整性 / 来源可信 / 签名状态。
3. **E MCP 发行入口**：`release.yml` 与 `package_release_assets.py` 从不打包独立 MCP 服务，CLI 也没有 MCP 启动子命令。选定可维护的投递路线后，从**下载并解压的候选包**验证版本、启动、握手、`tools/list`、关键成功流程与取消；开发目录的调试二进制不算证据。
4. **F 协议与记录一致性**：执行记录的协议版本与实际 `PROTOCOL_VERSION` 不一致。依官方规格、真实客户端与兼容性测试定支持策略，同步实现、配置示例、ADR、验收矩阵与发行说明；连带修正 `MODULE_MAP.md` 的 rmcp 失实表述与 rc.4 发行说明缺启动路径。
5. **PB-07 受控构造与工作区绑定**：`WorkspacePath` 受控构造/绑定，防普通路径或反序列化绕过约束；CLI `benchmark`、fleet 沙箱等未绑定 spawn 面补齐 `policy_root`/`Authorization`；链接与竞态在真实 I/O 边界处理；审计 MCP/CLI/fleet/desktop/history/cache/evidence 路径。
6. **供应链与代码扫描**：`deny.toml` 真正接入 CI（不得靠扩大忽略项或降低检查强度取绿）；CodeQL 7 条历史告警逐条核对，该修则修并验证，仅在有具体理由时保留。不批量忽略，不为绿色状态擅改远端处置；远端权限不足不阻塞源码整改。
7. **两类验收分开推进**：第一类程序化服务端验收（可信授权→生成预览→应用真实变更→运行验证→导出关联证据→核对最终文件与验证结论，另覆盖拒绝、取消、失败恢复、计划变更与并发冲突）；第二类真实外部 Agent 八场景（用现有授权与当前可用客户端，确实不可用则记录尝试、精确缺失条件与可复现材料并标 BLOCKED）。不得把第一类冒充第二类，也不得把第二类阻塞扩散为第一类无法开展。桌面端构建 / 安装 / 启动 / 关键交互分别记录，macOS 必要性依本轮实际支持承诺。
8. **新候选版本**：保留 rc.1—rc.4，不移动旧标签、不覆盖旧发行资产；把 PB-06 与本轮（A 授权来源、B 传输并发与在飞取消）及后续修复合入下一个候选，不为每个小修切一版。发布前用明确的必需资产清单核对；在既有预发布授权内继续发布，若授权确实不存在则完成候选工件、发行草稿与全部可完成验证，并在最终报告中一次性提出具体发布动作。不因 Stable 更易满足安装器版本格式而提前发布 Stable。