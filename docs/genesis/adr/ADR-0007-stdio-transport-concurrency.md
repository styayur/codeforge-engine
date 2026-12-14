# ADR-0007：MCP stdio 传输的并发调度与在飞取消

- 状态：**已接受（G1 施工中）**，本地实现与子进程验收已完成，真实外部客户端未验证
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `99f9a7d`（在其上继续施工）
- 关联：[ADR-0003](ADR-0003-agent-interface.md) 传输与会话、[ADR-0006](ADR-0006-trusted-authorization-sources.md) 授权闸门、[AGENT_INTERFACE.md](../AGENT_INTERFACE.md) §2、[SECURITY_MODEL.md](../SECURITY_MODEL.md)

## 背景

`codeforge-mcp` 的手写 stdio 传输此前是单条串行循环：读一行 → `await handle(request)` → 写一行 → 再读下一行（原 `jsonrpc.rs:68-100`）。这使「取消」在真实交互中不可达：

- `notifications/cancelled` 只有在**前一个请求已经返回**之后才会被读到。一个正在等待子进程的 `verification_run` 或 `change_apply` 把输入流完全占住，取消通知排在其后，等于永久失效。此前的回归测试只能在「令牌已提前 fire」的构造路径上通过（`change_apply_short_circuits_on_cancelled_token`），因此验收脚本条件 6 长期只能标 BLOCKED，而不是失败——因为它从来没机会被执行。
- 同一循环里没有任何并发上界，也没有帧长度上界；`BufReader::lines()` 会把一条无换行的输入一直缓冲进内存。
- 在飞请求表按 `request.id.clone().unwrap_or(Value::Null)` 注册，无 id 的消息会以 `null` 为键插入；随后任何 `requestId: null` 的取消通知都能命中它，多个无 id 请求还会互相覆盖。
- 若取消通知先于注册到达（请求正在排队），`cancel_notification` 找不到条目就直接丢弃，之后注册的令牌永远不被取消。
- 处理器返回的信封被 `serde_json::to_string(...).unwrap()` 序列化，任何异常直接 panic 掉服务进程。

## 决策

1. **三段调度取代串行循环。** 输入读取与派发在当前任务上进行；每个**请求**（有可回信 id 的消息）派生一个任务执行；响统一由一个写任务落到同一个 `BufWriter`。通知（无可回信 id）**内联执行且永不回信**，因此取消通知既不会被排在长任务之后，也不会与响应通道争抢。`run_stdio` 只是 `run_stream(stdin, stdout, handle)` 的具体化，测试可用 `tokio::io::duplex` 在进程内跑同一套调度。
2. **并发有界、排队有界、超限显式拒绝。** 同时执行的请求由 `Semaphore` 限制为 `MAX_CONCURRENT_REQUESTS = 8`；等待许可的已接受请求上限 `MAX_QUEUED_REQUESTS = 64`，超过即以 JSON-RPC `-32000 Server busy` 拒绝并附 `max_queued`。入站读取本身不阻塞在许可上，因此饱和时取消通知仍然可达。
3. **消息完整性由单写者保证。** 每条响应为「一行紧凑 JSON + `\n`」写完即 `flush`；不存在两个任务交错写同一行的可能。序列化失败降级为固定的 `-32603 Unserializable response` 行，不再 `unwrap` panic。
4. **帧上限 1 MiB，拒绝后流继续。** `read_frame` 用 `fill_buf`/`consume` 逐块读取，累计超过 `MAX_FRAME_BYTES` 即丢弃缓冲并跳过该行余下字节，回一条 `-32600 Frame exceeds the transport size limit`（`id` 为 `null`，因为超长帧的 id 已不可信），随后仍服务后续请求。
5. **协议一致性判定固定为：**
   - `jsonrpc` 字段存在但不是 `"2.0"` → `-32600`（保留可解析出的 `id`）。字段缺失容忍，以兼容现有客户端。
   - `"id": null` 归一化为「无 id」，即按通知处理，不再以 `null` 为键进入在飞表。
   - 请求型方法（`initialize`/`ping`/`tools/list`/`tools/call`）以通知形态到达时**直接忽略**：无 id 就无法回信，让一次写盘或一次执行在无人接收结果的情况下发生比忽略消息更危险。
   - 非法 JSON → `-32700`；缺 `method` 或非对象 → `-32600`。
6. **取消与注册之间不竞态。** `Server::register(id)` 先把新令牌插入在飞表，**再**消费 tombstone；`cancel_notification` 若查不到条目则把 id 记入 tombstone（上限 128，FIFO 淘汰）。两种到达顺序都只会得到「该请求被取消」这一个结果。`requestId: null` 的取消通知不再命中任何请求。
7. **断线与收尾。** 写任务失败（客户端关闭管道）时其 `watch::Sender` 随任务返回而丢弃，读取循环立即停止 intake； stdin 结束同样停止 intake。两种情况都保留写任务直到在飞请求自然结束，随后给 `SHUTDOWN_GRACE = 10s` 等待，超时的任务随 `JoinSet` 丢弃而被取消，子进程由 `kill_on_drop` 兜底。取消优先于强杀：正常取消路径会走 `run_command` 的进程树终止。
8. **协议版本协商不变。** 握手仍应答 `PROTOCOL_VERSION = "2024-11-05"`。本 ADR 不改动版本常量；`initialize` 中客户端声明的版本与支持策略之差已由 [ADR-0008](ADR-0008-mcp-protocol-version-support.md) 处理：定为 **legacy-only @ `2024-11-05`**，对客户端声明的各版本一律应答同一修订且**不新增错误码**——回 `-32022` 会被探测客户端判为 modern 服务端，反而破坏回落路径。**另记一处本 ADR 当时未察觉的口径冲突**：决策 2 选的 `-32000 Server busy` 落在 `AGENT_INTERFACE.md:81` 自述的「应用错误码应分配在 `-32768`–`-32000` 之外」边界上，也落在 modern 规格禁止新分配的 legacy 区间（`-32000`–`-32019`）内。本轮是 legacy 服务端，故不构成违规；转 dual-era 时须与本决策一并收敛（见 ADR-0008 决策 6）。

## 理由

- 取消必须在请求执行期间可达，否则「支持 `notifications/cancelled`」只是接口存在而非能力实现。三段调度是达到这一点的最小改动：不需要引入 SDK、也不需要让工具层感知传输。
- 无界 spawn 会让一个恶意或失控客户端把进程变成任务工厂；许可 + 队列上限 + 显式 busy 比静默积压更容易被客户端正确处理（`retryable` 语义留给后续信封扩展）。
- 通知内联执行的正确性依赖「通知不回信」这条协议约束；`debug_assert` 保证开发期发现任何返回响应的通知处理。
- 把 `"id": null` 读成通知，是为了消除「一个不可寻址的请求占住在飞表里唯一可被 `null` 命中的槽位」这一跨请求干扰，而不是为了让测试通过。

## 后果

- **响应顺序不再等于请求顺序**。JSON-RPC 允许，客户端必须按 `id` 配对；此前的串行行为掩盖了这一点。验收脚本 `scripts/verify_mcp_agent_acceptance.py` 已按 id 读取。
- 同一工作区的并发 `change_apply` 不再被串行传输天然错开，改为依赖 CM-04 的工作区排他锁返回拒绝（`codeforge-transform` 已有 `apply_refuses_a_workspace_already_locked` 回归）。这是把互斥从传输层移到真正需要它的层。
- 工具内部仍大量使用 `std::fs` 阻塞调用，它们在同一 worker 上运行；8 路并发提高的是 IO/子进程重叠度，不代表 CPU 解析并行度。
- 超出 10s 宽限仍未结束的请求会被取消（drop 其在飞 future）。其 `Drop` 守卫会释放工作区锁，但可能留下未 rename 的临时文件；事务历史不会记录半成品改动，因为 rename 前的回读校验仍在。
- 强并发暴露 `Server` 侧的 `Mutex<HashMap>` 竞争，目前量级无需换并发容器。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 保持串行循环，只在工具入口检查「是否已请求取消」 | 取消通知根本读不到，问题不在检查点而在输入调度 |
| 引入 `rmcp`/官方 SDK 承担调度 | 与 D-02 冲突（离线构建与 MSRV 风险），且仍需在工具层接令牌 |
| 每请求写自己的 stdout（无单写任务） | 两个任务的字节可能交错，破坏 newline-delimited 帧完整性 |
| 用无界 `tokio::spawn` 替代信号量 | 简单但把背压完全推给客户端，且子进程数量失去上界 |
| 队列满时阻塞读取 | 恰好挡住最需要畅通的取消通知 |
| 取消通知也派生成任务 | 通知不回信，派生只增加调度噪声与乱序风险 |

## 验证

进程内（`cargo test -p codeforge-mcp`，`tokio::io::duplex` 真实走 `run_stream`）：

| 判据 | 断言位置 | 观测 |
|---|---|---|
| 长请求不阻塞后续请求，且顺序按完成先后返回 | `jsonrpc::tests::a_long_request_does_not_block_later_requests` | 200ms 的 `slow` 与立即的 `quick` 并发；`quick` 先到，之后仍可继续请求 |
| 通知永不产生响应行 | `jsonrpc::tests::a_notification_is_never_answered` | 通知 + 请求只读到一行，其后 EOF |
| 超长帧被拒且流存活 | `jsonrpc::tests::an_oversized_frame_is_refused_without_ending_the_stream` | 1MiB+ 帧 → `-32600`；随后请求正常应答 |
| 非法 JSON 只影响该帧 | `jsonrpc::tests::a_malformed_frame_answers_a_parse_error` | `-32700` 后下一请求正常 |
| 并发与队列有界、溢出显式 busy | `jsonrpc::tests::intake_is_bounded_and_reports_busy` | 76 个并发慢请求中至少一个 `-32000`，且至少 `MAX_CONCURRENT_REQUESTS` 个正常完成 |
| 版本字段与 null id 归一 | `jsonrpc::tests::a_wrong_protocol_version_is_an_invalid_request`、`a_null_id_is_read_as_a_notification` | `-32600` 保留 id；null id 不再可寻址 |
| 取消先于注册仍生效 | `lib::tests::a_cancellation_earlier_than_registration_is_not_lost` | tombstone 使后注册的令牌立即 `is_cancelled` |
| 请求型方法的通知形态不执行 | `lib::tests::request_only_methods_arriving_as_notifications_are_ignored` | 五种方法均返回 `None` |

真实 stdio 子进程（`crates/codeforge-mcp/tests/stdio_cancellation.rs`，`env!("CARGO_BIN_EXE_codeforge-mcp")`，不依赖任何大模型客户端）：

| 判据 | 断言位置 | 观测 |
|---|---|---|
| 任务开始后取消 → 及时终止 | `cancelling_a_running_tool_call_over_stdio_terminates_it_and_keeps_serving` | 约 20s 的 `ping`/`sh` 命令运行 3s 后取消，10s 内收到应答；`_meta.duration_ms >= 1000` 证明确实在飞 |
| 取消结果如实上报，不计为通过 | 同上 | 槽位 `reason == "cancelled"`、`summary.passed == 0` |
| 后代进程清理 | 同上（`#[cfg(unix)]` 分支） | 后台心跳循环在取消后行数不再增长，且远小于 20 |
| 后续请求仍可工作 | 同上 | 取消后 `tools/call project_inspect` 返回 `ok:true` |
| 客户端断线后服务退出 | 同上 `Session::close_input` | 关闭 stdin 后 30s 内进程正常退出 |

Windows 侧后代清理不在此测试内断言（`ping` 无后代），由 `codeforge-verification` 的 `timeout_terminates_descendant_process_tree` 与 `cancellation_kills_child_and_marks_reason` 覆盖同一 `run_command` 杀死路径。

**断线信号的形态（Windows 实测）**：`tokio::process::ChildStdin::shutdown` 在 Windows 上是空操作——`ChildStdio.io` 是 `Blocking<ArcFile>`，而 `Blocking::poll_shutdown` 直接返回 `Ready(Ok(()))`，管道句柄要等 `ChildStdin` 被 drop 才关闭。因此验收脚本用 `drop(stdin.take())` 制造真正的 EOF；只调 `shutdown` 会让服务端一直等一个永不到来的输入，30s 内不退出。这不是被测代码的缺陷，而是测试客户端必须自己关掉写端。

## 未验证

- 未接入任何真实外部 MCP 客户端验证其是否会在长任务期间发取消通知、以及它对乱序响应的容忍度（属第二类验收）。
- 未在 macOS/远端 runner 上跑子进程取消用例；unix 心跳断言目前只在 Linux 语义下推理。
- `SHUTDOWN_GRACE` 超时导致的取消（而非正常取消路径）尚未构造真实触发用例；宽限内正常结束是唯一被观测到的路径。
- 帧上限、并发与队列常量取自工程判断，未做客户端实际负载测量；如真实客户端在 8 路以下即串行化，需要复核常量。
