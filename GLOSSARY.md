# 领域术语表（GLOSSARY）

> 上游术语 → 含义 → Rust 命名。所有 crate 必须使用同一命名；新增术语时追加。

| 上游术语 | 含义 | Rust 命名 |
| --- | --- | --- |
| Hive | 整个 agent 运行时/产品 | `Hive`（文档）/ crate 前缀 `hive-` |
| Queen | 长期存活的 `AgentLoop`，负责一个会话/目标的决策者 | `Queen` |
| Worker | Queen 的有界克隆，执行子任务 | `Worker` |
| Colony | 一组 Queen/Worker 及其共享状态、Tracker、任务计划的集合 | `Colony` |
| AgentLoop | 唯一执行原语：多轮流式 LLM 循环 | `AgentLoop` |
| Tracker | Colony 共享的 SQLite 账本（任务/worker/事件） | `Tracker` |
| Task plan | 持久化任务计划与状态机 | `TaskPlan` / `Task` |
| Event bus | 进程内/跨会话事件总线 | `EventBus` |
| Reminder hub | 提醒/定时唤醒中心 | `ReminderHub` |
| Session | 一次 Queen 对话及其磁盘目录 | `Session` |
| Live session | 内存中运行中的会话 | `LiveSession` |
| Cold session | 仅存在于磁盘的会话 | `ColdSession` |
| Colony fork | 从现有会话/colony 派生新 colony | `ColonyFork` |
| Worker profile | colony 内的 worker 模板条目 | `WorkerProfile` |
| Worker definition | `<colony>/worker.json` 的 worker 规格 | `WorkerDefinition` |
| Queen profile | Queen 人格/模型/工具配置 | `QueenProfile` |
| Skill | `SKILL.md` 定义的可加载能力 | `Skill` |
| Memory | 全局/colony/queen 作用域记忆 | `Memory` / `MemoryScope` |
| Credential provider | 凭据供应方（env/file/keyring/aden…） | `CredentialProvider` |
| Credential store | 加密凭据存储 | `CredentialStore` |
| Fernet | 上游使用的对称加密格式 | `Fernet` |
| MCP | Model Context Protocol 服务器/客户端 | `McpServer` / `McpRegistry` |
| Tool registry | 工具注册与分层（eager/lazy） | `ToolRegistry` |
| Builtin tool | 内建工具（read/write/terminal） | `BuiltinTool` |
| Live tools | 当前会话可用工具视图 | `LiveTools` |
| Sentinel | 运行监控与告警子系统 | `Sentinel` |
| Janitor | 数据保留/清理任务 | `Janitor` |
| Playbook | 收敛运行器/步骤编排 | `Playbook` |
| Pipeline | 阶段化处理管线 | `Pipeline` |
| Soul | agent 的人格/价值观配置 | `Soul` |
| Channel | 外部消息通道（Slack/微信等） | `Channel` |
| QueenMail | Queen 间邮件/消息 | `QueenMail` |
| Runtime health | 上游健康状态与降级原因 | `RuntimeHealth` |
| Stream token | 流式 token 刷新/占位 | `StreamToken` |
| HIVE_HOME | 状态根目录（默认平台 app-data） | `HiveHome` |
| Session report | 会话诊断报告包（tar.gz） | `SessionReport` |
| Parity | 与上游行为对等 | `Parity`（测试注解） |
| Unit | rust-anything 分析的移植单元 | `Unit` |
| Gate | rust-anything 的完成门禁 | `Gate` |
| Fallback | 整机移植中尚未移植、回落到原实现的路径 | `Fallback` |
| Lift | 移除 fallback，成为纯 Rust | `Lift` |
