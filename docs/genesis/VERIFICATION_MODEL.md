# 验证模型（VERIFICATION_MODEL）

2.0 的工作项绑定、隔离副本与重试见 [迁移指南](INTEGRATION.md)。旧会话与进程内接口保留原调用约定。验证分类各自独立。取消回执使用 cancelled，兼容接口仍可用 failed 和原因 cancelled 表达。下文缺口描述对应 G0 时点。

> 状态：G0 设计提案。**所有“现状缺口”均为已验证的源码事实**，修复属 G1/G4 范围，本轮不改代码。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`。
> 相关：[SECURITY_MODEL.md](SECURITY_MODEL.md)、[EVIDENCE_MODEL.md](EVIDENCE_MODEL.md)、[AGENT_INTERFACE.md](AGENT_INTERFACE.md)。

## 1. 范围与原则

验证层（L4）回答一个问题：**在指定工作区快照上，某个断言是否被某种强度的证据支持**。

原则：

1. **不产生统一质量分数**。不同证据类别不可折叠为单一等级、分数或布尔“通过”。
2. **缺失即缺失**。未运行、不可用、跳过、超时、取消必须各自可区分，不得折叠为“通过”或“失败”。
3. **无失败 ≠ 有证据**。判定必须基于**正向证据**（某个类别确实 Passed），而不是“没有 Failed”。
4. **计划即契约**。验证计划必须先显式生成并返回给调用方，执行结果必须可回溯到计划项。
5. **验证器能力显式声明**。每个验证器声明其证据类别、确定性、隔离级别、资源成本；不得由调用方猜测。
6. **验证不写工作区**。验证只读工作区（或在显式声明的临时沙箱内运行），副作用由 L3 事务层负责。
7. **验证结果可重放**。同一快照 + 同一计划 + 同一工具版本应产生可比结果；不可重放的验证器必须标注。

## 2. 证据类别

| 类别 | 产生方式 | 可支持的断言 | **不可**支持的断言 |
|---|---|---|---|
| `Heuristic` | Tree-sitter 语法解析、模式/子串规则、命名启发式 | “文本可被解析”“匹配某条启发式规则” | 语义正确性、类型正确性、行为等价 |
| `StaticAnalysis` | 外部静态分析器（ruff、clippy、eslint…）的结构化输出 | “某静态规则在该文件上报告/未报告” | 规则集之外的缺陷、运行时行为 |
| `CompilerVerified` | 语言编译器/类型检查器成功完成（`cargo check`、`tsc --noEmit`、`go build`…） | “代码可通过编译/类型检查” | 测试通过、行为正确、性能 |
| `TestVerified` | 测试运行器报告通过（**必须真实执行测试**） | “已执行的测试集通过” | 未覆盖路径正确、测试本身正确 |
| `DifferentialVerified` | 变更前后同一输入的输出对比 | “在已测输入上行为未变” | 未测输入上行为未变 |
| `EquivalenceVerified` | 形式化/符号等价性检查或等价性证明 | “两实现语义等价（在模型范围内）” | 模型范围之外的等价性 |
| `BenchmarkEvidence` | 受控环境下的性能测量 | “在记录环境下该指标为 X” | 跨环境/跨负载的可推广性 |
| `Unverified` | 无任何上述正向证据 | “未验证” | 任何正确性断言 |

### 2.1 禁止合并规则

| 编号 | 规则 |
|---|---|
| VC-01 | 任何输出不得把多类别证据压缩为单一等级、分数或 `bool`（现状 `evidence_level()` 违反此条） |
| VC-02 | 类别集合必须以**集合**形式返回，且每项附带产生它的证据引用；不得排序后取“最高” |
| VC-03 | `BenchmarkEvidence` 与正确性类别（Compiler/Test/Differential/Equivalence）**不可互相替代或排序** |
| VC-04 | `Heuristic` 与 `StaticAnalysis` 结果必须标注为启发式/静态，不得表述为语义事实 |
| VC-05 | 缺失类别必须显式列出（例如 `missing: ["TestVerified"]`），不得省略 |

## 3. 验证器（Verifier）模型

每个验证器是一个**声明式注册项**，不是隐式启发式：

| 字段 | 说明 |
|---|---|
| `id` | 稳定标识（如 `rust.cargo-check`、`python.pytest`） |
| `category` | 上表中的证据类别（**单个**；复合验证器必须拆成多个验证器） |
| `applies_to` | 触发条件：语言、构建系统、文件模式、项目模型特征 |
| `command` | 参数数组模板（禁止 shell）；模板变量来源必须可审计 |
| `cwd_policy` | 必须在工作区内；默认工作区根 |
| `env_policy` | 允许列表；默认清空（现状继承父进程全部环境） |
| `timeout_default` / `timeout_max` | 必填；调用方可收紧不可放宽超过 `timeout_max` |
| `output_limit` | 必填；超限必须标注 `truncated` |
| `isolation` | `none` / `process_group` / `sandbox`（见 [SECURITY_MODEL.md](SECURITY_MODEL.md) §5） |
| `determinism` | `deterministic` / `environment_dependent` / `nondeterministic` |
| `permission` | 所需权限等级（通常 `Execute`；纯内置语法检查为 `Analyze`） |
| `cost_hint` | 相对成本（用于计划预算与并发决策） |
| `version_probe` | 如何获取工具版本（必须写入证据） |

### 3.1 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| 验证器不是注册项，而是 `core::verification_plan` 里的命令拼装分支 | `crates/codeforge-core/src/lib.rs:718-905` |
| 计划生成依赖 `find_executable`，会在**工作区内**发现可执行文件 | `crates/codeforge-engines/src/tools.rs:363-382` |
| 配置键冲突：`format` 覆盖 `plan.syntax`，`lint` 覆盖 `plan.typecheck`（同一循环内后写覆盖先写） | `crates/codeforge-core/src/lib.rs:719-745` |
| Go：`plan.build` 被填为 `go test ./...`（实际是测试），`build` 槽位并非编译证据 | `crates/codeforge-core/src/lib.rs:833-843` |
| C：`plan.tests` 被填为 `cmake --build <dir>`（实际是构建），`tests` 槽位并非测试证据 | `crates/codeforge-core/src/lib.rs:845-869` |
| PowerShell：`plan.syntax` 的脚本读取 `$args[0]`，但命令未传任何文件参数 | `crates/codeforge-core/src/lib.rs:871-889` |
| 启发式仅在 `full=true` 时启用；`verify(false)` 只执行配置命令 | `crates/codeforge-core/src/lib.rs:747-750` |
| 引擎“可用性”与“能否分析”脱节：`ExternalToolAdapter` 只实现 `metadata`/`status`，`analyze` 落 trait 默认 `Unsupported`，注册表对 `Unsupported` 静默忽略，但 `statuses()` 仍上报 `available: true` | `crates/codeforge-engines/src/lib.rs:96-125,230-260,308-334` |

## 4. 验证计划（VerificationPlan）

| 编号 | 规则 |
|---|---|
| VP-01 | 计划必须由 `verification_plan` 工具显式生成并返回，包含每一项的 `verifier_id`、`category`、`rationale`、`command`、`timeout`、`isolation`、`determinism` |
| VP-02 | 计划必须同时列出**被排除**的验证器及排除理由（不适用 / 工具缺失 / 预算不足 / 权限不足） |
| VP-03 | 计划必须带 `plan_hash`（计划内容规范化后的哈希），执行结果必须引用同一 `plan_hash` |
| VP-04 | 工具缺失必须产生 `unavailable` 项并保留在计划中，不得从计划中消失 |
| VP-05 | 计划不得隐式依赖工作区内容中的可执行文件或仓库内配置命令；显式使用仓库配置命令必须标注 `source: "repository_config"` 并要求授权 |
| VP-06 | 计划必须声明预算（总时长、并发度、输出总量），超预算项标记 `skipped: budget` |

### 4.1 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| 计划不返回给调用方，只在 `verify_root` 内部生成并立即执行 | `crates/codeforge-core/src/lib.rs:528-550` |
| 计划中的“语法”项在未配置时由内部 `verify_syntax_files` 兜底，调用方无法预知 | `crates/codeforge-core/src/lib.rs:543-546` |
| 仓库配置 `.codeforge.toml` 的任意命令直接进入计划并被执行 | `crates/codeforge-core/src/config.rs:34-54` → `crates/codeforge-verification/src/lib.rs:178` |
| 无预算、无并发控制、无计划哈希 | 全仓无对应实现 |

## 5. 验证执行

| 编号 | 规则 |
|---|---|
| VX-01 | 顺序策略显式：默认“全部执行”，可声明 `fail_fast`；不得隐式短路 |
| VX-02 | 依赖关系显式：例如 `tests` 依赖 `build` 成功；依赖未满足时该项为 `skipped: dependency`，不得执行 |
| VX-03 | 每项独立超时 + 整体 deadline；两者都必须生效 |
| VX-04 | 取消必须终止整个进程树（见 SECURITY_MODEL CE-07、CN-01） |
| VX-05 | 输出超限必须 `truncated: true`，且**不得**把截断输出当作完整证据 |
| VX-06 | 环境变量采用允许列表，默认清空 |
| VX-07 | 验证不得写入工作区；需要构建产物时必须使用显式临时目录并声明 |
| VX-08 | 隔离级别必须随结果返回；`none` 级别必须显式标注 |

### 5.1 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| 8 项检查无条件顺序全执行，无 fail-fast、无依赖关系 | `crates/codeforge-verification/src/lib.rs:110-131` |
| 超时只 `child.start_kill()` 杀直接子进程，代码注释自认孙进程会存活 | `crates/codeforge-verification/src/lib.rs:213-221` |
| 子进程继承父进程全部环境变量（无 `env_clear`），仅追加 `spec.env` | `crates/codeforge-verification/src/lib.rs:173-196` |
| 无取消通道；`codeforge-scheduler` 全仓零引用 | `crates/codeforge-scheduler/src/lib.rs:240-246` |
| 超时后丢弃已采集输出（返回空 stdout/stderr）但仍产出 `Failed` 检查项 | `crates/codeforge-verification/src/lib.rs:218-227` |
| 唯一的子进程残留测试被 `#[ignore]` 标记，CI 从不运行 | `crates/codeforge-verification/src/lib.rs:286-290` |

## 6. 结果模型

### 6.1 状态语义

| 状态 | 语义 | 是否构成正向证据 |
|---|---|---|
| `passed` | 验证器成功完成且判定通过 | **是**（仅限其类别） |
| `failed` | 验证器完成且判定失败 | 否（构成反证） |
| `unavailable` | 验证器无法启动（工具缺失、权限不足、spawn 失败） | 否 |
| `skipped` | 计划中排除或依赖未满足 | 否 |
| `not_run` | 在计划中但未执行（预算、取消、上游失败） | 否 |
| `cancelled` | 执行中被取消（**提案新增**） | 否 |
| `inconclusive` | 完成但无法判定（输出截断、工具自身报告不确定）（**提案新增**） | 否 |

> `cancelled` / `inconclusive` 为**提案**，属 `protocol::VerificationStatus` 的枚举扩展，会影响公共契约，需 G1 授权（见 [RISKS.md](RISKS.md)）。

### 6.2 检查项字段（目标）

| 字段 | 说明 |
|---|---|
| `verifier_id` / `category` | 来自计划项 |
| `status` | 上表 |
| `command` | 完整 argv 数组 |
| `cwd` | 实际工作目录（工作区内） |
| `env_digest` | 实际传入环境变量的键集合 + 值哈希（不落原值） |
| `exit_code` | **结构化**整数（现状仅自由文本） |
| `duration_ms` | 墙钟耗时 |
| `output_hash` | stdout/stderr 各自哈希 |
| `output_truncated` | 截断标志 |
| `tool_version` | 验证器版本 |
| `isolation` | 实际隔离级别 |
| `plan_hash` / `request_id` | 关联 |

### 6.3 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| `VerificationCheck` 只有 `status`/`message`/`duration_ms`/`command`，无结构化 `exit_code`、工具版本、cwd、env、输出哈希 | `crates/codeforge-protocol/src/lib.rs:806-814` |
| 退出码只以自由文本出现在 `message`，且详情截断 500 字符 | `crates/codeforge-verification/src/lib.rs:262-281` |
| `VerificationEvidence::from_result` 只映射 syntax/build/tests/benchmark/equivalence，**丢弃 typecheck、fuzz、differential** | `crates/codeforge-protocol/src/lib.rs:906-921` |
| `evidence_level()` 把多类别压成单标签，且 `Benchmarked` 排在 `Compiled` 之前 | `crates/codeforge-protocol/src/lib.rs:889-903` |
| 报告渲染把 `result.syntax` 标为 “Format”，且只渲染 8 项中的 6 项（缺 fuzz、differential） | `crates/codeforge-fleet/src/evidence.rs:228-245` |

## 7. 判定（Gate）语义

判定属于 `policy`（L4），不属于验证器。

| 编号 | 规则 |
|---|---|
| VG-01 | 判定输入是**证据类别集合**与**策略要求**，不是单一等级 |
| VG-02 | 策略按变更类型声明所需类别；缺少必需类别 → 拒绝（不是“警告通过”） |
| VG-03 | 任一已执行项为 `failed` → 拒绝 |
| VG-04 | `unavailable`/`skipped`/`not_run`/`cancelled`/`inconclusive` **一律不满足**任何必需类别 |
| VG-05 | 判定必须记录：策略版本、所需类别、实际类别、判定结论、理由 |
| VG-06 | 判定不得被调用方参数绕过；如需豁免必须是**显式授权 + 记录**，不是布尔开关 |

### 7.1 现状缺口（已验证）

| 缺口 | 证据 |
|---|---|
| `VerificationResult::accepted()` 只要求 `syntax == Passed` 且 build/tests/equivalence **不为 Failed**；`Skipped`/`NotRun`/`Unavailable` 全部视为通过 | `crates/codeforge-protocol/src/lib.rs:882-887` |
| `transform::apply` 的唯一闸门就是 `accepted()` | `crates/codeforge-transform/src/lib.rs:174-176` |
| CLI `fix --apply` 传入的“验证结果”只有 `verify_prepared_syntax`（Tree-sitter 解析检查），其余 7 项为 `NotRun`，却作为完整 `VerificationResult` 存入事务记录 | `crates/codeforge-core/src/lib.rs:386-400` |
| `--force` 可完全绕过闸门（`ApplyOptions { force: true }`） | `crates/codeforge-cli/src/main.rs:177-181,731-733,819` |
| fleet 另立一套更严闸门 `verification_passes`，与 `accepted()` 语义不一致；沙箱路径用 `force: true` 绕过 | `crates/codeforge-fleet/src/runner.rs:1089,1095-1114` |
| “语法通过”对无 grammar 的语言是**空断言**：`analyze_source` 对 Markdown/JSON/YAML/TOML/HTML/CSS 直接返回无诊断 | `crates/codeforge-engines/src/language.rs:21-49` + `crates/codeforge-core/src/lib.rs:1209-1288` |
| `verify_syntax_files` 跳过未知扩展名文件，但消息仍报告 `files.len()` 为“解析成功”数量 | `crates/codeforge-core/src/lib.rs:1245-1285` |
| 外部引擎失败被静默丢弃（ruff 仅接受退出码 0/1，其余与错误一律忽略；clippy 不校验退出码） | `crates/codeforge-core/src/lib.rs:679-686,705-710` |
| 分析缓存复用不区分来源：`include_external=false` 时仍会复用上一轮缓存中的外部引擎诊断（缓存为进程内、按引擎实例） | `crates/codeforge-core/src/lib.rs:229-243,560-610` |
| 覆盖率 `submitted_files` 直接等于选中文件数，而非实际提交给引擎的数量（缓存命中时不减少） | `crates/codeforge-core/src/lib.rs:275-286` |

## 8. 与其他层的接口

| 方向 | 契约 |
|---|---|
| L3 → L4 | 变更事务提供 `before_hash`/`after_hash` 与受影响文件集；验证在**应用前**于沙箱或**应用后**于工作区执行，语义必须区分 |
| L4 → L5 | 每个检查项产生一条证据记录（含类别、argv、退出码、输出哈希、工具版本、隔离级别） |
| L4 → L2 | `verification_plan` 返回计划；`verification_run` 返回结果 + 证据引用 + 缺失类别列表 |
| L4 ↔ `policy` | 判定由 policy 执行；验证层只提供事实 |

## 9. 可转化为测试的验证规则清单

| 编号 | 用例 |
|---|---|
| VR-01 | 类别集合不被折叠：同时通过 build 与 benchmark 时，返回集合含两项，且不产生单一等级字段 |
| VR-02 | `unavailable` 不满足必需类别：工具缺失 → 判定拒绝 |
| VR-03 | `skipped`/`not_run` 不满足必需类别 |
| VR-04 | 计划与结果一致性：结果项集合 == 计划项集合，且 `plan_hash` 一致 |
| VR-05 | 排除项必须带理由：计划中每个未执行项都有 `rationale` |
| VR-06 | 结构化退出码：非零退出码在结果中为整数字段，不依赖消息文本解析 |
| VR-07 | 输出截断：超限输出产生 `truncated: true` 且状态不得为 `passed` |
| VR-08 | 取消：取消后 200ms 内停止、无残留进程、状态为 `cancelled`、仍写证据 |
| VR-09 | 超时终止进程树：孙进程不残留（必须在 Windows 与 Linux 各自验证） |
| VR-10 | 环境变量：未在允许列表中的变量不传入子进程 |
| VR-11 | 验证不写工作区：执行前后工作区文件哈希集合不变（临时目录除外且已声明） |
| VR-12 | 槽位语义正确：`build` 槽位不得由测试命令填充，`tests` 槽位不得由构建命令填充（覆盖现状 Go/C 缺陷） |
| VR-13 | 无 grammar 语言不得报告“语法通过”：应报告 `unavailable` 或 `not_applicable` |
| VR-14 | 外部引擎失败可见：非预期退出码必须产生 `unavailable`/`failed` 项，不得静默消失 |
| VR-15 | 缓存来源可追溯：复用缓存诊断时必须标注来源与缓存命中，不得改变 `include_external` 语义 |
| VR-16 | 覆盖率如实：`submitted_files` 等于实际提交数 |

## 10. 未验证事项

- 未实测 PowerShell 语法检查在缺参数时的实际行为（基于代码静态阅读）。
- 未实测 Go/C 槽位错配在真实仓库中的判定后果（基于代码静态阅读）。
- 未验证缓存复用导致外部诊断泄漏的实际触发条件（需同一进程内先跑一次 `include_external=true` 再跑 `false`；未构造复现）。
- 未评估 `accepted()` 语义在现网使用中造成的实际误放行率（需要真实变更样本）。
- 未验证 `codeforge-benchmark` 在 CI 环境中的可重复性。
