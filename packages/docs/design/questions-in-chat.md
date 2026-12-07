# 聊天里的提问与回答

## 0. 用户交互

- 选项一行一个、按顺序编号，点一下就发送完整选项文字。不预选，也不把顺序当作推荐；普通决策卡可显式标注至多一个推荐项（`recommended: true`）、可选说明（`description`）和风险等级（`low` / `medium` / `high`），但审批卡禁止标注推荐项。
- 最后一行常驻单行输入框，随内容增高，写完点旁边的发送键提交；无选项时只有这一行。数字按原文字发送，Enter 和输入法确认都不发送。
- 每张卡片都有编号选项和输入行，网页和手机结构相同，卡片上没有“忽略”按钮。用户不回答卡片、直接在聊天输入框向同一目标（Bot 主聊天或同一任务；Bot 主聊天也包括没有标明目标的卡片）发新消息时，客户端在消息通过校验、即将保存时，先对该目标下每张未答卡片逐一提交一条固定文字“忽略”的回答，再保存这条消息；“新任务”消息、其他任务和其他 Bot 的卡片不受影响，问题反馈、结果反馈和任务修订等非输入框发送也不忽略卡片。“忽略”回答结果未知时留在本机待重试，消息仍照常保存，因此断线时 Bot 可能先读到消息。卡片按已回答收起并显示“已忽略”。普通问题被忽略后不为它运行 Bot 回合，Bot 在下一轮的历史里读到这条回答。只接受选项的原生请求收不到可用答案，按超时后备处理。
- 挂起的原生审批也用同一结构：编号选项是 Node 给出的“允许本次”（原请求支持时）和“拒绝”。“忽略”（含发新消息带来的忽略）和自己写的回答都拒绝这次请求，分别显示“已忽略”和“已拒绝 · <原文>”。自己写的话只是拒绝理由，留在这条回答里，不另发给会话或 Bot。卡片只在原请求支持“允许本次”时说明“只允许这一次；自己写回答或直接发新消息都算拒绝。”
- 问题正文首个非空行是具体决定，其余段落说明已知情况、影响和为什么需要本人回答；未知信息明确说明。协调 Agent 提出的普通问题（不带 `--request-id`）必须带 2 到 3 个互不相同的真实替代方案，Node 拒绝其他数量、重复选项和名为“忽略”的选项（均按去掉首尾空白比较）。挂起的非审批请求（原生提问、hook 的 continue 等）按原请求需要给选项，不限数量；协议上限仍是 8 个。
- 消息首页顶部的待处理分区是问题和确认卡片的集中位置。待处理、聊天与任务详情仍可回答同一问题。
- 发送会回答本题。普通问题让 Bot 在原 Task 或 Main 继续，挂起的原生请求走独立控制通路。已有回答先显示真实胜者，再判失效；结果未知时只查询原回答，不能换答。

## 1. 行为

- 协调 Agent 要本人拍板时，在拥有该会话的 Bot 聊天里发一条提问：问题、可选答案、所涉设备和项目。提问是会话事件，和消息一样同步。
- 本人的回答是绑定原问题的一条消息，网页和手机把它折进问题卡片。普通问题按原目标排入后续 Answer 轮。带 live request 的问题不进入被挂起 Task 的 scheduler；执行设备从私有控制队列递交给原请求，避免等原 Task 释放槽位形成死锁。
- 允许本次和拒绝仅来自真实请求支持的动作。Node 绑定原问题和唯一答案、请求、会话、turn、transport generation 及权限版本。基础审批直接构造原生响应。文字题使用捕获配置的独立 Coordination session，按原题型校验后只发送一次，不恢复 Main 或 Task 原生会话。只有带 Node 动作的“允许本次”能批准；“忽略”和自由文字都按拒绝递交，未知结果不重放。
- 每个问题只有一个回答 ID，由问题 ID 派生。网页、Grok 或重试写的回答都是这一个 ID，所以“已回答”是一个事实。普通问题只排一次后续轮，live 请求只保存一项控制。两端同时写下不同文字时 rank 小者胜，输方把自己的回答换成“已由另一端回答：<胜者文字>”，不让它悄悄消失。回答的 `author` 不是本设备时（另一台设备签名的回答，或 Grok 经入口电脑写下的回答），网页和手机也显示“已由另一端回答”，卡片重新挂载后不丢；只有输掉竞争时才用警告样式。
- Grok 经现有 webhook 发件箱收到同一个问题，经现有 `POST /api/decision` 回答，落成聊天里的同一条回答。挂起的审批同样只认“允许本次”的选项序号为批准；Grok 的 `text`（含“忽略”）都按拒绝递交，文字只留在回答里。任一侧回答后，提问方 Node 再经发件箱通知 Grok 已回答。
- 消息首页的待处理分区列出全部会话里未回答的问题，可以就地回答，并能跳到对应聊天。
- 待处理分区的“全部忽略”和聊天里两张以上待答卡片时出现的同名操作，对列出的每个问题逐一提交“忽略”回答，每条回答各自签名、各自对账。其中仍被 Node 挂起的请求照单卡“忽略”处理：审批被拒绝，其他请求能接收文字时收到这句话，否则按后备处理。确认前写明其中审批的数量；所列问题变化后需要重新确认。对一张原请求已不在提问 Node 上等待的卡片提交“忽略”，会把它关闭为“已失效”并返回 `closed`，重试读回同一结果；其他回答仍被拒绝并可重试，因为断线期间丢失的请求会重新出现。请求在关闭后再次出现时仍绑定这张已关闭的卡片并立即按后备处理。经 `POST /api/decision` 的回答不关闭卡片。被忽略的普通问题不计入“没等到回复”的消息。
- 聊天未读数只统计仍在等待且本设备未读的问题：在聊天里看到卡片即标记其提醒已读，Bot 头像仍显示在等本人决定。待处理分区有其他更新时出现的“全部已读”同时标记所列问题的提醒。

## 2. 会话归属

Codex 线程或 Claude Code 会话（统称 session）属于某个 Bot，只有两种已记录的事实：

1. 工作记录：`WorkProgress { thread_id }` 由目标设备写入工作所在会话。派发即归属，不新增字段。App Server 的请求可能先于这条记录到达，所以运行它的设备在记录写入前以本机工作已绑定的线程为准。
2. 归属：`SessionAttributed` 事件，写入接手 Bot 的会话。只有运行该 session 的设备能写，签名形状要求 `node` 等于作者。

`vibeface codex send` 是 Bot 在本聊天里登记的工作，`WorkDispatched.thread` 记下目标线程；它和其他工作一样经 `WorkProgress` 归属。

两者都投影到 `session_owners`，主键 `(network_id, node, session_id)`。有 `SessionAttributed` 时 rank 最大的一条为准（后来的交接胜出），否则工作记录里 rank 最小者胜。没有归属的 session 是“外来会话”。

外来会话：

- 只看用户在用的会话。Codex rollout 首行 `session_meta` 的 `source` 为 `exec`/`mcp`、`source` 是子代理对象或 `originator` 以 `_exec` 结尾时跳过；App Server 的 `thread/started` 按同样规则记下后台线程；hook 进程按 rollout 首行（Codex）或 `CLAUDE_CODE_ENTRYPOINT=sdk-*`（Claude）在发出前跳过。普通 Stop 事件照常进分诊。
- 第一个事件到来时，运行它的 Node 直接把它归给主 Bot，写一次 `SessionAttributed`，不提问。归属已存在（含不再关注）就不再写，所以重复事件、重启和同步都不会再写；所属 Bot 被删除后，它名下的会话（含不再关注的）读取时视为无主，下一个事件到来时同样归给当时的主 Bot、只写一次，不在删除时批量改写；之后按普通归属路由，App Server 请求交给该 Bot 处理。没有 Bot 时事件丢弃，请求立即按方法兜底。
- 协调 Agent 自己的线程登记在 `coordination_threads`，永不清理，不会被归属。
- 交接由 Bot 自己判断，网页和手机都不做手动路由。Bot 每轮的 `bot.sessions` 列出它名下的会话（设备、会话 ID、版本、项目、摘要、是否还在关注），按最新优先截在 3000 字节内，省略条数记在 `sessions_omitted`。它用工具 `hand_over_session` 转给另一个 Bot（写新的 `SessionAttributed`），或不再关注（写 `SessionMuted`）。只有会话当前所属的 Bot 能操作，且要带上它看到的版本；运行该会话的设备在同一事务里核对归属和版本再写，不在本机时经节点间 RPC `hand_over_session` 转过去。请求的状态已成立时不写，所以重试只读回；结果未知时用同样的参数再调一次即对账。版本已变（例如对方已把会话转回来）时不写，错误里给出当前版本，所以两个 Bot 来回交接时过期的重试不会再写一次。
- 不再关注后该会话的事件在分诊前丢弃，不进待处理。它仍在原 Bot 名下，主 Bot 不会重新认领，原 Bot 被删除时除外；原 Bot 转给某个 Bot，或转给自己（重新关注）即恢复。
- 协调规则写在 Bot 的固定提示词里：无主会话归主 Bot；会话属于另一个 Bot 的领域时，先用 `message_bot` 商量，对方同意后再转；其他 Bot 的消息是同事的请求，不是本人授权；转走后不再处理该会话。
- `conversation.sessions` 仍向 Bot 和审计读取提供项目、摘要和是否关注；网页聊天不再把全部归属会话插进消息时间线，新的 `SessionAttributed` 通过提醒入口跳回所属 Bot。没有转交按钮。
- 不再关注存成 DAG 事件而不是本机表：归属本身是全网同步的事实，任一设备的 Bot 和网页都看到同一状态，重启和重建投影后仍在，也和归属一样只由运行设备写。

主 Bot：

- 每个个人网络一个，由用户在 Bot 页“设为主 Bot”选定，是同步的设置。未选或所选 Bot 已不存在时，用最早创建的 Bot。
- 外来会话直接归主 Bot。换主 Bot 后，下一个外来会话归新主 Bot，已归属的不变。

## 3. 数据形状

```text
const BOTS_SCOPE = "bots" // 网络级的 Bot 设置

PrimaryBotSet {                 // 写在 BOTS_SCOPE，须本人签名
	conversation_id: ScopeId,         // 主 Bot 的会话
}

Subject {                             // 问题所涉的设备、项目和 session
	node: DeviceId,                   // 运行该 session 的设备
	agent: Option<Provider>,          // codex | cursor | claude | pi | opencode；问的是该设备自身设置时为空
	session_id: String,               // Codex thread ID 或 Claude session ID
	cwd: String,                      // "workspace-N/…"：该设备第 N 个可用文件夹（roots，从 1 数）下的相对路径，不在任何文件夹下时为 "workspace"；网页和手机按该设备公开的 roots 还原成文件夹名
	summary: String,                  // 一行，session 最近在说什么
	request_id: Option<String>,       // 该设备上挂起的 App Server 请求
}

Choice {
	label: String,                    // 1-120 字符，同一问题内唯一
	action: Option<QuestionAction>,   // 可信原请求生成的 allow_once 或 deny；普通选项为空
	description: Option<String>,      // 可选依据或影响说明，1-240 字符
	recommended: bool,                // 普通决策卡至多 1 项为 true；审批卡恒为 false
	risk: Option<ChoiceRisk>,         // 可选 low | medium | high
}

QuestionAsked {                       // 写在拥有该 session 的 Bot 会话
	question_id: String,              // "q-" + digest(node, event_id)
	target: Option<InputTarget>,       // 已核验的原 Main、Task、Work 或 Routine；未知保持空
	severity: Severity,               // info | attention | urgent
	text: String,                     // 问题本身，≤1024 字节
	choices: Vec<Choice>,             // ≤8；普通问题可用文字回答，原生审批只接受绑定的真实动作
	about: Subject,
	attention: AttentionRequest,
}

AttentionRequest {
	kind: AttentionKind,             // question | approval | browser_takeover
	device_id: Option<DeviceId>,      // 非空时必须等于 about.node；browser_takeover 必须提供
}

MessagePosted {                       // 现有事件，新增一个字段
	...,
	answers: Option<String>,          // 仅 role=user：所答问题；此时 message_id 必须等于 "a-" + question_id
}

SessionAttributed {                   // 写在接手 Bot 的会话 scope；rank 最大者为准
	node: DeviceId,
	agent: Provider,
	session_id: String,
	cwd: String,
	summary: String,
}

SessionMuted {                        // 写在当前接手 Bot 的会话 scope：不再关注
	node: DeviceId,
	session_id: String,
}

QuestionClosed {                      // 提问设备写在问题所在会话：挂起的请求已消失、答案无处可送；已有回答仍以回答为准
	question_id: String,
	reason: CloseReason,              // request_lost
}
```

签名规则：网页回答须本人设备签名。Grok 经已验证的 decision token 回答，由入口 Node 保存同一答案及私有授权绑定。普通无签名消息不能进入本人控制通路。普通问题后续轮的触发类型为 `answer`，保持原目标且不提供改设置工具；live request 的答案不用 Answer job。

投影：

| 表 | 主键 | 规则 |
|---|---|---|
| `questions` | `(network_id, question_id)` | rank 最小者胜；存会话 ID、事件体、作者、时间和 `closed` |
| `messages.answers` | 新列，索引 `(network_id, answers)` | 回答即消息；同 ID 先到者胜 |
| `session_owners` | `(network_id, node, session_id)` | 来自 `WorkProgress.thread_id`（rank 最小者胜）与 `SessionAttributed`（rank 最大者胜，覆盖工作记录）；`muted` 由同一 Bot 会话里 rank 更大的 `SessionMuted` 置位，新的 `SessionAttributed` 清除 |

未回答 = `questions` 左连接 `messages.answers` 为空且 `closed` 为空。不另设“已回答”状态；提问设备可用 `QuestionClosed` 关闭已无法送达的问题。

主 Bot 不建表，也不改数据纪元。读取时取 `BOTS_SCOPE` 里 rank 最大的 `PrimaryBotSet`，所指 Bot 仍在则用它，否则用最早创建的 Bot。旧版本 Node 不认识这个事件，升级前会拒收。

删除：`AttentionRaised`、`AttentionResolved`、`AlertResolution`、`ChoiceLabel`、`ATTENTION_SCOPE`，表 `alerts`、`alert_resolutions`、`triage_cards`、`triage_matters`、`decision_journal`，`runtime/decision.rs`，RPC `alerts`、`resolve_alert`、`send_decision`，以及 matter 合并窗口。

## 4. 接口

Agent 侧（CLI → `/api/triage`）：

- `vibeface triage raise --event-id ID --severity S --question TEXT [--choice LABEL | --choice-json JSON]... [--recommended LABEL_OR_INDEX] [--request-id R] [--attention-kind question|approval|browser-takeover]`：写入拥有该 session 的 Bot 会话。不带 `--request-id` 时必须给 2 到 3 个互不相同、不叫“忽略”的选项；支持通过 `--choice-json` 或 `--recommended` 传入结构化说明、风险和至多一个推荐项；挂起的审批忽略 `--choice` 与推荐标记，改用 Node 的“允许本次”和“拒绝”。同一 session 同一请求已有未答问题时返回原问题。需要本人在事件设备的浏览器继续操作时指定 `browser-takeover`；不传时根据挂起请求推断提问或审批。卡片类型不授予操作权限，也不能改变接管设备。带 `--request-id` 时请求挂起到回答为止，回答沿独立私有控制递交原请求；失效 transport 和未知发送结果不自动重放。
- `vibeface triage dismiss --event-id ID`：不变。
- `vibeface respond REQUEST_ID RESULT_JSON [--node DEVICE]`：不带 attempt 的回答（本机或经 `--node` 转发到持有请求的设备）只能回答仍在待处理队列、未被认领、且没有已提问 `question_id` 的请求，首个回答生效，之后只读回；带 `VIBEFACE_TRIAGE_ATTEMPT` 的回答只用于该 attempt 领取的私有回答控制。本机 Node 地址参数为 `--node-url`。
- 协调工具 `hand_over_session { node, session_id, version, to? | stop_following? }`：Bot 把名下的会话转给 `to`（Bot 的会话 ID 或名称），或不再关注；`version` 是 `bot.sessions` 里的版本，即最后改动归属的事件 hash 前 16 位。返回 `{node, session_id, conversation_id, muted, version, changed}`，状态已成立时 `changed = false`、不写事件；版本已变时拒绝。

用户侧 RPC：

- `questions`：全网未回答问题，含所属会话与 Bot 名。
- `dismiss_question { conversation_id, question_id, attestation }`：只为普通未回答问题写入待处理的私有列表回执；回执按网络、会话和问题 ID 区分并同步到其他设备，不能回答、关闭或改变聊天。
- `answer { question_id, text, attestation }`：写回答消息。普通问题按原目标准入 Answer 轮或转交调度 Node；挂起的原生请求走独立控制队列，基础审批不新建普通 Answer 轮。同一问题已有不同回答时返回已有回答，`status = "already_answered"`。
- `conversation` 快照新增 `questions`（含回答）和 `sessions`（归给本 Bot 的外来会话 `{node, agent, session_id, cwd, summary, muted, created_at_ms}`）。
- `bots` 返回 `primary`，即主 Bot 的会话 ID，没有 Bot 时为 `null`。
- `set_primary_bot { conversation_id, attestation }`：本人选定主 Bot，签名事件体为 `{"type":"primary_bot_set", conversation_id}`，scope 为 `bots`。

Grok 侧：

- webhook 事件 `{"type":"question", question_id, severity, text, choices[{index,label}], about, bot, answer:{url, device_id, question_id}}` 和 `{"type":"answered", question_id, text}`，`event_id` 分别为问题 ID 与 `answered-<问题 ID>-<回答事件哈希前 16 位>`。两端同时回答时 rank 小者胜，同步把输方本机的回答换成胜者；提问方 Node 按新的回答再发一次 `answered`，未送出的旧 `answered` 撤下。接收方以同一 `question_id` 最后收到的为准。
- `POST /api/decision { device_id, question_id, choice | text }`：返回 `{question_id, answer_id, status: "answered" | "already_answered", text}`。重试同一请求只读回。`forwarding.any` 的公共节点不核对成员，把请求转给 `device_id`；成员 Node 处理自己的会话，其余只转给当前成员 Node，非成员目标拒绝，token 只由目标核验。每台 Node 同时最多处理 16 个 decision 请求，每分钟最多记 256 个来源、每来源 12 次（IPv6 按 /56 计），超出回 429。回答落成消息后的私有回答控制与其他分诊轮共用 `daily_decision_limit`，每次领取占一次额度。

Bot 一轮的输入：`trigger.event` 是回答消息，另附 `trigger.question`（问题全文、选项和 Subject），说明它回答哪个问题。提示要求 Bot 用回答消息的 `message_id` 作为 `vibeface codex send --id`。会话在本人自己的 Codex 上时，配置了它的 App Server socket 才能送达，否则 Bot 告诉本人没有送达并给出原文。这次发送是这一轮的工作，同一轮重试只读回；回合结束后结果作为 `work_result` 轮回到 Bot。
