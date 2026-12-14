# ADR-0008：MCP 协议版本支持策略（legacy-only @ `2024-11-05`）

- 状态：**已接受（G1 施工中）**，支持策略与兼容性测试已落地，真实客户端行为未验证
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `e4498cb`（在其上继续施工）
- 关联：[ADR-0003](ADR-0003-agent-interface.md) 协议依据与 D-03、[ADR-0007](ADR-0007-stdio-transport-concurrency.md) §8 第 8 条的前向引用、[ADR-0011](ADR-0011-mcp-delivery-route.md) 验收脚本的协议版本断言、[PROTOCOL_DESIGN.md](../PROTOCOL_DESIGN.md) §1/§2/§7 D-2/§8

> 编号说明：ADR-0008 此前在 [README](../README.md) 与 [ADR-0009](ADR-0009-dependency-analysis.md) 中登记为「预留」。本 ADR 占用该编号，处理 §7 待办 F 项。

## 背景

待办 F 要求：执行记录的协议版本与实际 `PROTOCOL_VERSION` 不一致，须依**官方规格、真实客户端与兼容性测试**定支持策略，并同步实现、配置示例、ADR、验收矩阵与发行说明。

### 代码现状（全部为本轮实测行号）

| 现状 | 位置 | 含义 |
|---|---|---|
| 唯一版本常量 `PROTOCOL_VERSION = "2024-11-05"` | `crates/codeforge-mcp/src/lib.rs:20` | 服务端只声明一个修订 |
| `initialize` 应答该常量，**完全不读**客户端声明的 `params.protocolVersion` | `lib.rs:150-172` | 无协商、无拒绝、无降级信号 |
| 未实现 `server/discover`；未知方法一律 `-32601` | `lib.rs:66-71` | modern 必须项缺席 |
| `tools/list` 却携带 `resultType`/`ttlMs`/`cacheScope` | `lib.rs:182-187` | 按本仓 [PROTOCOL_DESIGN](../PROTOCOL_DESIGN.md) §2.1:23 与 §2.2:39，这三项属 `2026-07-28` 形状 |
| 队列超限用 `-32000` | `jsonrpc.rs:294` | 落在 PROTOCOL_DESIGN §2.1:29 标为「legacy、不得新分配」的区间 |
| 无 `rmcp` 依赖 | `crates/codeforge-mcp/Cargo.toml`（依赖仅 core/engines/git/protocol/transform/verification/workspace + regex/serde/serde_json/tokio/toml/uuid），`Cargo.lock` 亦无 | 手写 JSON-RPC，与 `MODULE_MAP.md:121`「唯一依赖 `rmcp`」相反 |

### 官方规格事实（2026-12-14 复抓 `modelcontextprotocol.io`，非推断）

- 当前修订为 **`2026-07-28`**。规格自称三类实现：**modern**（每请求在 `_meta` 携带版本、无握手）、**legacy**（`2025-11-25` 及更早、用 `initialize` 握手）、**dual-era**（两者都支持）。
- 版本随**每个请求**声明，服务端**独立**接受或拒绝每个请求；不支持时**必须**回 `UnsupportedProtocolVersionError`（`-32022`），`data.supported` 列出支持的版本、`data.requested` 列出被拒的版本。
- `server/discover` 是 modern 服务端**必须**实现的 RPC，返回支持的协议版本、能力与身份。
- stdio 向后兼容：客户端**应**先发 `server/discover` 探测，「任何**不被识别为 modern 的错误**」即回落 `initialize`。规格明写：被识别的 modern 错误（如 `-32022`）⇒ 判为 modern 服务端，客户端改用支持版本重试而**不回落**；**其余一律判为 legacy 服务端**。
- 兼容矩阵：**Legacy × Legacy = 按该 legacy 版本工作**；**Modern × Legacy = 失败**（服务端可自定义错误、可沉默、甚至用 legacy 语义处理时代歧义方法）；**Legacy × Dual-era = 工作**。
- 错误码分配：`-32000`–`-32019` 为 legacy 区间且**不得新分配**；`-32020`–`-32099` 保留给规范（含 `-32022`）；应用自定义码**应**分配在 JSON-RPC 保留区间之外。

### 结论与文档矛盾

本服务是 **legacy-only 服务端，修订 `2024-11-05`**（属 `2025-11-25` 及更早）。这本身不是缺陷——兼容矩阵里 Legacy × Legacy 是成立的——但它是**从未被声明、也从未被测过的事实**。五处文档各自说法不同：

| 文档 | 表述 | 与代码/规格的关系 |
|---|---|---|
| `EXECUTION_STATE.md` D-03 | 「仅实现 2026-07-28 `initialize`」 | **自相矛盾**：`2026-07-28` 无 `initialize`（PROTOCOL_DESIGN §2.1:24、ADR-0003 未验证项均已写明），且代码应答的是 `2024-11-05` |
| `MIGRATION_NOTES.md:21` | 「协议版本 `2024-11-05`（D-03：仅新握手）」 | 把 legacy 握手表为「新握手」，与 D-03 原意相反 |
| `ACCEPTANCE_MATRIX.md:102` | 「握手版本一致 … PASS」 | 未写「与什么一致」。实际只与自身常量一致，与文档声称的目标修订 `2026-07-28` 不一致；记 PASS 而依据缺失 |
| `MODULE_MAP.md:121` | 「`codeforge-mcp` … 唯一依赖 `rmcp`」 | 失实：该 crate 手写 JSON-RPC，无 `rmcp`；D-02/D-1 已决定先自实现 |
| `PROTOCOL_DESIGN.md:12/16` | 「目标规范版本 `2026-07-28`」、「实现 `server/discover`；是否兼容 legacy `initialize` 待决策」 | 实现恰好相反（只有 legacy、无 `server/discover`）；D-2 早已由 D-02 接管为「先自实现最小 stdio 适配器」 |

「执行记录的协议版本与实际 `PROTOCOL_VERSION` 不一致」的落点由此确定：**不是**某个记录字段抄错了常量（`tools.rs:1180` 记的就是 `crate::PROTOCOL_VERSION`），而是**验收记录声称的「版本一致」缺少依据**——`scripts/verify_mcp_agent_acceptance.py` 此前只记录 `protocolVersion` 而不断言，故记录可以声称任何版本仍 exit 0；该断言已随 ADR-0011 补上（`EXPECTED_PROTOCOL_VERSION` + `protocol_version_matches_server`）。

## 决策

1. **本轮把服务端明确定义为 legacy-only、修订 `2024-11-05`，并把这一身份写进线协议文档与验收记录。** `2026-07-28` 是**后续阶段目标**，不是本轮事实。理由：实现已经如此，声明它比改代码便宜且诚实；反之若继续把 `2026-07-28` 写成「目标版本」而不标注未实现，任何读者都会把「握手 PASS」读成「符合当前规范」。

2. **`initialize` 继续应答唯一支持修订，不读客户端声明的版本、不新增错误码。** 依 legacy 修订语义：服务端回它支持的版本，由客户端决定是否断开。**决定性理由**：若对 `initialize` 回 `-32022`，按规格「被识别为 modern 错误 ⇒ 判为 modern 服务端，客户端重试而不回落」，这会把一个 legacy 服务端**误分类**为 modern，反而破坏 dual-era 客户端本已可用的回落路径。规格中「不支持的版本应在错误里列出支持版本」那条是给 **modern-only 服务端**的 SHOULD，不适用于本服务。

3. **本轮不实现 `server/discover`。** 它是 modern 必须项，实现即把服务端变成 **dual-era**：需要按客户端时代分别服务、需要校验每请求 `_meta` 必填字段（缺失须 `-32602`）、需要无状态化。这超出待办 F「定支持策略」的范围，且会改变已在线协议面的行为。代价如实记录：**只讲 modern 且不回落的客户端连不上本服务**（兼容矩阵 Modern × Legacy = 失败）；dual-era 客户端可以连（探测得 `-32601` ⇒ 判为 legacy ⇒ 回落 `initialize`）。

4. **用测试钉住时代判定，而不只钉住版本号。** 新增 `server/discover` → `-32601` 的回归。这条比「应答版本等于某字面量」更承重：客户端的时代分类依赖它，而分类结果决定回落与否。将来若实现 `server/discover`，该测试**必须**同时改写，从而迫使「转为 dual-era」这个决策显式发生，而不是悄悄漂移。

5. **`tools/list` 的 `resultType`/`ttlMs`/`cacheScope` 保留，但记为「不是 modern 时代的证据」。** legacy 客户端忽略未知字段，故保留无行为损失；删除是无收益的线协议变更。**不得**据此宣称实现了 modern 修订，也不得把这三个字段当作 `2026-07-28` 兼容性的证据。

6. **`-32000`（队列超限）保留，但记为成为 dual-era 时的迁移项，且本轮发现它与本仓自述口径冲突。** [ADR-0007](ADR-0007-stdio-transport-concurrency.md) 决策 2 选 `-32000 Server busy`，而 `AGENT_INTERFACE.md:81` 自述「应用错误码分配在 JSON-RPC 保留区间（`-32768`–`-32000`）之外」，PROTOCOL_DESIGN §2.1:29 又核实 modern 规格把 `-32000`–`-32019` 标为 legacy 且不得新分配。三处口径互不完全一致：本轮是 **legacy 服务端**，`-32000`–`-32099` 在 legacy 语义下属实现自定义的 server error，故**当前不构成违规**；但转 modern 时必须换到保留区间外，并同步 ADR-0007 与 `AGENT_INTERFACE.md:81`。现在换码同样是线协议变更，无本轮收益，故只登记不实施。

7. **不修改已发布的 `v2.0.0-rc.4` 发行说明正文。** 待办 F 要求补「启动路径」，但 rc.4 的发行资产**根本不含 MCP 二进制**（ADR-0011 之前从未投递），且正文已在发布页固化：改仓库文件会与发布页分叉，补启动路径又会描述包里不存在的可执行文件。改为：启动路径与客户端配置示例写进**仓库文档**，并作为**下一候选**发行说明的必需条目。

## 理由

- 待办 F 的验收条件是「依官方规格、真实客户端与兼容性测试定支持策略」。规格侧已复抓核实（含兼容矩阵与错误码分配），真实客户端侧仍不可得（第二类验收 BLOCKED），因此**兼容性测试**是本轮唯一能落地的证据来源——这要求测试钉的是**可观测行为**（时代判定、各客户端版本下的应答），而不是文档措辞。
- PROTOCOL_DESIGN §8 第 2 条本来就把「客户端分别以 `2026-07-28`、`2025-11-25`、未知版本调用，断言错误码与降级行为」列为 G1 必做项，从未执行。本决策把它补齐，且断言的是「应答唯一支持修订且不报错」这一**真实**降级行为，而不是臆想的错误码。
- 时代判定之所以比版本号更重要：规格把「回落与否」完全交给错误码的**可识别性**。一个版本号字面量的回归只会让握手数据变错，而时代判定的回归会让客户端走错分支、且**失败方式沉默**（矩阵里 Modern × Legacy 一行明写服务端可以「沉默」）。沉默失败是最需要测试钉住的一类。

## 后果

- 下一候选的**必需资产清单**除 ADR-0011 的 8 项外，发行说明必须新增 MCP 启动路径与客户端配置示例；rc.4 发布页正文保持原样不动。
- `ACCEPTANCE_MATRIX.md`「握手版本一致」一行改为写明依据（与自身常量一致 + 规格时代归类）与边界（不代表符合 `2026-07-28`）。
- 第二类验收多一条**精确前置条件**：客户端须为 legacy 或 dual-era。只讲 `2026-07-28` 且不回落的客户端当前连不上——这必须写进 BLOCKED 记录的缺失条件，不得含糊成「没有外部 Agent」。
- `MODULE_MAP.md` 的 crate 表须改判为「手写 stdio JSON-RPC 适配器，无 `rmcp`」，并保留 D-02 的引入时机待决状态。
- 协议阶段（G2）新增两项显式迁移义务：实现 `server/discover` + 每请求 `_meta` 校验；`-32000` 换到保留区间外并同步 `ADR-0007` 决策 2 与 `AGENT_INTERFACE.md:81` 的三处口径。两者都改变线协议面，须各自取得授权。

## 替代方案

| 方案 | 处置 |
|---|---|
| 立即实现 `server/discover` 与每请求 `_meta` 校验，转为 dual-era | **否决（本轮）**：超出待办 F 范围，改变已在线协议面，需无状态化改造；记为 G2 义务（决策 3） |
| 对不支持的客户端版本回 `-32022` `UnsupportedProtocolVersionError` | **否决**：会把 legacy 服务端误分类为 modern、破坏回落路径（决策 2） |
| 删除 `tools/list` 的三个 modern 形状字段以求「纯 legacy」 | **否决**：无收益的线协议变更（决策 5） |
| 现在就把 `-32000` 换成保留区间外的自定义码 | **否决（本轮）**：legacy 区间内合法，换码是线协议变更；记为迁移项（决策 6） |
| 直接编辑 rc.4 发行说明正文补启动路径 | **否决**：与发布页分叉，且描述包内不存在的二进制（决策 7） |
| 引入 `rmcp` 承担 modern 修订 | **否决**：D-02/D-1 已决定先自实现（离线构建与 MSRV 风险），且属依赖变更需单独授权 |
| 只改文档、不加测试 | **否决**：沉默失败类回归无测试即不可发现，且待办 F 明确要求兼容性测试（决策 4） |

## 验证

| 条件 | 证据 | 状态 |
|---|---|---|
| 规格事实已核实而非推断 | 2026-12-14 复抓 `modelcontextprotocol.io/specification/versioning` 与 `/2026-07-28/basic/versioning`：当前修订 `2026-07-28`、modern/legacy/dual-era 定义、`-32022` 的 `data.supported`/`data.requested` 形状、`server/discover` 为必须项、stdio 回落判据、兼容矩阵、`-32000`–`-32019` 不得新分配 | **已落地** |
| 客户端声明各版本时的降级行为 | `lib.rs:385` `initialize_names_the_single_supported_revision_for_every_client_version`：以 `2024-11-05`/`2025-06-18`/`2025-11-25`/`2026-07-28`/`1900-01-01`/缺失 六种 `params.protocolVersion` 调 `initialize`，断言均**无 error** 且 `result.protocolVersion == PROTOCOL_VERSION` | **已落地**（`codeforge-mcp` lib 63 passed） |
| 时代判定被钉住 | `lib.rs:418` `an_unimplemented_server_discover_keeps_clients_on_the_legacy_path`：带 modern `_meta` 调 `server/discover`，断言 `error.code == -32601` | **已落地** |
| 握手版本被断言而非仅记录 | `scripts/verify_mcp_agent_acceptance.py` 的 `EXPECTED_PROTOCOL_VERSION` + `protocol_version_matches_server`（ADR-0011 已落地），实跑 `protocol_version: 2024-11-05`、42 项全 PASS | **已落地** |
| 五处文档矛盾逐条修正 | `EXECUTION_STATE.md` D-03 行改为「已定（ADR-0008）：legacy-only @ `2024-11-05`」并标注原表述自相矛盾；`MIGRATION_NOTES.md:21` 改为三类客户端可连性；`ACCEPTANCE_MATRIX.md` 握手版本一致行补明依据并以「PASS（仅指与自身声明一致）」收口；`MODULE_MAP.md:121` 更正「唯一依赖 `rmcp`」为「无 `rmcp`」；`PROTOCOL_DESIGN.md:12/16` 区分 G0 目标修订与实现事实、D-2 标记已决 | **已落地**（另加 `README.md`、`ADR-0003`、`ADR-0007` §8、`ADR-0009` 编号说明、`SECURITY_MODEL.md` 三处口径） |
| 启动路径与配置示例进入仓库文档 | `AGENT_INTERFACE.md` §6.1「启动路径与客户端配置」：三类客户端可连性表、两条二进制途径及其证据边界、握手/列工具/调用/取消的 JSON 帧序列、四处不得误读的细节、`mcpServers` 配置示例与宿主会话级 `env` 授权说明 | **已落地**（仅写入 `docs/genesis/`；顶层 `README.md` **未**加 MCP 章节，因为已发布的 Stable `v1.1.1` 不含该服务，加上去会失实——待下一个候选切版时随发行说明一并处理） |
| 下一个候选的发行说明必须含 MCP 启动路径 | `MIGRATION_NOTES.md` 切版清单新增必需条目 | **已落地**（条目已写入；候选尚未切版，故无发行说明文本可核） |
| rc.4 发布页正文未被改动 | `gh release view v2.0.0-rc.4`（2026-12-14）：`publishedAt 2026-12-13T16:06:36Z`、`isDraft false`、`isPrerelease true`、6 个资产（`checksums.txt`、CLI zip、CLI tar.gz、AppImage、deb、`x64-setup.exe`），正文首段仍为「Release candidate — not stable」 | **已核实未改动** |

## 未验证

- **真实客户端时代行为未实测**：无外部 MCP 客户端，`-32601` ⇒ 判为 legacy ⇒ 回落 `initialize` 这条路径是**按规格文本推断**，不是观测。不得表述为「已验证与真实客户端兼容」。
- **`2024-11-05` legacy 修订的规范正文未逐条核对**：本轮只核实了 `2026-07-28` 的版本协商与向后兼容章节。legacy 修订自身对 `initialize` 参数、能力字段与错误码的要求未逐条比对，故「符合 legacy 修订」这一说法**未验证**。
- **服务端不要求先握手即可服务工具**：`lib.rs:53-77` 的方法分派没有「必须先 `initialize`」闸门，故未握手的客户端也能调 `tools/list`/`tools/call`。这一宽容行为本轮既未测也未声明为契约，不得被读成「已验证 legacy 会话语义」。
- PROTOCOL_DESIGN §8 其余各项（无状态交错、stdio 纯净性、Schema 往返）本轮**未**系统执行，不得因本 ADR 落地而被读成 §8 全部完成。
- 只讲 modern 且不回落的真实客户端**是否实际存在、占多少**：未调研，故「连不上」的影响面未知。
- 代码签名与公证未接入（同 ADR-0011），MCP 二进制未签名。
