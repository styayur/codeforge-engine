# ADR-0011：MCP 服务的发行投递路线

- 状态：**已接受（G1 施工中）**，Windows zip 路径本地实测落地；Linux/tar 路径与 `release.yml` 改动无 run 证据
- 日期：2026-12-14
- 审计基线：分支 `genesis/g1-implementation` @ `e4498cb`（在其上继续施工）
- 关联：[ADR-0008](ADR-0008-mcp-protocol-version-support.md) 验收脚本的协议版本断言、[AGENTS.md](../../../AGENTS.md) 发行身份口径、`DEPENDENCY_GRAPH.md:85` 适配器平级约束

## 背景

§7 待办 E 要求检查 `release.yml`、`package_release_assets.py` 与 CLI 入口：发行流程从不构建、打包独立 MCP 服务，CLI 也没有 MCP 启动子命令。逐条核对源码后确认现状（全部为本轮实测行号，非推断）：

| 现状 | 位置 | 后果 |
|---|---|---|
| 发行只构建 CLI | `.github/workflows/release.yml:93-94`（`cargo build --release --locked -p codeforge-cli`） | `codeforge-mcp` 从未进入发行链 |
| 归档只装 CLI 与文档 | `scripts/package_release_assets.py:79-82` | staging 里没有 MCP 可执行文件 |
| 归档名以 CLI 命名 | 同上 `:64`、`:70`（`codeforge-cli-<tag>-<target>.zip\|tar.gz`） | 资产身份绑定在 CLI 上 |
| tar 可执行位只认 CLI 文件名 | 同上 `:94`（`0o755 if path.name == cli.name else 0o644`） | 第二个二进制会被记成 `0o644`，在 Linux 上不可执行 |
| CLI 无 `mcp` 子命令 | `crates/codeforge-cli/src/main.rs:30-50`（Scan/Review/Apply/Verify/Benchmark） | 没有「一条命令启动 MCP 服务」的入口 |
| MCP 是独立 bin target 但无投递路径 | `crates/codeforge-mcp/src/main.rs` 存在 | 能构建，不能被下载 |

外部 MCP 客户端（Claude Desktop 等）需要配置一个 stdio 服务的**可执行文件路径**，而 rc.1—rc.4 的发行资产里没有这个文件。因此「发行流程跑通」这一条只对 CLI 与桌面安装器成立，对 MCP 服务**不成立**，不得合并表述。

## 决策

1. **MCP 服务作为独立归档资产投递，不并入 CLI 归档。** 新增 `codeforge-mcp-<tag>-<target>.zip`（Windows）与 `codeforge-mcp-<tag>-<target>.tar.gz`（Linux），内含 `codeforge-mcp[.exe]` + `README.md` + `LICENSE` + `RELEASE_NOTES.md`，与 CLI 归档产出到同一 `artifacts/` 目录。三条理由，第三条是决定性的：
   - `codeforge-cli-*` 的资产名与内容**逐字不变**。AGENTS.md 要求保留发行身份，rc.1—rc.4 的已发布资产不得被新形状追溯改变；把 MCP 塞进现有归档，要么名字名不副实，要么改名，两者都动到已发布的身份。
   - 名字自描述且下载量最小：配置 MCP 的客户端只需一个归档，不必拉取含桌面安装器的整包。
   - 校验和与上传彼此独立：一个资产损坏或命名冲突不会牵连另一个，`checksum_release_assets.py` 的生成/回读验证也逐资产成立。

   代价如实记录：同一套 README/LICENSE/NOTES 在两个归档里各存一份；两者都要的用户下载两次。这两条都接受，不用「合并归档」来省。

2. **不做 CLI `mcp` 子命令，也不为此迁移依赖图。** `docs/genesis/DEPENDENCY_GRAPH.md:85` 把 `mcp`/`cli`/`jsonrpc` 列为平级适配器，允许依赖只有 `agent` + L0，并明禁「互相依赖」。给 CLI 加 `mcp` 子命令只有两条路：新增 `cli → mcp` 的 crate 边（直接违反该行），或让 CLI 以外部进程方式 exec 同级二进制（引入「到哪里找这个二进制」的新失败面，且能力对齐无法由类型系统保证）。本决策**不迁移该图**；将来若迁移，必须先改 `DEPENDENCY_GRAPH.md` 与 ADR-0002，并补不变量 3（`:103`，能力集合可对齐测试）要求的证据。

3. **打包脚本以可选 `--mcp <path>` 扩展，不新建第二个脚本。** 给出该参数时在同一 `--output` 目录追加 MCP 归档；**未给出时行为与今日逐字相同**，便于本地复用与渐进迁移。tar 的可执行位规则从「等于 `cli.name`」泛化为「属于本次声明的可执行文件集合」，避免第二个二进制被记成 `0o644`。MCP 二进制缺失或后缀与平台不符时即 `fail`，不静默产出不含 MCP 的「MCP 归档」。

4. **验证从解压后的归档进行，构建目录的调试二进制不算证据。** 分两层：
   - **build job**：打包后把本 job 产出的 MCP 归档解压到临时目录，对**解压出的二进制**跑 `initialize`（断言 `protocolVersion`）、`tools/list`（断言 12 个工具）与 `scripts/verify_mcp_agent_acceptance.py`。
   - **publish job**：在既有的「下载已发布资产 + 校验 checksum」之后，对下载到的 Linux MCP 归档重复同一验证。

5. **平台证据边界如实区分。** Windows 侧的「解压验证」用的是本 job 产出、随后上传的字节——与发布页字节同源但**未经发布页回读**；publish job 的回读验证只覆盖 Linux（该 job 跑在 `ubuntu-latest`）。不得把前者表述为「已从下载的候选包验证」。macOS 与签名按本轮实际支持承诺处理，不用 Linux 结果冒充。

## 理由

- 待办 E 的验收条件是「从下载并解压的候选包验证版本、启动、握手、`tools/list`、关键成功流程与取消」。只有把验证挂在归档解压之后，这条才可能成立；挂在 `target/release/` 上验证的是构建产物，不是发行物。
- 独立归档让「发行流程跑通」这句话可以对 MCP 单独成立，而不是借 CLI 的绿灯蒙混——这正是本轮要求把「发行流程跑通 / 接口存在 / 能力实现 / 服务端成功路径验收 / 真实 Agent 验收」分开记录的同一条口径。
- `verify_mcp_agent_acceptance.py` 已经是标准库实现、自建 tempdir、不依赖仓库内容，因此它天然可以对着任意路径的二进制跑；复用它比在 YAML 里内联一段 JSON-RPC 更不容易腐化。

## 后果

- 发行资产从 rc.4 实测的 6 个（`checksums.txt` + 两份 CLI 归档 + AppImage/deb/NSIS `setup.exe`，预发布无 msi）增加到 **8 个**：每平台多一个 MCP 归档。`publish` 的 `files:` glob 已覆盖 `*.zip` 与 `*.tar.gz`，无需改 glob，但**必需资产清单**必须相应更新，否则「清单核对」会漏掉新资产。
- `release.yml` 的 build job 多一次 `cargo build -p codeforge-mcp` 与两步验证，发行时长增加；缓存命中时增量很小。
- 归档内多一份 README/LICENSE/NOTES 副本，体积略增。
- CLI 仍然没有 `mcp` 子命令：「一条命令启动服务」这一用户期望**本轮不满足**，须如实写明，不得用「可以手动启动 MCP 二进制」冒充。

## 替代方案

| 方案 | 处置 |
|---|---|
| 把 `codeforge-mcp` 放进现有 CLI 归档 | **否决**：要么归档名从此名不副实，要么改名从而改变已发布资产身份（决策 1） |
| 新增 `codeforge mcp` 子命令 | **否决**：违反 `DEPENDENCY_GRAPH.md:85`，或引入 exec 路径搜索的新失败面（决策 2） |
| 只产 MCP 归档、不再产 CLI 归档 | **否决**：CLI 是既有发行身份，取消它是破坏性变更且与本待办无关 |
| MCP 服务拆到独立仓库/独立发布链 | **否决**：与引擎同源代码同版本，拆仓立刻产生版本漂移与双份发布授权面 |
| 经 npm/crate 等第三方渠道投递 | **否决**：引入额外供应链与授权面，本机无法验证，且 AGENTS.md 的发行身份口径以 GitHub Release 为准 |
| 在 YAML 内联 JSON-RPC 握手做冒烟 | **否决**：与既有验收脚本重复且更易腐化；复用脚本可同时覆盖成功流程与边界（决策 4） |

## 验证

| 条件 | 证据 | 状态 |
|---|---|---|
| 发行链构建 MCP 服务 | `release.yml` build job 新增 `cargo build --release --locked -p codeforge-mcp` 步骤 | **已写入，无 run 证据**：`release.yml` 只在 tag push 或 `workflow_dispatch` 触发，本轮未切版 |
| MCP 进入归档 | 本地 Windows 实跑 `package_release_assets.py --mcp`：产出 `codeforge-mcp-v2.0.0-rc.4-x86_64-pc-windows-msvc.zip`（28,480,660 bytes），内含 `codeforge-mcp.exe` + `LICENSE` + `README.md` + `RELEASE_NOTES.md` | **已落地（Windows zip）** |
| tar 可执行位为 `0o755` | 规则从 `path.name == cli.name` 泛化为 `path.name in executables`（每归档恰一个元素） | **未实测**：本机无 Linux，tar 路径从未产出过真实归档 |
| 未给 `--mcp` 时行为不变 | 本地实跑：仅产出 `codeforge-cli-*.zip` + 安装器，与改动前逐项相同 | **已落地** |
| MCP 二进制缺失即失败，不静默降级 | 本地实跑：`--mcp` 指向不存在的文件得 `release packaging error: MCP binary does not exist: …`，exit 1 | **已落地** |
| 解压后的二进制能握手并暴露完整工具面 | `extract_release_archive.py` 解压真实归档后，`verify_mcp_agent_acceptance.py <解压路径>` **exit 0、42 项检查全 PASS**，含 `tools_list_has_12` 与 `protocol_version_matches_server` | **已落地（Windows zip 路径）** |
| 解压验证不依赖构建目录 | 同上实跑中，被验证的二进制位于与仓库**不同盘符**（`D:` vs `E:`），顺带暴露并修复了 `os.path.relpath` 的跨盘 `ValueError`（新增 `display_path`） | **已落地** |
| 已发布资产可被回读验证 | publish job 新增「下载已发布资产后解压 Linux MCP 归档并跑同一脚本」步骤 | **已写入，无 run 证据** |
| 验收脚本断言协议版本 | `EXPECTED_PROTOCOL_VERSION = "2024-11-05"` 字面量 + `protocol_version_matches_server` 检查（此前只记录不断言） | **已落地**：实跑 `protocol_version: 2024-11-05` |

## 未验证

- **Linux/tar 路径完全未实测**：打包脚本的 tar 分支（含 `0o755` 可执行位与 `extract_release_archive.py` 的 `tarfile` 解压）本机无 Linux，从未产出或解开过真实归档。Windows zip 的全绿**不得**被表述为「两个平台的投递路线都已验证」。
- **`release.yml` 的改动没有真实 run 证据**：该 workflow 只在 tag push 或 `workflow_dispatch` 时执行，本轮未切版也未手动触发，故「发行链构建 MCP 服务」与「已发布资产回读验证」两条只有写入的 workflow 文本。下次切候选时必须把这两条列为必需观察项，跑通后再改状态。
- macOS 发行不在本轮矩阵内（`release.yml` 的 build 矩阵只有 windows-x64 与 linux-x64），MCP 归档同样不覆盖 macOS。
- 代码签名与公证未接入，MCP 二进制与 CLI 二进制同样**未签名**，故归档内不含签名声明；这一事实须写进发行说明，不得让「有归档」被读成「有签名」。
- 「真实外部 Agent 从下载的候选包配置并连上 MCP 服务」属第二类验收，仍 BLOCKED；本 ADR 只解决**投递与解压后可用**，不解决真实客户端接入。
- 归档体积与下载耗时未设上限也未测：本地实测的是 **debug** 构建（MCP zip 28,480,660 bytes、CLI zip 37,422,724 bytes），发行用 release 构建的体积与解压耗时均未测。
- `EXPECTED_PROTOCOL_VERSION` 是脚本内的字面量副本，与 `crates/codeforge-mcp/src/lib.rs` 的 `PROTOCOL_VERSION` **没有自动同步机制**；协议升级时若只改 Rust 侧，脚本会失败（这是有意设计），但反过来若只改脚本侧则会假绿。待办 F 的协议版本统一须覆盖这两处。