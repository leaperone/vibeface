---
title: Bot 如何协调，Agent 在哪里执行
description: 分清共享 Bot、协调角色与本机执行，了解复用 Codex 和 Claude Code 的条件。
---

# Bot 如何协调，Agent 在哪里执行

Bot 负责在长期聊天里理解和协调工作，选定电脑上的 Agent 执行具体任务。两种角色可以使用不同产品，任务结果仍回到同一段 Bot 聊天。

## Bot 与执行分开

Bot 的名称、职责、项目偏好和聊天是共享记录。创建 Bot 不会立即启动模型。当前负责 Node 上的协调 Agent 根据这些记录组织一轮回复，再派发需要执行的工作。

执行 Agent 有自己的原生工作会话。即使协调和执行都选择 Codex，也不能把共享 Bot 聊天当作一份可以搬到任意电脑的 Codex 私有会话。共享的是业务历史，本机程序和 SDK 缓存各自保留。

本人消息可以引用同一聊天里的另一条消息。协调 Agent 看到的这条消息带 `quotes`，内含被引用消息的 `author`、`seq`、`role` 和前 1000 字节正文；需要更多内容时按 `author` 和 `seq` 用 `context` 读取。本机还没有被引用的消息时，`quotes` 为 `{"unavailable":true}`。

当前接入 Codex、Claude Code、pi、opencode、Cursor 与 Antigravity。它们的图片、补充输入和续接会话能力有差异，接入列表不代表全部产品与模型组合都已实测。操作步骤见 [配置管理 Agent](node.md#配置管理-agent)。

外部客户端还可以通过统一的 Vibeface MCP（Node HTTP `/mcp` 或 CLI stdio `vibeface mcp`）读取状态、回答问题或直接向本机/远端 Node 的已启用执行 Agent 派发工作；MCP 派发同样受 `roots`、`providers.execution` 与 `call_ref` 幂等检查约束，并写入共享 DAG。

## 复用本机 Codex 与 Claude Code

Vibeface 使用你已经安装的程序，以及为该 Node 配置的登录或认证环境。它不安装这些 Agent，不代你登录，也不包含模型与额度。原先的终端登录不一定适用于 Node 的私有运行目录，首次使用按设备 **AI** 设置提供的命令登录。本机运行程序仍可能把任务内容发送到所选模型服务。

### Codex

默认模式下，Node 为每个回合或派发工作启动一次性 `codex exec --json`（续接时使用 `codex exec resume <session_id> --json`）子进程，写入提示词后立即关闭 stdin，结束即退出，不常驻 `codex app-server`。启动时使用 Node-owned 的 `CODEX_HOME`、sessions 和 hooks 根，不复用用户的交互目录。只有显式配置 `AppServerMode::System` 与 socket 时，才连接已有 Codex App Server 并沿用该服务的环境。

这不意味着 Node 能接管任意已打开的 Codex 会话。连接方式、路径和工作条件见 [使用 Codex SDK](node.md#使用-codex-sdk) 与 [配置 SDK 与 App Server](deployment.md#配置-sdk-与-app-server)。

### 其他执行器

Claude Code、pi、opencode、Cursor 与 Antigravity 在默认模式下也统一采用一次性托管子进程：每次回合或工作单独启动并在完成后退出，不常驻守护进程、常驻 RPC、每 Bot 常驻实例或空闲热池。Claude Code 写入提示词后立即关闭 stdin 并保留 `--resume <session_id>`；opencode 通过 `opencode run --format json --standalone --auto` 使用私有 XDG 根并保留 `--session`；pi 与 Antigravity 同样在回合结束后退出并保留本地会话续接。

### Claude Code

Node 启动本机 `claude` CLI，直接使用宿主机的 Claude 配置目录（默认 `~/.claude`，或显式配置的 `CLAUDE_CONFIG_DIR`）以及现有登录、插件和会话，或使用为该服务配置的认证变量。续接原生 session 需要那台电脑保留对应的本机 transcript，不能只靠同步 Bot 聊天完成。

同一台电脑上，本人另外打开的交互会话也不自动成为 Vibeface 的任务会话。准备方式和会话限制见 [使用 Claude Code、pi 或 opencode](node.md#使用-claude-codepi-或-opencode)。

## 工作如何回到原聊天

协调 Bot 登记一项工作后，Node 才交给执行器。派到另一台设备时，目标设备自己的协调 Agent 选择本机执行产品。发起方不能指定远端使用哪一种 Provider。

共享 DAG 采用 ticket-only 模型，只写入并同步工单派发（`WorkDispatched`）、最终结果（`WorkFinished`）以及需要派工方处理的显式阻塞提问（`WorkQuestion`）。中间阶段、计划、工具调用与子代理进度不再写入 `WorkProgress` 事件，也不跨设备同步；本地执行状态与用于 `continues` 的 `last_thread_id` 仅保留在执行 Node 本机的 `work_runs` 记录中。逐字流式进度属于来源 Node 上的临时观察数据，重连后不能依靠它还原全部输出。

排队、开始执行和执行完成是不同状态。回执丢失或原会话不可达时，Node 先核对已登记的工作；无法确认就保留为待核对，不通过换设备重发来猜测结果。详见 [待核对](node.md#待核对) 与 [历史同步](history-sync.md)。

## 另一台设备需要准备什么

目标电脑需要加入同一个人网络，并具备相应的本机 Agent、登录、模型服务和工程目录。项目文件与依赖不会随聊天自动复制。添加设备见 [添加自己的设备](node.md#添加自己的设备)。

新任务的真实目录要通过目标 Node 的 `roots` 检查。Bot 的项目偏好不会自行授予目录权限。`roots` 也不是操作系统沙箱：协调 Agent 可以访问宿主机，Codex 与 Claude Code 使用完全访问权限。授权前应阅读 [执行权限与项目目录](privacy-security.md#执行权限与项目目录)。

从另一台 Node 接着协调，还需要先同步历史，再由本人切换负责人。它会建立自己的本机 Agent 上下文，条件见 [接着协调需要哪些条件](history-sync.md#接着协调需要哪些条件)。
