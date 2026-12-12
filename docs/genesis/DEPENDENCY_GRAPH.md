# 依赖图（DEPENDENCY_GRAPH）

> 现状边集由 `cargo metadata --offline --no-deps` 与 `cargo tree --offline` 实证（2026-12-12，本机），非手工推导。
> 审计基线：远端 `main` @ `9c04c556fea242d70f41719d7bcf816c181525c9`（`crates/` 与基线一致）。

## 1. 现状：真实依赖边（已验证）

```text
                       ┌──────────────────────────┐
                       │   codeforge-protocol     │  ← 唯一底层契约，无内部依赖
                       └────────────▲─────────────┘
        ┌───────────┬───────────┬───┴────┬──────────┬───────────┬────────────┬──────────┐
        │           │           │        │          │           │            │          │
   baseline    diagnostics   engines    git     plugin    transform   verification  workspace
        │           │           │        │          │           │            │
        │           │           │        │          │           │            │
        │           │           │        │          │           │            │
        └───────────┴───────────┴────────┴──────────┴─────┬─────┴────────────┘
                                                          │
                              benchmark ──────────────────┘ (benchmark → protocol, verification)

   scheduler（无内部依赖，孤立）

   core → benchmark, diagnostics, engines, git, plugin, protocol, scheduler, transform, verification, workspace
   fleet → core, engines, git, protocol, transform, verification
   cli → baseline, core, fleet, protocol
   desktop → baseline, core, fleet, protocol, transform
```

| 事实 | 证据 |
|---|---|
| 无环（DAG），`protocol` 为唯一底层 | `cargo metadata` 边集；`cargo tree -p codeforge-core` 一致 |
| `core` 依赖 10 个内部 crate，是枢纽 | `crates/codeforge-core/Cargo.toml:9-18` |
| `fleet` 同时依赖 `core` 与其下层 crate，绕过 core 门面 | `crates/codeforge-fleet/Cargo.toml:9-14` |
| `cli` 绕过 core 直接依赖 `baseline` | `crates/codeforge-cli/Cargo.toml:9-12` |
| `desktop` 绕过 core 直接依赖 `transform` | `apps/desktop/src-tauri/Cargo.toml:17-21` |

## 2. 死边与重复边（已验证）

| 问题 | 证据 | 影响 |
|---|---|---|
| **死依赖**：`core → plugin` | `crates/codeforge-core/Cargo.toml:14` 声明；全仓 `.rs` 中 `codeforge_plugin` **零命中** | 插件系统未接入运行时，却随 core→fleet→cli/desktop 传递编译 |
| **死依赖**：`core → scheduler` | `crates/codeforge-core/Cargo.toml:16` 声明；全仓 `.rs` 中 `codeforge_scheduler` **零命中** | 取消/超时/有界调度能力完全未被使用（与“验证超时只杀直接子进程”“取消仅启动前检查”一致） |
| **重复实现**：`fleet` 与 `core` 各写一套 git 分支同步 | `crates/codeforge-fleet/src/runner.rs:1387` vs `crates/codeforge-core/src/lib.rs:1312` | 两处均绕过 `codeforge-git`；行为可能漂移 |
| **重复实现**：诊断→变换转换 | `fleet/src/runner.rs:1137` vs `core/src/lib.rs:369-378,471-491` | 同上 |
| **重复实现**：sandbox→preview→apply→verify 流程 | `fleet/src/runner.rs:1076` vs `core/src/lib.rs:493-505` | 策略闸门只在 fleet 生效，core 路径无同等门禁 |
| **旁路抽象**：`fleet` 直接使用 `TransactionManager`、`VerificationPipeline`、`CommandSpec` | `fleet/src/runner.rs:635,829,868,1081`、`doctor.rs:5`、`pr.rs:1`、`tools.rs:9` | core 的编排契约未被复用，跨仓库与单仓库行为可能不一致 |

## 3. 现状问题总结

1. **枢纽过载**：`core`（2896 行，单文件 1426 行）同时承担门面、外部进程编排、两套 JSON 解析器、9 语言验证计划启发式、基准命令探测、语法校验、git 分支同步。
2. **契约层无版本控制**：`protocol` 中 `Patch`、`TransactionRecord`、`EvidenceBundle`、`FleetRunSummary` 无版本字段；兼容完全依赖 `serde(default)` 与未知字段容忍。
3. **无接口层**：不存在 MCP / JSON-RPC / stdio 协议（全仓 grep `mcp|jsonrpc|json-rpc|lsp` 仅命中 `std::process::Stdio` 与一个 `.mjs` 脚本）。
4. **无策略层**：权限判定分散在 CLI 参数（`--apply`、`--allow-unsafe`、`--force`）与 fleet 策略配置中，无统一权限模型。
5. **无证据层**：证据类型在 `protocol`，写入在 `fleet/evidence.rs`，校验语义在 `verification`，无单一所有者。
6. **无观测层**：直接使用 `tracing`，无 span 契约、无指标、无与证据的关联 ID 规范（文档声称 task/run/repository 标识关联，但无强制）。

## 4. 目标依赖图（G0 提案）

分层强制单向：`L0 → L1 → L2 → L3 → L4 → L5`，同层允许横向依赖但不得反向。

```text
L5 Evidence      evidence ──────────────┐
                 (baseline, benchmark)  │
L4 Verification  verification, policy ──┤
L3 Execution     execution, transform ──┤
L2 Agent Iface   agent (Core API)       │  ← mcp / cli / jsonrpc 为平级适配器，仅依赖 agent
                 mcp | cli | jsonrpc    │
L1 Intelligence  project, parser, semantic, graph, workspace, git
L0 Foundation    foundation, protocol, observability
```

| 目标模块 | 允许依赖 | 禁止依赖 |
|---|---|---|
| `foundation` | 仅第三方 | 任何内部模块 |
| `protocol` | `foundation` | L1–L5 |
| `observability` | `foundation` | L1–L5 |
| `workspace` / `git` | `foundation`, `protocol`, `observability` | L2–L5 |
| `parser` / `semantic` / `graph` / `project` | L0 + `workspace` / `git` | L2–L5 |
| `agent`（Core API） | L0 + L1 | `mcp`、`cli`、L3–L5 的实现细节（仅通过 trait 端口） |
| `execution` / `transform` | L0 + L1 | `agent`、`mcp`、`cli` |
| `verification` / `policy` | L0 + L1 + `execution` | `agent`、`mcp`、`cli` |
| `evidence` | L0 + L1 + `verification` | `agent`、`mcp`、`cli` |
| `baseline` / `benchmark` | L0 + L1 + `verification`（证据生产者） | `agent`、`mcp`、`cli` |
| `mcp` / `cli` / `jsonrpc` | `agent` + L0 | 互相依赖；直接依赖 L3–L5 实现 |
| `fleet`（批量编排） | `agent` + L0（经 `agent` 调用 L1–L5，不得直连实现） | 直连 L3–L5 实现；自带闸门 |

### 4.1 与现状的关键差异

| 差异 | 理由 |
|---|---|
| `agent` 成为唯一对外门面，`mcp`/`cli`/`jsonrpc` 平级 | 防止 MCP 变成内部强制依赖；防止 CLI 独有行为 |
| 引入 `policy` | 权限等级（Read/Analyze/Prepare/Write/Execute/Publish）必须有单一判定点 |
| 引入 `evidence` | 证据写入、哈希、来源、重放需要单一所有者 |
| 引入 `observability` | span/指标/关联 ID 契约化，与证据交叉引用 |
| `semantic` 与 `graph` 从 `engines`/`core::context` 中独立 | Tree-sitter 不等于语义；必须能以 LSP/编译器实现替换 |
| 移除 `core → plugin`、`core → scheduler` 死边 | 现状未使用；能力要么接入要么删除（决策见 MIGRATION_PLAN） |

## 5. 必须验证的迁移不变量

1. 迁移后 `cargo tree` 仍为 DAG，且无跨层反向边（建议加 `cargo deny` 或自定义检查脚本）。
2. 适配器不得直接依赖 L3–L5 实现 crate（防止协议绕过策略层）。
3. 任何能力不得只在某一适配器可用（CLI/MCP/JSON-RPC 能力集合必须可对齐测试）。
4. `protocol` 线上格式变更必须带版本字段与兼容测试（见 ADR-0002）。

## 6. 未验证事项

- 目标分层尚未实现，**不存在**可编译验证的证据；本图是设计约束，不是现状描述。
- 现状边集未包含 dev-dependencies 与 build-dependencies 的完整影响（`cargo tree -e all` 未跑）。
- 未验证 `fleet`/`core` 重复逻辑的行为差异是否已造成实际不一致（仅确认代码重复）。
