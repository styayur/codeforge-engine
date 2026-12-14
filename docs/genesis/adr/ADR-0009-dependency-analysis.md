# ADR-0009：依赖分析的导入解析与边类型分层

- 状态：**已接受（G1 施工中）**，设计与语言范围先行，实施与夹具验证在同批完成
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `ea8dd55`
- 关联：[ADR-0002](ADR-0002-core-architecture.md) 核心架构、[ADR-0003](ADR-0003-agent-interface.md) Agent 接口、[AGENT_INTERFACE.md](../AGENT_INTERFACE.md) §4.4/§4.5/§4.6、[ROADMAP.md](../ROADMAP.md) G1 验收第 5 条、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) §2

> 编号说明：本 ADR 当初跳过 0008，是因为该编号预留给协议版本协商（§7 待办 F 项）且尚未撰写，以免与 ADR-0007 §8 的前向引用冲突。0008 现由 [ADR-0008](ADR-0008-mcp-protocol-version-support.md) 占用。

## 背景

G1 现状把「依赖分析」记为能力不存在，这是事实，但也停在了事实层面：

- `dependency_trace` 在 dispatch 处**硬编码**返回 `CF_ANALYSIS_UNAVAILABLE`（`crates/codeforge-mcp/src/tools.rs:118-121`），从未读取任何源文件。
- `project_map` 只按一级目录分组，`"edges"` 恒为 `[]`，并发出 `CF_NO_IMPORT_RESOLUTION` 告警（`tools.rs:268-277`）。
- `SourceGraph` 唯一的边是**符号名匹配**的调用关系：`Relation { caller, candidate_callee, ambiguous }`，由 `names: BTreeMap<&str, Vec<usize>>` 建出（`crates/codeforge-core/src/context.rs:129-151`）。它不是依赖边，同名即连边。
- `syntax_facts` 只提取 5 类函数节点（`crates/codeforge-engines/src/context.rs:45-52`），**完全不读取导入声明**。

同时存在三类被混用风险极高的关系，必须分层且不得互相冒充：

| 关系 | 语义 | 现状 |
|---|---|---|
| 项目级依赖 | 清单文件声明的包依赖（`Cargo.toml [dependencies]`、`package.json dependencies`、`pyproject.toml [project.dependencies]`、`go.mod require`） | 不存在 |
| 文件导入 | 源文件里的 `use` / `import` / `#include` / `require` 声明 | 不存在 |
| 符号引用 | 函数/方法调用指向同名符号 | 存在，但是**名称子串/精确匹配**，非语义解析 |

`ROADMAP.md:67` 的验收判据是「对支持语言返回真实依赖链；不支持语法显式 `unavailable`；启发式结果不得被表述为语义事实」，`AGENT_INTERFACE.md:152` 进一步禁止「用文件名/目录猜测冒充依赖事实」。因此本项的约束不是「做出依赖图」，而是**做出可证明为真、且失败时如实说明的依赖图**。

已核实的技术前提（不依赖记忆）：vendored tree-sitter 语法的 `node-types.json` 确实提供导入节点——

| 语言 | 语法版本 | 导入节点 kind | 关键字段 |
|---|---|---|---|
| Rust | 0.24.2 | `use_declaration` | `argument` |
| Python | 0.25.0 | `import_statement` / `import_from_statement` / `relative_import` / `import_prefix` | `name` / `module_name`,`name` |
| JavaScript | 0.25.0 | `import_statement` / `export_statement` | `source` |
| TypeScript | 0.23.2 | `import_statement` / `export_statement` / `import_require_clause` | `source` |
| Go | 0.25.0 | `import_declaration` → `import_spec` | `path` |
| Java | 0.23.5 | `import_declaration` | 无命名字段（子节点 `scoped_identifier`） |
| C | 0.24.2 | `preproc_include` | `path`（`string_literal` 或 `system_lib_string`） |
| Dart | 0.3.0 | `import_or_export` → `import` | 无命名字段（`import_specification.uri`） |

## 决策

1. **依赖图只有两种边，各有 `kind` 与 `provenance`；符号名匹配不是依赖边类型。**
   - `kind: "import"`，`provenance: "syntax"`：源文件导入声明解析到**工作区内真实存在的文件**（Go 为包目录）。
   - `kind: "manifest_dependency"`，`provenance: "manifest"`：清单声明的包依赖，`to` 是包名而非文件路径，**永不**指向工作区文件。
   - 名称匹配的调用边**不进入依赖图**。本决策原文曾把它列为第三种 `kind: "symbol_reference"`，实施时否决：`DependencyEdge` 结构没有承载 `ambiguous` 的字段，而「必须带 `ambiguous` 标记」正是这一层允许成为边的前提条件；把无法标注多义的边混进依赖图，等于让 Agent 把同名巧合读成依赖事实。该层保留在 `SourceGraph::relations`（`crates/codeforge-core/src/context.rs`），由 `impact_analyze` 消费，其 `heuristic` 标注与 `ambiguous` 标记不变。`DependencyEdgeKind::parse` 因此拒绝 `"semantic"` 与 `"symbol_reference"`，`edge_kinds` 入参同样拒绝。
2. **支持语言集合是显式枚举，不是「能解析就解析」。** 首批纳入 Rust、Python、JavaScript、TypeScript、Go、Java、C——每种都必须有夹具测试证明其导入节点被正确提取。Dart、PowerShell 及所有非代码语言（Markdown/Json/Yaml/Toml/Html/Css）记为 `unsupported`，**显式返回或显式记入 `coverage.unsupported_files`，绝不静默产出空结果**。
3. **解析规则是「有界候选集 + 唯一命中才成边」。** 每种语言给出确定性的候选路径集合；候选中**恰好一个**存在于工作区文件集才产出边，**多于一个**记 `ambiguous`（不静默择一，与 `symbol_lookup` 既有行为一致），**零个**记入 `unresolved` 并带 `reason`。
4. **裸说明符一律不猜路径。** `serde`、`lodash`、`os.path` 这类无法在工作区内定位的说明符归入 `unresolved`，`reason` ∈ `{ "external_package", "alias_unsupported", "not_in_workspace", "source_root_unknown", "ambiguous" }`。禁止把包名按目录名近似匹配到文件。
5. **相对说明符只在工作区内解析。** `./x`、`../y`、`crate::`、`self::`、`super::`、Python 的 `.`/`..` 前缀按语言固定规则展开；展开结果超出 `root` 即丢弃并记 `not_in_workspace`，不越界读取。
6. **清单依赖独立采集。** 只读 `Cargo.toml`、`package.json`、`pyproject.toml`、`go.mod`，产出 `manifest_dependency` 边（`from` = 清单文件，`to` = 包名 + 可选版本约束原文）。解析失败（语法错误）记入 `unresolved` 而非中止。
7. **覆盖率与限制随结果强制返回。** `coverage: { files_scanned, declarations_found, resolved, ambiguous, unresolved, unsupported_files, by_language }`；`limits` 逐条列出未覆盖机制（tsconfig `paths`/`imports` 别名、条件导出、`__init__.py` 再导出链、宏生成代码、`include!`/`mod.rs` 多层间接、workspace 多 crate、构建期生成代码）。`capability.level` 只能是 `syntax` 或 `heuristic`，**永不** `semantic`。
8. **`project_map` 改为输出真实 `import` 边**（按一级目录聚合到模块粒度），`CF_NO_IMPORT_RESOLUTION` 告警只在「支持语言中确实没有任何导入声明」时发出；存在不支持语言时改发 `CF_ANALYSIS_UNSUPPORTED_LANGUAGE` 并计入 `coverage`。
9. **权限维持 `Analyze`，全程只读。** 不写盘、不 spawn 外部工具、不执行项目代码；`dependency_trace` 与 `project_map` 都不引入新的授权面。
10. **`dependency_trace` 的接口变更是附加式的。** 新增可选 `edge_kinds`（默认 `["import","manifest_dependency"]`）与输出中的 `coverage`/`limits`；既有 `{ edges, unresolved, truncated }` 字段与 `from`/`direction`/`depth`/`max_nodes` 输入语义不变。工具 `description` 必须同步改写——现文案「Compiler-level import resolution is not implemented」在实施后即为失实。
11. **验收脚本的能力边界触发点随之迁移。** `scripts/verify_mcp_agent_acceptance.py` 条件 5 不再依赖 `dependency_trace` 恒 `unavailable`；改为断言「不支持语言/裸外部说明符仍被如实标为边界」，并把 Rust 样例的真实 `mod lib` 边纳入只读链的成功判据。ROADMAP 第 5 条「至少一次触发能力边界」继续可满足。

## 理由

- 「唯一命中才成边」是把**猜测**与**事实**分开的最低成本判据：它不需要语义解析，却保证产出的每条边都能被复核到具体文件。宁可多报 `unresolved`，不可少报原因。
- 显式语言枚举而非「尽力而为」，是因为静默降级会让 Agent 把「没解析出来」读成「没有依赖」——这正是 `AGENT_INTERFACE.md:152` 要禁止的误判方向。
- 两类依赖边分层而非合并成一张图，是因为它们的**可信度不同**（清单是项目自己声明的事实、导入是语法可验证的），合并后无法向 Agent 传达差别；而符号名匹配连「可复核到具体文件」都做不到，因此它不是第三种边，而是另一件工具的另一类输出。
- 不引入 LSP/编译器前端：与 D-02（离线构建、MSRV 风险）和 D-12（LSP 属 G2）冲突，且 tree-sitter 已 vendored，导入提取不需要新的依赖。
- 覆盖率作为强制输出而非可选告警，是为了让「部分正确」可被量化；`partial` 布尔量不足以区分「扫了 3 个文件」与「扫了 3000 个文件但只解析出 1 条边」。

## 后果

- **`dependency_trace` 不再是恒 `unavailable` 的工具**，依赖它的验收断言必须同步改写；这是一次有意的能力变更，不是回归。
- **`project_map` 的 `edges` 不再恒空**，既有测试 `project_map_groups_modules_without_import_edges`（`c8f057f` 引入，只证明「空边 + 告警」）已删除，替换为 `project_map_groups_modules_and_emits_resolved_import_edges`（断言真实目录聚合边 + 无 `CF_NO_IMPORT_RESOLUTION`）与 `project_map_warns_only_when_nothing_was_declared`（断言告警是条件性的）；不得保留一个只证明旧缺陷的测试。
- Java/C 的解析受源码根与包含目录布局限制：单根布局可解析，多模块/自定义 `include` 路径会落到 `source_root_unknown`。这是**如实标注的限制**，不是缺陷；扩展需要构建系统集成，属 G2+。
- Dart/PowerShell 虽有 vendored 语法，但本批不做：Dart 的 `import_or_export` 无命名字段、PowerShell 无标准导入语法，强行实现会产出不确定性边。
- 名称匹配的调用边仍由 `impact_analyze` 消费（`SourceGraph::relations`），其 `heuristic` 标注与 `ambiguous` 标记不变；本 ADR 不提升其可信度，也不把它计入 `coverage`。
- 大仓库的 AST 遍历成本上升：沿用 `SourceGraph::build` 既有的 `max_files`/符号上限/字节预算与 `partial` 标记，超限即 `truncated: true`，不静默截断。

## 替代方案

| 方案 | 拒绝理由 |
|---|---|
| 保持 `unavailable`，只在文档里说明 | 用户要求「完成承诺的工具与语言能力」；接口存在但能力恒空不是交付 |
| 用文件名/目录名近似匹配包名与模块 | `AGENT_INTERFACE.md:152` 明令禁止；会把启发式包装成依赖事实 |
| 引入 LSP（rust-analyzer/tsserver）做真解析 | 属 G2（D-12），且需要外部进程与授权面，超出本项边界 |
| 一次性支持全部 15 种语言 | Dart/PowerShell 导入语义不确定；非代码语言无导入概念，强行覆盖只会制造假边 |
| 把两类依赖边与符号调用边合并为单一 `edges` 数组 + `confidence` 字段 | 可信度差异无法由单一数值传达，且容易让 Agent 把启发式边当事实 |
| 给 `DependencyEdge` 增加 `ambiguous` 字段以容纳符号调用边 | 为一个不属于依赖图的关系层扩张核心数据结构；`SourceGraph::relations` 已带该标记，重复建模只会产生两处可能不一致的事实 |
| 解析失败即整体返回 `unavailable` | 一个语言不支持就让整仓依赖分析不可用，等于放弃能力；应按文件/语言粒度降级并如实计数 |

## 验证

实施后必须逐项给出观测（不接受「应该可以」）：

| 判据 | 断言位置 | 观测要求 |
|---|---|---|
| 每种支持语言的导入声明被正确提取 | `codeforge-engines` 夹具测试 | 每语言至少一个真实片段，断言说明符原文与声明数量 |
| Rust `mod`/`use` 解析到工作区文件 | `codeforge-core` 依赖图测试 | `src/main.rs` 的 `mod lib;` → `src/lib.rs`，`provenance: "syntax"` |
| 唯一命中才成边 | 同上 | 两个同名候选 → `ambiguous`，不产边 |
| 裸说明符不猜路径 | 同上 | `use serde::Serialize;` → `unresolved{reason: "external_package"}`，无边 |
| 越界说明符被丢弃 | 同上 | `../outside` → `unresolved{reason: "not_in_workspace"}`，不读取 root 之外 |
| 不支持语言显式降级 | 同上 | `.md`/`.json` → `coverage.unsupported_files` 计数，不产边、不静默 |
| 清单依赖独立成边 | 同上 | `Cargo.toml` → `manifest_dependency`，`to` 为包名非路径 |
| 覆盖率与限制随结果返回 | `codeforge-mcp` 工具测试 | `coverage` 各计数与 `limits` 非空 |
| `project_map` 输出真实边 | 同上 | 目录聚合后边非空，且无 `CF_NO_IMPORT_RESOLUTION` |
| 全程只读 | `scripts/verify_mcp_agent_acceptance.py` | 工作区文件哈希前后一致（条件 7 不变） |
| 能力边界仍可触发 | 同上 | 条件 5 改为不支持语言/裸说明符的显式边界 |
| 符号名不是依赖选择子 | `codeforge-mcp` 工具测试 | `from: { name }` → `CF_ANALYSIS_INVALID_QUERY`；`from: { path: "../../x" }` → `CF_PATH_ESCAPE`；`edge_kinds: ["semantic"]` → `CF_INVALID_INPUT` |

### 实施观测（2026-12-14，Windows GNU 目标，离线构建）

| 判据 | 观测 | 结果 |
|---|---|---|
| 每种支持语言的导入声明被正确提取 | `codeforge-engines` `context.rs` 夹具：Rust/Python/JavaScript/TypeScript/Go/Java/C 各一片段，另断言 Dart/PowerShell `imports_supported == false` | 通过（`cargo test -p codeforge-engines`，lib 20 + 集成 3） |
| Rust `mod`/`use` 解析到工作区文件 | `dependencies.rs` `rust_mod_and_crate_use_resolve_to_real_workspace_files`、`nested_rust_modules_super_and_crate_paths_resolve_per_module_rules` | 通过 |
| 唯一命中才成边 | `two_matching_candidates_are_reported_ambiguous_instead_of_picked`（`reason: "ambiguous"`，`candidates` 长度 2）；MCP 侧 `dependency_trace_reports_two_matching_candidates_as_ambiguous` | 通过 |
| 裸说明符不猜路径 | `bare_python_specifiers_are_never_matched_to_a_same_named_directory`；MCP 侧断言 `serde::Serialize` → `external_package` | 通过 |
| 越界说明符被丢弃 | `a_specifier_climbing_above_the_root_is_discarded_not_shortened`（`join_lexical` 返回 `None`，不缩短为根内路径） | 通过 |
| 不支持语言显式降级 | `unsupported_languages_are_counted_rather_than_read_as_no_dependencies` | 通过 |
| 清单依赖独立成边 | `manifest_dependencies_are_package_names_never_workspace_files` | 通过 |
| 覆盖率与限制随结果返回 | `build_is_deterministic_read_only_and_reports_its_limits`、`an_exhausted_file_budget_is_reported_as_partial`；MCP 侧断言 `limits` 非空且 `capability.level == "syntax"` | 通过 |
| `project_map` 输出真实边 | `project_map_groups_modules_and_emits_resolved_import_edges`（Go 夹具：`cmd` → `internal`）+ `project_map_warns_only_when_nothing_was_declared` | 通过 |
| 边类型往返且不谎称语义 | `edge_kinds_round_trip_and_never_claim_semantic_provenance` | 通过 |
| 全程只读 / 能力边界 | `scripts/verify_mcp_agent_acceptance.py` 条件 5 迁移 | 通过（exit 0）：只读链新增 `readonly_dependency_trace`；`dependency_trace_resolves_real_edge`（`src/main.rs` → `src/lib.rs`，`kind: import`，`provenance: syntax`，`line: 1`）；`dependency_trace_never_claims_semantic`（`capability.level == "syntax"`）；`dependency_trace_reports_limits`（10 条）；`unsupported_language_counted`（`coverage.unsupported_files == 1`，即 README.md）；三条边界拒绝 `boundary_symbol_selector_refused`（`CF_ANALYSIS_INVALID_QUERY`/`invalid_input`）、`boundary_escaping_selector_refused`（`CF_PATH_ESCAPE`/`denied`）、`boundary_semantic_edge_kind_refused`（`CF_INVALID_INPUT`/`invalid_input`）；`workspace_unchanged == true`。外部 Agent 条件 1–2 仍如实标 BLOCKED |
| 工作区整体 | `cargo test --workspace --exclude codeforge-desktop`、`cargo clippy -p codeforge-core -p codeforge-engines -p codeforge-mcp --all-targets -- -D warnings`、`cargo fmt --all -- --check` | 全绿（exit 0） |

## 未验证

- 多 crate workspace（`[workspace] members`）的 Rust 跨 crate 导入：候选集需要 crate 根映射，本批不做，记入 `limits`。
- tsconfig `paths` / package.json `imports` 别名、条件导出、打包器扩展名解析（`.ts` → `.js` 产物）：不实现，记入 `limits`。
- Python `__init__.py` 再导出链与 `sys.path` 注入：不实现，记入 `limits`。
- 宏/属性生成代码、构建期生成代码（`protoc`、`build.rs`）产生的导入：不可见，记入 `limits`。
- 真实外部 Agent 对 `edge_kinds`/`coverage` 的消费方式：属第二类验收，本轮无法证明。
- Linux/macOS runner 上的夹具测试：本机仅 Windows GNU 目标，跨平台一致性待 CI 复验。