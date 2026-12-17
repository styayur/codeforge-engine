# ADR-0029：`change_apply.allow_review_required` 惰性属性的处置（删除，非保留、非实现）

> 状态：已实施（本文件与代码同一提交）。**wire 契约变更（删除一个 advertised 输入属性）**，但**非已发布契约破坏**：MCP 二进制从未进入 rc.1–rc.4 发行资产（[ADR-0008](ADR-0008-mcp-protocol-version-support.md) 决策 7），故无外部客户端消费过该 schema；且 `change_apply` 行为逐字不变（该属性从未被读取，删除前后客户端发送它都只是被静默忽略）。**无 MCP 工具数变化、无错误码变化、无线协议结构变化、无代码逻辑改动**。
> 触发来源：[ADR-0024](ADR-0024-require-verification-contract.md) 残留缺口与未验证第 2 条把 `allow_review_required`（`registry.rs:259`）登记为「完全惰性的 advertised 属性——全仓除 schema 外零读取，连拒绝门都没有……处置应同样单独决策（删除或实现）」；[ADR-0026](ADR-0026-policy-root-typing.md) 背景同样把它列为待处置余项；EXECUTION_STATE §7 第 ⑧ 项余项同记。本 ADR 就是那个单独决策。

## 背景

1. **属性完全惰性：无读取、无门、无效果**。`allow_review_required` 只在 `crates/codeforge-mcp/src/registry.rs:259` 作为 `change_apply` 的 inputSchema 属性 `{ "type": "boolean" }` 出现（无 `description`、无 `default`、非 required）。`change_apply` 处理器（`tools.rs:956-998`）读取 `root`（`:962`）、`require_verification`（`:964`）、`preview_id`（`:971`），**从不读取 `allow_review_required`**；全仓 `grep` 除该 schema 行与文档外零命中，验收脚本（`verify_mcp_agent_acceptance.py` / `verify_server_side_success_flow.py`）亦不发送它。即它既不能放行也不能拒绝任何变更——是一个 advertised 但零行为的旋钮。且 dispatch（`tools.rs:122-150`）按工具名直接派发、各 handler 只读取自身所需参数，schema 的 `additionalProperties: false`（`registry.rs:47`）**仅是对客户端的广告、服务端不做 JSON-schema 校验**（`codeforge-mcp` 无 jsonschema/schemars 依赖），故删除该属性后客户端即便仍发送它也只会被同样忽略、不会被拒绝——这是「删除非破坏」的决定性依据。
2. **与 `require_verification` 的关键差异：后者有真门，前者没有**。`require_verification`（`tools.rs:964-970`）至少拒绝任何非 `"syntax"` 槽位为 `CF_VERIFY_UNAVAILABLE`，是一个 fail-closed 拒绝门，故 [ADR-0024](ADR-0024-require-verification-contract.md) 保留它 + 补 `description`（删除会把「显式拒绝」变成「静默忽略」）。`allow_review_required` **没有任何门**：删除它不会把任何「显式拒绝」变成「静默忽略」，因为从来就没有拒绝——ADR-0024 保留 require_verification 的决定性理由在此**不成立**。
3. **`risk: "review_required"` 是客户端侧建议性免责，不是服务端审批门**。`change_preview`（`tools.rs:878-885`）对**所有** preview 无条件输出 `risk: "review_required"`、`requires_approval: true`，并附 `reasons: ["preview does not guarantee semantic correctness", "risk does not constitute a safety guarantee"]`；`AGENT_INTERFACE.md:194` 亦记「`risk` 来自规则自述，**不构成安全保证**」。即该标志是「预览不保证语义正确、请人工复核」的**诚实建议**，复核决定完全在客户端（人/Agent 看过 patch 后自行决定是否 apply）；服务端 apply 的门是 **Write 授权 + 验证门 + before-hash 门**（`tools.rs:963` / `:990-998`、`TransactionManager::apply`），**与 review 无关**。一个「允许 review_required」的覆盖旋钮暗示服务端存在审批门，而它不存在。
4. **实现为门会与免责语义自相矛盾、且使每次 apply 都需该标志**。若把 `allow_review_required` 实现为「preview 的 risk 为 review_required 时，apply 须 `allow_review_required=true` 才放行」，因 risk **恒为** review_required（背景 3），等于让**每一次 apply 都必须带该标志**——一个重大行为变更，且把一句「不构成安全保证」的建议性免责升格为强制审批门，正是 [ADR-0024](ADR-0024-require-verification-contract.md) 决策 4 否决的「为不存在的驱动扩 API、谎称能力」。
5. **从未发布，故删除非已发布契约破坏**。MCP stdio 服务由 `a3485b5` 引入（十二工具面），`allow_review_required` 自该提交起即存在且始终惰性（`git log -S` 确认无其他提交触碰过该字符串）；而 `v2.0.0-rc.1`–`rc.4` 的发行资产**不含 MCP 二进制**（[ADR-0008](ADR-0008-mcp-protocol-version-support.md) 决策 7），该 schema 从未对外发布、无任何客户端消费过。删除它不改变任何已发布产物的契约。

## 决策

1. **删除 `allow_review_required`**：从 `change_apply` 的 inputSchema（`registry.rs:259`）与 `AGENT_INTERFACE.md:200` 的输入文档中移除该属性。理由：它是 advertised 但零行为的旋钮（背景 1），删除不损失任何 fail-closed 门（背景 2），且它暗示的「服务端审批覆盖」与 risk 的免责语义相矛盾（背景 3）。保留它（即便补 `description`）等于对外 advertise 一个不存在的审批能力，属「接口存在」冒充「能力实现」。
2. **不实现为审批门**：否决（背景 4）。risk 恒为 review_required 会使每次 apply 都需该标志，且把建议性免责升格为强制门，是为假想需求设计 + 谎称能力。
3. **`change_preview` 的 `risk`/`requires_approval`/`reasons` 输出保持不变**：它们是诚实的客户端侧建议（背景 3），不在本决策范围内；删除的只是 apply 侧那个无门的覆盖旋钮。
4. **wire 影响如实记录为「非已发布契约破坏」**：删除一个 advertised 输入属性确属 wire schema 变更，但因 MCP 从未发布（背景 5）且 apply 行为逐字不变（属性从未被读取），不构成已发布契约破坏；在 [MIGRATION_NOTES](../MIGRATION_NOTES.md) §5 的 rc.5 客户端可见变化中登记「change_apply 输入不再 advertise `allow_review_required`」。
5. **不顺手改 `AGENT_INTERFACE.md:191` 的 `risk: "low"|"review_required"` 枚举**：实现恒输出 review_required（背景 3），该枚举与实现不符属**另一处文档准确性观察**，与「删除 apply 侧惰性旋钮」是不同处置，本 ADR 不扩 scope，仅在残留登记。

## 后果

- **能力**：`change_apply` 的 advertised schema 不再含一个零行为旋钮；客户端不会再被诱导发送一个被静默忽略的 `allow_review_required`。接口面与实际能力（Write + 验证 + before-hash 三门、无审批门）一致。
- **未变**：`change_apply` 的行为、错误码、必填性、工具数、wire 结构全部逐字不变；`change_preview` 的 risk/requires_approval/reasons 输出不变；既有调用点零破坏（无代码读取该属性）。
- **代价**：删除 1 行 schema 属性 + 1 处文档；`no_advertised_property_is_an_empty_schema` 等 registry 结构断言不受影响（该属性本就有 `type`、删除只是少遍历一个属性）；[ADR-0024](ADR-0024-require-verification-contract.md) 残留/未验证与 [ADR-0026](ADR-0026-policy-root-typing.md) 背景的待处置项、EXECUTION_STATE §7 ⑧ 余项闭合。
- **残留（如实保留，不因本单元闭合）**：`AGENT_INTERFACE.md:191` 的 `risk: "low"|"review_required"` 枚举与实现（恒 review_required）不符，属另一文档准确性项、本 ADR 不处置；`tools.rs:1663` 的 `requires_approval: !fix.safe`（rule-fix 路径的动态审批标志）是否也需对偶的 apply 侧旋钮，未单独评估。

## 替代方案

1. **保留 + 补 `description` 标记为惰性/保留**：否决。require_verification 保留是因为它有真门（背景 2），此前提在此不成立；给一个零行为旋钮写「保留供未来使用」的 description 等于 advertise 一个投机能力，正是 [ADR-0024](ADR-0024-require-verification-contract.md) 决策 4 与「不为假想需求设计」所否决的。
2. **实现为真正的审批门**：否决（背景 4）。risk 恒 review_required 使每次 apply 都需该标志，且升格建议性免责为强制门，谎称能力。
3. **保持现状不动**：否决。schema 会继续 advertise 一个被静默忽略的旋钮，使「接口存在」与「能力实现」不一致，违背不得用 advertised 属性冒充能力的纪律。

## 实施

- `crates/codeforge-mcp/src/registry.rs`：删除 `change_apply` inputSchema 的 `"allow_review_required": { "type": "boolean" },` 一行（`:259`）。
- `docs/genesis/AGENT_INTERFACE.md`：`:200` 的 change_apply 输入移除 `allow_review_required?: bool`。
- 无代码逻辑改动、无行为变化；无新测试（删除一个零行为属性不引入新行为，既有 change_apply 测试与服务端成功路径脚本继续覆盖 apply 三门）。
- 文档：README ADR 索引新增本条；EXECUTION_STATE §7 第 ⑧ 项余项标记闭合；MIGRATION_NOTES §5 登记「change_apply 输入不再 advertise allow_review_required」；ADR-0024 残留/未验证与 ADR-0026 背景的待处置项标记为已由本 ADR 闭合。

## 未验证

- **删除属性后 registry 结构断言 ~~未在 runner 复跑~~ → 已闭合（2026-12-16，runner 复跑证明）**：CI run `49760582865` @ `4b05b49`（即删除 `allow_review_required` 所在提交；`git show 4b05b49:crates/codeforge-mcp/src/registry.rs` 复核该属性计数为 **0**，证明确实测的是删除后状态而非删除前）三作业全 success——windows-latest job `153294213210` **286 passed / 0 failed / 3 ignored**（26 阶段，与本机 GNU 逐字相同）、ubuntu-latest job `153294213289` **283 passed / 0 failed / 3 ignored**（26 阶段，3 条差额为既有 windows 专属测集合）、MSRV job `153294212584` success（只跑 `cargo check`，不构成测试证据）。`registry::tests::no_advertised_property_is_an_empty_schema` 与 `registry::tests::change_preview_advertises_both_source_variants` **两侧日志逐字 `... ok`**（非由总数推断），证明删除一行属性未破坏其余 schema 结构。两侧不得互推。
- **真实外部 Agent 对 change_apply 输入面的消费未观测**：删除该属性对真实客户端可读性的提升属第二类验收，未取证据。
- **`risk` 枚举与实现不符（`AGENT_INTERFACE.md:191`）未处置**：恒 review_required vs 文档 `"low"|"review_required"` 是另一处准确性项，本 ADR 不闭合。