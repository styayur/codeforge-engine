# Ergondesu v2.0.0 — Genesis 迁移指南

Ergondesu 是 CodeForge Engine 的延续。仓库 ID 保持 `1400085574`。改名前核对旧远端、开放 PR、分支规则、发布历史和治理引用。改名后在原检出中执行 `git remote set-url origin https://github.com/styayur/Ergondesu.git`，核对 `git ls-remote origin HEAD` 和 PR #111，勿重新占用旧名。主仓和治理清单都以原 ID 对账。历史签名、来源证明和历史文档仍指向构建当时的身份。新标签发布只接受上述 ID、完整新仓库名、main 祖先和匹配的标签提交。

| 接口 | 迁移方式 |
|---|---|
| CLI | `cargo build -p ergondesu-cli` 同时生成 `ergondesu` 和 `codeforge`。新发行归档只提供新命令。原自动化可先用旧名构建或在已核验二进制上配置本机别名。 |
| MCP | `cargo build -p ergondesu-mcp` 同时生成新旧入口，服务名 `ergondesu-mcp`。原有工具名、JSON-RPC、错误代码与两种握手保留。 |
| 配置和授权 | 继续读取 `.codeforge.toml`、`.codeforge/policy.toml` 和原宿主策略路径。授权变量统一使用 `ERGONDESU_` 或 `CODEFORGE_` 加 `ALLOW_WRITE`、`ALLOW_EXECUTE`、`ALLOW_PUBLISH`、`ALLOW_PROGRAMS`、`GRANT_WORKSPACES`、`POLICY_FILE`。两套授权变量混用时拒绝环境及文件授权。工作区和程序列表用逗号分隔。不要省略范围。 |
| 数据 | 保留 `.codeforge/`、历史时间戳、哈希和 CF_*。只在信任原始记录和工作区时撤销。旧无完整性值的历史仅供查阅。需要逆向变更时，用可信版本库和备份比对后生成新预览，核对摘要并另行授权提交，不给旧记录补签。新撤销保留原字节为 `.revoked`，失败回滚保留 `.aborted`。 |
| 桌面 | 窗口和 NSIS 卸载展示使用 Ergondesu。为原位升级保留 `dev.codeforge.engine`、原进程名和生成安装键的 Tauri productName。旧名仍可能出现在安装向导、MSI、DEB 与快捷方式。升级前备份用户数据。卸载默认保留数据，彻底清理由所有者在核对备份、实际数据路径与审计保留义务后另行执行。 |
| Rust | `ergondesu-sdk` 提供 Engine、protocol、plugin、policy、dependencies、semantic。保留内部 crate 及旧库导入。进程内扩展与宿主同权限。 |

### MCP 与语义查询

```json
{"mcpServers":{"ergondesu":{"command":"C:/tools/ergondesu-mcp.exe","args":[]}}}
```

默认不启动语义服务。宿主单独设置 `ERGONDESU_RUST_ANALYZER` 为可信 rust-analyzer 路径，或 `ERGONDESU_NODE` 和 `ERGONDESU_TS_SERVER` 为可信 Node 与 typescript-language-server 的 cli.mjs 绝对路径。限制 Execute 的程序为对应可执行文件绝对路径，限定工作区。语言服务可读取项目外依赖、执行工具链或写缓存，仅对受信工程授权。每次会话限时 30 秒。Rust 先等待索引就绪，Cargo metadata 使用 `--locked`。项目没有有效锁文件时，跨 crate 解析可能不完整。Rust 不索引标准库、不运行构建脚本和过程宏。TypeScript 禁用快速语法服务和自动类型下载。

对 `symbol_lookup`、`dependency_trace`、`impact_analyze` 在原参数上附加 `"semantic":{"path":"src/lib.rs","line":1,"character":7}`。坐标从零开始，列按 UTF-16 计。指定位置应匹配查询名、起点或目标。仅 `data.semantic` 返回单位置的语言服务定义、引用与引用文件到唯一声明文件的边。原图保留原层级。每类最多 256 个工作区位置，源文件最大 1 MiB。缺工具、无本地定义、超时和工具失败显式降级为 unavailable。拒绝执行返回策略错误。结果不证明全项目覆盖。宿主可在同一连接提供 `_meta["io.modelcontextprotocol/related-task"].taskId`，或沿用 `_meta.request_id`。冲突或缺失时不跨请求关联。

验证计划保留 checks 的已配置命令列表，新增 slots 列出全部结果槽、选择状态和理由。结果的 truncated 表示进程输出捕获不完整，包含超时放弃捕获的情形。超限即使返回退出码 0 亦判失败，原因是 output_truncated。仅缩短展示摘要不代表捕获不完整。

### 跨调用工作项

1. 在 `project_inspect`、`change_preview` 或 `verification_plan` 的原参数中加入 `"start_operation":true`。保存返回的 `data.operation_id`。后续检查、预览、计划以及 `change_apply`、`verification_run`、`evidence_export` 使用同一规范工作区和该 `operation_id`。每次请求仍有独立的响应和取消 ID。不要同时指定宿主关联元数据或再次要求新建。
2. 核对预览，再用同一工作项的 `preview_id` 申请写入。每次单独验证权限。工作项与计划最多缓存 64 项，闲置 30 分钟失效，未提交的预览最多保留 5 分钟。准备阶段只在内存中保存。重启后重新获取计划和未提交预览。应用响应丢失可重试原句柄，对已提交事务返回原标识和 `replayed`。撤销后不能复用原预览再次应用。
3. 执行时须有 Execute、程序授权和写回执所需的 Write。传回本会话签发的 `plan_hash` 并保持 `full` 一致。命令在 `.codeforge/verify-*` 临时副本中运行，工作目录随副本迁移，使用相对工程路径。拒绝链接、联接点、非常规文件和超过 2 GiB 的副本。副本包括本地 node_modules 及包内的 dist。省略 .git、.codeforge 和依赖包以外的 target、dist、.vite、__pycache__。源码摘要另排除 node_modules，并核对事务路径和最新提交内容。预先配置的构建目录可能需要在副本中重新生成。子进程组清理不能阻止绝对路径、外部缓存、网络或不可信构建脚本的副作用。
4. 用 `evidence_export` 读取 `correlation`。每次验证有独立的 `execution_id`，`covered_transactions` 仅列出当前仍拥有全部后像的事务，查看 `executions`、源码状态、事务、分类及缺失原因。只有最近一次回执完整、验证前后及当前摘要一致时才提供当前验证结果。失败和取消也有记录。关联完整并不保证测试通过。缺回执时核查外部副作用，再重新申请验证。只读 inline 导出不写磁盘。路径导出另需 Write。

### 事务恢复

仅在停止所有写入者并核验遗留锁（见下文）后检查 `.codeforge/history/`。备份原件，核对可信来源和每个文件的前后摘要，再授予此工作区 Write，运行 `ergondesu recover . --transaction UUID`。它将指定的 `.pending` 或 `.undoing` 恢复到变更前状态，遇第三种内容即拒绝，新申请的写操作也会拒绝未解决的中断。重复执行不会重写已回滚的文件。撤销使用 `ergondesu undo . --transaction UUID`，原记录与撤销回执分别保存。回执缺失时用相同的 recover 命令补齐。

协作写入共用工作区锁。Linux 需要支持 [RENAME_EXCHANGE](https://man7.org/linux/man-pages/man2/rename.2.html) 的文件系统。Windows 使用 [ReplaceFileW](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-replacefilew) 保留被替换文件。交换后核验旧内容，发现第三种内容即保留现场并报冲突。故障可能留下暂存或置换副本，先隔离并逐一核对。锁无法约束外部进程已打开的文件描述符、连续目录替换或交换之后的写入，维护时应停止其他写入者。摘要不能抵御可重写所有记录的攻击者。

见 [Genesis 发行说明](../releases/v2.0.0.md) 和 [最新公开版本](https://github.com/styayur/Ergondesu/releases/latest)。

## 迁移与权限

- v1.x 使用者先备份仓库、配置、`.codeforge` 及桌面用户数据。保留原二进制和校验和，在隔离副本上并行试用新 CLI。先检查只读分析和历史记录，再单独启用执行或写入。Rust 调用者按[公共 API](PUBLIC_API.md)迁移 `Timestamp`，不要重写旧事务或摘要。
- rc.5 使用者保留旧版本安装包。桌面安装验收对 rc.4 和 rc.5 固定原始校验清单摘要，不声称有来源证明。新包执行前必须通过对应标签、提交及发行工作流的来源验证。正式升级应先核对目标版本、SHA-256 和来源证明，再用同架构 NSIS 覆盖安装、用包管理器升级 DEB，或并存 AppImage。恢复时关闭进程，用对应旧二进制和备份副本核对历史。保留新增审计材料，禁止拿旧快照覆盖新记录。不要混用 NSIS 与 MSI 作为同一升级路线。
- CLI 和 MCP 是独立归档。替换客户端配置中的 `command` 为已核验的绝对路径，保留 `args: []`，先不给予写入和执行权限。旧协议仍能使用。现代配置见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)。更换授权后重启服务并重新获取计划。工具元数据不赋予权限。
- [扩展示例](../../examples/adapters/todo-markers/README.md)使用每次调用的独立授权。只信任已审阅的程序。macOS 没有本轮发布和安装证据。

- 外部 Ruff、Clippy 需要分析及程序执行授权。CLI 写基线或 SARIF 须使用工作区内受授权的 .json 或 .sarif 目标。Fleet 即使预演也会写报告，按根目录授权，应用时再逐仓授权。CMake 默认命令使用事先配置的 `.codeforge/build`。

## 数据和故障边界

原始参数、源码和环境参与内部判断。磁盘事务、历史和审计目录应由工作区所有者限制访问。展示出口投影常见凭据。外发应选 `evidence_export` 的 inline share 并复核。路径、标识符、未知或编码秘密可能漏检。私有历史文件不会被批量改写。

清理需显式授权，持久意图先于删除，完成记录可在下次清理补写。进程在删除后退出可能留下工作区锁。先停止并确认所有写入者退出，保留锁和审计目录副本，只有在独占维护且确认原持有者与锁身份时才隔离遗留锁。无法确认则保持拒绝。再由授权操作者检查 status、重试 cleanup、检查占用及重复执行结果。没有自动破锁、跨存储原子性或物理断电保证。详见[证据模型](EVIDENCE_MODEL.md)。

旧事务可按原字节读取。没有完整性字段的记录仅供查阅，不能直接 undo。需要恢复时，先在隔离副本中对照可信 Git 版本或备份核实原始内容，再由授权操作者生成新的反向预览并复核，保留原记录。Unix 替换要求属主和属组不变，拒绝多重硬链接、setuid、setgid 文件。Linux 拒绝可见的扩展属性，Windows 在写入前比对属主、属组及 DACL。其他元数据及文件系统特有的安全属性需另行核验。

未在清单中绑定保留期限的旧工件一律保留。历史处置记录仍可核验，单独补写租约不能获得删除权限。配额预算包含发布期间并存的暂存与正式清单。保留记录已落盘而清单尚未发布时，下次授权的无配额路径导出会复核暂存清单、前序、仓库身份与文件摘要。旧式无配额、无租约导出只能修复前序清单确认的同一目标。先将损坏的原始字节保留为 `quarantine-<SHA256>.bin`，再对照原件进行保留置换。隔离文件视同私有源材料。带配额导出保持拒绝，避免在额度不足时提前落盘。缺少保留记录的暂存文件不授予清理权限，需单独审计。恢复依然要求先核实原锁持有者。

历史 DEB 在 dpkg 中的版本为 `2.0.0-rc.5`，高于裸版本 `2.0.0`。Genesis 的 DEB 控制字段使用 `2.0.0+genesis.1`，以便在保留原包名的同时覆盖升级。产品、资产文件名和标签仍用原定 SemVer。候选安装测试与正式包验收分别记录。

新增的路径清单保留原有 prev_hash，同时记录前一份清单原始字节的 SHA-256 和本次保留时间。相同内容的重复导出仍然各自关联。旧版清单按原契约读取，无法反推历史保留记录是否曾被修改。校验不提供签名、外部时间锚点或整库替换检测。

## 验收与发行

原始门禁以[验收标准](ACCEPTANCE_CRITERIA.md)、[矩阵](ACCEPTANCE_MATRIX.md)和各 ADR 为准。记录 PR head、CI 实际 checkout、最终 main 和 tag 解引用。不同提交的通过结果不移作同一候选结论。性能复测使用 `python scripts/probes/compare_mcp.py BASELINE CANDIDATE --pairs 7`，交替启动两个解包后的程序，在同一临时源文件上测旧协议、列举、检查、搜索及采样时进程峰值。除去构建负载后复测异常值，不设任意通过线。

1. 完成审查、联合测试和版本迁移后，核对所有清单、锁文件、桌面配置、CHANGELOG 和对应发行说明。只在已验收的源码上创建全新标签。不要用旧标签演练。
2. Windows 签名可通过仓库变量 `WINDOWS_CERTIFICATE_THUMBPRINT` 和 `WINDOWS_TIMESTAMP_URL` 对接已授权且已在受信任构建机配置的证书。缺省不签名。任一参数设置后要求两者完整，强制验证安装器的公信状态、身份和时间戳。仓库不保存私钥。
3. [Release](../../.github/workflows/release.yml) 分离构建、清单、证明和建稿权限。SPDX 扫描分发文件和依赖锁，可包含开发依赖，不能证明运行时加载项齐全。`source.json` 绑定仓库、提交、标签与运行。SHA-256 覆盖其余所有文件，来源证明覆盖最终集合（含清单本身）。保留证明、运行链接和独立验收记录，避免仅靠临时 CI 工件。
4. Stable 保持草稿。用独立目录回下载，核对文件集合、摘要、来源仓库、工作流、标签与提交。参见[验证脚本](../../scripts/verify_release_set.sh)、[GitHub 构建来源证明](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations)与 [gh attestation verify](https://cli.github.com/manual/gh_attestation_verify)。用下载的真实字节分别执行安装、升级、运行、卸载和 Agent 验收。通过后才能公开并切换 Latest，公开后再次回读核验。
5. 失败时停止发布，保留草稿、原始附件、证明和日志。已公开版本出现问题应公告影响范围并指向上一个核验版本，用新补丁版本修复。禁止重用标签、替换资产或删除审计材料。
