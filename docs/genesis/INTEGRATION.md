# Genesis 联合开发版

本页描述尚待合并的源码。正式下载仍见 [v1.1.1](https://github.com/styayur/codeforge-engine/releases/tag/v1.1.1) 和 [rc.5](https://github.com/styayur/codeforge-engine/releases/tag/v2.0.0-rc.5)。版本字段沿用 rc.5，内部测试包另加 dev 编号，均不能用作 Stable 发行证据。

## 迁移与权限

- v1.x 使用者先备份仓库、配置、`.codeforge` 及桌面用户数据。保留原二进制和校验和，在隔离副本上并行试用新 CLI。先检查只读分析和历史记录，再单独启用执行或写入。Rust 调用者按[公共 API](PUBLIC_API.md)迁移 `Timestamp`，不要重写旧事务或摘要。
- rc.5 使用者保留旧版本安装包。正式升级应先核对目标版本、SHA-256 和来源证明，再用同架构 NSIS 覆盖安装、用包管理器升级 DEB，或并存 AppImage。恢复时关闭进程，用对应旧二进制和备份副本核对历史。保留新增审计材料，禁止拿旧快照覆盖新记录。不要混用 NSIS 与 MSI 作为同一升级路线。
- CLI 和 MCP 是独立归档。替换客户端配置中的 `command` 为已核验的绝对路径，保留 `args: []`，先不给予写入和执行权限。旧协议仍能使用。现代配置见 [ADR-0008](adr/ADR-0008-mcp-protocol-version-support.md)。更换授权后重启服务并重新获取计划。工具元数据不赋予权限。
- [扩展示例](../../examples/adapters/todo-markers/README.md)使用每次调用的独立授权。只信任已审阅的程序。macOS 没有本轮发布和安装证据。

## 数据和故障边界

原始参数、源码和环境参与内部判断。磁盘事务、历史和审计目录应由工作区所有者限制访问。展示出口投影常见凭据。外发应选 `evidence_export` 的 inline share 并复核。路径、标识符、未知或编码秘密可能漏检。私有历史文件不会被批量改写。

清理需显式授权，持久意图先于删除，完成记录可在下次清理补写。进程在删除后退出可能留下工作区锁。先停止并确认所有写入者退出，保留锁和审计目录副本，只有在独占维护且确认原持有者与锁身份时才隔离遗留锁。无法确认则保持拒绝。再由授权操作者检查 status、重试 cleanup、检查占用及重复执行结果。没有自动破锁、跨存储原子性或物理断电保证。详见[证据模型](EVIDENCE_MODEL.md)。

## 验收与发行

原始门禁以[验收标准](ACCEPTANCE_CRITERIA.md)、[矩阵](ACCEPTANCE_MATRIX.md)和各 ADR 为准。记录 PR head、CI 实际 checkout、最终 main 和 tag 解引用。不同提交的通过结果不移作同一候选结论。性能复测使用 `python scripts/probes/compare_mcp.py BASELINE CANDIDATE --pairs 7`，交替启动两个解包后的程序，在同一临时源文件上测旧协议、列举、检查、搜索及采样时进程峰值。除去构建负载后复测异常值，不设任意通过线。

1. 完成审查、联合测试和版本迁移后，核对所有清单、锁文件、桌面配置、CHANGELOG 和对应发行说明。只在已验收的源码上创建全新标签。不要用旧标签演练。
2. Windows 签名可通过仓库变量 `WINDOWS_CERTIFICATE_THUMBPRINT` 和 `WINDOWS_TIMESTAMP_URL` 对接已授权且已在受信任构建机配置的证书。缺省不签名。任一参数设置后要求两者完整，强制验证安装器的公信状态、身份和时间戳。仓库不保存私钥。
3. [Release](../../.github/workflows/release.yml) 分离构建、清单、证明和建稿权限。SPDX 扫描分发文件和依赖锁，可包含开发依赖，不能证明运行时加载项齐全。`source.json` 绑定仓库、提交、标签与运行。SHA-256 覆盖其余所有文件，来源证明覆盖最终集合（含清单本身）。保留证明、运行链接和独立验收记录，避免仅靠临时 CI 工件。
4. Stable 保持草稿。用独立目录回下载，核对文件集合、摘要、来源仓库、工作流、标签与提交。参见[验证脚本](../../scripts/verify_release_set.sh)、[GitHub 构建来源证明](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations)与 [gh attestation verify](https://cli.github.com/manual/gh_attestation_verify)。用下载的真实字节分别执行安装、升级、运行、卸载和 Agent 验收。通过后才能公开并切换 Latest，公开后再次回读核验。
5. 失败时停止发布，保留草稿、原始附件、证明和日志。已公开版本出现问题应公告影响范围并指向上一个核验版本，用新补丁版本修复。禁止重用标签、替换资产或删除审计材料。
