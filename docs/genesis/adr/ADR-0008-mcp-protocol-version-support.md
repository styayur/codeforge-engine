# ADR-0008：MCP 协议版本支持策略（legacy-only @ `2024-11-05`）

- 状态：**已接受（G1 施工中）**，支持策略与兼容性测试已落地；真实客户端回落路径已于 2026-12-16 **实测**（Codex CLI 0.174.0），并据此发现并修复一处使严格客户端丢弃整个 `tools/list` 应答的字段越界缺陷（决策 8）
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

8. **`tools/list` 的 `cacheScope` 取 `"public"`；原值 `"session"` 是缺陷，2026-12-16 修正**（决策 5 保留这三个字段，但保留不等于保留一个越界取值）。依本仓 [PROTOCOL_DESIGN](../PROTOCOL_DESIGN.md) §2.2:39 与 `2026-07-28` 规格，该字段**只**接受 `"public"`/`"private"`。严格反序列化列表结果的客户端会因**单个字段越界**而丢弃**整个** `tools/list` 应答：实测 Codex CLI 0.174.0 因此报 `MCP server startup failed server_name="codeforge" error=Unexpected response type` 并放弃本服务，12 个工具一个都拿不到，且失败是**沉默的**（客户端只说「没有 CodeForge 工具」，不提协议原因）。取 `"public"` 而非 `"private"` 的理由：工具清单来自 `registry::tool_definitions()`，是静态的、与调用者无关的 schema，不含任何 per-caller 数据，故 `"public"` 是唯一如实的取值；`"private"` 会谎称响应含私密数据。对 stdio 传输该取值是**惰性**的（不存在跨调用者共享缓存），但若 [ADR-0011](ADR-0011-mcp-delivery-route.md) 将来增加 streamable-HTTP 投递路径，`"public"` + `ttlMs: 60000` 意味着网关可在 60 秒内跨调用者共享该清单，届时须重新评估。新增 `tools_list_carries_a_spec_valid_cache_scope` 钉住取值集合与非空清单，防止静默回退。

9. **本轮维持 legacy-only，不因真实客户端可连而提前转 dual-era。** 实测表明 Codex CLI 0.174.0 是**会回落的** dual-era 客户端：它先发 `server/discover`（`_meta` 声明 `io.modelcontextprotocol/protocolVersion: 2026-07-28`），收到 `-32601` 后按规格判为 legacy 并回落 `initialize`，随后正常 `tools/list`。这既没有推翻决策 3 的代价声明（「只讲 modern 且不回落的客户端连不上」仍然成立，只是**该客户端不属于这一类**），也没有把决策 3 变为无代价。转 dual-era 仍是 G2 义务（决策 3、后果第 5 条），需要按时代分别服务、强制校验每请求 `_meta`、无状态化，且改变已在线协议面，须各自取得授权。

## 理由

- 待办 F 的验收条件是「依官方规格、真实客户端与兼容性测试定支持策略」。规格侧已复抓核实（含兼容矩阵与错误码分配），真实客户端侧仍不可得（第二类验收 BLOCKED），因此**兼容性测试**是本轮唯一能落地的证据来源——这要求测试钉的是**可观测行为**（时代判定、各客户端版本下的应答），而不是文档措辞。**（2026-12-16 更正）** 「真实客户端侧仍不可得」是**当时**的判断，现已不成立：本机装有 Codex CLI 0.174.0 且已认证，可直接驱动本服务。原先把它记成 BLOCKED 的前置条件描述（「没有外部 Agent」）是错的，真正的阻塞是一个线协议缺陷（决策 8）。
- PROTOCOL_DESIGN §8 第 2 条本来就把「客户端分别以 `2026-07-28`、`2025-11-25`、未知版本调用，断言错误码与降级行为」列为 G1 必做项，从未执行。本决策把它补齐，且断言的是「应答唯一支持修订且不报错」这一**真实**降级行为，而不是臆想的错误码。
- 时代判定之所以比版本号更重要：规格把「回落与否」完全交给错误码的**可识别性**。一个版本号字面量的回归只会让握手数据变错，而时代判定的回归会让客户端走错分支、且**失败方式沉默**（矩阵里 Modern × Legacy 一行明写服务端可以「沉默」）。沉默失败是最需要测试钉住的一类。

## 后果

- 下一候选的**必需资产清单**除 ADR-0011 的 8 项外，发行说明必须新增 MCP 启动路径与客户端配置示例；rc.4 发布页正文保持原样不动。
- `ACCEPTANCE_MATRIX.md`「握手版本一致」一行改为写明依据（与自身常量一致 + 规格时代归类）与边界（不代表符合 `2026-07-28`）。
- 第二类验收多一条**精确前置条件**：客户端须为 legacy 或 dual-era。只讲 `2026-07-28` 且不回落的客户端当前连不上——这必须写进 BLOCKED 记录的缺失条件，不得含糊成「没有外部 Agent」。**（2026-12-16 更新）** 该前置条件已在真实客户端上部分落地：Codex CLI 0.174.0 属 dual-era（探测 `server/discover` 后回落 `initialize`），故**可以**连；但它曾长期连不上的真实原因是决策 8 的 `cacheScope` 越界缺陷，**不是**时代判定。把两者混为一谈会得出「必须转 dual-era 才能接真实客户端」的错误结论。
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
| 真实客户端时代行为**已实测**（原为规格推断） | 2026-12-16，Codex CLI 0.174.0（`codex doctor`：auth ✓、`auth_mode=chatgpt`、stored ChatGPT tokens true），经 stdio 中继逐帧抓取（`server/discover` → `-32601` → `initialize` → `notifications/initialized` → `tools/list`）：客户端**确实回落** `initialize`，未因 `-32601` 放弃；`server/discover` 缺席**不是**连接失败的原因 | **已落地**（观测，非推断） |
| `cacheScope` 越界缺陷已修复并有回归 | 修复前同一客户端报 `MCP server startup failed server_name="codeforge" error=Unexpected response type`（两次独立复现）；`cacheScope` 改为 `"public"` 并重建后，同一命令**零**启动失败、`tools/list` 返回全部 12 个工具。新增 `tools_list_carries_a_spec_valid_cache_scope`（`codeforge-mcp` lib 69 passed / 0 failed） | **已落地** |

## 未验证

- **真实客户端时代行为已实测，但只覆盖一个客户端**：2026-12-16 以 Codex CLI 0.174.0 观测到 `-32601` ⇒ 判为 legacy ⇒ 回落 `initialize` 这条路径**确实成立**（逐帧抓取，见验证表），故本条不再是纯推断。但**仍不得**表述为「已验证与真实客户端兼容」：其他 MCP 客户端（Claude Code、Gemini CLI、各类 IDE 宿主、Python/TS SDK）未测，且同一台机器上 `claude`/`gemini`/`ollama`/`cursor-agent` 均不存在，无法就地扩测。
- **`2024-11-05` legacy 修订的规范正文未逐条核对**：本轮只核实了 `2026-07-28` 的版本协商与向后兼容章节。legacy 修订自身对 `initialize` 参数、能力字段与错误码的要求未逐条比对，故「符合 legacy 修订」这一说法**未验证**。
- **服务端不要求先握手即可服务工具**：`lib.rs:53-77` 的方法分派没有「必须先 `initialize`」闸门，故未握手的客户端也能调 `tools/list`/`tools/call`。这一宽容行为本轮既未测也未声明为契约，不得被读成「已验证 legacy 会话语义」。
- PROTOCOL_DESIGN §8 其余各项（无状态交错、stdio 纯净性、Schema 往返）本轮**未**系统执行，不得因本 ADR 落地而被读成 §8 全部完成。
- 只讲 modern 且不回落的真实客户端**是否实际存在、占多少**：仍未调研，故「连不上」的影响面未知。**但已观测到一个反例方向的样本**：Codex CLI 0.174.0 会发 `server/discover` 探测（形似 modern-only）**却会回落**，故它不属于「不回落」那一类；决策 3 的代价声明对它不成立，不得据此推断所有 modern 客户端都能连。
- **`cacheScope` 越界的影响面只在一个客户端上被观测**：已证实它使 Codex CLI 0.174.0 放弃本服务，但「严格反序列化的客户端都会丢弃整个 `tools/list`」是**由 rmcp 的失败形态推断**的——本机无 `rmcp` 源码可读，未能核对其反序列化是否真把该字段当作强类型枚举。其他客户端是否同样失败未测。**修复后是否还有第二个越界字段：2026-12-16 逐面复核，未发现第二处**——按「字段值越出规格定义的枚举/类型集合」这一判据核查全部五个线协议面：① `tools/list` 信封的 `resultType: "complete"`（§2.1:23 只允许 `complete`/`input_required`，在集合内）与 `ttlMs`（§2.2:39 只要求存在、未定义取值范围，`60000` 为无符号整数），二者连同 `cacheScope` 已由 `tools_list_carries_a_spec_valid_cache_scope` 钉住；② 工具定义（`registry::tool_definitions()`）的 `annotations` 只用 `readOnlyHint`/`destructiveHint`/`idempotentHint`/`openWorldHint` 四个**布尔**提示、`inputSchema` 为合法 2020-12 对象、工具名符合 §2.2:37 的字符与长度规则；③ `tools/call` 结果携带规格要求的 `resultType`/`content[{type:"text",text}]`/`isError`，由 `stdio_cancellation.rs`、`stdio_evidence_export.rs` 端到端读取 `content[0].text`；④ `initialize` 回显的 `protocolVersion` 为 `2024-11-05`（legacy-only 立场的正确回显，见决策 1）；⑤ JSON-RPC error 为 `{code,message,data}` 标准形状，自定义错误经工具结果 `isError` 的 `ToolError` 携带而非占用 JSON-RPC 自定义码区间。**结论：`cacheScope` 是唯一的越界取值字段。** 本结论只覆盖「枚举/类型集合越界」这一缺陷类；legacy 修订正文（上一条）与其他客户端失败形态（本条前半）仍未验证，故仍**不等于**全量线协议合规。
- 代码签名与公证未接入（同 ADR-0011），MCP 二进制未签名。

## 补记（2026-12-20）：官方 Rust SDK 客户端时代矩阵实测

不改变上述任何决策；服务端仍为 legacy-only `2024-11-05`，未新增 `server/discover`、`_meta` 校验或 SDK 依赖。独立探针 [scripts/probes/rmcp-v316-era-matrix](../../../scripts/probes/rmcp-v316-era-matrix/observed.json) 锁定 `rmcp = "=3.16.0"`（crates.io 当时最新稳定；上游称其 `2026-07-28` 支持为 beta），在 Rust 工作区外的隔离目录以 Windows GNU `--locked --offline` 构建，分别启动正式 rc.5 Windows MSVC MCP（二进制 SHA-256 `201a8ae0…f978`）与 CI 运行 50581478026 的开发候选原始归档（源 `02db6a0`，checkout `abccf85`，二进制 `976ab109…23fe`）。每行用新的空 fixture，宿主授权 execute/write 均为 0。两者结果除工具数（12 / 13）外完全一致：

| 客户端行（rmcp `ClientLifecycleMode`） | 观测 | 规格矩阵归类 |
|---|---|---|
| `Initialize`，声明 `2024-11-05` | 服务端答 `2024-11-05`，列工具，`project_inspect` 成功 | Legacy × Legacy：工作 |
| `Initialize`，声明 `2025-11-25` 或 SDK 默认 `2026-07-28` | 服务端仍答 `2024-11-05`，rmcp 接受并继续，调用成功 | 决策 2 的降级行为在真实 SDK 上成立 |
| `Auto`（legacy 版本 `2024-11-05` 或 SDK 默认） | `server/discover` → `-32601` → 回落 `initialize` → `2024-11-05`，调用成功 | Dual-era 客户端 × Legacy：工作 |
| `Discover`（仅 modern `2026-07-28`） | `server/discover` → `-32601`，SDK 返回 JSON-RPC 错误，确定性失败、不挂起 | Modern × Legacy：失败（预期） |
| 原始帧：带 modern `_meta`、跳过 `server/discover` 直接 `tools/list`/`tools/call` | 两者均返回结果、无版本错误，`isError:false` | 规格允许的「以 legacy 语义处理时代歧义方法」；**不是** modern 互操作 |

边界：这是 SDK 驱动的程序化探针，不是新的自主 Agent 会话；仅本机 Windows，未探测 Linux 二进制；Modern × Dual-era 不适用（本仓没有 dual-era 服务端）；Streamable HTTP 未实现故未测；最后一行同时观测到「未 `initialize` 即可服务工具」，仍只是观测，不升格为契约（见上文未验证第三条）。实现 dual-era 仍是需单独授权、单独提交与测试的工作单元，不进入 rc.5。

## 联合开发版增补（覆盖此前的旧版服务端决策）

已发行 rc.5 保持原状。联合源码以 [2026-07-28 版本规则](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)、[基础消息](https://modelcontextprotocol.io/specification/2026-07-28/basic)和[工具契约](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)为现代 stdio 目标。仅提供本地工具能力。当前 Genesis 无需联网，暂不开放 Streamable HTTP、远程身份映射或网络监听。

现代请求逐条附带版本和客户端能力。探测可选，返回两代版本和工具能力。示例为单行 JSON-RPC。

```json
{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
```

现代调用不需要 `initialize`。`protocol.rs` 检查元数据，版本不支持返回 `-32022` 及支持版本，元数据或参数无效返回 `-32602`。注册表只校验本项目静态工具模式实际使用的约束，拓展模式须同步扩展校验和负例。成功结果带 `_meta` 中的 `io.modelcontextprotocol/serverInfo`，工具返回结构化内容和兼容文本。旧客户端继续 `initialize`、`notifications/initialized`、列举及调用。无现代元数据的普通旧版请求保持兼容，现代握手不改变后续请求授权。两条路径共享执行器。

官方 Rust `rmcp = 3.16.0` 的独立锁文件探针覆盖 Initialize、Discover 和 Auto。它在两个原生归档检查中以 `--require-dual-era` 运行。生产保留当前有界输入、取消和账本逻辑，避免把独立 SDK 依赖和运行时迁移绑到 Rust 1.90 工作区。对新协议版本单独评审，不追随草案。
