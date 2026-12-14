# 验收标准（ACCEPTANCE_CRITERIA）

> 状态：G0。**本文件区分“已达成 / 部分达成 / 未验证”，不得把未验证项记为通过。**
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。

## 1. G0 验收（逐项对照）

| # | 验收要求 | 依据 | 状态 |
|---|---|---|---|
| 1 | 完整源码级审计基础 | [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md)（`cargo metadata`/`cargo tree` 实证边集）、[MODULE_MAP.md](MODULE_MAP.md)（13 crate + 桌面端的行数/依赖/消费者/判定）、各文档“现状缺口（已验证）”表（均带 `file:line`） | **已达成** |
| 2 | 目标模块边界清晰 | [ARCHITECTURE.md](ARCHITECTURE.md) §3–§8（每模块职责/输入/输出/依赖/生命周期/错误）+ §2 单向分层 + [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md) §4 允许/禁止依赖表 | **已达成** |
| 3 | 新旧 crate 映射完整 | [MODULE_MAP.md](MODULE_MAP.md) §1（现状清单）、§2（目标模块→来源→处置）、§3（拆分依据）、§4（废弃/接入决策）、§5（物理 crate 建议） | **已达成** |
| 4 | Agent API schema 可实现 | [AGENT_INTERFACE.md](AGENT_INTERFACE.md)：统一成功/错误信封、错误码命名空间、通用输入字段、12 个工具各自的用途/权限/输入/输出/错误/超时取消/证据/能力边界、工具→现有 CLI 映射、MCP 映射 | **已达成**（实现属 G1） |
| 5 | MCP 技术路线有协议依据 | [PROTOCOL_DESIGN.md](PROTOCOL_DESIGN.md) §2（协议版本、基础协议、tools、stdio、扩展与废弃项，均标注为已验证协议事实）+ §3 分层证明 MCP 仅为适配器 + §6 决策点 | **已达成**（`rmcp` 引入需授权） |
| 6 | 权限与安全模型可转化为测试 | [SECURITY_MODEL.md](SECURITY_MODEL.md) §12（PB/CE/CN/TX/CM/EV/SR/PI + 权限共 ≥50 条用例）、[VERIFICATION_MODEL.md](VERIFICATION_MODEL.md) §9（VR-01…VR-16）、[EVIDENCE_MODEL.md](EVIDENCE_MODEL.md) §9（EVT-01…EVT-14） | **已达成**（测试实现属 G1/G4） |
| 7 | Genesis 路线图有明确交付门禁 | [ROADMAP.md](ROADMAP.md) G0–G5（目标/交付物/依赖/技术选择/测试策略/验收/风险/非目标）+ 阶段间门禁 + G1 真实 Agent 端到端验收 8 条 | **已达成** |
| 8 | 无未解释的重大架构决策 | `adr/ADR-0001…0005`（产品边界、核心架构、Agent 接口、安全模型、证据模型），每条含背景/决策/理由/后果/替代方案/状态 | **已达成** |
| 9 | 现有 Stable 发布不受影响 | 本轮**零代码变更**：`git status --porcelain` 仅显示 `?? docs/genesis/`；未提交、未推送、未改 tag/release、未升级依赖、未改许可证；v1.1.1 release 未触碰 | **已达成** |
| 10 | 全部交付物经过交叉一致性检查 | 见 §4 交叉一致性检查表 | **已达成**（检查结果见 §4） |

## 2. 本轮实际执行的验证（如实记录）

| 命令 | 结果 | 限制 |
|---|---|---|
| `cargo fmt --all -- --check` | **exit 0** | 无 |
| `cargo +stable-x86_64-pc-windows-gnu clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings` | **exit 0** | **非 CI 目标**：本机无 MSVC 工具链，改用 windows-gnu 目标；排除 `codeforge-desktop` |
| `cargo +stable-x86_64-pc-windows-gnu test --workspace --exclude codeforge-desktop --offline` | **exit 0**；合计 **84 passed / 0 failed / 1 ignored**（含 doc-tests） | 同上；被忽略的是 `codeforge-verification` 中 `#[ignore]` 的子进程夹具 |
| `cargo clippy` / `cargo test`（MSVC 目标，含 desktop） | **未执行（BLOCKED）** | 本机缺少 MSVC/Visual Studio；Git for Windows 的 `link.exe` 遮蔽 MSVC 链接器导致链接失败 |
| `pnpm install --frozen-lockfile --dir apps/desktop` + `pnpm --dir apps/desktop run build` | **均 exit 0**（详见 §2.1） | 仅本地证据，不等于 CI 证据 |
| `cargo metadata --offline --no-deps` / `cargo tree --offline` | 成功，用于 [DEPENDENCY_GRAPH.md](DEPENDENCY_GRAPH.md) | 未跑 `cargo tree -e all`（dev/build 依赖未纳入） |
| `cargo audit` / `gitleaks` / CodeQL | **未执行** | 属 CI 安全工作流职责；本轮仅审阅工作流定义与既有结果 |

### 2.1 桌面端构建（本机实际结果）

| 项 | 结果 |
|---|---|
| `pnpm install --frozen-lockfile --dir apps/desktop` | **exit 0**（pnpm v12.28.0，耗时约 5m55s，全部依赖来自本地 store，`downloaded 0`） |
| `pnpm --dir apps/desktop run build`（`tsc -b && vite build`） | **exit 0**（类型检查通过，产物构建完成，约 4.45s） |

限制：本机证据，**不等于 CI 证据**；未运行 `pnpm --dir apps/desktop run lint`；未运行 Tauri 打包（`tauri build`）；未运行 `check_desktop_browser.py`（该脚本使用合成 `__TAURI_INTERNALS__` 夹具）。

### 2.2 本机工作树与审计基线的差异（已核对）

本机 `HEAD` 为 `b52f32526b2525810f62215b0be004f7e298b989`，审计基线为 `origin/main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`（本机落后 1 个提交，#87）。

| 差异范围 | 基线相对本机的变化 | 对本轮结论的影响 |
|---|---|---|
| `crates/`（全部 Rust 源码） | **无差异**（`git diff --stat HEAD origin/main -- crates/` 为空） | 全部源码级 `file:line` 引用对基线成立 |
| `.github/workflows/{ci,glib-security,release,security}.yml` | Action 由 tag 改为 SHA 固定；`release.yml` 顶层权限由 `contents: write` 收窄为 `contents: read`，仅 `publish` 作业保留 `contents: write` | 工作流相关引用已**逐条对 `origin/main` 复核**：`release.yml:165` `overwrite_files: true`、`ci.yml:21` 矩阵仅 ubuntu+windows、`ci.yml:55` clippy `--all-targets --all-features`、`ci.yml:58` test `--lib --bins --tests`、`ci.yml:124` MSRV 仅 `cargo check --workspace --all-targets --locked` |
| `Cargo.lock` | 仅 `serde_json` 1.0.154 → 1.0.157 | `Cargo.lock:1595-1596`（vendored `glib` 0.18.5 无 `source`/`checksum`）已对 `origin/main` 复核，行号未偏移 |
| `apps/desktop`（`pnpm-lock.yaml`、`pnpm-workspace.yaml`、Monaco 补丁、第三方 notice）与 `THIRD_PARTY_LICENSES.md`、`security/minimatch-compatibility.md`、`scripts/verify_offline_editor_notices.cjs` | 依赖锁定与第三方声明更新 | §2.1 的桌面端构建是在**本机 `b52f325` 锁文件**上执行，未在基线锁文件上重跑 |

结论：Rust 侧结论与源码引用对基线成立；桌面端构建证据对应本机提交，**不构成基线证据**（见 §5）。

## 3. 阶段验收（摘要，详见 ROADMAP）

| 阶段 | 关键验收 |
|---|---|
| G1 | 真实外部 Agent 经 MCP stdio 完成只读端到端任务（8 条，见 ROADMAP §G1）；权限拒绝无副作用；取消无残留；工作区哈希不变 |
| G2 | `dependency_trace` 对支持语言返回真实依赖链；不支持语法显式 `unavailable`；启发式结果带 provenance 且不得表述为语义事实。**G1 已提前交付语法级部分**（[ADR-0009](adr/ADR-0009-dependency-analysis.md)：七种语言的导入解析 + 清单包依赖，`capability.level` 为 `syntax`/`heuristic`）；本阶段余项为语义层，且「不支持语法」的口径已从整工具 `unavailable` 改为逐文件 `coverage.unsupported_files` + `CF_ANALYSIS_UNSUPPORTED_LANGUAGE` |
| G3 | 成功写入必有事务 + 证据；篡改历史被检测；越界被拒绝；`safe` 修复不产生错误改写 |
| G4 | 缺失类别显式列出；证据可校验（哈希链）；单仓库路径也产生证据；无统一质量分数 |
| G5 | 无死边；无重复闸门；适配器不绕过策略层；三适配器能力集合对齐 |

## 4. 交叉一致性检查表

| 检查项 | 方法 | 结果 |
|---|---|---|
| 目标模块名称在 ARCHITECTURE / MODULE_MAP / DEPENDENCY_GRAPH / MIGRATION_PLAN 中一致 | 逐文档比对模块清单 | 一致（`foundation`、`protocol`、`observability`、`workspace`、`git`、`parser`、`semantic`、`graph`、`project`、`agent`、`mcp`、`cli`、`jsonrpc`、`execution`、`transform`、`verification`、`policy`、`evidence`、`baseline`、`benchmark`、`fleet`）；检查中发现 DEPENDENCY_GRAPH §4 依赖表缺 `baseline`/`benchmark`/`fleet` 三行，已补齐 |
| 分层编号一致（L0–L5） | 比对四份文档的分层表 | 一致 |
| 权限等级一致（Read/Analyze/Prepare/Write/Execute/Publish） | 比对 AGENT_INTERFACE / SECURITY_MODEL / ARCHITECTURE | 一致 |
| 证据类别一致（7 类 + Unverified） | 比对 VERIFICATION_MODEL / EVIDENCE_MODEL / AGENT_INTERFACE | 一致 |
| 规则编号无冲突 | SECURITY_MODEL 用 PB/CE/CN/TX/CM/EV/SR/PI；VERIFICATION_MODEL 用 VC/VP/VX/VG/VR；EVIDENCE_MODEL 用 ER/EP/EVT | 无冲突；每个编号仅定义一次，其余为范围引用 |
| 12 个工具在 AGENT_INTERFACE 与 ROADMAP/ACCEPTANCE 中一致 | 比对工具清单 | 一致（12 个工具名在 7 份文档中出现，无异名） |
| 现状缺口引用可回溯 | 每条缺口均含 `crate/path:line` | 全部含定位；关键引用已逐条打开源码核对（workspace / transform / protocol / engines / core / fleet / cli / git / scheduler / plugin / baseline / benchmark / `Cargo.lock` / `release.yml`）；核对中修正 3 处行号区间（workspace `190-231`→`190-233`、`233-236`→`235-238`） |
| 文档内部链接可解析 | 脚本遍历全部相对链接并检查目标存在 | 无断链 |
| 审计基线一致 | 各文档头部基线 SHA | 全部 19 份文档（14 篇正文 + 5 篇 ADR）均为 `9c04c556fea242d70f41719d7bcf816c181525c9`；检查中发现 PROTOCOL_DESIGN 缺基线标注，已补；文档中未出现其他 40 位 SHA |
| 与既有 `docs/` 不冲突 | 既有 `docs/EVIDENCE_MODEL.md`、`docs/VERIFICATION.md`、`docs/SECURITY.md` 描述现状实现，本目录为 G0 提案；差异在 [RISKS.md](RISKS.md) 记录 | 已记录，未修改既有文档 |
| 未把“未验证”写成“已验证” | 检查各文档“未验证事项”小节 | 各文档均含该小节 |
| 本轮未产生代码变更 | `git status --porcelain` | 仅 `?? docs/genesis/` |
| 本机工作树与基线的差异已核对 | `git diff --name-only HEAD origin/main`，并对 `origin/main` 逐条复核工作流与 `Cargo.lock` 引用 | `crates/` 无差异；工作流/`Cargo.lock` 引用对基线成立；差异与影响见 §2.2 |

## 5. 未验证事项（G0 层面）

- MSVC 目标与 CI 等价性未验证（本机工具链限制）。
- `cargo tree -e all`（dev/build 依赖）未跑。
- 未构造 PoC 验证 `undo` 越界写入、符号链接逃逸、进程树残留（均为静态判断，见 SECURITY_MODEL §13）。
- 未评估 `.codeforge.toml` 任意命令在真实仓库中的触发面。
- 未验证 `rmcp` 与本仓 MSRV/edition 的兼容性。
- 未运行 `pnpm --dir apps/desktop run lint`、`tauri build`、`check_desktop_browser.py`。
- 桌面端 `pnpm install` / `pnpm build` 在本机 `b52f325` 锁文件上执行，**未在基线 `9c04c55` 锁文件上重跑**（见 §2.2）。
- 未逐条核对全部 `file:line` 引用；已核对的是本轮写入文档中引用的关键位置（见 §4）。
