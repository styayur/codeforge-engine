# ADR-0012：供应链门禁（cargo deny）的接入与判据

- 状态：**已接受（G1 施工中）**。配置与仓库侧整改已本地实测通过，并已随 `7630dbd` 在 ubuntu-latest 的 `Security` 运行（run `49313824001`，job `151738268170`）中绿色执行一次——该 run 是 `pull_request` 事件，审的是 **merge ref** 而非分支头。该缺口按决策 8 闭合：`security.yml` 加 `workflow_dispatch`（`ec3042a`），对分支头手动触发的 run `49318847230`（`ec3042a`）**四 job 全绿**，首次拿到分支头自身的 deny 与 audit 证据
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `69147ea`（合入 `origin/main` 之后）
- 关联：[RISKS.md](../RISKS.md) R-12 / R-21 / R-22、决策 D-16、[ACCEPTANCE_MATRIX.md](../ACCEPTANCE_MATRIX.md) §4、[security/glib-backport.md](../../../security/glib-backport.md)

## 背景

§10 步骤 7/8 与本轮待办要求「`deny.toml` 真正接入 CI，不得靠扩大忽略项或降低检查强度获得绿色结果」。逐条核对后确认现状（全部为本轮实测，非推断）：

| 事实 | 证据 |
|---|---|
| `deny.toml` 从未被任何工作流引用 | 改动前 `grep -rln deny .github/workflows/` 为空 |
| 现行 cargo-deny 读不懂旧配置，**即使接入也是零检查** | `cargo-deny 0.22.3` 对旧文件报 `error[unexpected-value]: expected '["all", "workspace", "transitive", "none"]'` @ `deny.toml:5:17` + `[ERROR] failed to deserialize config`，exit 2 |
| 0.22 系列删掉了 `[advisories]` 的 lint 级键 | 官方 cfg 文档：`vulnerability`/`unsound`/`notice`/`severity-threshold` 为「removed … all vulnerability advisories now emit errors」；`unmaintained`/`unsound` 现为**作用域**键（`all`/`workspace`/`transitive`/`none`，默认 `workspace`）；`yanked` 仍是 lint 级（默认 `warn`） |
| 首次接入实测有 18 条 error | exit code 位集 `7` = advisories(0x1)+bans(0x2)+licenses(0x4)；4 `yanked` + 12 `wildcard` + 1 `rejected`（许可）+ 1 `unmaintained` |
| 4 条 `yanked` 是上游已撤回的版本 | `serde`/`serde_core`/`serde_derive` `1.0.229`、`pin-project-lite` `0.2.18`；crates.io API 显示 `serde 1.0.230`（2026-12-08）、`pin-project-lite 0.2.19`（2026-12-02）均未 yank |
| 12 条 `wildcard` 全部指向**工作区内 path 依赖** | `crates/*/Cargo.toml`、`apps/desktop/src-tauri/Cargo.toml` 对 `[workspace.dependencies]`（根 `Cargo.toml:14-24`，只有 `path` 无 `version`）的引用 |
| `unmaintained` 命中 chrono 且**无法用升级清除** | `RUSTSEC-2026-0543`：`informational = "unmaintained"`、`[versions] patched = []`、正文「all versions are affected」；推荐替代品 jiff / time |
| 许可拒绝来自一条 SPDX 表达式 | `target-lexicon 0.12.16` 的 `license = "Apache-2.0 WITH LLVM-exception"`，路径 `cfg-expr ← system-deps ← (build) atk-sys/cairo-sys-rs …`（桌面 GTK 链） |
| 成员 crate 事实上不发布 | `crates.io` 对 `codeforge-core`/`codeforge-cli`/`codeforge-engine` 返回 **404**；`grep -rn "cargo publish" .github scripts docs` 为空 |
| 接入后门禁仍**审不到 G1 的分支头** | 改触发前 `security.yml` 的 `on:` 只有 `push: branches: [main]`、`pull_request`、`schedule`，无 `workflow_dispatch` ⇒ 特性分支既不被 push 命中，PR run 又审 merge ref。R-21 已给出这一缺口的实证：分支本机 `cargo audit` **exit 1（3 条 serde_json 漏洞）**的同一天，`cargo-audit` job **success** |

`cargo audit` 在合入主干后已 exit 0（serde_json `1.0.157`，见 R-21），但它对 yanked 只给 warning、不看许可/来源/重复/通配版本，故不能替代 deny。

## 决策

1. **接入点选 `security.yml` 新 job，工具版本钉死。** `cargo install cargo-deny --version 0.22.3 --locked` + `cargo deny check`。版本必须钉：本文件按 0.22 schema 书写，旧版对这些键的含义不同。不引入第三方 composite action——仓库刚在 `69147ea` 把四个工作流的 action 全部 SHA 固定，新增未固定 action 是倒退。

2. **配置按 0.22 schema 重写，语义只增不减。** 映射关系（同时写进 `deny.toml` 头部注释，避免下次再被读成笔误）：
   - `vulnerability = "deny"` → 删键。0.22 无条件把漏洞告警记为 error，且**无法**从配置放松，比原设置更强。
   - `unmaintained = "warn"` → `unmaintained = "workspace"`。0.22 没有「报告但不失败」这一档；取「直接依赖命中即红」严于原 `warn`，transitive 侧仍由 `cargo-audit` job 继续 warn。
   - `yanked = "deny"` → 原样保留（0.22 默认是 `warn`，此处刻意更严）。
   - `db-path = "~/.cargo/advisory-db"` → 删键。该路径是 cargo-audit 的克隆布局，cargo-deny 不共用，留着等于指向空库。

3. **yanked 用 lockfile 升级修掉，不动 `yanked = "deny"`。** `cargo update -p serde --precise 1.0.230`（连带 `serde_core`/`serde_derive`）与 `cargo update -p pin-project-lite --precise 0.2.19`，均为 semver 兼容位版本。

4. **wildcard 用「声明不发布 + `allow-wildcard-paths`」修掉，不动 `wildcards = "deny"`。** 根 `[workspace.package]` 加 `publish = false`，14 个成员以 `publish.workspace = true` 消费；`[bans] allow-wildcard-paths = true`。理由与反证：
   - 该 flag 的语义是「**私有** crate 的 path/git 依赖不再告警」，公开 crate 的 path 依赖仍报错（官方 bans cfg 文档原句 + 本轮两组实验，见验证表）。所以它豁免的是「本地源码没有 registry 版本要求」这一事实，而不是通配版本检查本身。
   - 不给 path 依赖写死版本号：实测 cargo **不接受** `[workspace.dependencies]` 里 `version.workspace = true`（`error: invalid type: map, expected a string` @ 根 `Cargo.toml:15`），只能逐条写死 `2.0.0-rc.4`，于是每次切版多出 14 处构建必改点——把一个门禁问题换成一个腐化点。
   - 不用 `bans.allow`：该列表是 deny-by-default 语义（「列了任何条目后，不在列表里的 crate 一律被拒」），加 14 个成员等于把所有外部依赖放行。

5. **chrono 只登记一条到期自封的 ignore。** `{ id = "RUSTSEC-2026-0543", reason = …, expiry = "2027-06-30" }`。因为上游 `patched = []`，任何版本都清除不了；到期后门禁重新变红，逼迫要么完成迁移要么由 owner 明确续期。同时新增 R-22 与决策 D-16 承载真正的迁移选择（jiff / time / 续期）。不采用 `unmaintained = "none"`、不采用 `-A unmaintained`、不删 `cargo-audit` job——三者都会把「直接依赖腐烂」变成不可见。

6. **许可 allow 列表增加 `Apache-2.0 WITH LLVM-exception`。** 它是 SPDX 表达式而非第三种许可：义务仍是 Apache-2.0，异常只是允许把该代码与非 Apache 代码一起编译。命中链是桌面构建的 `system-deps` 侧，不是引擎核心。

7. **本轮只恢复既有意图，不顺手加新政策。** `[bans.build]`（构建脚本/内嵌可执行文件扫描）、`std-replacements`、`multiple-versions = "deny"` 均未启用；`[bans.workspace-dependencies]` 与 `[advisories] unsound` 保持默认（默认即 `deny`/`workspace`，实测无违规）。这些是可选的下一步收紧，与「把已有门禁接上」是两件事，混在一起会让门禁接入本身失去可评审性。

8. **门禁必须能审「分支头本身」，取 `workflow_dispatch` 而非改推送触发。** 接上之后立刻暴露一个新缺口：`security.yml` 的 push 触发只匹配 `main`，`pull_request` 审的是 **merge ref**（`9c04c55` 的 serde_json 修补会盖掉分支的回归），schedule 是异步的——于是「CI 绿」在 G1 期间**逻辑上不可能**证明分支自身干净（R-21 的实证）。处置是加 `workflow_dispatch:`（`ec3042a`），理由与边界：
   - 它把「审哪棵树」变成操作者的显式动作，产出的 run 直接绑在分支头 SHA 上，可复核、可引用；不需要为了拿到证据去伪造一个 PR 事件或推空提交。
   - **不改成 `push: branches: ['**']`**：那会让每个特性分支的每次推送都占用四个 job（含 `cargo install cargo-deny` 的编译，实测 1m43s），而 G1 只有一个受审分支；且它会改变主干之外所有分支的默认行为，属独立的 CI 容量决策。
   - **不删 `pull_request`**：merge ref 检查回答的是「合并后是否干净」，与分支头检查是两个问题，不可互相替代。
   - 手动触发不解除 R-21 的流程性根因——它仍然**依赖有人按下按钮**。把「切候选前对分支头跑一次 Security 并引用 run id」写进 `MIGRATION_NOTES.md` §5 的发布前清单，才是可执行的红线。

## 后果

- CI 多一个 job：`cargo install` 编译 cargo-deny + 一次全量 `cargo deny check`（本机首轮含 advisory DB 克隆）。
- 门禁稳定态是 **0 error / 41 warning**（39 `duplicate` + 2 `license-not-encountered`）。warning 不阻塞，`multiple-versions = "warn"` 是原文件既有的取舍。
- `BSD-2-Clause`、`ISC` 两项许可当前在图中未被命中（即那 2 条 `license-not-encountered`）。保留它们，避免下次 bump 立刻变红；删除它们不减强度，故留待后续清理，不视为门禁收紧。
- 14 个成员 `Cargo.toml` 与根 `[workspace.package]` 出现 `publish` 声明。若将来真要发布 crate，须显式移除并重新处理 wildcard 判定——这一步必须是单独决策，不能顺带发生。
- ignore 到期即红是**设计行为**，不得在到期时用续期掩盖未做的迁移。

## 替代方案

| 方案 | 处置 |
|---|---|
| `wildcards = "warn"` 或 `-A wildcard` | **否决**：直接降低检查强度换绿色 |
| 给 14 条 path 依赖写死版本 | **否决**：cargo 不支持从 `[workspace.package]` 继承（决策 4），会把每次切版变成 14 处必改点 |
| 用 `bans.allow` 放行成员 crate | **否决**：deny-by-default 语义会放行逻辑倒置，外部依赖全被拒或全被放（决策 4） |
| `unmaintained = "none"` / `-A unmaintained` / 删除 cargo-audit job | **否决**：把直接依赖腐烂变成不可见（决策 5） |
| 本轮直接把 chrono 换成 time/jiff | **否决**：5 个成员（`codeforge-baseline`/`-benchmark`/`-fleet`/`-protocol`/`-transform`）直接依赖，且 `[chrono] features = ["serde"]` 决定报告时间戳的序列化形状，迁移须带兼容测试；与门禁接入无关，列为 D-16 |
| 只保留 cargo-audit | **否决**：audit 不看许可/来源/通配/重复，且 yanked 只 warn，接不上 `deny.toml` 的既有意图 |
| 采用预编译投递的第三方 cargo-deny action | **否决**：与刚完成的 action SHA 固定冲突，且需另行授权 |
| 把 4 条 yanked 加进 `advisories.ignore` | **否决**：存在未 yank 的兼容版本，属于可修项，忽略即掩盖 |

## 验证

| 条件 | 证据 | 状态 |
|---|---|---|
| 配置能被工具读取 | 改前：0.22.3 反序列化失败 exit 2；改后：`cargo deny check` 正常执行 | **已落地** |
| 全量门禁无 error | `cargo deny check` → **exit 0**，41 warning（39 `duplicate` + 2 `license-not-encountered`） | **已落地** |
| yanked 已修而非放宽 | `Cargo.lock`：`serde`/`serde_core`/`serde_derive` `1.0.230`、`pin-project-lite` `0.2.19`；`deny.toml` 仍 `yanked = "deny"` | **已落地** |
| 与 audit 信号不冲突 | `cargo audit` → exit 0，allowed warnings 由 6 降到 2（`chrono`、`proc-macro-error` 均 unmaintained；yanked 4 条消失） | **已落地** |
| 豁免只作用于本地 path 依赖（反证 A） | 同一仓库、同一工具，仅把 `allow-wildcard-paths` 设为 `false` → **12 条 `error[wildcard]` 复现**，bans 位集 exit 2 | **已落地** |
| 豁免不放过 registry 通配（反证 B） | 隔离 probe crate：`publish = false` + `{serde = "*", inner = {path}}` → **1 条 error（serde）**；去掉 `publish = false` → **2 条 error** | **已落地** |
| `publish = false` 与事实一致 | crates.io `codeforge-*` 全 404；仓库无 `cargo publish` 引用 | **已落地** |
| 继承字段真的落到工具看到的元数据 | `cargo metadata --no-deps` 对 **14 个成员**均输出 `"publish": []`（即不可发布），这正是 cargo-deny 判定「private crate」的输入 | **已落地（本机 windows-gnu）** |
| 三门复验 | `cargo fmt --all -- --check`、`clippy --workspace --exclude codeforge-desktop --all-targets --offline -- -D warnings`、`cargo test --workspace --exclude codeforge-desktop --offline` | **已落地（本机 windows-gnu）**：fmt exit 0；clippy exit 0（**0 warning**）；test **35 个阶段 227 passed / 0 failed / 3 ignored**，与合入 `origin/main` 后的基线逐位相同——本批只动 `Cargo.lock` 位版本与元数据，测试计数不变正是「行为未变」的观测。细节见 [EXECUTION_STATE.md](../EXECUTION_STATE.md) §2 台账「deny gate」行 |
| CI 真实执行（merge ref） | `security.yml` `cargo-deny` job | **已验证一次**：run `49313824001` / job `151738268170`（`7630dbd`，2026-12-14T14:50:13Z 起，ubuntu-latest）——`cargo install cargo-deny --version 0.22.3 --locked` 编译 1m43s，`cargo deny check` 于 14:52:13–14:52:16 结束并输出 `advisories ok, bans ok, licenses ok, sources ok`；日志里 **0 条 `error[`**、**39 条 `warning[duplicate]` + 2 条 `warning[license-not-encountered]`，与本机 Windows 结果逐类同数**；`publish.workspace = true` 在 stable/Linux 工具链下被正常解析（无 unused-manifest-key 警告）。**边界**：该 run 为 `pull_request` 事件 ⇒ 审的是 merge ref |
| CI 真实执行（分支头，决策 8） | `workflow_dispatch` run `49318847230` | **已验证**：`ec3042a`（= 当时的 `genesis/g1-implementation` 头），2026-12-14T15:13:33Z 起，四 job 全 **success**——`cargo-deny`（job `151756195927`，15:13:37→15:15:21）日志 **0 条 `error[`**、**39 `duplicate` + 2 `license-not-encountered`，与本机及 merge-ref run 逐类同数**；`cargo-audit`（job `151756195059`，→15:16:31）末行 `warning: 2 allowed warnings found`（仅 `chrono`、`proc-macro-error`，**无 serde_json**）；`frontend-audit`、`secret-scan` 亦 success。这同时是 R-21 的分支头直接证据：门禁审的树里 `serde_json` 已是 `1.0.157` |

## 未验证

- **分支头证据来自手动触发，不是自动化**：run `49318847230`（`workflow_dispatch`）已证明门禁能在 `ec3042a` 本身上跑绿，但 push（仅 `main`）与 schedule 两条路径**仍无各自的观测记录**，且手动触发依赖有人按下按钮——R-21 的流程性根因只被削弱、未被消除。advisory DB 的**新鲜度**不可从日志判定（`cargo-deny` 取不到库会直接 error，故绿色意味着库可用，但不等于拉到最新提交）；本机 `cargo-deny` 首轮克隆为 7.2 MB 浅库（`$CARGO_HOME/advisory-dbs/advisory-db-<hash>`），runner 侧未打印克隆进度。按 AGENTS.md，Linux runner 结果不能由本机代替，反之亦然。
- 39 条 `duplicate` 未逐条分析可否收敛（`multiple-versions` 仍是原文件的 `warn` 取舍）。
- deny 的检查图含全部平台边（本机 Windows 图中已出现 `gtk`/`webkit2gtk` 等 Linux-only 链），但**未在 Linux runner 复核**图差异；`[graph] targets = []` 未设，等价于全目标。
- chrono 迁移的成本与目标库未评估（D-16 未决）。
- ignore 的 `expiry = "2027-06-30"` 是工程判断而非上游承诺；owner 可缩短，不得在不迁移的情况下无限续期。
- vendored `glib` 仍是以 `path` 进入 `[patch.crates-io]` 且 `Cargo.lock` 无 `checksum`（R-12 首项），deny 门禁**不会**为此报错——`sources` 检查只看 registry/git 来源。该项须靠 `scripts/verify_glib_backport.py` 的字节校验，两件事不可互相冒充。
