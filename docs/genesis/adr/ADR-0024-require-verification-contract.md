# ADR-0024：`change_apply.require_verification` 的契约处置（保留为约束门，非控制）

> 状态：已实施（本文件与 schema 描述同一提交）。**无线协议行为变化**：`require_verification` 的拒绝行为逐字不变，只在 `change_apply` 的 inputSchema 里补一条 `description`，把"约束而非控制"写明。无代码逻辑改动。
> 触发来源：[ADR-0021](ADR-0021-server-side-success-flow-acceptance.md) 决策 4 与替代方案 2 把 `require_verification` 的契约处置（实现 / 删除 / 记为空操作）**显式登记为余项**——"删除该参数或真正实现它都属于线协议契约变更，需要单独决策"。EXECUTION_STATE §7 第 ⑧ 项列为待决。本 ADR 就是那个单独决策。

## 背景

1. **参数被读出、被校验、从不被转发**：`change_apply`（`crates/codeforge-mcp/src/tools.rs:964-970`）读 `require_verification` 并拒绝任何非 `"syntax"` 槽位（`CF_VERIFY_UNAVAILABLE`，"only syntax verification is available for apply in this build"），但 `:990-998` 调用的是 `engine.apply_preview_with_cancellation`/`apply_preview`，**该参数从不进入引擎调用**。
2. **引擎侧的验证深度不可由调用方配置**：`apply_preview_inner`（`crates/codeforge-core/src/lib.rs:452`）**无条件**调用 `verify_prepared_syntax(preview)`，`TransactionManager::apply`（`crates/codeforge-transform/src/lib.rs:196-198`）在 `!force && !verification.accepted()` 时拒绝。即**每一次 apply 都跑语法验证、门不可绕过**，且 `apply_preview` 没有"多跑/少跑某个槽位"的入口。`force` 在 MCP 路径恒为 `false`。
3. **因此该参数没有控制面**：它既不能关掉验证，也不能要求更多验证——省略、`[]`、`["syntax"]` 三种写法落到同一个门禁，`["semantic"]` 之类被诚实拒绝（ADR-0021 背景 4 实测）。它能做的只是**拒绝一个本构建无法提供的验证请求**。
4. **schema 此前没有说明这一点**：`require_verification` 在 `registry.rs:260` 只是一个无 `description` 的 `{ "type": "array", "items": { "type": "string" } }`，与真正的控制参数无从区分；客户端会以为它能配置 apply 的验证深度，而实际不能。
5. **行为已被钉住、但钉的是脚本不是 schema**：`scripts/verify_server_side_success_flow.py` 的 `_empty_slot_list_cannot_disable_the_gate` 与 `_explicit_syntax_slot_is_also_enforced` 钉住"三种写法到达同一门禁、没有一种能把未验证写入变成写入"，`ACCEPTANCE_MATRIX` 验证门行记为 PASS。即**行为正确且已验证**，缺的是契约的**自我描述**。

## 决策

1. **保留 `require_verification` 作为约束门，不删除、不实现为控制**。它是本构建对"apply 只能做语法验证"这一事实的**诚实表达**：客户端请求一个无法提供的验证槽位时，得到的是显式拒绝（`CF_VERIFY_UNAVAILABLE`）而不是静默降级。
2. **在 inputSchema 补 `description`，把"约束而非控制"写明**：只接受 `["syntax"]`，其他槽位被拒为 `CF_VERIFY_UNAVAILABLE` 而非静默降级；apply 始终执行语法验证，不能要求更多或更少。
3. **不删除该参数的理由**：删除会让"请求无法提供的验证"从**显式拒绝**变成**静默忽略**——客户端请求 `["semantic"]` 会拿到一次只做了语法验证的 apply 却无从知晓，这正是"把缺失证据转为通过"的契约版本。保留拒绝门是**fail-closed**，与"不得把 unavailable 冒充成功"一致。
4. **不实现为控制的理由**：实现它需要引擎暴露"要求/跳过某验证槽位"的入口，而 `apply_preview` 只有无条件语法验证；为一个本构建不存在的验证深度去扩引擎 API，属于为假想需求设计，且会改变 wire 行为。当前没有"语义验证"驱动，实现它只能是谎称。
5. **这是描述性澄清，不是行为变更**：`require_verification` 的结构（array of string）、拒绝行为、必填性（非 required）均不变；只有 schema 的 `description` 文本新增。故**不构成 wire 协议破坏**，已发送该参数的客户端行为逐字不变。

## 后果

- **能力**：`change_apply` 的 advertised schema 现在如实告诉客户端 `require_verification` 是约束而非控制；请求不可用验证会得到显式 `CF_VERIFY_UNAVAILABLE` 而非静默降级。
- **未变**：拒绝行为、引擎调用、门禁语义、必填性、wire 结构全部逐字不变；`codeforge-mcp` 无代码逻辑改动。
- **代价**：一条 schema `description`；ADR-0021 的余项 ⑧ 闭合。
- **残留缺口（不因本单元闭合）**：`allow_review_required`（`registry.rs:259`）是**完全惰性**的 advertised 属性——全仓除 schema 外零读取，连拒绝门都没有。它与 `require_verification` 不同（后者至少拒绝不可用槽位），处置应同样单独决策（删除或实现），本 ADR 不顺手处置它，仅在此登记为下一余项。**〔2026-12-16 更新：已由 [ADR-0029](ADR-0029-allow-review-required-disposition.md) 决策为删除并实施（`registry.rs:259` 与 `AGENT_INTERFACE.md:200` 已移除该属性），本余项闭合。〕**

## 替代方案

1. **删除 `require_verification`**：否决。会把"请求不可用验证"从显式拒绝变成静默忽略（决策 3），且会让已发布 rc 的 schema 少一个字段；ADR-0021 替代方案 2 已据此否决删除。
2. **实现为真正的验证控制**：否决。需要引擎新增"多跑/少跑槽位"的入口，而 `apply_preview` 只有无条件语法验证（背景 2）；为不存在的"语义验证"驱动扩 API 是谎称能力，且改变 wire 行为。
3. **保持现状不加 description**：否决。schema 会继续误导客户端以为它能配置验证深度（背景 4）；"记为空操作"的诚实做法是**在契约里写明**，而不是留一个无说明的参数让人猜。

## 实施

- `crates/codeforge-mcp/src/registry.rs`：`change_apply` inputSchema 的 `require_verification` 属性补 `description`（约束而非控制、只接受 `["syntax"]`、其他槽位拒为 `CF_VERIFY_UNAVAILABLE`、apply 始终执行语法验证）。
- 无代码逻辑改动、无行为变化；`scripts/verify_server_side_success_flow.py` 的既有断言（三种写法到达同一门禁）继续成立。
- 文档：README ADR 索引新增本条；EXECUTION_STATE §7 第 ⑧ 项标记闭合；MIGRATION_NOTES §5 rc.5 必需条目登记"schema 描述澄清"（非破坏）。

## 未验证

- **schema `description` 变化是否影响任何 registry 结构断言未在本机复核**：`no_advertised_property_is_an_empty_schema` 与 `change_preview_advertises_both_source_variants` 等断言的是 schema 结构而非 `description` 文本，加 `description` 不改变结构；但**未在 runner 复跑证明**，不得据本机推断 runner 全绿。
- **`allow_review_required` 的处置未决**：它是完全惰性的 advertised 属性（零读取、无拒绝门），与 `require_verification` 的"约束门"不同；删除或实现都属 wire 契约变更，需单独 ADR，本单元不处置。**〔2026-12-16 更新：已由 [ADR-0029](ADR-0029-allow-review-required-disposition.md) 处置（决策为删除），不再未决。〕**
- **第二类真实外部 Agent 对 `require_verification` 的消费未观测**：schema 描述澄清对真实客户端的可读性提升属第二类验收，未取证据。