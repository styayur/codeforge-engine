# ADR-0023：CLI 在飞取消（PB-07d，Ctrl-C → `CancellationToken`）

> 状态：已实施（本文件与代码同一提交）。**无 MCP 工具面变化、无线协议变化**（CLI 不经 MCP）。`review`/`refactor`/`optimize`/`benchmark` 的取消变体是余项，**本单元不谎称它们可取消**。
> 触发来源：EXECUTION_STATE §7 第 5 项 PB-07d「CLI Ctrl-C → `CancellationToken` 未做」。引擎侧取消汇点（`verify_with_cancellation`/`apply_preview_with_cancellation`）与 MCP 侧的 `notifications/cancelled` → token 接线早已落地（[ADR-0007](ADR-0007-stdio-transport-concurrency.md)、[ADR-0020](ADR-0020-mcp-transaction-error-codes.md)），CLI 是缺失的信号源。

## 背景

1. **CLI 零取消基础设施**：`crates/codeforge-cli/src/main.rs` 全文无 `CancellationToken`/`ctrl_c`/`signal`/`tokio::select`（grep 命中为空）。`#[tokio::main]`（`:403`）直接 `match cli.command` 分派到各 `async fn`，每个都调用引擎的**非取消**变体。
2. **引擎侧取消汇点早已存在、且 MCP 已证明可用**：`CodeForgeEngine::verify_with_cancellation(full, token)`（`crates/codeforge-core/src/lib.rs:478`）与 `apply_preview_with_cancellation(preview, title, force, token)`（`:435`）；MCP 把 `notifications/cancelled` 转成 token 取消并只在 `change_apply`/`verification_run` 两个工具上接线（`crates/codeforge-mcp/src/lib.rs:226-233`、`tools.rs:991-993/1090-1092`）。CLI 缺的**只是信号源**，不是汇点。
3. **现状下 Ctrl-C 是粗暴终止**：`verify`（`main.rs:937-950`，`engine.verify(true)` 跑子进程树）与 `apply`（`:730-843`，`engine.apply_preview` 事务写盘）在长操作中按 Ctrl-C 会直接杀进程，既不优雅退出也不走取消语义；而引擎本可在取消点停下并诚实报告。
4. **取消错误已有稳定措辞**：`VerificationError::Cancelled { label }` = 「verification {label} was cancelled before completion」（`crates/codeforge-verification/src/lib.rs:32-33`），MCP 据措辞 `was cancelled` 映射 `CF_CANCELLED`/cancelled（`tools.rs:2185-2192`）。CLI 的 `exit_code_for`（`main.rs:484-499`）是纯措辞映射、**无取消分支**：取消的 verify 会先命中 `contains("verification")` 而误判为退出码 2（验证失败），把"用户中断"混同为"验证失败"。
5. **`tokio` 未启用 `signal` 特性**：workspace `tokio = { features = ["fs","io-util","macros","process","rt-multi-thread","sync","time"] }`（根 `Cargo.toml:44`）不含 `signal`，故 `tokio::signal::ctrl_c()` 当前不可用。
6. **部分引擎操作没有取消变体**：`review`（`:241`）、`optimize`（`:505`）、`benchmark`（`:487`）只有非取消形态；`apply` 内部先跑 `review`（`main.rs:735-741`）再 `apply_preview`。给这些操作补取消变体要改引擎内部（分析 registry、benchmark runner 的采样循环），**超出 CLI 层**。

## 决策

1. **在 CLI 接线 Ctrl-C → `CancellationToken`，只喂给已具备取消变体的操作**：`verify` 改用 `verify_with_cancellation`、`apply` 的写盘步改用 `apply_preview_with_cancellation`。`review`/`refactor`/`optimize`/`benchmark` **如实记为无取消变体的余项**，不谎称可取消、也不为它们临时加一个只在操作结束后才检查 token 的假取消（那不是"在飞取消"，只是事后告知）。
2. **取消映射为独立退出码 7**：`exit_code_for` 在 `verification` 分支**之前**先判 `was cancelled`/`cancelled`，使"用户中断"与"验证失败（2）"可分。脚本据此能区分"被中断"与"跑挂了"。
3. **信号源抽象成可单测的纯函数**：把「信号触发即取消 token」抽成 `cancel_token_on(signal)`（收任意 future），真实 `ctrl_c()` 只在 `main` 里喂给它。单测注入一个可控 future 即可钉住「信号触发 ⇒ token 取消」，**不依赖真实 Ctrl-C**（规避背景中"信号处理难便携单测"的问题）。
4. **token 显式传参、不用全局静态**：`verify(args, token)`/`apply(args, token)` 显式收 token，与 MCP 的 per-request token 同构；数据流在调用点可见，避免 `static`/`OnceLock` 带来的全局可变状态与测试污染。

## 后果

- **能力**：`codeforge verify` 与 `codeforge apply --apply` 在飞时按 Ctrl-C 会取消在飞执行（验证子进程树停止、事务写盘在取消点中止），并以退出码 7 诚实报告，而不是被静默杀进程或误报为验证失败。
- **未变**：MCP 工具面与线协议零变化；`review`/`refactor`/`optimize`/`benchmark` 仍无取消（Ctrl-C 对它们仍是杀进程）——**这是如实记录的余项，不是本单元闭合的**。
- **代价**：workspace `tokio` 新增 `signal` 特性（启用一个已存在模块，非版本/公共 API 变化，不引入新依赖）。
- **残留缺口（不因本单元闭合）**：`review`/`optimize`/`benchmark` 的取消变体；取消与事务回滚交互的端到端验证；真实 Ctrl-C 的端到端实测（需交互式终端）。

## 替代方案

1. **先给所有引擎操作补取消变体再接线 CLI**：否决。那要改引擎内部（分析 registry、benchmark 采样循环），属引擎层扩权；CLI 层的职责是接线已存在的汇点，不是制造汇点。
2. **用全局 `static`/`OnceLock` token**：否决。与 MCP 的 per-request token 不同构，数据流在调用点不可见，且全局可变状态让单测互相污染。
3. **引入 `ctrlc`/`signal-hook` 新依赖或平台特定代码**：否决。`tokio::signal::ctrl_c()` 已足够，启用其 `signal` 特性即可；新依赖会增加供应链面（与 ADR-0012 的收紧方向相反）。
4. **取消后返回成功退出码**：否决。会把"用户主动中断"伪装成"正常完成"，与"取消不计为通过"的既有语义（[ADR-0021](ADR-0021-server-side-success-flow-acceptance.md)）相反。

## 实施

- 根 `Cargo.toml`：workspace `tokio` 增 `signal` 特性。
- `crates/codeforge-cli/src/main.rs`：新增 `cancel_token_on`（可测信号→取消抽象）与 `spawn_ctrl_c_cancellation`（真实 `ctrl_c()` 接线）；`main` 创建 token 并喂给 `verify`/`apply`；`exit_code_for` 增取消分支（退出码 7，置于 `verification` 之前）。
- 测试：`cancel_token_on` 在注入信号下取消 token（不取消时保持）；`exit_code_for` 对 `was cancelled` 映射 7、对验证失败仍映射 2。**CLI 单测不直接断言"已触发的 token 取消在飞 verify"**——见下「未验证」第一条：取消汇点在 `run_command` 的子进程 spawn 前才查 token，空工作区无文件、无配置校验器，`verify_with_cancellation` 会诚实返回 `syntax: Passed`（"0 source files parsed"）而非取消；该取消行为已在 `codeforge-verification`（`pre_cancelled_token_short_circuits_spawn`）与 `codeforge-mcp`（`stdio_cancellation`）层证明，CLI 的职责只是把 token 接进去。

## 未验证

- **真实 Ctrl-C 的端到端实测未做**：`ctrl_c()` 需交互式终端，单测只覆盖抽象的信号→取消逻辑；真实终端按 Ctrl-C 的端到端行为须在有 TTY 的环境观测，本机不据单测冒充。
- **空工作区不触发取消（语义正确，但单测钉不住）**：取消汇点在 `run_command` 的子进程 spawn 前才查 token（`verification/src/lib.rs:386-387`），空工作区无文件、无配置校验器，`verify_with_cancellation` 走无条件 `verify_syntax_files`（`core/src/lib.rs:658-659`）诚实返回 `syntax: Passed`（"0 source files parsed"）而非取消错误。要在 CLI 层钉住"已触发的 token 取消在飞 verify"，需构造含真实可中断工作（配置校验器命令 + 源文件）的工作区；该取消行为已在 `codeforge-verification`/`codeforge-mcp` 层证明，CLI 单测只覆盖信号接线与退出码映射。
- **`review`/`refactor`/`optimize`/`benchmark` 仍无取消变体**：Ctrl-C 对这些操作仍是杀进程；补变体属引擎层，另案。
- **取消与事务回滚的交互未端到端验证**：`apply` 在写盘中被取消时事务账本与文件字节的状态，只有引擎侧单测、无 CLI 端到端样本。
- **Windows 上 `ctrl_c()` 的行为差异**：Windows 的 Ctrl-C 处理与 Unix 不同（控制台控制事件），未在 runner 上取证据。