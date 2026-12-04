# Agent 直连 App Server 与 Node 分诊

协调 Agent 直接连接本机 Codex App Server，默认完全访问。Node 负责跨设备派发、进展观察、记录和重启对账，并把需要用户处理的会话事件交给协调 Agent 分诊。提问和回答进入拥有该会话的 Bot 聊天，按项目设置同步发往 webhook。

工作记录与传输见 [Node 协议参考](../node-protocol.md)，聊天行为见 [提问与回答](questions-in-chat.md)。

## 1. App Server 客户端

`vibeface-bridge` 按 Rust 方法表中的人工分类处理 Codex 请求与通知。bridge 的测试会核对已提交的协议 schema、分类和说明。协议版本、各组数量和逐方法处理方式见 [Codex App Server 方法覆盖表](../codex-app-server.md)。

| 方向 | 表中的分类 | 含义 |
|---|---|---|
| 客户端请求 | `read` | 只读，可重试，失败不算结果不明 |
| | `write` | 有副作用，连接中断时结果不明，不自动重发 |
| | `hidden` | 客户端能发，但不经 Node 暴露给网页（文件读写、任意命令执行、凭证刷新） |
| 服务端通知 | 归约类别 | 观察状态的归约函数按通知类别更新状态 |
| 服务端请求 | 交给协调 Agent | Node 挂起请求并唤醒协调 Agent，由它回答或提问，见 1.2 |

### 1.1 观察状态

客户端把每条通知归约进观察状态：每个线程的状态、名称、模型和推理强度、进行中的回合、最近回合的结果、最后一段回答、计划步骤、推理摘要、token 用量、目标和归档状态，以及全局的账户类型、额度、模型列表、技能、插件、MCP 状态和最近的警告。账户状态只保留类型、套餐和登录与否，不保留任何 token。

送往网页之前，Node 用 `sanitize` 去掉执行内容：`commandExecution`、`fileChange`、`functionCallOutput` 只留 `id`、`type`、`status`；`turn/diff/updated`、命令输出和进程输出的增量不送出。状态里保留原始内容，供对账和 Agent 使用。

### 1.2 服务端请求

工作线程用 `approvalPolicy=never` 启动，正常不会收到审批。仍可能到达的请求（Node 订阅的线程上的，或不属于任何线程的）由 bridge 交给 Node，Node 不按方法自动回复：

1. Node 给请求分配 `request_id`，挂起并记入 `node.log`（方法和线程，不含命令文本），然后作为 `needs_input` 事件（带 `request_id`）立即唤醒本机协调 Agent。事件只含方法、原因和问题，命令、补丁和路径不进事件。
2. Agent 用 `vibeface requests` 查看挂起的请求（含完整参数），用 `vibeface respond <request_id> '<result-json>'` 回答。只有仍在待处理队列、且没有已提问 `question_id` 的请求能这样回答；同一 `request_id` 只回答一次，重复调用返回第一次的结果。
3. 需要本人决定时，Agent 用 `vibeface triage raise --request-id <ID> --question <问题>` 在负责该线程的 Bot 聊天里提问。挂起的审批只用 Node 给出的“允许本次”（原请求支持时）和“拒绝”，`--choice` 不用于挂起的审批；不带 `--request-id` 的普通提问必须给 2 到 3 个互不相同的选项。提问挂住请求直到有回答，不设超时。本人回答保存为签名消息后，持有原请求的 Node 领取一条独立的私有回答控制（计入分诊次数，但不受 `daily_decision_limit` 预算暂停影响），在新的协调会话里核验原请求、传输代次、权限和响应 schema，只向仍活跃的原请求应答一次；它不进入 Bot 的 Main/Task 回合，Agent 不能用 `respond` 替本人回答已提问的请求，结果未知时不重放。线程不属于任何 Bot 时立即兜底。
4. 没有配置协调 Agent、唤醒失败，或 Agent 120 秒内既没回答也没提问时，Node 按方法给出确定的拒绝并记录：

| 请求 | 兜底回复 |
|---|---|
| `item/commandExecution/requestApproval`、`item/fileChange/requestApproval` | `decline` |
| `execCommandApproval`、`applyPatchApproval` | `denied` |
| `item/permissions/requestApproval` | 不授予任何权限 |
| `item/tool/requestUserInput` | 空回答 |
| `mcpServer/elicitation/request` | `cancel` |
| `item/tool/call` | 返回失败 |
| `account/chatgptAuthTokens/refresh`、`attestation/generate` | JSON-RPC 错误，Node 不持有凭证 |

挂起的请求只在内存里，随 App Server 连接断开而作废。终端里打开的会话、别的客户端发起的回合，Node 没有订阅时留给原客户端回答。

## 2. 协调 Agent 直连

### 2.1 分工

| 归属 | 内容 |
|---|---|
| 协调 Agent（Shell 完全访问） | 经 `vibeface codex` 直接调用 App Server 的任意方法；本机派发时自己开线程、发回合 |
| 运行时（Node 进程，`runtime/codex_server.rs`） | App Server 进程与 socket 的生命周期；工作登记与绑定；`thread/resume` 订阅并把进展写成事件；重启和超时对账；跨设备派发；同步、身份与网页；webhook 发件箱（第 4 节）；送决定（第 5 节） |

Node 保留 `runtime/executor.rs` 定义的多 Provider 执行器。`WorkKind::Agent(provider)` 序列化为 `codex`、`cursor`、`claude`、`pi` 或 `opencode`，`WorkKind::Task` 序列化为 `task`。Codex CLI 可以登记并直接发送回合，Node 观察与对账；其他执行器由 Node 启动相应 Provider。所有路径共用工作登记、状态机和恢复记录。

### 2.1a 用哪个 App Server

独立的 App Server 让 Node 能管理自己的运行环境和重启对账，同时保留本人 Codex 会话的归属。需要联系本人已有的线程时，Node 把消息发到持有该线程的 App Server。两个进程不能同时写同一个线程，因此复用会话需要连到原进程。

协调 Agent 通过稳定的本机入口找到 Node 正在使用的 App Server，切换配置时无需更新 Agent 的环境。向已有会话发消息前，Agent 另向 Node 查询线程归属，避免在无法确认目标时登记或发送工作。模式、socket 和连接语义见 [Codex App Server 配置](../node-protocol.md#codex-app-server-配置)。

### 2.2 薄 CLI

`vibeface codex` 直接发送 App Server 请求。CLI 命令如下。

| 命令 | 作用 |
|---|---|
| `vibeface codex call <method> [json]` | 调用名单里的任意方法，原样打印结果；`json` 用 App Server 自己的 camelCase 字段名，例如 `thread/read '{"threadId":"…"}'`，不是 Node 工具里的 `thread_id`；写方法结果不明时报错并提示先回读 |
| `vibeface codex send <thread> <text> --id ID [--model M] [--effort E] [--image PATH]...` | 带 `thread` 的 `dispatch_work`：登记工作后 `thread/resume`，回合进行中时 `turn/steer`，否则 `turn/start`；输出与 `dispatch_work` 相同 |
| `vibeface codex watch <thread>` | `thread/resume` 后逐行打印通知 |

`send` 和其他派发共用工作登记，以 `--id` 作为 `call_ref`。同一轮重试同一 ID 时，Node 回读已有工作。发送结果不明时，Node 按 `clientUserMessageId` 对账。Bot 转达本人的回答时，以回答消息的 `message_id` 作为 `--id`。入口与覆盖规则见[线程定位与回合行为](../node-protocol.md#codex-app-server-配置)。

### 2.3 派发流程

`vibeface tool dispatch_work` 在本机派发时由 CLI 进程自己连 App Server：

```mermaid
sequenceDiagram
	participant A as 协调 Agent（CLI）
	participant N as Node
	participant X as App Server
	A->>N: track_work（title、prompt、cwd、call_ref…）
	N-->>A: work_id、may_send、send_by_ms、cwd、thread_id?
	A->>X: initialize、thread/start（never、danger-full-access）
	A->>N: bind_work（report: thread）
	A->>X: turn/start（clientUserMessageId=work_id）
	A->>N: bind_work（report: turn | rejected | unknown）
	N->>X: thread/resume 订阅，观察进展
```

- `track_work` 在发送前登记。Node 校验授权，写入 `WorkDispatched` 和本机日志。只有第一次登记返回 `may_send=true`；同一 `call_ref` 的重试拿到原工作的状态，CLI 不再发送。
- 新开线程的第一次登记另带 `work_access { env, guide }`：这次工作自己的作用域（见 2.7）。CLI 把 `env` 放进 `thread/start` 的 `config.shell_environment_policy.set`，把 `guide` 作为 `developerInstructions`；它们不进 `WorkDispatched` 和工作提示词，重试和已有线程的登记不带。
- `continues` 指向原工作时，`track_work` 返回原 thread，CLI 跳过 `thread/start`。
- CLI 在 `send_by_ms`（登记后 60 秒）之后不再发送。线程在发 `turn/start` 之前绑定，绑定失败就不发送。
- `turn/start` 带 `clientUserMessageId=work_id`。回合里的 `userMessage.clientId` 证明这次发送，对账靠它，不靠“最后一个回合”。
- `model` 在接纳时解析并持久化为 `resolved`，后续 `turn/start` 使用冻结值。`effort` 和 `images`（本机图片路径或 URL）按 Provider 能力传递。
- `target_node` 是另一台设备时，Node 把任务作为签名的 `WorkDispatched`（`kind=task`）交给那台设备的协调 Agent，由它在本机直连派发。目标设备必须启用协调 Agent。
- Cursor CLI 的 Node 工具通过作用域 MCP 接入，`dispatch_work` 在 Node 进程里执行同一个 `agent_cli::dispatch`。

### 2.4 状态机

`WorkState` 删除 `WaitingApproval`。状态为 `accepted`、`starting`、`running`、`interrupting`、`finished`、`unverified`。

| 情况 | 结果 |
|---|---|
| `send_by_ms` 加 30 秒后仍是 `accepted` 或没有线程的 `starting` | `rejected`，没有回合可能开始 |
| 窗口结束后线程里找不到 `clientId=work_id` 的回合 | `rejected` |
| 找到该回合 | 按回合状态进入 `running` 或结束 |
| CLI 报告 `turn/start` 结果不明 | 立即按 `clientId` 对账一次；窗口内找不到时保持 `starting`，窗口结束再定 |
| App Server 重连 | 新 epoch，按线程和回合对账，不重发 |

### 2.5 观察和记录

Node 对每个未结束工作的线程保持 `thread/resume` 订阅（重连后自动恢复；本人自己 Codex 上的线程除外），这些线程上的服务端请求交给协调 Agent（1.2）。进展写成 `WorkProgress` 事件，手机离线后也能看到：计划更新和阶段性说明写入，同一工作两次写入至少间隔 5 秒，摘要不变时不写。事件只含计划和说明文字，不含命令、输出和 diff。

`interrupt_work` 由 Node 发 `turn/interrupt`，停止按钮不变。

### 2.6 工具

| 工具 | 运行位置 | 作用 |
|---|---|---|
| `dispatch_work` | CLI（Cursor 为 Node 回调） | 本机：登记、开线程、发回合、绑定；其他设备：交给那台设备的协调 Agent |
| `track_work`、`bind_work` | Node | `dispatch_work` 内部使用的登记和绑定 |
| `nodes`、`context`、`work_status`、`interrupt_work`、`call_lookup` | Node | 不变 |
| `work_note`、`ask_dispatcher` | Node | 只提供给被派发的工作，见 2.7 |

其余 App Server 操作（插话、读线程、模型列表、review、fork 等）都用 `vibeface codex`，Node 不再提供 `codex`、`steer_work` 这类包装工具。

Codex Bot 在 App Server 上的协调回合用 `sandboxMode=danger-full-access`、`approvalPolicy=never`，每个 `turn/start` 都带 `sandboxPolicy`；只有健康提醒开启的回合用只读沙箱（`readOnly`，`networkAccess: true`）并关闭 `web_search`。没有 `vibeface_manager` 权限配置。

### 2.7 工作自己的作用域

被派发的工作只有两个 Node 工具，经同一个 CLI 调用：

| 命令 | 作用 |
|---|---|
| `vibeface tool work_note --json '{"text":…}'` | 留一条进度说明，写成该工作的 `WorkProgress`，派发它的 Bot 和本人都能看到 |
| `vibeface tool ask_dispatcher --json '{"question":…}'` | 向派发它的 Bot 提问；立即返回，回答以后作为新消息进入这个会话 |

- 令牌沿用 Bot 轮次的令牌表和工具入口，但属于单独的权限范围：只授权这两个工具，绑定网络、会话和 `work_id`，工作结束即失效。不能派发、不能给 Bot 发消息、不能读上下文。限额见 [Node 协议参考](../node-protocol.md)。
- `ask_dispatcher` 接纳一个 `work_question` 轮给派发它的 Bot（会话由另一台设备调度时走 outbox）。Bot 能回答时用 `dispatch_work { thread: <工作的会话>, call_ref }` 把回答送回去：Codex 线程里插入正在进行的回合或新开回合；其他产品的会话要等原工作的回合结束后才接收。需要本人决定时 Bot 在聊天里问本人，不替本人批准。
- 说明文字各产品相同。Codex 的线程 Shell 环境在 `thread/start` 时固定，所以令牌和说明随线程下发一次，之后同一线程里的工作由 Node 把该线程的令牌改绑到当前工作；Claude Code、pi 每次工作一个进程，opencode 每次工作重设会话环境，说明附在工作提示词之后，续接的会话也能看到。
- 不下发的情形：Cursor（Shell 环境属于多个工作共用的进程）、本人自己 Codex 上的线程、不是由工作新开的 Codex 线程、另一台设备的 `task`（它是那台设备 Bot 的轮次，有 Bot 自己的工具），以及由 `task` 轮次或工作区任务派发的工作（它们的结果回到各自的 session，提问还到不了那里）。Node 重启后内存里的令牌作废，重启前开始的工作不再能调用这两个工具。

## 3. 网页的会话控制

网页不调用 App Server 方法，只读状态摘要。`node` 参数指向另一台设备时，Node 经成员连接转发（对方要求 `human=true`），只接受本人令牌。本人的决定经 `answer` 回答提问，见 [聊天里的提问与回答](questions-in-chat.md)。

| RPC | 作用 |
|---|---|
| `codex_state {node?}` | 返回 `{connection, threads: [{thread_id, name, status, cwd, plan, reasoning, token_usage}], rate_limits}`，不含命令、输出和 diff |

续接会话、review、fork、模型和技能管理等操作交给协调 Agent 用 `vibeface codex` 完成。

## 4. 分诊

### 4.1 采集

| 来源 | 方式 |
|---|---|
| 终端 OSC 7501（PTY 包装） | `vibeface watch -- <命令...>` 透明包装任意终端会话，解析标准 OSC 7501（Program Status Protocol）状态序列并异步上报 |
| 终端 OSC 7501（原生终端上报） | 支持 OSC 7501 的终端（如 Rex、Ghostty 脚本）调用 `vibeface report` 非阻塞上报状态 |
| App Server | 本机 App Server 报告的所有线程的 `turn/completed`（完成、失败、中断） |
| 会话扫描 | 默认关闭；显式启用后，每 5 分钟扫描 `triage.codex_sessions` 配置目录下 24 小时内修改的 `rollout-*.jsonl`，按文件记录已读偏移，读 `task_complete`、`turn_aborted` |

`vibeface watch` 与 `vibeface report` 将 OSC 7501 状态（`TerminalStatusReport`）POST 到本机 Node 的 `/api/observations/status`。该路由只在本机监听器上，只接受回环地址、没有 `Origin` 和转发头、并带所有者 bearer 的 JSON 请求：CLI 读取数据目录私有的 `local-access.json`，按其中记录的 origin 发请求并附 capability，浏览器跨站请求和读不到该目录的进程一律拒绝；同一 OS 账户的完整 Shell 不在此隔离之内。Node 对每条合法状态立即更新本机 `SessionDigest`，并将需要关注的状态转换（`blocked` → `needs_input`，`done` / `error` → `turn_end`）转为分诊观测事件入队，绝不阻塞本地终端进程。Node 第一次见到启动前就存在的 rollout 文件时从文件末尾开始读，不把历史当新事件。

Core 封装后的存储与脱敏输出格式（普通事件 schema_version 1）：

```text
{ schema_version, event_id, source, host, node, agent, event, status, session_id, turn_id,
  cwd, repo, git_branch, git_head, last_message, detail, ts_ms, test, request_id, hold }
```

外部 `/api/observations/status` 使用 `TerminalStatusReport`（包含 `session_id`、可选 `turn_id`、`cwd`、`pid`、`ts_ms`、`test` 及严格按官方 OSC 7501 规范校验的 `status: {state, kind?, progress?, id?, app?, title?, msg?}`），并拒绝携带 Core 内部封装字段（`schema_version`、`event_id`、`node`、`host`、`request_id`）的未知键。Core 用本机身份封装为 `AgentObservation`，只有 Codex App Server 已捕获的活请求才能绑定 `request_id`。

- `source`：`terminal`（OSC 7501）、`app_server` 或 `session_scan`。
- `agent`：由 OSC 7501 `app` 推断的 `codex`、`cursor`、`claude`、`pi`、`opencode` 或其他程序标识。`event`：`turn_end`、`needs_input`、`notification`。`status`：`completed`、`failed`、`interrupted` 或空。
- `event_id = sha256(node, agent, session_id, turn_key, event)` 的前 32 个十六进制字符。`turn_key` 是回合编号或本机终端状态周期序号；同一回合从终端上报、App Server 和扫描进来且携带相同 `turn_id` 时得到同一个 `event_id`，只处理一次。
- `last_message` 最多 4000 字，`detail` 最多 2000 字；OSC 7501 原始 `title` ≤ 192 字节、`msg` ≤ 2048 字节、整条序列 ≤ 4096 字节。

### 4.2 判断

判断留在协调 Agent 里，Node 不写规则。Node 只做不花 token 的确定性工作：收事件、去重、排队、按 Agent 的决定路由和投递。

- 新事件进入本机待处理队列。每 20 秒唤醒一次本机协调 Agent（有挂起的服务端请求时立即唤醒），把待处理事件（最多 20 条）交给它，新会话，带完整 Shell。每个事件附所属 Bot 的指令和最新几条笔记：会话里挂着请求的 Bot 给完整指令（一批合计 16384 字节以内，超出的和其他 Bot 一样只给前 1000 字节，`instructions_truncated` 标明），带 `request_id` 的事件另附该 Bot 派进这个会话的工作 `bot.work { work_id, title, prompt }`（`prompt` 最多 2000 字节），让它对照任务来决定。这一轮结束后，它没处理的事件直接丢弃，没回答也没提问的请求按兜底回复。不属于任何 Bot 的交互会话先由运行它的设备归给主 Bot 再入队；不再关注的和 `codex exec`、子代理等后台会话的事件不入队。`test=true` 的事件只确认收到，不入队。
- Agent 用 Shell 命令回答：
  - `vibeface triage events [--since <毫秒>]`：列出待处理事件（JSON）。
  - `vibeface triage raise --event-id <ID> --severity info|attention|urgent --question <问题> [--choice <标签>]... [--request-id <ID>]`：需要本人看，在拥有该会话的 Bot 聊天里提问。`--choice` 可重复，最多 8 个，文字回答总是可用；`--request-id` 让提问挂住该请求。
  - `vibeface requests`、`vibeface respond <request_id> '<result-json>'`：查看和回答挂起的服务端请求（1.2），也走 `/api/triage`。
  - `vibeface triage dismiss --event-id <ID>`：静默处理。
- 命令走本机监听器的 `/api/triage`，边界与 `/api/observations/status` 相同（回环、无 `Origin`、所有者 bearer 与 origin 绑定）。唤醒时 Node 把本机监听器地址放进 `VIBEFACE_TRIAGE_URL`，把本轮 attempt 放进 `VIBEFACE_TRIAGE_ATTEMPT`；私有回答控制只接受带该 attempt 的 `respond`。
- 没有配置协调 Agent 时，事件直接丢弃，不排队也不过期；服务端请求立即按兜底回复。

`raise` 和 `dismiss` 按 `event_id` 幂等，重复调用返回第一次的结果。同一 session 同一请求已有未回答的提问时，`raise` 返回原提问，这是确定性去重，不是判断。

### 4.3 出口

出口按项目选择：`config.json` 的 `triage.projects` 按 `cwd` 前缀匹配，最长前缀优先，没有匹配时用 `triage.default_outlet`。取值为 `record`（默认）和 `both`，提问总会写进聊天。

- **record**：写一条 `QuestionAsked` 事件，作用域为拥有该会话的 Bot 会话，随 DAG 同步；网页在聊天和“待处理”里显示。
- **both**：另外 HMAC 签名 POST 到 `triage.webhook_url`。请求头 `X-Vibeface-Event-Id`、`X-Vibeface-Timestamp`（Unix 秒）、`X-Vibeface-Signature: v1=<hex>`，签名为 `HMAC-SHA256(key, timestamp + "." + body)`。正文为 `{"type":"question", question_id, severity, text, choices: [{index, label}], about, bot, answer: {url, device_id, question_id}}`，`event_id` 为提问 ID；任一侧回答后，提问方 Node 再发 `{"type":"answered", question_id, text}`，`event_id` 为 `answered-<提问 ID>-<回答事件哈希前 16 位>`；并发回答被同步换成胜者时，按胜者再发一次。`schema_version` 为 1。接收方应拒绝 5 分钟以外的时间戳，并按 `event_id` 去重。发件箱存在本机 SQLite（不同步）：2xx 记为已送达；408、429 和 5xx 退避重试（10 秒起翻倍），最多 8 次后进入死信；其他 4xx 直接死信。同一 `event_id` 只入队一次。

密钥只存在数据目录的 `triage-webhook.key`（0600），不进 `config.json`、DAG、日志和诊断包。网页只能设置或清除，读不回来。

设置是本机的，只有管理设备或本机会话能改，经浏览器会话的方法调用，或在本机用 `vibeface triage settings|configure|test-webhook|create-token|revoke-token`：

| 方法 | 参数 | 返回 |
|---|---|---|
| `triage_settings` | 无 | `{default_outlet, projects, webhook_url, scan_codex_sessions, codex_sessions, webhook_secret_set, decision_url, device_id, decision_tokens: [{token_id, label, created_ms}], outbox: {pending, delivered, dead}, status: {budget: {day, used, limit, retry_at_ms, paused_reason}, pending_events, inflight_events, unknown_events}}` |
| `configure_triage` | `{default_outlet, projects: [{prefix, outlet}], webhook_url, scan_codex_sessions, codex_sessions, webhook_secret?}`；`webhook_secret` 为字符串时设置，`null` 时清除，缺省时保留 | 同 `triage_settings` |
| `test_webhook` | 无 | `{ok, status, error}`，立即发一条签名的测试事件，不进发件箱 |
| `create_decision_token` | `{label}` | `{token_id, token, label, created_ms}`，`token` 只在这里出现一次 |
| `revoke_decision_token` | `{token_id}` | `{revoked}` |

启用会话扫描前必须设置 `codex_sessions` 的绝对路径，配置示例见[部署说明](../deployment.md)。

提问经 `rpc` 读写：`questions` 返回全网未回答的提问；`answer {question_id, text, attestation}` 写该提问唯一的回答消息。形状见 [聊天里的提问与回答](questions-in-chat.md)。

## 5. 回答回到会话

回答是 Bot 聊天里的一条消息 `a-<question_id>`，每个提问只有一个。网页、Grok Bot 和重试写的都是这一条，已有不同回答时返回已有回答。普通问题的回答作为 `answer` 轮交给该 Bot（“忽略”除外，它只落成回答，不运行回合），它用 `vibeface codex send <线程> <文字> --id a-<question_id>` 转达，重试只回读。挂起请求的回答按第 3 步沿私有回答控制只应答原请求一次；挂起的审批只有“允许本次”批准，“拒绝”、“忽略”和自己写的话（含 Grok 的 `text`）都按拒绝递交，文字只作为拒绝理由留在回答里，不另发给会话。

Grok Bot 用 HTTPS 调 webhook 正文里的 `answer.url`（即 `triage_settings` 的 `decision_url`）：`POST <answer.url>`，`Authorization: Bearer <决定令牌>`，正文 `{device_id, question_id, choice?, text?}`，`choice`（选项序号）与 `text` 二选一，返回 `{question_id, answer_id, status, text}`。`forwarding.any` 的公共节点不校验令牌也不核对成员，经 iroh 的 `vibeface/decision/1` 按设备编号经 mesh 转给任一目标设备。目标 Node 用本机保存的令牌哈希校验，令牌只能调用这一个接口，不能读会话、改设置或做别的操作。令牌在网页设置里生成，只显示一次，可撤销。成员 Node 自己有公网 HTTPS 时，同一路由直接处理本机的提问，其他设备的只转给当前成员 Node，非成员目标拒绝。`answer.url` 是 `<public_url>/api/decision`；`public_url` 不是公网 HTTPS 时，改用默认 bootstrap 节点（`config/public-bootstrap.json` 的 `issuer`）在 mesh 记录里公告、且 `/api/info` 验证为该设备的网关，即 `https://node.vibeface.dev:4792/api/decision`；验证不过就仍用 `public_url`。答复带着决定令牌，所以从不改用其他设备公告的网关。令牌错误返回 401。每台 Node 同时最多处理 16 个 decision 请求，每分钟最多记 256 个来源、每来源 12 次（IPv6 按 /56 计），超出回 429，来源按 [node.md](../node.md) 的 `--trusted-proxy` 规则认定。

## 6. 终端 OSC 7501 接入

```sh
vibeface watch [--data-dir <数据目录>] [--session-id <ID>] [--app <名称>] -- <命令...>
vibeface report [--data-dir <数据目录>] --state <状态> [--kind <类型>] [--progress <0-100>] [--app <名称>] [--title <标题>] [--msg <正文>] [--dry-run]
vibeface report [--data-dir <数据目录>] --osc '<原始 OSC 7501 载荷>'
vibeface report [--data-dir <数据目录>] --test
```

`watch` 通过透明 PTY 包装任意子命令，自动响应 OSC 7501 能力探针（`ESC ] 7501 ; ? ST`），并在子进程输出状态帧、回到 shell prompt（`OSC 133;A/D`）、终端重置（`ESC c`）或退出时将状态异步上报给本机 Node；退出码原样透传子进程。`report` 供已原生支持 OSC 7501 的终端或脚本直接上报单条状态，`--dry-run` 只校验并输出将发送的 JSON 载荷，`--test` 仅向明确指定的 Node 发送探活请求。两者均不修改任何 Coding Agent 配置文件。
