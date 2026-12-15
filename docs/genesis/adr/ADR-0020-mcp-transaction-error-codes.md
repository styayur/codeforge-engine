# ADR-0020：事务与并发路径的错误码分类（PB-07i）

> 状态：已实施（本文件与代码同一提交）。线协议可见变化，进 [MIGRATION_NOTES](../MIGRATION_NOTES.md) §2。
> 触发来源：第一类程序化服务端验收（拒绝 / 取消 / 失败恢复 / 计划变更 / **并发冲突**）要求客户端能按错误码分支，而事务路径的冲突一律落到 `CF_INTERNAL`。

## 背景

1. **对外形状**：MCP 工具错误是 `{code, kind, message, retryable, details}`（`crates/codeforge-mcp/src/envelope.rs`），客户端按 `code` 分支；`kind` 有八类（`InvalidInput`/`Denied`/`Unavailable`/`Timeout`/`Cancelled`/`Conflict`/`NotFound`/`Internal`）。`Internal` 在线协议语义里是"不可恢复的内部故障"。
2. **事务路径的码是怎么来的**：`change_apply`/`undo` 的错误来自 `codeforge_core::CoreError`（`crates/codeforge-core/src/lib.rs:37-60`，`Transform(#[from] TransformError)` 是 `transparent`），而 MCP 的 `core_error`（`crates/codeforge-mcp/src/tools.rs:2110`）**按消息子串**匹配：含 `"outside the workspace"`/`"escapes"` ⇒ `CF_PATH_ESCAPE`、含 `"was cancelled"` ⇒ `CF_CANCELLED`、含 `"verification failed"` ⇒ `CF_VERIFY_REJECTED`，**其余一律 `ToolError::internal` ⇒ `CF_INTERNAL` + `ErrorKind::Internal`**。
3. **因此落在 `CF_INTERNAL` 的分支逐条核对**（`TransformError`，`crates/codeforge-transform/src/lib.rs:19-58`）：

   | 变体 | 消息 | 现码 / kind | 客户端真正需要的语义 |
   |---|---|---|---|
   | `StalePreview(path)` | `file changed after preview: {0}` | `CF_INTERNAL` / Internal | 冲突：预览之后工作区被改写，须重新 preview |
   | `WorkspaceBusy(path)` | `workspace is busy with another transaction: {0}` | `CF_INTERNAL` / Internal | 冲突：并发事务持有锁，可重试 |
   | `UndoConflict(path)` | `transaction cannot be undone because workspace files changed: {0}` | `CF_INTERNAL` / Internal | 冲突：undo 前提不成立 |
   | `TransactionNotFound(id)` | `transaction not found: {0}` | `CF_INTERNAL` / Internal | 查找失败 |
   | `InvalidTransactionId(id)` | `invalid transaction id: {0}` | `CF_INTERNAL` / Internal | 输入错误 |
   | `OverlappingEdits(path)` | `edit ranges overlap in {0}` | `CF_INTERNAL` / Internal | 输入错误：客户端给的 edits 互相重叠 |
   | `InvalidUtf8Boundary(path)` | `edit offsets do not fall on UTF-8 character boundaries in {0}` | `CF_INTERNAL` / Internal | 输入错误：偏移不在字符边界 |
   | `CorruptTransaction(id)` | `transaction data is corrupt: {0}` | `CF_INTERNAL` / Internal | **确实是**内部故障（保持） |

4. **同一事实已经在另一个入口有码**：`workspace_error`（`crates/codeforge-mcp/src/tools.rs:2023`）把 `WorkspaceError::WorkspaceBusy` 映射为 `CF_WORKSPACE_BUSY` + `Conflict` + `retryable: true`（`:2053-2062`）。即"并发占锁"在受控写出路径上有码、在事务路径上没有——两个入口对同一事实给出不同对外形状。
5. **为什么不只是不好看**：用户指令要求第一类服务端验收覆盖并发冲突与失败恢复。若这两条路径只能返回 `CF_INTERNAL`，验收脚本无法区分"产品按设计拒绝了并发竞争"与"产品出了内部故障"；客户端侧同理——把冲突当内部故障会触发错误的重试/告警策略，把内部故障当冲突会让合法竞争看起来像缺陷。证据侧也受影响：事务账本记录了 transaction id，但客户端拿不到"这次 apply 为什么没有产生事务"的可分支原因。
6. **子串匹配本身是脆弱面**：`message.contains("was cancelled")` 依赖 `TransformError::Cancelled` 的英文措辞（`apply was cancelled after touching {0} file(s)`）。任何措辞调整都会**静默**把取消降级为 `CF_INTERNAL`，而取消是 CN-01…CN-04 证据链的一环（[ADR-0007](ADR-0007-stdio-transport-concurrency.md)）。`"verification failed"` 同理依赖 `VerificationRejected` 的措辞。
7. **同一缺陷在第二个入口上以另一种形状存在**：`change_preview` 已经有一个 `transform_error`（HEAD `crates/codeforge-mcp/src/tools.rs:1731`/`:1733` 的 `map_err`），但它只有 `OutsideWorkspace`/`ReservedDeviceName` 两臂，**其余变体一律 `ToolError::internal`**；而这两个臂的措辞是手写的（`path escapes the workspace: …`），与 `workspace_error` 一致、却与 `error.to_string()` 不同。即同一个 `TransformError` 在 preview 与 apply 两个入口上、对同一变体给出**不同的码集合与不同的消息**，而本 ADR 要修的只是 apply 一侧。任何"只改 `core_error`"的方案都会把这个分裂原样留下。

## 决策

1. **按变体结构化匹配，不再按消息子串**。`core_error` 改为 `match CoreError`：`CoreError::Workspace(e)` 直接复用既有 `workspace_error(e)`（码、kind、`retryable` 逐字不变），`CoreError::Transform(e)` 走 `transform_error(e)`——该函数**不是新增的**，而是背景 7 里 preview 路径已有的那一个，本单元把它从两臂扩到全变体，并让 preview 与 apply 两个入口共用同一个函数（否则同一变体在两个入口上仍会有两套码）。其余 `CoreError` 变体（`Verification`/`Io`/`Git`/`Config`/`Sandbox`/`Benchmark`/`InvalidProject`/`DiagnosticNotFound`/`FixNotFound`）**本轮不动**，落到保留措辞回退的 `unclassified_core_error`，避免把与本缺陷无关的路径的码一起改掉。
2. **新码与既有码的对应**（对外可见变化）：

   | 变体 | code | kind | retryable | message |
   |---|---|---|---|---|
   | `OutsideWorkspace` | `CF_PATH_ESCAPE`（保持） | Denied | false | 沿用 `workspace_error` 措辞（决策 3） |
   | `ReservedDeviceName` | `CF_RESERVED_NAME`（保持） | Denied | false | 同上 |
   | `MissingWorkspace` | `CF_INVALID_INPUT`（复用） | InvalidInput | false | `error.to_string()` |
   | `RangeOutsideFile` | `CF_INVALID_INPUT`（复用） | InvalidInput | false | `error.to_string()` |
   | `OverlappingEdits` | `CF_INVALID_INPUT`（复用） | InvalidInput | false | `error.to_string()` |
   | `InvalidUtf8Boundary` | `CF_INVALID_INPUT`（复用） | InvalidInput | false | `error.to_string()` |
   | `InvalidTransactionId` | `CF_INVALID_INPUT`（复用） | InvalidInput | false | `error.to_string()` |
   | `StalePreview` | `CF_STALE_PREVIEW`（新） | Conflict | false | `error.to_string()` |
   | `UndoConflict` | `CF_UNDO_CONFLICT`（新） | Conflict | false | `error.to_string()` |
   | `WorkspaceBusy` | `CF_WORKSPACE_BUSY`（复用 `workspace_error` 的同码） | Conflict | true | `error.to_string()` |
   | `TransactionNotFound` | `CF_TRANSACTION_NOT_FOUND`（新） | NotFound | false | `error.to_string()` |
   | `VerificationRejected` | `CF_VERIFY_REJECTED`（保持） | Conflict | false（保持） | `error.to_string()` |
   | `Cancelled(n)` | `CF_CANCELLED`（保持） | Cancelled | true（保持） | `error.to_string()` |
   | `CorruptTransaction` | `CF_INTERNAL`（保持） | Internal | false | `error.to_string()` |
   | `Io` / `Json` | `CF_INTERNAL`（保持） | Internal | false | `error.to_string()` |

3. **消息以"不改写既有原句"为限，且两个入口不得各说一套**：除 `OutsideWorkspace`/`ReservedDeviceName` 外，`message` 仍是 `error.to_string()`，因此依赖消息的既有断言不会失效；这两个变体沿用 `workspace_error` 已经在用的措辞（`path escapes the workspace: …`、`path uses a Windows reserved device name (…)`），因为同一事实在受控写出路径上已有对外措辞。由此产生的**线协议可见消息变化**只有两处，且都在 preview 入口：
   - `change_preview` 的回退臂：`MissingWorkspace`/`RangeOutsideFile`/`OverlappingEdits`/`InvalidUtf8Boundary`/`InvalidTransactionId` 此前是 `CF_INTERNAL` + `error.to_string()`，现在是 `CF_INVALID_INPUT` + **同一句** `error.to_string()`（只换码与 kind）；
   - `change_apply` 路径上 `OutsideWorkspace`/`ReservedDeviceName` 的消息从 `error.to_string()` 变成上述共用措辞——这两个变体在 apply 路径上实际不可达（路径在 preview 阶段已被同一函数拒绝），故不构成真实客户端可见的变化。

   反过来也**不得**因为换了码就改写措辞：措辞现在不参与判定，改写它只会破坏既有日志与文档里引用的原句。
4. **两个"过期预览"必须可分**：`change_apply` 在 `preview_id` 未知或过期时已返回 `CF_CHANGE_STALE_PREVIEW`（`crates/codeforge-mcp/src/tools.rs:985`）；新增的 `CF_STALE_PREVIEW` 说的是**另一件事**——预览本身有效，但工作区文件在预览之后被改写。两者不得"统一"为一个码，否则客户端无法区分"重新取 preview_id"与"重新 preview"。
5. **取消与验证拒绝的码保持不变**，但判定来源从子串改为变体：这是本 ADR 顺带闭合的脆弱面（背景 6），不是新语义。
6. **验收侧钉住**：单测逐变体断言 `(code, kind, retryable)` 三元组；第一类服务端验收脚本 `scripts/verify_server_side_success_flow.py` 在真实 stdio 子进程上断言并发 apply 得到 `CF_WORKSPACE_BUSY` 或 `CF_STALE_PREVIEW` 而**不是** `CF_INTERNAL`，且失败之后文件字节与事务账本不变。

## 后果

- 正面：客户端可按 `code` 分支处理并发与恢复；`Internal` 回到"真的是内部故障"的含义；**事务路径**上的取消与验证拒绝不再依赖英文措辞；preview 与 apply 两个入口对同一 `TransformError` 给出同一形状（背景 7 的分裂闭合）。
- 代价：对外码集合变大——新增 `CF_STALE_PREVIEW`、`CF_UNDO_CONFLICT`、`CF_TRANSACTION_NOT_FOUND`；`kind` 由 `Internal` 改为 `Conflict`（`StalePreview`/`WorkspaceBusy`/`UndoConflict`）、`NotFound`（`TransactionNotFound`）、`InvalidInput`（`MissingWorkspace`/`RangeOutsideFile`/`OverlappingEdits`/`InvalidUtf8Boundary`/`InvalidTransactionId`）、`Denied`（`ReservedDeviceName`，仅 apply 路径且实际不可达）；`retryable` 由 false 改为 true 一处（事务路径的 `WorkspaceBusy`）。属线协议可见变化，须进迁移说明 §2 与 rc.5 发行说明的必需条目。
- 未闭合：`Verification`/`Io`/`Git` 等 `CoreError` 变体仍走 `unclassified_core_error` 的措辞回退，本 ADR **不**声称所有错误都有可分支码；`details` 字段仍为 `None`（结构化上下文未填，另案）；MCP 工具面共 12 个工具、**没有 `undo`**，故 `CF_UNDO_CONFLICT` 在 MCP 面不可达，本轮只有单测覆盖、无端到端样本。

## 替代方案

1. **只改 `message` 不改码**：否决——客户端分支依据是 `code`，改消息不解决可分支性。
2. **事务错误统一映射为 `Conflict`**：否决——`InvalidTransactionId` 是输入错误、`TransactionNotFound` 是查找失败、`CorruptTransaction` 是内部故障，统一成 Conflict 会掩盖三类不同处置，且 `retryable` 无法表达。
3. **在 `CoreError` 上携带结构化码**（让 core 决定对外码）：否决——对外码是 MCP 线协议的一部分，`codeforge-core` 不应知道协议存在；下沉会让 CLI 与 MCP 共用一套对外码，把破坏面扩大到非 MCP 消费者。
4. **保持子串匹配并补几条子串**：否决——背景 6 的脆弱性正是这样产生的，且子串无法表达 `kind`/`retryable` 的差别。
5. **给 `change_apply` 加应用级串行化（队列）从而消灭并发冲突**：否决——那会把"竞争"变成"排队"，掩盖操作员真正关心的事实（两个事务想要同一份工作区），并与 ADR-0013 的排他锁语义冲突。

## 实施

1. `crates/codeforge-mcp/src/tools.rs`：
   - `transform_error`（`:2093`）由两臂扩为全 16 变体。签名仍按值收 `TransformError`，因此 `change_preview` 的 `:1731`/`:1733` 两个 `map_err` 调用点**无需改动**即共用扩写后的映射（背景 7 的分裂由此闭合）。
   - `core_error`（`:2171`）改为 `match CoreError`：`Workspace` → 既有 `workspace_error`、`Transform` → `transform_error`、其余 → `unclassified_core_error`。
   - `unclassified_core_error`（`:2183`）只保留 `"was cancelled"` 与 `"verification failed"` 两条措辞回退（`VerificationError` 的措辞仍需要它们），其余落 `ToolError::internal`。
   - 没有新增第二个映射函数、没有改 `workspace_error`、没有改 `CF_CHANGE_STALE_PREVIEW`（`:985`，说的是 preview_id 未知或过期）。
2. 新增测试四条（同文件）：
   - `every_transaction_variant_maps_to_its_own_code`（`:2678`）：16 例逐变体断言 `(code, kind, retryable)`，并断言 `details.is_none()`。匹配是穷尽的，新增变体即编译失败，这是"不再静默落回 `CF_INTERNAL`"的结构性保证。
   - `transaction_path_rejections_keep_the_shared_wording`（`:2801`）：钉住两个路径变体沿用 `workspace_error` 的措辞（决策 3）。
   - `a_concurrent_transaction_is_a_conflict_not_an_internal_fault`（`:2824`）：真实路径。持有 `WorkspaceLock` 后 apply ⇒ `CF_WORKSPACE_BUSY` / Conflict / retryable，文件字节与 `.codeforge/history` 不变；释放锁后**同一** preview_id 仍可 apply 成功。
   - `a_worktree_changed_after_preview_is_a_conflict_not_an_internal_fault`（`:2895`）：真实路径。preview 后改写目标文件 ⇒ apply 得 `CF_STALE_PREVIEW` / Conflict / 不可重试，较新内容存活、无事务记录。
3. 本机三门（`stable-x86_64-pc-windows-gnu`，`--offline`，排除 `codeforge-desktop`；日志 `D:/temp/cf-pb07i/gates-{fmt,clippy,test}.log`）：`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0（**0 warning**）；`cargo test --workspace` exit 0 —— **37 阶段 269 passed / 0 failed / 3 ignored**（基线 265 passed，+4 全部来自本单元；`codeforge-mcp` lib 64 → 68）。

## 验证

1. **本机**：三门全绿；两条真实路径测试证明 `CF_STALE_PREVIEW` 与 `CF_WORKSPACE_BUSY` 确实在 `change_apply` 上可达、且失败后字节与事务账本不变——不是只测映射表。
2. **runner 已回填**：CI run `49572709300` @ `4ee7597` 全绿——`ubuntu-latest` job `152642287911` success（26 阶段 **266 passed / 0 failed / 3 ignored**）、`windows-latest` job `152642288587` success（26 阶段 **269 passed / 0 failed / 3 ignored**，与本机 GNU 工具链逐字相同）、`Rust 1.90 MSRV` job `152642288562` success（该 job 只跑 `cargo check --workspace --all-targets --locked`，**不构成测试证据**）；Security run `49572709263` 的 cargo-audit / cargo-deny / secret-scan / frontend-audit 四个 job 全部 success，GLib 回源 run `49572709267` success。本 ADR 新增的 4 条测试在两侧的 `codeforge-mcp` 阶段内实跑。**第一类服务端验收脚本已落地**（[ADR-0021](ADR-0021-server-side-success-flow-acceptance.md)）：`scripts/verify_server_side_success_flow.py` 在真实 stdio 子进程上取得 `CF_STALE_PREVIEW`/conflict 与 `CF_WORKSPACE_BUSY`/conflict/**retryable true** 的线级样本，并断言二者都不是 `CF_INTERNAL`、且失败后字节与事务账本不变；该脚本目前**只有 win32 一次运行**（91/91），跨平台结果未取。
3. **本机未制造、但已由 runner 证明的情形**：Windows 8.3 短名与长名的拼写差异——`windows-latest` 复跑已绿，故"修复有效"成立，但本机仍无短名环境样本（见 [ADR-0018](ADR-0018-git-spawn-hardening.md) 未验证 9 的闭合说明）。**仍未制造的情形**：真实两个在飞 `change_apply`——同进程内用 `WorkspaceLock` 持锁模拟的是"另一个事务正持有锁"，验收脚本用**外来锁文件**模拟的同样是"另一个持有者在场"，两者都不是两个 stdio 子进程的并发竞争。

## 未验证 / 余项

1. `details` 字段仍为 `None`：客户端拿不到结构化的冲突上下文（例如"哪个文件被改写"只能从消息文本读）。填 `details` 属线协议扩容，需单独授权。
2. `Verification`/`Io`/`Git`/`Config`/`Sandbox`/`Benchmark` 变体仍走既有回退，未逐变体核对是否都应给码。
3. CLI 侧（`codeforge apply`/`undo`）不走 MCP 码，本 ADR 不影响其退出码与消息；两侧对同一冲突的对外形状是否应一致，未做决策。
4. 真实并发竞争的线协议样本（两个在飞 `change_apply`）**仍未取得**。验收脚本首跑（[ADR-0021](ADR-0021-server-side-success-flow-acceptance.md)）已把 `CF_STALE_PREVIEW` 与 `CF_WORKSPACE_BUSY` 变成真实 stdio 子进程上的线级样本，但并发那一支用的是**外来锁文件**模拟持有者，不是第二个服务端进程；该脚本目前也只有 win32 一次运行，跨平台与真并发都还是余项。