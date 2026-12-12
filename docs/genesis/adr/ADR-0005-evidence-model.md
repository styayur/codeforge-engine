# ADR-0005：证据模型（类别不可折叠、完整性、可追溯）

- 状态：**提议（G0）**，未生效
- 日期：2026-12-12
- 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`
- 关联：[EVIDENCE_MODEL.md](../EVIDENCE_MODEL.md)、[VERIFICATION_MODEL.md](../VERIFICATION_MODEL.md)、[RISKS.md](../RISKS.md) R-06、R-07、D-06、D-09、D-14

## 背景

已验证的现状：

- `EvidenceBundle`（`crates/codeforge-protocol/src/lib.rs:1335-1355`）无 `schema_version`、无 `codeforge_version`、无哈希、无签名、无 `request_id`/`transaction_id`、无时间戳；全仓仅 `BaselineFile` 有 `schema_version`（`:1291`）。
- 全仓无哈希链/签名/防篡改实现（grep `prev_hash|hash_chain|signature|tamper|merkle` 无匹配）。
- 证据落盘为 temp + rename，**无 fsync**（`crates/codeforge-fleet/src/evidence.rs:256-274`）。
- **只有 fleet 产生证据**；CLI 单仓库路径与桌面端不写任何证据。
- `write_evidence` 存在被丢弃的参数 `_after`；`verify`/`optimize` 路径中 `baseline` 与 `after` 为同一对象（`crates/codeforge-fleet/src/runner.rs:1345-1357,475-489,526-540`）。
- `VerificationEvidence::from_result` 丢弃 `typecheck`/`fuzz`/`differential`（`crates/codeforge-protocol/src/lib.rs:906-921`）；`evidence_level()` 把多类证据压成单标签且 `Benchmarked` 排在 `Compiled` 之前（`:889-903`）。
- 报告把 `syntax` 渲染为 “Format”，只渲染 8 项中的 6 项（`crates/codeforge-fleet/src/evidence.rs:228-245`）；`latest()` 以字典序取最大，而目录名含随机 UUID，非时间序（`:143-155`）。
- 事务历史明文保存完整前后源码，`undo` 成功后物理删除历史，无审计留痕。

## 决策

1. **证据类别不可折叠**：Heuristic / StaticAnalysis / CompilerVerified / TestVerified / DifferentialVerified / EquivalenceVerified / BenchmarkEvidence（+ Unverified）。任何输出**不得**把多类别压缩为单一等级、分数或布尔“通过”；不得排序后取“最高”；`BenchmarkEvidence` 与正确性类别不可互相替代或排序；缺失类别必须显式列出。
2. 证据记录必填字段：`evidence_id`、`schema_version`、`codeforge_version`、`request_id`、`transaction_id`、`plan_hash`、`category`、`verifier_id`、`command`、`cwd`、`env_digest`、`exit_code`、`duration_ms`、`stdout_hash`/`stderr_hash`、`output_truncated`、`tool_version`、`isolation`、`status`、`created_at`、`content_hash`、`prev_hash`、`redaction`、`sensitivity`。
3. **完整性**：每条记录含 `content_hash`；记录组成哈希链（`prev_hash`）；每个证据束含 `manifest` 与束级哈希；写入必须原子（temp + fsync + rename，且对目录 fsync）；证据目录只追加；撤销以新记录表达，不物理删除；导出时重算哈希并输出 `integrity: verified | unverified | corrupted`。
4. **签名**为可选增强，不作为 G1 必需项；哈希链为必需项。
5. **来源**：记录输入快照（工作区根、相关文件内容哈希、git commit/branch）、工具链快照（名称/版本/路径来源）、策略与授权来源、实际隔离级别、缓存命中与缓存内容哈希；启发式/静态结果必须携带 provenance。
6. **关联 ID**：`request_id` 贯穿 L2→L5；证据可反查 `request_id`、`transaction_id`、`plan_hash`。
7. **脱敏**：证据、日志、报告落盘与导出前经过脱敏管道；规则 ID 与命中计数写入记录，原值不落盘；事务历史不得明文保存完整源码。
8. **单仓库路径也必须产生证据**（CLI/桌面端）。
9. 判定语义重写时，`accepted()` 单点闸门必须移除；`EvidenceLevel` 单标签必须替换为类别集合（决策 D-09）。
10. 协议枚举扩展（`cancelled`/`inconclusive`）属破坏性变更，需单独授权（决策 D-06）。

## 理由

- “不同证据合并为统一质量分数”会掩盖能力边界，使未验证项被误读为已验证。
- 无哈希与无关联 ID 的证据无法被第三方复核，也无法防篡改。
- 证据只由 fleet 产生，使单仓库（CLI/桌面端）操作完全不可审计。
- 先哈希链后签名可在不引入密钥管理的前提下获得可校验性。

## 后果

- 需新增 `evidence` 作为单一所有者；`verification`、`fleet`、`transform`、`cli`、桌面端需接入。
- 报告与证据格式变化需 `schema_version` 与读旧写新策略；既有 v1.1.1 报告消费者需兼容证据（A-09）。
- 证据体积增长需要保留期与分级策略（决策 D-14）。
- 事务历史改为“补丁 + 哈希 + 可选压缩内容”后，`undo` 语义与既有历史文件兼容性需验证。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 保留单一 `EvidenceLevel` 标签 | 直接违反“不得合并为统一质量分数” |
| 仅记录结论不记录过程 | 不可复核、不可重放 |
| 立即引入签名与密钥管理 | 成本高且非 G1 必需；哈希链已可校验 |
| 物理删除被撤销的证据 | 破坏审计留痕 |
| 证据仅由 fleet 产生 | 单仓库操作不可审计 |

## 未验证

- 未验证 `latest()` 字典序在真实多次运行下的错误选中率。
- 未评估历史证据目录的体积增长与保留策略需求。
- 未验证 `_after` 参数被忽略对既有报告消费者的实际影响。
- 未评估引入哈希链对现有 v1.1.1 报告格式的兼容影响。
