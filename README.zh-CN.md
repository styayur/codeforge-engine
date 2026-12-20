# Ergondesu — Agent Engineering Infrastructure

[Genesis 联合开发版的接口、迁移与验收边界](docs/genesis/INTEGRATION.md)

Ergondesu 由 CodeForge Engine 演进而来，为 Agent 提供本地项目分析、授权变更、验证和可审计的事务记录。内置分析可离线运行。

Genesis 源码版可用 `cargo build --locked -p ergondesu-cli -p ergondesu-mcp` 构建。运行 `ergondesu scan .` 或将 MCP 客户端指向 `ergondesu-mcp` 的绝对路径。Rust SDK 位于 `crates/ergondesu-sdk`。语义工具需另行配置并授权执行。Windows 开发包未验证签名。

[下载 v1.1.1](https://github.com/styayur/Ergondesu/releases/tag/v1.1.1) · [Genesis rc.5 预发行](https://github.com/styayur/Ergondesu/releases/tag/v2.0.0-rc.5) · [使用指南](docs/README.md) · [English](README.md)

[![CI](https://github.com/styayur/Ergondesu/actions/workflows/ci.yml/badge.svg)](https://github.com/styayur/Ergondesu/actions/workflows/ci.yml)
[![Security](https://github.com/styayur/Ergondesu/actions/workflows/security.yml/badge.svg)](https://github.com/styayur/Ergondesu/actions/workflows/security.yml)

**Alpha 阶段。** 独立安装、升级和长期使用仍需验证。示例适用于 v1.1.1，默认分支可能包含尚未发布的功能。

## 首次扫描

下载 Windows 或 Linux x86-64 命令行压缩包，按 `checksums.txt` 校验后，将可执行文件解压到 PATH 中的目录。
桌面版在 Windows 需要 WebView2，Linux 需要 WebKitGTK。可选的[语言工具](docs/ENGINES.md)需另行安装。

在可信仓库中运行以下命令。

```sh
codeforge --version
codeforge scan .
codeforge review . --json
```

在仅含一个 Python 文件的目录中运行 `codeforge scan .`，v1.1.1 的部分输出如下。

```text
Languages:
  Python           1 files          16 bytes
Engines:
  Python Tree-sitter Adapter available
```

对照源码检查 JSON 报告中的发现。需要 SARIF 时可运行 `codeforge review . --sarif > codeforge.sarif`。
分享前检查报告中的路径、源码片段和工具输出。

## 从发现问题到修改代码

- 用 `codeforge refactor .` 预览候选修改，在[应用事务](docs/transformation-safety.md)前检查差异。
- 先审查项目命令，再运行 `codeforge verify .`。检查通过仅能证明所测内容。[证据模型](docs/EVIDENCE_MODEL.md)区分跳过的检查、启发式建议和测试结果。
- 在 CI 中使用[基线](docs/baseline.md)前需先审查。[Fleet](docs/FLEET.md) 按仓库独立处理事务，发布到 GitHub 需显式启用 PR 模式。

[上下文和影响分析](docs/source-context.md)采用有范围限制的启发式方法。[外部 SARIF](docs/SARIF.md) 应视为不可信输入。实验性 CodeQL 适配器仍需实测。

## 安全边界

工具发现可能执行版本探测。外部命令继承宿主权限和环境，可以写文件和访问网络，没有操作系统沙箱隔离。无需账户、遥测或托管模型。

默认分支中的写入、验证命令和发布操作需要[宿主授权](docs/genesis/SECURITY_MODEL.md)，工作区策略只能收紧权限。详见[安全指南](docs/SECURITY.md)和[漏洞私密报告方式](SECURITY.md)。

## 开发

在 v1.1.1 源码目录中用 Cargo 安装命令行工具。

```sh
cargo install --locked --path crates/codeforge-cli
```

参阅[架构](docs/ARCHITECTURE.md)、[开发环境](docs/DEVELOPMENT.md)、[贡献指南](CONTRIBUTING.md)和[变更记录](CHANGELOG.md)。

[Apache-2.0](LICENSE) · [版权声明](NOTICE) · [第三方许可](THIRD_PARTY_LICENSES.md) · [许可历史](docs/LICENSE_HISTORY.md)
