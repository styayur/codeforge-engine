# ADR-0028：为其余长运行命令补在飞取消变体（PB-07d 余项，review/refactor/optimize/benchmark）

> 状态：已实施（本文件与代码同一提交）。**纯增量公开 API**（新增 `*_with_cancellation`，既有非取消方法逐字保留并委托给一个永不取消的 token）、**无 MCP 工具面变化、无线协议变化、无破坏性迁移**。
> 触发来源：[ADR-0023](ADR-0023-cli-inflight-cancellation.md) 未验证/余项「`review`/`refactor`/`optimize`/`benchmark` 仍无取消变体：Ctrl-C 对这些操作仍是杀进程；补变体属引擎层，另案」；用户指令「从授权来源和运行中取消开始复核并实施」。EXECUTION_STATE §7 第 5 项 ⑥ 余项同记。

## 背景

1. **ADR-0023 当时把补变体判为「引擎层扩权」并推迟**，理由是「要改引擎内部（分析 registry、benchmark 采样循环）」。本单元复核发现：**该假设对「spawn 路径」过于悲观**。`benchmark` 的采样循环与 `review` 的外部分析**都已流经 `run_command`**，而 `run_command` 的取消汇点是通用的、`CommandSpec` 早已带可选 token——补变体是**把 token 递到已经过取消闸的 spec 上**，不是改 registry 或 runner 内部。
2. **取消汇点通用且早于一切**（`crates/codeforge-verification/src/lib.rs`）：`CommandSpec::with_cancellation(token)`（`:159`，`Option<CancellationToken>`、`Clone`）；`run_command`（`:385`）**第一件事**就是 `spec.cancellation.is_cancelled()` 即返 `Cancelled`（`:386-388`，**先于** policy root 解析、`cwd` 包含判定与授权检查）；在飞期间 `poll_cancellation`（`:484-496`）杀掉子进程并返 `Cancelled`。`VerificationPlan::with_cancellation`（`:213`）把同一 token 扇到每个槽。故任何经 `run_command` 的 spawn 都已可取消，只缺把 token 接上。
3. **四条命令的 spawn 画像（源码直读，非推断）**：
   - `benchmark(samples)`（`crates/codeforge-core/src/lib.rs:487`）：`benchmark_command`（`:1043`，检测 `cargo bench`/`go test -bench`/`npm run bench`，或 `.codeforge.toml` 的 `[commands.benchmark]`）→ `BenchmarkRunner::measure`（`crates/codeforge-benchmark/src/lib.rs:55`）在 warmup+samples 循环里逐次 `run_command(spec.clone())`。**必然 spawn、长运行**。
   - `optimize()`（`core/src/lib.rs:505`）：`review(include_external:true)`（外部 ruff/clippy）+ 沙箱 `preview/apply` + `verify_root` + `benchmark` 经 `compare_at`（`benchmark/src/lib.rs:96`，再 `measure` 两次）。**必然 spawn、长运行**。
   - `review(options)`（`core/src/lib.rs:241`）与 CLI `refactor`（`crates/codeforge-cli/src/main.rs:724`，调 `review`）：进程内 `registry.analyze` 恒跑；外部 `run_external_review`（`core/src/lib.rs:762`，ruff `:792` / clippy `:814`，超时各 120s/300s）**仅当 `include_external`**（CLI `--external`，`review_options:1708`）。
   - **进程内分析循环无 spawn**：`registry.analyze` 是 CPU  Bound 进程内工作，对典型仓库快，且不经 `run_command`。
4. **`CancellationToken::new()` 是永不取消的 `Clone`/`Arc` 句柄**（`crates/codeforge-protocol/src/cancellation.rs:31`），故非取消变体可委托给它而**行为逐字不变**（`is_cancelled()` 恒 false ⇒ `run_command` 的取消闸不触发，其余路径不动）。
5. **取消已有稳定措辞与退出码**：`VerificationError::Cancelled { label }` = 「verification {label} was cancelled before completion」；`BenchmarkError::Verification` 是 `#[error(transparent)]`（`benchmark/src/lib.rs:20-21`）、`CoreError::Benchmark` 是「benchmark failed: {0}」（`core/src/lib.rs:56-57`），故一条被取消的 benchmark 显示为「benchmark failed: verification … was cancelled …」；CLI `exit_code_for`（`main.rs:508-513`）**先判** `was cancelled`/`cancelled` ⇒ 退出码 7，置于 `verification`（2）之前，用户中断不会被误报为验证失败或 benchmark 失败（ADR-0023 决策 2 的同一原则）。

## 决策

1. **只把 token 接进「外部 spawn 路径」**：`run_external_review` 的 ruff/clippy spec、`benchmark_command` 的 spec、`optimize` 的 `verify_root` 与 `compare_at` 的 before/after spec。落点是**新增增量公开方法** `review_with_cancellation` / `review_including_non_production_with_cancellation` / `benchmark_with_cancellation` / `optimize_with_cancellation`（各收一个 `codeforge_protocol::CancellationToken`）；既有 `review` / `review_including_non_production` / `benchmark` / `optimize` **保留并委托**给新方法 + `CancellationToken::new()`，故公开 API 只增不改、既有调用点零破坏。内部 `review_with_policy` 与 `run_external_review` 增 `Option<CancellationToken>` 参数，`Some` 时对每个 spec `.with_cancellation(token.clone())`。
2. **CLI 把已生成的 Ctrl-C token 接进四条命令**：`review`/`refactor`/`optimize`/`benchmark` 处理器增 `cancellation: CancellationToken` 形参（与 `verify`/`apply` 同构，ADR-0023 决策 4 的显式传参、不用全局静态），`main` 分派对每条 `cancellation.clone()`。**顺带把 `apply` 内部的 `review` 阶段也接进同一 token**：`apply` 早已持有 token（ADR-0023 只把它用于写盘步 `apply_preview_with_cancellation`），而其 `review` 阶段在 `--external` 下spawn 与 `review --external` 同一条 clippy/ruff 长运行路径；不接会让「review 可取消、apply 的 review 阶段不可取消」自相矛盾。改动是一行 `engine.review(...)` → `engine.review_with_cancellation(..., cancellation.clone())`，使 `apply` 端到端可取消（review 阶段 + 写盘阶段），未取消时行为逐字不变。`apply` 的写盘步取消语义仍由 ADR-0023 承载、本单元不改。
3. **不在进程内 `registry.analyze` 循环里加 token 检查**：该循环无 spawn、CPU Bound、对典型仓库快，Ctrl-C 真正有意义的是外部 spawn（已被决策 1 覆盖，且外部分析器各有 120s/300s 超时上界）；在 registry 内部插检查是对 `codeforge-engines` 的更深改动、换有界价值。**记为作用域边界、不记为缺口**：`review`/`refactor` 在不带 `--external` 时仍是进程内分析、不可在飞取消。
4. **不给 `optimize` 的同步沙箱 `manager.apply` 与 `environment_at` 的 `probe_version` 接 token**：前者是写临时沙箱的同步快操作、后者是有界（10s）的描述性探测；取消 belong 在长的异步 spawn 点（决策 1 已覆盖 verify 与 benchmark 的 spawn）。
5. **取消经既有措辞 surfaced 为退出码 7**：不新增错误类型、不改 `exit_code_for`；被取消的 benchmark/optimize/external-review 显示含「was cancelled」⇒ 退出码 7（背景 5）。

## 后果

- **能力**：`codeforge benchmark`、`codeforge optimize`、带 `--external` 的 `codeforge review`/`refactor` 在飞时按 Ctrl-C 会**取消在飞 spawn**（`cargo bench`/clippy/ruff 子进程被停、verify 子进程树被停），并以退出码 7 诚实报告，而不是被静默杀进程或误报为验证/benchmark 失败。
- **未变**：MCP 工具面与线协议零变化；`review`/`refactor`/`optimize`/`benchmark` 的**非取消**方法签名与行为逐字保留（委托给永不取消 token）；既有调用点零破坏。
- **代价**：`codeforge-core` 新增 4 个公开方法、`run_external_review`/`review_with_policy` 两个私有方法各增一个 `Option<CancellationToken>` 形参；`codeforge-cli` 四条处理器各增一个形参。**无新依赖、无线协议变化、无数据迁移**。
- **残留（如实保留，不因本单元闭合）**：不带 `--external` 的 `review`/`refactor` 进程内分析仍不可在飞取消（决策 3 的作用域边界）；真实 Ctrl-C 端到端需 TTY（继承 ADR-0023 未验证）；`optimize` 取消与事务回滚交互无端到端样本；Windows `ctrl_c()` 控制台事件差异未在 runner 取证。

## 替代方案

1. **维持 ADR-0023 的推迟、不补变体**：否决。ADR-0023 把补变体判为「引擎层扩权（改 registry/采样循环）」，但复核证明 spawn 路径的接线是**边界工作**（token 递到已过取消闸的 spec），不是 registry/runner 内部手术；且用户点名「运行中取消」要推进。推迟的理由对 spawn 路径不成立。
2. **同时给进程内分析 registry 加 token 检查**：否决（决策 3）。无 spawn、CPU Bound、对典型仓库快，是更深的 `codeforge-engines` 改动换有界价值；外部 spawn 才是 Ctrl-C 真正有意义处。
3. **加「只在操作结束后才检查 token」的假取消**：否决。那不是「在飞取消」，只是事后告知（与 ADR-0023 决策 1 同一否决理由）。
4. **用全局 `static`/`OnceLock` token 而非显式传参**：否决。与 MCP per-request token 不同构、数据流在调用点不可见、全局可变状态污染单测（ADR-0023 决策 4）。
5. **把取消新建为独立错误类型/退出码**：否决。既有 `Cancelled` 措辞 + 退出码 7 已稳定且可分（背景 5），新类型会引入第二套措辞映射并可能漂移。

## 实施

- `crates/codeforge-core/src/lib.rs`：`review_with_policy` 与 `run_external_review` 增 `Option<CancellationToken>` 形参，`Some` 时对 ruff/clippy spec `.with_cancellation(token.clone())`；新增 `review_with_cancellation`/`review_including_non_production_with_cancellation`/`benchmark_with_cancellation`/`optimize_with_cancellation`，既有四方法委托给它们 + `CancellationToken::new()`；`optimize_with_cancellation` 把 token 接进 `review_with_policy`（external）、`verify_root_with_cancellation` 与 `compare_at` 的 before/after spec。
- `crates/codeforge-cli/src/main.rs`：`review`/`refactor`/`optimize`/`benchmark` 处理器增 `cancellation` 形参并调用对应 `*_with_cancellation`；`apply` 的内部 `review` 阶段改用 `review_with_cancellation`（复用其已有 token）；`main` 分派对这四条 `cancellation.clone()`。
- 测试：`codeforge-core` 一条——配置 `.codeforge.toml` 的 `[commands.benchmark]`（`rustc --version`）+ **预取消 token** 调 `benchmark_with_cancellation`，断言返 `CoreError::Benchmark(Verification(Cancelled))`（取消闸先于 spawn 与授权，故无需 grant、不真跑 rustc）；`codeforge-benchmark` 一条——带预取消 token 的 spec 经 `BenchmarkRunner::measure` 返 `Cancelled`（镜像 verification 的 `pre_cancelled_token_short_circuits_spawn`）。**不在单测里断言「在飞中途取消」**——那需可中断的慢程序与时序运气，取消的中途杀子进程行为已在 `codeforge-verification`（`cancellation_kills_child_and_marks_reason`）与 `codeforge-mcp`（`stdio_cancellation`）层证明，本单元的单测只钉「token 确实接到了 benchmark/external 的 spec」。

## 未验证

- **真实 Ctrl-C 端到端未做**：`ctrl_c()` 需交互式终端，单测只覆盖「预取消 token ⇒ 取消闸触发」；真实终端按 Ctrl-C 取消在飞 `cargo bench`/clippy 的端到端须在有 TTY 的环境观测（继承 ADR-0023 未验证第一条），本机不据单测冒充。
- **在飞中途取消的时序未观测**：单测用**预取消** token（取消闸在 spawn 前即触发），未构造「spawn 已起、运行中取消、子进程被杀」的慢程序样本；该行为已在 `codeforge-verification`/`codeforge-mcp` 层证明，本单元只证 token 接线。
- **`optimize` 取消与事务回滚交互无端到端样本**：`optimize_with_cancellation` 把 token 接进 verify 与 benchmark 的 spawn，但「取消发生在沙箱 apply 之后、verify 之中」时沙箱与事务账本的状态只有引擎侧单测、无 CLI 端到端。
- **不带 `--external` 的 `review`/`refactor` 不可在飞取消**（决策 3 的作用域边界）：进程内分析循环无取消检查，这是**刻意记为边界**而非缺口，不得被读成「review 总可取消」。
- **Windows `ctrl_c()` 控制台事件差异未在 runner 取证**（继承 ADR-0023）：Windows 的 Ctrl-C 处理与 Unix 不同（控制台控制事件），未在 runner 上取证据。
- **两条新单测已在 runner 复跑（2026-12-16，CI run `49760582865` @ `4b05b49`）——正面证据，但不闭合上面五条**：实施节所述 core 的 `benchmark_with_cancellation_stops_a_pre_cancelled_token_before_spawn` 与 benchmark 的 `a_pre_cancelled_token_stops_measure_before_spawning` 在 windows-latest（job `153294213210`，**286 passed / 0 failed / 3 ignored**，26 阶段，与本机 GNU 逐字相同）与 ubuntu-latest（job `153294213289`，**283 passed / 0 failed / 3 ignored**，26 阶段，3 条差额为既有 windows 专属测集合）**两侧逐条 `... ok`**（非由总数推断；MSRV job `153294212584` success 但只跑 `cargo check`；两侧不得互推）。**这仅证明 token 接线单测的平台可移植性**：真实 Ctrl-C 需 TTY、在飞中途取消时序、`optimize` 回滚交互、Windows 控制台事件差异，runner 的非交互 `cargo test` 均不提供（CI 无 Ctrl-C 通道），故上面五条未验证**逐条不变**。