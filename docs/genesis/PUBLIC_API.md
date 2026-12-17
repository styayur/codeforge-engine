# Genesis 对主线 Rust 调用方的兼容说明

基线为 8e4cc1c。原 plugin、scheduler、禁用的 AI 提供者及对应协议类型保留。清单发现不会启动插件。工具链快照继续使用 Chrono，Timestamp 可独立使用。

| 原入口 | 新能力与边界 |
|---|---|
| CommandSpec、VerificationPlan、VerificationPipeline | 原字段和返回值保留。未绑定执行根的进程请求会被拒绝。调用 with_policy_root 并绑定宿主授权后可用 run_scoped_command。 |
| VerificationCheck、VerificationResult | 需要退出码和原因的调用方使用 run_detailed 或 verify_with_cancellation。MCP 证据保留详细结果。 |
| PreparedFile、ApplyOptions、TransactionRecord | apply 重新在工作区内绑定相对路径并核对公开路径，即使 force 也不能改写目标。apply_with_cancellation 支持取消。磁盘记录保留完整性摘要，verified_history 提供摘要视图。 |
| SyntaxFacts、syntax_facts | syntax_facts_with_imports 额外报告导入与覆盖范围。 |
| FleetRunOptions、RepoExecutionContext | 默认执行器在构造时获取宿主授权。发布方法的旧入口不赋予隐式写权限，显式授权入口使用 _authorized 后缀。 |
| environment、environment_at | 同步入口提供系统及 Git 信息。工具链版本探测使用异步 environment_at_authorized。 |
| 公开错误枚举 | 保留原有变体集合。新增拒绝原因通过 Io 携带，可由 failure() 取得类型化详情。 |

旧代码可以继续构造参数。进程执行、发布、路径校验和验证通过条件遵循当前安全策略，依赖旧宽松行为的调用方应显式提供可信上下文。原始路径工具只供调用方发现和显示，执行路径使用受检查的接口。

运行 cargo test -p codeforge-core --test main_api 检查旧调用方式、未授权命令及被篡改的预览。完整验收还需执行工作区测试与 MCP 脚本。程序化服务端测试不代表外部自主客户端验收。
