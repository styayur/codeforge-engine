# ADR-0021：第一类服务端成功路径验收脚本与 `require_verification` 的实际语义

> 状态：已实施（本文件与脚本同一提交）。**无线协议变化**：本单元不改 `codeforge-mcp` 的任何对外形状，只新增验收脚本与文档。
> 触发来源：用户指令要求把验收分成两条互不冒充的轨道——第一类"程序化服务端成功路径验收"不得依赖真实大模型客户端，不得继续以"没有外部 Agent"为由阻塞；第二类真实 Agent 验收另行记录。第一类此前被 ADR-0020 之前的事务错误码歧义挡住，PB-07i 已铺平，本单元落地脚本。

## 背景

1. **复核起点是一个疑似缺陷，结论与疑似方向相反**。复核 `change_apply` 时发现：`require_verification` 在 `crates/codeforge-mcp/src/tools.rs:964` 被读出、在 `:965-970` 被校验（只允许 `"syntax"`，否则 `CF_VERIFY_UNAVAILABLE`），但 `:990-998` 调用的是 `engine.apply_preview(&stored, "MCP change_apply", false)`，**该参数从未被转发**。工具自述（`crates/codeforge-mcp/src/registry.rs:190`）写着 "verification failures reject the change"，能力声明（`tools.rs:1018`）写着"写入经事务与语法验证"。疑似结论是"advertised 的验证其实没跑"。
2. **实测推翻了这个疑似结论，且方向是反的**：`apply_preview_inner`（`crates/codeforge-core/src/lib.rs:445-463`）在 `:452` **无条件**调用 `verify_prepared_syntax(preview)`，并把结果作为第三个实参交给 `TransactionManager::apply`；后者在 `crates/codeforge-transform/src/lib.rs:196-198` 判定 `if !options.force && !verification.accepted() { return Err(TransformError::VerificationRejected) }`。即**每一次 apply 都跑语法验证**，`force` 恒为 `false`，验证门禁从来不是可绕过的。
3. **为什么语法单检能构成"通过"**：`VerificationResult::accepted()`（`crates/codeforge-protocol/src/lib.rs:923-935`）要求 `syntax == Passed` 且 `build`/`tests` ∈ {Passed, Skipped}、其余槽位不为 Failed；`non_syntax_skipped()`（`crates/codeforge-core/src/lib.rs:1383-1395`）把这五个槽位置为 `Skipped`。所以 `verify_prepared_syntax` 的 `syntax: passed + ..non_syntax_skipped()` 确实满足 `accepted()`，验证拒绝路径是可达的而不是死代码。
4. **`require_verification` 的真实语义因此是"空操作"**：它只校验自己的取值。省略、`[]`、`["syntax"]` 三种写法落到同一个门禁；`["semantic"]` 之类被诚实拒绝。**它既不能关掉验证，也不能要求更多验证**。这是契约上的冗余输入，不是安全缺口——把前者写成"验证未执行"会是错误指控，把后者写成"参数生效"会是错误背书。
5. **PARSE-001 的可复现夹具是 Rust 而不是 Python**：`collect_tree_findings`（`crates/codeforge-engines/src/builtin.rs:204-229`）对任何 `is_error()`/`is_missing()` 节点产出 `PARSE-001`，而仓库里已被钉住的输入是 `fn main( {`（`builtin.rs:1023-1032` 的 `broken_rust_is_reported_as_parse_error`）。验收脚本若自创一段"看起来非法"的 Python，失败原因可能是语法恰好被容错，而不是门禁生效。
6. **`ErrorKind` 的线上拼写不是 Rust 变体名**：`crates/codeforge-mcp/src/envelope.rs:9-20` 带 `#[serde(rename_all = "snake_case")]`，故线上是 `invalid_input`/`denied`/`conflict`/`cancelled`/`unavailable`/`internal`。首版脚本按变体名断言，8 个场景全部只在 `_kind` 子断言上红——**码全对、拼写全错**，这恰好说明"把 kind 读回来再和它自己比"的断言毫无价值。
7. **证据关联以 `_meta.request_id` 为键**：`crates/codeforge-mcp/src/lib.rs:217-222` 从 `_meta.request_id` 取业务 id（缺失则生成 uuid），账本按它串联各阶段。实测：不给共享 id 时 `correlation.missing` 四个阶段全是 `no_record`、`resolved` 为空、且**事务 id 不出现在写出的 bundle 里**；给共享 id 后四个阶段全部 resolved、事务 id 进入 bundle。即"bundle 是否自描述"取决于链条是否被关联，不是一件无条件成立的事。
8. **取消以 JSON-RPC 请求 id 为键，且有"早于注册"的墓碑路径**：`cancel_notification`（`crates/codeforge-mcp/src/lib.rs:79-105`）在 `inflight` 里找不到 token 时记墓碑；`register`（`:135-146`）先发布 token 再兑现墓碑，两种消息顺序都不会漏。`tools/call` 在 `:224` 注册并把 token 交给 `handle_tool_with_context`。因此"先发取消通知、再发请求"是**无需运气**的确定性取消路径。
9. **门禁与锁的先后顺序决定了拒绝会留下什么**：`TransactionManager::apply` 的顺序是 取消检查（`transform/src/lib.rs:189-195`）→ 验证判定（`:196-198`）→ **取锁**（`:200`）→ before_hash 复核（`:202-207`）→ 建事务写盘。所以验证拒绝与取消拒绝都发生在取锁之前，**不会留下 `.codeforge/workspace.lock`**；而并发占锁与 stale 发生在取锁之后。锁本身是 `create_new` 文件 `.codeforge/workspace.lock`，Drop 只在内容仍等于自己的 token 时删除（`crates/codeforge-workspace/src/artifact.rs:50-80`）。
10. **授权层级决定哪些场景能"先成功后拒绝"**：`PermissionLevel::needs_grant()` 只有 `Write`/`Execute`/`Publish`（`crates/codeforge-protocol/src/policy.rs:88-90`），`Prepare`/`Read`/`Analyze` 默认开放；拒绝码由 `level_denial_code` 给出 `CF_POLICY_DENIED`（`:859-864`），经 `impl From<PolicyError> for ToolError`（`crates/codeforge-mcp/src/envelope.rs:80-90`）变成 `Denied` + `retryable: false`，消息里带 `hint_for` 的补救指引（`:866-872`）。于是"无 grant"场景可以证明 `change_preview` 成功而 `change_apply` 被拒——**拒绝发生在副作用之前**，而不是整条链一起失败。
11. **既有验收脚本不能直接扩写**：`scripts/verify_mcp_agent_acceptance.py` 的条件 7 要求只读样例工作区**字节不变**，而本单元每个场景都要写盘、改配置、占锁。两者不能共用一个工作区。

## 决策

1. **新增独立脚本 `scripts/verify_server_side_success_flow.py`，复用而非重写传输层**。客户端（`McpClient`）、信封解析（`envelope_of`）、工作区哈希（`workspace_hashes`）、证据清单复检（`manifest_paths`/`rehash_manifest`）、授权环境（`granted_env`）、协议版本字面量（`EXPECTED_PROTOCOL_VERSION`）全部从既有脚本 import。协议版本仍**故意复制而不读回**：读回来的值会和服务端就任何东西达成一致，包括一次回归。
2. **证据以磁盘字节为准，服务端自述不作为证据**。成功路径的每条断言都对着读回来的字节做：应用后的文件内容逐字比对、`before_hash`/`after_hash` 用本脚本自己的 `hashlib` 从重算、`.codeforge/history/*.json` 读回后比对 `files[].before`/`files[].after` 与工作区实际字节、导出清单的每个 artifact 独立重算 sha256/bytes/bundle_hash。
3. **每个场景一个全新临时工作区 + 独立子进程**。场景会改写 `.codeforge.toml`、放置外来锁文件、写入文件；共用工作区会让后一场景的绿色取决于前一场景的残留，那是"自己和自己一致"。
4. **`require_verification` 只记录、不改动**。源码已经无条件执行门禁，故该参数是空操作。脚本钉住的是**可持久成立的安全断言**——省略、`["syntax"]`、`[]` 三种写法都到达同一门禁，且没有一种能把未验证的写入变成写入；并把"参数对 `[]`/`["syntax"]` 无行为差异"记为 observation。删除该参数或真正实现它都属于线协议契约变更，需要单独决策，本单元不做（见"替代方案"2）。
5. **拒绝按三元组 `(code, kind, retryable)` 断言，拼写字面量在脚本顶部钉死**（`KIND_CONFLICT` 等），并附三条"无残留"断言：文件字节不变、无事务记录、未取锁。
6. **并发用外来锁文件模拟，并如实说明**。锁是 `create_new` 文件，放置一个内容不同的外来 token 等价于另一个进程持有它。脚本额外断言**拒绝不会消耗他人的锁**（锁文件仍在且内容未被改写）——这是 Drop 的 token 比对在 MCP 面上的真实可见后果。
7. **取消走墓碑路径**（通知先于请求），因为它是确定性的；**运行中取消**仍归 `crates/codeforge-mcp/tests/stdio_cancellation.rs`（真实子进程里跑约 20s 的验证命令、3s 后取消、断言及时终止与继续服务），本脚本不冒充。
8. **记录里第二类轨道恒为 BLOCKED**，并列出未验证项；退出码 0 只代表第一类通过。脚本结尾显式打印"green here is NOT a real-agent pass and NOT cross-platform evidence"。
9. **事务 `integrity` 只断言存在、不重算**。复现 serde_json 的规范字段序等于在 Python 里写第二套实现，那套实现可能和服务端就任何东西达成一致。
10. **一个 ADR 编号缺口如实登记**：`ADR-0019` 被 5 份文档引用为"另立/交由"，但 `git log --all -- docs/genesis/adr/ADR-0019*` 为空——该文件从未存在，ADR-0020 是在没有 0019 的情况下编号的。本单元不追造一份占位 ADR，而是把缺口登记为余项：git **写**路径的政策分级（CE-08）仍需一份真正的 ADR，在它写出之前，引用处应说明该编号是预留而非已有文件。

## 后果

- **新增**：`scripts/verify_server_side_success_flow.py`（stdlib-only、可 import、`__main__` 守卫），8 个场景、91 条断言、30 次工具调用记录。
- **第一类验收从"被阻塞"变为"可重复执行"**：拒绝（无 grant、越界路径、未知/过期 preview、计划变更、并发占锁、验证拒绝、取消）与失败恢复（重新 preview 后落盘、释放锁后重试落盘）都有字节级证据，且每条拒绝都证明"无字节、无事务、无锁"残留。
- **一处产品事实被钉住**：`require_verification` 是空操作。今后若有人实现它或删除它，本脚本的 `_empty_slot_list_cannot_disable_the_gate` 与 `_explicit_syntax_slot_is_also_enforced` 会立刻反映真实行为变化。
- **两处此前靠推测的契约被实测纠正**：`ErrorKind` 的线上拼写是 snake_case（背景 6）；bundle 是否携带事务 id 取决于链条是否被关联（背景 7）。两者都已写进脚本注释，避免下一个写验收的人重踩。
- **没有线协议变化**：`codeforge-mcp` 源码零改动，故不进 MIGRATION_NOTES §2 的"客户端可见变化"，只在 §5/§6 记为验收侧进展。
- **ADR-0019 缺口成为显式余项**，而不是继续以悬空链接的形式留在 5 份文档里。

## 替代方案

1. **把写场景扩进 `verify_mcp_agent_acceptance.py`**：否决。该脚本的条件 7（只读工作区字节不变）与写场景直接冲突；混在一起会让"工作区未被写入"这条既有断言失去意义。
2. **顺手实现或删除 `require_verification`**：否决。两者都是线协议契约变更——实现它需要决定"要求更多槽位"在只有 syntax 驱动时是拒绝还是降级，删除它会让已发布 rc 的 schema 少一个字段。用户指令要求重要设计先写 ADR 再实施，且本单元的目标是**验收**而不是改契约。登记为余项。
3. **用第二个 stdio 子进程制造真并发**：否决（本单元）。两个进程竞争同一把 `create_new` 锁需要编排时序，失败时难以区分"产品有缺陷"与"夹具没排好"。外来锁文件是确定性的，且脚本明说这是模拟；真并发留作余项。
4. **把事务 `integrity` 在 Python 里重算**：否决（理由见决策 9）。改为断言存在并把重算列入未验证。
5. **让脚本在服务端没有共享 `request_id` 时也断言关联解析**：否决。实测那样四个阶段全是 `no_record`（背景 7），断言会因"没人问对问题"而红，属于夹具缺陷而不是产品缺陷。

## 实施

- `scripts/verify_server_side_success_flow.py`：模块 docstring 含场景清单与 **WHAT THIS IS NOT**（第二类恒 BLOCKED、跨平台不互证、运行中取消归集成测试、`integrity` 不重算）；`Session`（子进程 + 调用记账，调用序列写进共享 record）、`Checker`（`note`/`observed`）、8 个 `scenario_*` 函数、`SCENARIOS` 表、`main`（record JSON + 汇总 + 退出码）。
- 场景与断言要点：
  1. `scenario_success_chain` — 共享 `CHAIN_REQUEST_ID` 走完 preview→apply→plan→run→export；文件字节、前后哈希、history 记录名/完整性/syntax 槽位/前后内容、关联四阶段 resolved 且点名真实 id、清单独立重算、"只有被预览的文件变了"、服务端仍健康。
  2. `scenario_verification_gate` — `fn main( {` 被拒为 `CF_VERIFY_REJECTED`/conflict/不可重试，无字节、无事务、**未取锁**；`["syntax"]` 与 `[]` 同样被拒；`["semantic"]` 为 `CF_VERIFY_UNAVAILABLE`/unavailable 且无字节。
  3. `scenario_missing_grant` — 显式从环境里**删除**四个 `CODEFORGE_*` 授权变量；preview 成功（Prepare 默认开放）、apply 与 verification_run 均 `CF_POLICY_DENIED`/denied，消息点名缺失的 `CODEFORGE_ALLOW_WRITE`，工作区哈希不变。
  4. `scenario_path_escape` — 越界编辑路径（父目录里预先放好目标文件，确保走"存在但越界"分支）与 `dependency_trace` 的 `../../etc/passwd` 选择器均 `CF_PATH_ESCAPE`/denied；越界目标文件字节不变、工作区不变、服务端仍健康。
  5. `scenario_stale_preview` — 未知 id 为 `CF_CHANGE_STALE_PREVIEW`/invalid_input（且显式断言不是 `CF_INTERNAL`）；preview 后改写工作区 → `CF_STALE_PREVIEW`/conflict，较新字节存活、无事务；重新 preview 后落盘成功且只记一条事务。
  6. `scenario_plan_change` — 错误 plan_hash 为 `CF_VERIFY_PLAN_MISMATCH`/conflict；改写 syntax 命令的 args 后 plan_hash **确实变了**（否则上一条可能因错误原因通过），旧 hash 被拒；不带 hash 的调用重新推导并真的跑出结果。
  7. `scenario_workspace_busy` — 放置外来 token 锁文件后 apply 得 `CF_WORKSPACE_BUSY`/conflict/**retryable true**、无字节、无事务、**外来锁未被消耗**；删除锁后重试落盘成功。
  8. `scenario_cancellation` — 先发 `notifications/cancelled`（`requestId` = 即将使用的 JSON-RPC id）再发 apply，得 `CF_CANCELLED`/cancelled；无字节、无事务、未取锁、服务端仍健康。
- 线拼写字面量集中在 `KIND_INVALID_INPUT`/`KIND_DENIED`/`KIND_CONFLICT`/`KIND_CANCELLED`，`CHAIN_REQUEST_ID`、`CANCELLED_REQUEST_ID`、`VALID_RUST`/`CHANGED_RUST`/`BROKEN_RUST`/`TARGET` 同理集中，附注释说明为何故意钉死而不读回。
- 本机日志：`D:/temp/cf-track1/run1.log`（首版，8 场景 `_kind` 全红 + 1 条 manifest 断言红）、`run2.log`（修拼写与关联后全绿）、`run3.log`（补调用记账后全绿，**91/91**）、`run4.log`（文档回填后的独立复跑，仍 **91/91**）。`run1` 保留不删：它是"断言写错"的证据，删掉就看不出首版为什么会全红。

## 验证

1. **本机（win32，GNU 工具链）全绿**：`python scripts/verify_server_side_success_flow.py` 退出码 0，`track 1 (programmatic server side): PASS`，record 里 91 条断言全过、0 条失败，30 次工具调用按场景分组记录，14 次拒绝全部落在预期 `(code, kind)` 上：`CF_VERIFY_REJECTED`×3、`CF_VERIFY_UNAVAILABLE`×1、`CF_POLICY_DENIED`×2、`CF_PATH_ESCAPE`×2、`CF_CHANGE_STALE_PREVIEW`×1、`CF_STALE_PREVIEW`×1、`CF_VERIFY_PLAN_MISMATCH`×2、`CF_WORKSPACE_BUSY`×1、`CF_CANCELLED`×1。**复跑可重现**：台账与迁移说明回填之后在同一工作树再跑一次（`run4.log`），退出码、91 条断言、30 次调用与 14 次拒绝的码分布逐项相同——即不是一次侥幸绿；两次运行都只覆盖 win32。
2. **第二类轨道仍为 BLOCKED**，由脚本自己声明而不是由本文件事后声明：record 的 `track_2_real_external_agent` 字段写明条件 1/2 需要真实外部 MCP 客户端自主选工具并适应结果，本脚本驱动的是固定序列。**〔2026-12-16 更正〕** 本条的实质（本脚本不是第二类，不得冒充）仍然成立，但"第二类因缺客户端而 BLOCKED"这一**前提**已失实：本机有已认证的真实 MCP 客户端（Codex CLI 0.174.0），它此前连不上的原因是本服务 `tools/list` 的 `cacheScope` 取了规格外取值，已由 [ADR-0008](ADR-0008-mcp-protocol-version-support.md) 决策 8 修复。**八场景验收本身仍未执行**，不得因"能连上"而记为已完成。
3. **本单元未改动任何 Rust 源码**，故 PB-07i 的三门与 runner 结果不受影响；`4ee7597` 的 runner 已全绿（见 EXECUTION_STATE 验证基线与 ADR-0018/0020 的回填）。
4. **本提交自身的 runner 结果已取到**（`94cdc71`）：CI run `49579207174`、Security run `49579206784`、GLib 回源 run `49579206942` 全 **success**，`Native auto-merge` `49579206988` 对非 merge ref 正常 skipped。**这条证据的边界必须写明**：三个工作流都**不跑** `scripts/verify_server_side_success_flow.py`（`grep -rn scripts/ .github/workflows/` 只有 `check_release_metadata.py`、`verify_offline_editor_notices.cjs`、`check_desktop_browser.py`、`package_release_assets.py`、`extract_release_archive.py`、`verify_mcp_agent_acceptance.py`、`checksum_release_assets.py`），所以绿的是"本提交没有破坏 Rust 门禁与供应链门禁"，**不是**"脚本在 ubuntu 上跑通"；脚本的跨平台结果仍未取得（未验证 1）。

## 未验证 / 余项

1. **跨平台**：本脚本只在 win32 上跑过。ubuntu/windows runner 上的结果尚未取得，且**不得**用一侧推另一侧；`make_workspace` 的 syntax 命令已按 `os.name` 分支（Windows `ping -n 1 127.0.0.1`、unix `sh -c "exit 0"`），但 unix 侧从未实跑。
2. **真并发**：背景 9/决策 6 用外来锁文件模拟，两个 stdio 子进程真竞争同一把锁未构造。
3. **运行中取消**：墓碑路径已覆盖，"取消到达时工具已在跑"仍只有 `stdio_cancellation.rs` 的证据。
4. **事务 `integrity`**：只断言存在，未独立重算（决策 9）。
5. **`require_verification` 的契约处置未决**：实现它、删除它、或在 schema 里说明它是空操作，三者都需要单独决策；当前状态是"源码无条件执行门禁 + 脚本钉住不可削弱"。
6. **平台专属与真机项**：桌面端的构建/安装/启动/关键交互仍须分别记录；macOS 必要性仍按本轮实际支持承诺判断。
7. **ADR-0019 缺口**：引用存在、文件从未存在（决策 10）。git 写路径政策分级需要一份真正的 ADR。