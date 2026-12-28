# Node 协议参考

协议版本为 `1`，数据格式 `data_epoch=1`，Core 和 delivery 数据库的 `user_version=1`。写入状态及共享工作区的传输类型见 `crates/protocol`，成员与恢复记录见 `crates/secure/src/membership.rs`，Core 的签名业务事件见 `apps/core/src/model.rs`。本文描述本机配置、HTTP 与浏览器通道、业务 RPC、调度、工作、事件 DAG、写入保护和 Node 之间的 iroh 传输。同一个人网络中的所有 Node 必须使用当前格式。`data-epoch.json` 检查本机目录，未知协议字段和旧格式会被拒绝。程序不迁移或清空旧数据。

## 身份与数据范围

`network_id` 是个人网络根 Ed25519 公钥，`device_id` 是设备 Ed25519 公钥本身，均编码为 64 个小写十六进制字符。Node 的 `device_id` 同时是它的 iroh `EndpointId`。地址不参与身份计算。

个人网络使用 `NetworkState { genesis, checkpoints, events }`，保留所有根 checkpoint 和各 epoch 的管理事件，两份状态在 checkpoint 链兼容时的合并是并集；同一 epoch 出现两个不同 checkpoint 时合并失败，本机状态不变。根身份签署初始 `Genesis`，其中包含根公钥及初始 Node、客户端成员。每个 `RootCheckpoint` 带下一把恢复密钥 `recovery_key`，由上一把签名，第一把是根密钥。恢复私钥只在加密恢复文件里，Node 不持有。

`Member` 包含 `device_id`、`kind`、`name` 和 `manage`，没有角色。`kind` 为 `node` 或 `client`。任何管理设备都能授予或撤销成员，并可把 `manage` 授予新的客户端成员，或用一条新的 `grant` 改变已加入设备的 `name`（电脑、浏览器或手机）或客户端的 `manage`，`kind` 不变。客户端成员不需要管理权限也能撤销自己（`issuer` 与被撤销设备相同），不能撤销其他设备；Node 成员不能撤销自己。取消管理或撤销都不能让网络失去最后一台管理设备，权限变化后该设备的订阅会断开重连以取得新权限；Node 成员不能持有管理权限。Node 不分类型：加入个人网络的 Node 承担网页、同步、调度和执行，`network` 决定它是否另外运行 relay、是否加入全网；不加入任何个人网络、只按配置提供 relay 和浏览器转发的 Node 称为公共节点。任何 Node 都可显式启用独立的文件交付服务，服务权限不改变成员关系。

管理事件含 `version`、`network_id`、`epoch`、`parents`、`issuer`、`action` 和 `signature`。授权动作为 `grant`，撤销动作为 `revoke`，撤销带 `cutoff_seq` 和 `cutoff_hash`，即发起撤销时所连 Node 上该设备主分支的头，设备没写过时为 `0` 和 `null`。被撤销设备只有不超过这个上限的事件计入投影，超出的仍可入库但不计入。并发的授予与撤销冲突时撤销优先。管理事件签发者有没有权限，按该事件因果祖先里的授权投影判定，不看最终目录。一台设备被撤销后，只有撤销事件因果祖先里它已签的管理事件计入；不在祖先里的事件，包括 `parents` 或签名时间写在撤销之前的授权，以及由这些授权派生的成员和管理权限，一律不计入，事件本身仍保留在历史里。客户端的管理权被取消时同理，只有之后因果上重新授予才恢复。互相撤销或派生成环而无法确定的权限按无权处理；同一设备被并发授予不同权限时取较窄的一份。根恢复由当前恢复密钥签名、epoch 加一的 checkpoint 建立新授权并换恢复密钥；`directory` 为空的 checkpoint 只换恢复密钥，目录沿用上一 epoch，立即生效；checkpoint 的 `retired` 列出没有保留的设备及其最终上限，旧 epoch 的事件不能放宽当前上限。

换目录的 checkpoint 带签名时间 `issued_at_ms` 和 `heads`（签名时恢复密钥所在 epoch 的管理事件 heads，rotation 为空），默认从这时起等 48 小时（`RECOVERY_DELAY_MS`）生效，之前视图仍是原目录，`pending` 给出它的哈希、`effective_at_ms` 和待生效成员。等待期内，原目录里的管理设备可以在原 epoch 签 `approve` 立即确认或签 `veto` 拦截。立即确认的事件是 `{"type":"approve","checkpoint":<checkpoint 哈希>,"at_ms":<签名时间>}`，只能由当前管理设备针对当前 `pending` 生成，并且 `at_ms` 必须早于自然生效时间；它的因果祖先须包含 checkpoint 的全部 `heads`。确认事件到达后，Node 在 `at_ms` 到达时按同一事件 DAG 投影新目录。时钟落后的 Node 将 `pending.effective_at_ms` 提前到最早合法确认时间，让已有恢复定时器在该时刻重新安装目录。管理设备也可以签 `veto`：`{"type":"veto","checkpoint":<checkpoint 哈希>,"at_ms":<签名时间>}`。否决优先于确认，算不算数只看它自己和它的因果祖先，之后到达的事件改变不了：因果祖先须包含该 checkpoint 的全部 `heads`，签发者在这些祖先里是管理设备且未被撤销（否则整份状态无效），`at_ms` 早于生效时刻；目标不符或祖先不全的否决不起作用。所以改写 `parents` 绕不过找回前的撤销，而先否决、后被撤销的设备，否决仍然有效。`heads` 含本机没有的事件的 checkpoint 不生效，`recover` 直接拒绝（`this recovery rests on device changes this Node has not received; sync it first`），同步合并时它保持等待，补齐事件后再按签名时间判定。同一把恢复密钥在找回生效前签出的 rotation（`issued_at_ms` 早于该找回的生效时刻）也会让它作废，换恢复密码不受等待中的找回阻塞。被否决或被 rotation 取代的 checkpoint 及建在它上面的 checkpoint 作废，哈希列入视图的 `stopped`，原目录继续有效。同一把恢复密钥只能出现一次；一把密钥再签时，此前签的每个找回要么有合法否决，要么被这次 rotation 取代，否则整份状态无效。最多 64 个未被否决的 checkpoint。生效不是终局：生效目录是签名记录和墙钟的纯函数，Node 不拒绝任何合法历史。窗口内签的否决或确认（或倒签到窗口内的 rotation）晚到时，所有 Node 按签名时间收敛；否决晚到时可将已按墙钟或确认翻转的 Node 回到旧目录。回滚前，它可能短暂按新目录放行。所以翻转时不往共享日志写不可撤回的记录：找回移出的 Node 上未完成的工作不记为待确认，它超出上限的写入只是在投影里不计入，回滚后重新计入；只有管理设备签名的 `revoke` 才把被移除设备的工作记为待确认（`unverified`）。作废邀请、`identity_meta.recovery_since`（首次见到某把密钥生效的时间，只用于展示）和地址簿清理都是本机可重做的。认为对方已被移除的 Node 仍接受对方推来的成员状态，所以被找回移出、又因否决回到目录的 Node 也能收敛。未被移除的被偷管理设备可以随时拦下找回或确认找回（含补签迟到否决），这个限制早已存在，补救是先移除它再找回；移除后它签出的管理事件，包括倒签到撤销之前的授权及由此派生的身份，都不计入（见上文）。曾考虑过的方案：生效即终局会让休眠错过窗口的 Node 拒绝否决、永久分叉；成员时钟会让丢失的 Node 永远拦住找回，且两台都过期的 Node 互相交换后仍会分叉；否决按 epoch 最终投影计数会让事后撤销否决人立即复活找回。视图的 `epoch` 是生效的 epoch。`attestation` 的签名设备须在任一 epoch 做过客户端。

一个数据目录只属于一个个人网络，一个 Node 进程只服务一个网络。成员关系、项目和会话不发布到公共目录。签名地址记录只在个人网络内传播；`network.mesh.enabled`（`init` 默认开启）另向[全网](#全网)公开本 Node 的设备编号、直连地址、home relay 和角色。

## 本机配置

`config.json` 由 `init` 生成。网页通过加密客户端通道修改 `manager`、`roots`、`providers` 和 `bins` 后，新操作立即读取；其他字段手动修改后重启生效。字段名固定，不接受未知字段。

| 字段 | 含义 |
|---|---|
| `listen` | HTTP 监听地址，默认 `127.0.0.1:4790`，决定可接入的网卡；iroh 默认在同一端口号上监听 UDP |
| `local_listen` | 本机会话的固定回环地址，默认 `127.0.0.1:4791`，让本机 origin 和浏览器存储跨重启不变 |
| `public_url` | 本 Node 的网页 origin，公网为 HTTPS；网页开启时作为地址记录的 `gateway_url` |
| `tls` | 默认 `false`；`true` 时 `listen` 只接受 TLS，使用数据目录里的证书链 `tls-cert.pem` 和私钥 `tls-key.pem`，`init --tls` 先为 `public_url` 的主机名或 IP 写一对自签占位，部署方可换成 CA 签发的一对，文件变化后不重启即重新加载；要求 HTTPS 的 `public_url` |
| `allowed_origins` | 额外允许的浏览器 origin 数组，默认空；`init --allowed-origin` 可重复指定 |
| `allow_insecure_lan` | 明确允许可信 LAN 上的明文 HTTP |
| `local_auto_access` | 默认 `true`，通过独立回环入口和本机凭据建立受限本机会话 |
| `web_enabled` | 是否提供网页和浏览器访问，默认 `true`。启动时 `--no-web` 只关闭本次进程的浏览器访问 |
| `roots` | 本机 Agent 和工作可选择的绝对项目目录 |
| `network` | iroh 传输、relay 和全网设置，见下表 |
| `forwarding` | 浏览器转发：`any` 默认 `false`，只转发给本网络的 Node，`true` 时转发给任何设备（`--forward-any`）；`sessions` 是同时转发的会话数，默认 256（`--forward-sessions`）；`queue` 是排队数，默认 0（`--forward-queue`），两者之和不超过 256；`rate` 是每个会话双向合计每秒的字节数，省略时不限（`--forward-rate`）；`per_ip` 是同一浏览器地址（IPv6 按 /56 计）在 `listen` 上同时保持的 `/api/client` 连接数，含目标为本 Node 的会话，省略时不限（`--forward-per-ip`）；`trusted_proxies` 是自建反代的地址，只有来自它们的连接才按单个 `X-Real-IP` 认定浏览器地址（`--trusted-proxy`），浏览器直连的 Node（如官方公共节点）不设 |
| `manager` | 本机管理配置。共享 Bot 使用各自的资料选择回复代理，执行时使用指定电脑的 `providers.execution`。 |
| `providers.execution` | 已启用代理的列表，默认空。共享 Bot 和工单使用 `codex`、`claude` 或 `antigravity`。`providers.execution_models` 为各代理设置本机默认模型。 |
| `providers.codex_app_server` | 本机 App Server 连接设置，见 [Codex App Server 配置](#codex-app-server-配置)。 |
| `bins` | 本机各代理的可执行程序路径。后台服务建议使用绝对路径。 |
| `timeout_secs` | 调用超时设置，默认 600 秒。 |
| `daily_decision_limit` | 本机管理决策额度设置，默认 20。 |

`network` 的字段：

| 字段 | `init` 参数 | 含义 |
|---|---|---|
| `bind` | 无 | iroh 的 UDP 地址；省略时在 `listen` 端口上绑定 IPv4 与 IPv6 通配地址，IPv6 失败不阻止启动 |
| `relays` | `--relay URL`、`--relay-token URL=FILE` | 额外使用的 relay `[{url, token?}]`，最多 16 个；`token` 是该 relay 向个人网络以外的设备要求的令牌 |
| `relay_listen` | `--relay-listen ADDR` | 本 Node 运行 TCP relay 的地址 |
| `relay_url` | `--relay-url URL` | 其他设备访问本 relay 的 URL，默认 `http://<relay_listen>` |
| `relay_operator_token` | `--relay-operator-token FILE` | 个人网络以外的设备出示后可用本 relay 的令牌，64 个十六进制字符 |
| `relay_open` | `--relay-open` | 本 relay 接纳任何设备，默认 `false` |
| `relay_rate` | `--relay-rate BYTES` | relay 每秒从每个连接读取的字节数，省略时不限 |
| `relay_max_clients` | `--relay-max-clients N` | relay 同时保持的个人网络以外的连接数，本 Node 和成员 Node 不计，省略时不限 |
| `relay_max_clients_per_ip` | `--relay-max-clients-per-ip N` | 同一 IPv4 地址或 IPv6 /56 同时保持的 TCP 连接数，含成员，省略时不限 |
| `relay_blocked` | 无 | relay 拒绝的设备编号 |
| `mesh` | `--no-mesh`、`--mesh-network NAME`、`--bootstrap URL` | `{enabled, network, bootstrap, allow_private}`，见[全网](#全网)。省略时关闭；`init` 和首次直接启动写 `enabled: true`、`network: "vibeface"` 和官方 bootstrap 节点 |

iroh 默认开启路由器端口映射；配置了 `network.bind` 时关闭，不发布未配置的路由器地址。`relay_url`、`relay_operator_token`、`relay_open`、`relay_rate`、`relay_max_clients`、`relay_max_clients_per_ip` 和 `relay_blocked` 要求 `relay_listen`；`relay_open` 要求 `relay_rate` 和 `relay_max_clients`，且不能有 `relay_operator_token`；relay 监听通配地址时必须给 `relay_url`。`network.mesh.bootstrap` 最多 16 个，同一设备只列一次；给了 `--bootstrap` 或换了 `--mesh-network` 时不再带官方 bootstrap 节点。

### Codex App Server 配置

本机配置中保留 `providers.codex_app_server.mode` 和 `socket`。显式选择 `system` 时，启用 Codex 需指定绝对 socket 路径。默认模式不会启动专用 App Server。共享 Bot 和工单通过 [单次执行器](../../apps/core/src/runtime/ticket_runner.rs) 调用 Codex CLI。对话保存在个人网络中，不能靠修改 socket 接管其他终端的线程。

## 数据目录

| 文件 | 内容 |
|---|---|
| `identity.json` | 设备私钥，0600 |
| `config.json` | 本机配置，0600 |
| `data-epoch.json` | `{"data_epoch":1}`，程序拒绝其他 epoch |
| `node.sqlite3` | 成员目录、签名日志、投影和本机表，`user_version=1` |
| `bootstrap.json` | 建网前的一次性本机 capability |
| `local-sessions.json` | 本机会话的 cookie 摘要 |
| `local-access.json` | 本机 HTTP 所有者凭据 `{origin, node_id, capability}`，0600，Node 每次启动重新生成；`vibeface` 命令和桌面应用读取它证明所属 OS 账户，用于 `/api/local/setup`、`/api/local/launch`、`/api/observations/status`、`/api/triage` 和 `/api/log` |
| `update.json` | 更新策略（渠道、是否自动、安装根目录），0600，不进入共享记录 |
| `update-pending.json` | 一次更新激活的 journal（前后版本、可选快照路径、阶段与是否强制重置）；确认成功后删除，失败时保留并要求再次 `update apply`，它存在时不清理任何快照 |
| `delivery-settings.json` | 可选文件交付设置，与 `config.json` 分开 |
| `delivery-wallet.json` | 独立加密 EVM 钱包，0600，不包含接收密钥 |
| `delivery/service.sqlite3` | 订单、接收密钥、证明任务、续传偏移、nonce 和签名交易账本；`user_version=1`，只初始化空库，不进入共享 DAG |
| `delivery/objects/`、`delivery/private/` | 交付对象与本机私密材料，目录 0700、文件 0600；完整恢复需保留整个 `delivery/` |
| `join.json` | `vibeface join` 或本机网页进行中的加入请求，重试时沿用同一请求 |
| `providers/codex/local-login.json` | 首次导入的私有 auth.json 摘要标记，不含认证值；用户独立修改该文件后不再借用本机登录 |
| `providers/codex/local-login-access.json` | Node 专属 Codex 访问令牌快照，0600，不含源刷新令牌；后续更新不写入 CLI 的 auth.json |
| `ticket-logs/<ticket_id>.jsonl` | 执行节点本机的工单日志，按需读取。 |
| `node.log`、`node.log.1`…`node.log.4` | Node 日志，JSON lines，0600，8 MiB 轮转，共保留 5 个 |
| `service.*.log`、`update.*.log` | macOS 服务和更新器的标准输出与错误 |

这张表说明各文件的用途和私密程度，不是备份白名单：`node.sqlite3` 以 WAL 模式运行，去重、待补依赖和投影状态都在数据库文件里，备份须在停止 Node 后复制整个目录。

运行中的 Node 独占数据目录并通过受保护的维护通道提供状态与加入操作。`join --json --no-wait -` 从标准输入接收邀请。保留回执中的 `device_id` 和 `join_id`，通过 `client --json node-join-status` 查询同一申请。使用 `--code-output` 将短码写到新的私有文件。独立客户端的申请保存在自己的客户端目录，用 `client --json enroll --resume --no-wait` 继续。详见[自动安装与组网](agent-setup.md)。

## HTTP 与客户端通道

允许的浏览器入口由 `public_url`、`allowed_origins`、本机 HTTP 别名，以及地址簿中未撤销成员 Node 的 `gateway_url` 组成。本机别名为 `127.0.0.1`、`localhost`、`0.0.0.0`，端口使用 `listen` 的端口。允许入口不会改变监听网卡或开放防火墙。

显式入口是不含路径、查询参数或凭证的完整 HTTP 或 HTTPS origin。非本机 HTTP 入口需要 `allow_insecure_lan`。同一主机和端口不能同时配置两个 scheme。HTTP 检查 Host，带 Origin 时必须匹配该 Host 对应的同一入口；只有 `/api/client` 和 `GET /api/info` 接受任一允许入口的跨源请求，`/api/info` 对带 Origin 的请求回 `Access-Control-Allow-Origin`，所以官方页面能读取公共节点的设备编号。普通 HTTP 正文上限为 2 MiB，自定义工具回调上限为 1 MiB。

| 路径 | 方法 | 用途 |
| --- | --- | --- |
| `/`、`/assets/*` | GET | App 静态网页客户端；`/assets/` 下为带哈希的不可变资源 |
| `/sw.js`、`/manifest.webmanifest`、`/icon.svg` | GET | 离线应用外壳和 PWA 清单，`no-cache` |
| `/vibeface_secure.js`、`/vibeface_secure_bg.wasm` | GET | 同一 Rust 密码学实现的浏览器构建 |
| `/api/info` | GET | `device_id` 和 `version`；允许入口可跨源读取 |
| `/api/local/setup` | POST | 本机状态与所有者材料：所有者进程凭 `local-access.json` 的 bearer 读取一次性初始化邀请、当前入口和本机启动 token，匿名本机网页只得到状态；`forwarding.any` 的公共节点回 404 |
| `/api/client` | GET，WebSocket upgrade | 浏览器网关 |
| `/api/decision` | POST | 决定令牌回答提问 `{device_id, question_id, choice \| text}`，`Authorization: Bearer <令牌>`；目标是本机时核验令牌并回答，`forwarding.any` 的公共节点不核对成员、经 `vibeface/decision/1` 转给目标，成员 Node 只转给当前成员 Node；每台 Node 同时最多 16 个、每分钟 256 个来源、每来源 12 次（IPv6 按 /56 计），超出回 429，来源按 `forwarding.trusted_proxies` 认定 |
| `/sdk.v1.SdkCustomToolCallbackService/CallCustomTool` | POST | 只在独立的回环工具端口上提供；`vibeface tool` 发 `{toolName, args, agentId}`，回 `{result}`；按当前 attempt bearer 授权，`agentId` 不授予权限 |
| `/mcp` | POST | 只在同一私有回环工具端口提供的无状态 Streamable HTTP MCP；initialize、tools/list、tools/call 均验证当前 attempt bearer，调用同一 Runtime.tool 与 call_ref 去重路径 |

网站不提供用户名密码注册或明文业务 RPC。`/api/local/setup` 要求正文为 `{}`，实际 TCP 来源为 loopback，Host 为字面 localhost 或 loopback 地址，Origin 与该入口完整一致，且不带 `Forwarded`、`X-Forwarded-*` 或 `X-Real-IP`。所有者身份另由 `Authorization: Bearer <capability>` 证明：capability 连同 `origin`、`node_id` 记在数据目录私有的 `local-access.json`，Node 每次启动重新生成，只有能读该目录的 OS 账户进程拿得到，回环连接本身不证明账户；`vibeface` 命令和桌面应用经 Core 的 `local_setup` 控制请求读取它并代为调用。未初始化时所有者得到 `{ kind: "uninitialized", invitation: { url, device_id, capability } }`，匿名请求得到 `{ kind: "owner_required", initialized: false }`，本机网页只能用 `vibeface access` 打印的链接随 fragment 带来的邀请；已有网络时两者都得到 `{ kind: "initialized", entry, removed, local_launch? }`，`removed` 表示这台电脑已被移出，`local_launch { url, device_id, token }` 只在所有者请求且本机访问开启时给出。只有 `local_listen` 的本机 router 接受所有者凭据；公开 listener 上的同名路径不签发邀请或启动 token，隐藏真实来源的回环反代也不行。该响应不授予成员资格。

独立回环 listener（`local_listen`）提供 `/api/local/info`、`/api/local/launch`、`/api/local/exchange` 和 `/api/local/ws`。`launch` 只接受本机私有启动凭据，`exchange` 消费 URL fragment 中的单次 token 后签发绑定浏览器公钥的 HttpOnly Cookie，`ws` 仍执行 Noise 握手。公开 router 不挂这些入口。关闭 `local_auto_access` 会撤销本机会话、待兑换 token 和连接。

### 浏览器通道

浏览器连接 `/api/client` 后先发送文本帧 `{"type":"connect","target":"DEVICE_ID"}`：

- `target` 是本 Node 时，Noise 在这里终止。
- `target` 是其他设备时，网关经 iroh `vibeface/client/1` 打开一条流，双向原样搬运二进制帧，单帧最多 1 MiB。`forwarding.any` 为 `false` 时只转发给本网络的 Node，目标不是成员时不排队，直接回 `{"type":"error","code":"target_not_member"}`；连不上时回 `target_unreachable`，随后关闭。
- 网关按设备编号拨号，候选地址来自地址簿、局域网广播和全网表；表里没有时向全网邻居查询。拨号最多 7 秒，在浏览器 10 秒连接超时之前回 `target_unreachable`；没有共同 relay 且无法直连时也是这个结果。
- 网关同时最多转发 `forwarding.sessions` 个会话。名额用完时，新会话最多 `forwarding.queue` 个排队：网关立即回 `{"type":"queued","position":n}`，之后每 2 秒更新一次，轮到时回 `position` 为 0 再拨号；排队期间浏览器发来的最多 4 帧暂存，之后转给目标。队列也满时回 `gateway_busy` 并关闭。设了 `forwarding.per_ip` 时，同一浏览器地址（IPv6 按 /56 计）在 `listen` 上同时保持的 `/api/client` 连接不超过它，含目标为本 Node 的会话；超出的连接在 WebSocket 升级前收到 HTTP 429，浏览器只看到连接失败。浏览器地址是 TCP 对端，对端列在 `forwarding.trusted_proxies` 里时取它发来的唯一一个 `X-Real-IP`。`forwarding.rate` 限制每个会话双向合计的字节速率。`connect` 首帧须在 10 秒内到达。浏览器把 `queued` 当作等待而不是拒绝，每收到一帧就重新开始连接超时计时。

随后浏览器与目标执行 `Noise_XX_25519_ChaChaPoly_SHA256`，prologue 为 `vibeface:client:v1`。双方每次会话生成临时 Noise 静态密钥，并在握手 payload 中携带 `Proof { device_id, signature }`，签名覆盖 `"vibeface:noise-static:v1" ‖ prologue ‖ 本次静态公钥`。浏览器的签名来自不可导出的 WebCrypto Ed25519 `CryptoKey`。浏览器钉住目标 `device_id`，编号不符时关闭连接。目标验证浏览器的 `Proof` 后按成员目录授权。转发会话的网关、它前面的 TLS 终止方和 relay 只能看到 Noise 密文。提供网页的 origin 不在此列：它分发浏览器运行的代码，必须是本人信任的网页：自己的 Gateway、自己服务器上的公共节点或官方 App。

握手后的应用消息均为二进制加密记录，大消息分片重组。解密后的请求为 `{ id, method, params }`，响应为 `{ id, result, error?, code? }`。`code` 标记调用方要区别处理的状态：`codex_missing`（这台电脑上没找到 Codex，网页据此提示而不是报错）、`client_overloaded`（这条连接上的请求太多，这次请求没有开始执行，可以安全重发）、`log_rejected` 与 `log_rate_limited`（见 `log`）、`invalid_request`。解密后的请求解析不了（如带孤立代理字符）但有合法 `id` 时，Node 只对这条请求回错误，`log` 请求的 `code` 为 `log_rejected`，其他为 `invalid_request`，通道不断开；没有合法 `id` 时仍断开。请求 ID 只用于匹配响应，写入去重依靠业务 ID。Noise 握手须在 10 秒内完成。连接每 20 秒心跳，90 秒无数据关闭，单次调用 120 秒超时，超时的写操作结果未知，需要按业务 ID 对账。空闲计时只看相邻两次收发的间隔，不计 Node 处理一次调用的时间，调用回复后重新计时。每台 Node 同时最多保留 32 个未加入设备的会话，超出时回 `too many devices are joining this Node; try again later`；未加入设备的会话最长 15 分钟，加入后不再计入。

| method | params | 用途 |
| --- | --- | --- |
| `info` | `{}` | 访客仅得到通用名称 `Node`、`device_id`、`version`、`initialized` 和 `network_id: null`；有效成员或本机会话还可读取真实名称、`network_id` 和 `connection_entry` |
| `authenticate` | 可选 `network_id` | 验证成员授权或本机会话；不是成员但在找回目录里做管理设备的，回 `recovery: {status: "waiting", checkpoint, effective_at_ms}` 或 `{status: "stopped", checkpoint}`，`checkpoint` 是该次找回的精确哈希，用于未知结果对账，不透露成员目录 |
| `directory` | `{}` | 当前签名目录及投影 |
| `entrances` | `{}` | 地址簿中的签名地址记录，浏览器自行验签 |
| `subscribe` | 可选 `vector`、`notices` | 订阅 `changed` 推送；浏览器带已见的版本向量，入口落后时回 `behind: true` 并立即同步。应答带 `notices: {boot, n}`，见下文非事件推送。`replay` 说明客户端错过的事件怎么补：`vector` 之后本 Node 已有的事件不超过 32 条时为 `events`，按正常推送路径逐条补发，再推新事件；超过时为 `resync`，只推一次 `{"type":"resync","notices":…}`；带了 `vector` 且 `notices` 与当前值不同（含 Node 重启后 `boot` 变了）时也为 `resync`；不带 `vector` 或没有错过时为 `none`。`vector` 里没有的作者从第一条算起。`events` 时客户端不用应答里的 `vector` 推进已见向量，只按补发推送逐条的 `author`、`seq` 推进；`resync` 时全量重读 |
| `relay_grant` | `endpoint` | 只给已验证的成员：本 Node 运行 relay 时签一份只准入 `endpoint` 的 relay 授权（`relay-grant` 域），回 `{relay_url, grant, expires_at_ms, now_ms}`，`expires_at_ms` 与授权载荷里的相同，`now_ms` 是 Node 应答时的时钟；不运行 relay 时前三者都是 `null`，`now_ms` 照常给出。授权载荷为 `{v: 1, relay, issuer, endpoint, expires_at_ms, max_bytes}`：`issuer` 是请求的成员设备，`expires_at_ms` 为 24 小时后，`max_bytes` 为 4 GiB。Node 在内存里为每个签发成员记最近 8 个 `endpoint`，再签第 9 个时最早的失效，同一 `endpoint` 重签不另占名额；重启后全部失效。relay 准入时核对签名、未过期、`endpoint` 仍在签发者的名单里、用量未超 `max_bytes`，且签发者仍是成员。同一 `endpoint` 同时在用的授权连接共用一份额度：第一条连接准入时以 `max_bytes` 减去已写入的用量、正在写入的字节和其他在用连接尚未写入的字节初始化，之后的连接直接共用，最后一条关闭时写回用量并释放；额度用完时新连接也被拒绝。连接期间，授权因名额被淘汰、名单里的到期时间已过或签发者不再是成员时（签发新授权和成员目录变化时立即检查，另每 60 秒检查一次），relay 断开该授权准入的连接；共用的额度用完时也断开。用量在 relay 的连接表锁外写入数据库，写库慢时不阻塞已有额度的准入和其他连接；某个 `endpoint` 第一条授权连接准入时要读一次数据库，连接关闭时同步写回它的用量；连接数在下一次定时写入或连接关闭时计入。成员目录读取失败时这一轮只跳过成员判断，名额淘汰和过期照常断开。开放的 relay 不按授权限制。手机 App 用自己传输密钥的设备编号在每次会话建立后请求，会话期间在授权剩余不足 2 小时时再请求一次（两次请求至少间隔 10 分钟，请求失败时 10 分钟后重试，会话结束或更换后停止）；App 按 `expires_at_ms - now_ms` 在手机自己的时钟上计算续期时间；原生层判断授权过期或剩余不足 1 小时时仍用手机时钟比较授权载荷里的 `expires_at_ms`，两端时钟偏差超过 1 小时时，旧凭证要等 relay 拒绝后才被替换，拨号时把 `grant` 作为该 relay 的凭证。iroh 只在建立 relay 连接时读取凭证，原地更新不生效，所以已持有的凭证只在 relay 拒绝它、授权已过期或剩余不足 1 小时时替换，替换会断开走该 relay 的其他会话；relay 拒绝的授权即使与新给的相同，下次拨号时也用它重连一次 |
| `rpc` | 下节业务对象 | 业务读写 |
| `delivery` | `{op, ...}` | 独立文件交付通道，见[可选文件交付](#可选文件交付)；不经业务 RPC 或 Agent 工具 |
| `write_state` | `{}` | 写入状态和本机记下的冲突，见 [写入保护](#写入保护) |
| `confirm_writable` | `{}` | 本人确认数据目录不是从备份恢复的，只读或对齐中的 Node 进入可写 |
| `diagnostics` | 可选 `since_ms`、`until_ms`，默认最近一天 | 脱敏诊断包，见 [排障](troubleshooting.md) |
| `log` | `records`：1 到 20 条 `{level, event, message, conversation_id?, work_id?, fields?}`，可选 `source`：`web`（默认）或 `mobile` | 浏览器和手机写日志。`source` 由客户端自报，`fields.device_id` 由 Node 填为认证这条通道的设备。每条 JSON 不超过 8 KiB，每台设备每分钟 120 条。`fields.client_seq`（非负整数）和 `fields.client_ts_ms`（整数）可选，Node 跳过编号不大于该设备已写入最大编号的记录。回 `{accepted}`；有记录被跳过时回 `{accepted, skipped, max_seq}`：`skipped` 是跳过的条数，按编号递增发送时就是这一批最前面的 `skipped` 条，`max_seq` 是写完这一批后该设备已写入的最大编号。整批拒绝时错误码为 `log_rejected`（记录或参数无效，重发也不会收下）或 `log_rate_limited`（超出额度，一分钟后再发）；其他错误码或没有错误码的失败与这一批无关，可以重发 |
| `logs` | 可选 `since_ms`、`until_ms`、`level`、`sources`、`conversation_id`、`work_id`、`text`、`limit` | 读本机日志，返回 `records`，最多 20000 条 |
| `node_settings` | `{}` | 读取本机 `settings {roots, manager}`、`defaults`、`readiness {manager}`和 `providers`。`providers` 只列 `supports` 非空的产品，每项为 `{provider, roles, supports, installed, state, observed, issues, bin, app_server, execution_model, execution_readiness, env, probe, readiness, setup, endpoint}`，`bin` 是它实际运行的程序，`installed` 说明这台电脑上找得到这个程序（同启动时的查找）：`roles` 是它现在的用途（运行 Bot 为 `agent`，执行派发的工作为 `execution`），`state` 为 `ready`、`unverified`、`needs_setup`、`starting` 或 `off`（没有用途）。`observed` 分别记录 installed、launchable、authenticated、model_known、ready，每项包含 confirmed/rejected/unknown 状态和固定 evidence 代码；未观察登录或模型不等于不可运行，也不等于 ready。`env` 只说明变量是否已设置。`endpoint` 对 opencode 和 pi 有值：未设置自定义模型服务时为 `null`，否则为 `{protocol, base_url, models, has_api_key}`，不返回 Token。`display_paths` 把响应里位于主目录下的每个绝对路径映射为 `~/…` 写法，只用于显示；`configure_provider` 和 `configure_node` 收到的路径以 `~` 开头时按主目录展开 |
| `configure_node` | `manager`、`roots` | 保存可用文件夹和当前 Bot 的模型和工作目录，路径开头的 `~` 按本机主目录展开；不能开关 Bot 或更换它的服务 |
| `configure_provider` | `provider`，可选 `bot`、`execution`、`execution_model`、`bin`、`app_server`、`env`、`connect_local`、`opencode_endpoint`、`pi_endpoint` | 唯一选择用途的方法。`bot: true` 让这个服务运行 Bot，保留已有的 Bot 设置，没有时用 `defaults`；Cursor 模型为空时取 `auto`，换到 Codex 时 `auto` 改为默认。`bot: false` 只在 Bot 运行于这个服务时关闭它。任务只经目标设备的 Bot 到达，所以这台设备没有 Bot 时，`execution: true` 且未给 `bot` 会让这个服务同时运行 Bot。`bot` 和 `execution` 只用于 `supports` 含对应用途的产品，`app_server` 只用于 Codex；`bin` 为空时恢复默认程序。`execution_model` 只写执行角色的设备默认模型，空字符串清除覆盖并回落 Provider 默认；`env` 中字符串设置变量，`null` 删除，值只写入本机私有文件。`opencode_endpoint` 只用于 opencode：`{protocol, base_url, models, api_key?}` 设置自定义模型服务，`api_key` 省略时保留已存 Token、`null` 删除、字符串写入私有变量 `OPENCODE_ENDPOINT_API_KEY`；整个字段为 `null` 时删除服务和 Token；`base_url` 须为不带账号密码的 http(s) URL，`base_url` 和模型名不能含 `{`、`}`，Token 不能含引号、反斜杠、`{`、`}` 或空白，未设 Token 时以固定值 `no-token` 认证；变更在下一轮重启 Node 自己的 `opencode serve`。`pi_endpoint` 只用于 pi，字段相同，模型写入 Node-owned `models.json` 并以 `vibeface/<模型名>` 使用，Token 只写入 `PI_ENDPOINT_API_KEY`。`bin` 和 `app_server.socket` 开头的 `~` 按本机主目录展开；`CODEX_HOME` 由 Node 固定为 Node-owned 根。`connect_local:true` 只对 Codex、Claude Code、Cursor 补齐本机程序、私有配置和所需环境变量，不改变用途，返回完整 `node_settings` 形状；尚未启用的服务也可准备。开启用途时自动走同一补缺。Cursor 只使用官方 CLI 订阅登录，拒绝 CURSOR_API_KEY、CURSOR_AUTH_TOKEN 与 AGENT_CLI_CREDENTIAL_STORE 设置；自动接入会把不支持的 SDK Bridge 选择改为发现的官方 CLI，保留有效自定义 CLI。本次显式编辑的变量名含 `null` 不补回。已有私有值优先，其次 Node 环境，再按需查询受限交互登录 shell；来源异常返回固定安全错误。system 模式跳过私有接入，不发现个人会话或 socket。 |
| `provider_models` | `provider` | 读取共享模型目录 `ModelCatalog`，Bot 和执行任务复用。`available` 带模型和覆盖范围，`unavailable` 带原因；两种状态都保留默认和手填。Codex 经 App Server `model/list`，pi 经无会话 RPC 列出 |
| `provider_probe` | `provider` | 主动刷新该 Provider 的无 prompt 检查，返回完整 `ProviderStatus`；不调用模型或执行登录 |
| `local_access` | 可选 `enabled` | 查询或开关本机自动访问 |
| `invite` | `record` | 管理设备登记签名邀请，返回 `join_id` 和本 Node 的节点链接 `entry` |
| `share_link` | 无 | 返回 `{link}`，本 Node 当前的节点链接 `vibeface://node/<设备编号>?addr=…&relay=…` |
| `join_check` | `secret` | 打开链接时询问入口还收不收它，回 `invite` 为 `open`、`used` 或 `expired`，不占用链接。必须持有 secret 才能问。没登记过的 secret 与过期的回答相同，回答也不超出 `join` 拒绝时给的信息。本设备已提交且仍在等待的请求回 `open` |
| `join` | `secret`、`public_key`、`kind`、`name`、`commit` | 新设备提交加入请求，`public_key` 必须是本通道设备 |
| `join_status` | 可选 `join_id`、`reveal` | 新设备查询或揭示随机数，请求已有 `admin_id` 时另带该管理设备的名字 `admin_name`；不带 `join_id` 时管理设备列出所有入口上的待处理请求 |
| `join_withdraw` | `join_id` | 新设备撤回自己仍在等待的加入请求，只认提交该请求的设备；请求已结束时原样返回当前状态。网页和手机点“取消”时经当前通道发一次，不重试，回复丢失时请求按期过期 |
| `approve` | `join_id` 加 `admin_nonce`、`event` 或 `reject: true` | 管理设备推进或拒绝加入，请求在其他入口时转发过去 |
| `grant` | `event` | 管理设备签名改已加入设备的名称或客户端的 `manage`，`kind` 须与现有成员一致，`epoch` 须是生效 epoch，之后须仍有管理设备；新设备只经 `approve` 加入。同一事件重发不新增记录 |
| `revoke` | `event` | 管理设备签名撤销成员，或客户端成员签名撤销自己，`epoch` 须是生效 epoch，撤销后须仍有管理设备 |
| `veto` | `event` | 管理设备签名否决正在等待的找回：签发者是本通道设备，`epoch` 是生效 epoch，`at_ms` 与 Node 时间相差不超过 10 分钟，目标须是当前 `pending`，且离生效至少还有 10 分钟；同一事件重复提交返回原结果 |
| `approve_recovery` | `event` | 管理设备签名确认当前等待的找回并立即生效：`epoch` 是生效 epoch，`at_ms` 不晚于 Node 当前时间且相差不超过 10 分钟，并早于生效时间，目标须是当前 `pending`。确认确实改变生效 epoch 后才安装，返回 `state`、`view` 和 `now_ms`，即使新目录移除了签发者也返回这份签名结果。同一事件重复提交不新增记录 |
| `recovery_state` | `expires_at_ms`、`signature`、`checkpoints`、`events` | 恢复密钥以绑定本通道设备的两分钟签名读取当前目录 `state` 和本机各作者主分支的头 `heads`；先合并恢复文件带来的 `checkpoints` 和 `events`；新 checkpoint 据此为没有保留的 Node 写 `retired`，并从 `state` 取签名 epoch 的管理事件 heads 写入 `heads` |
| `recover` | `genesis`、`checkpoints`、`events`、`capability` | `checkpoints` 是完整链，最后一个是新 checkpoint，`events` 是恢复文件里的管理事件。空 Node 凭 `capability` 安装整条链和全部事件；已建网 Node 只取指向所带 checkpoint 的 `veto`，`approve` 和其余事件丢弃，最后一个 checkpoint 本机已有时什么也不改，否则合并后安装它。新的换目录 checkpoint 的 `issued_at_ms` 须在 Node 时间 10 分钟内（太早回 `this recovery was signed too long ago; start it again`，太晚回时钟偏差）；本机没有的旧 checkpoint 已作废的直接放过，仍会生效的同样检查 |

`ProviderStatus.setup` 为 `{directory, command}` 或 `null`，只含非敏感私有目录和可复制登录命令。Codex spawn、Claude Code 和 OpenCode 提供入口，Web 和 Mobile 保留复制与检查可用性。Codex system 的 `setup` 为 `null`。pi 只隔离会话目录并保留本机认证，`setup=null`。

未加入的设备只能调用 `info`、`authenticate`、`join_check`、`join`、`join_status`、`join_withdraw`、`recovery_state`、`recover`，以及本机加入流程使用的 `node_join_check`、`node_join`、`node_join_cancel` 和 `rejoin`。其他方法要求已验证的成员或本机会话。`recovery_state` 和 `recover` 是根恢复的专用准入：前者要求当前恢复密钥对 `{device_id, expires_at_ms, network_id}` 的签名，`device_id` 为本通道设备，有效期最长两分钟；后者在安装前验证新 `RootCheckpoint` 由当前恢复密钥签名且 epoch 加一，验证前没有副作用。签名来自已被替换的恢复密钥时两者都回 `this recovery key was replaced by a newer recovery`，有找回在等时回 `another recovery is waiting to take effect`，来自被否决的找回时回 `one of your devices stopped this recovery`。所有管理浏览器都丢失时，新浏览器凭恢复文件经这两个方法找回，48 小时后得到管理权限，等待期内它只是未加入的设备。`authenticate`、`directory` 和 `recovery_state` 的回复带 `now_ms`，回复里的视图按这个时间算出，浏览器和原生客户端用它复算核对（WASM 与 FFI 的 `verify_membership` 都接受 `now`），签否决或确认时也用 Node 时间。到点或迟到的否决改变生效目录时，Node 重新安装一次签名状态，重算投影并作废邀请；定时任务每次最多睡 15 分钟，醒来按墙钟重算。每个请求都重新查成员目录；目录变化时，已订阅或正在观察进度的会话重新核对，设备被移除后会话关闭。`confirm_writable`、`diagnostics`、`logs`、`node_settings`、`provider_models`、`provider_probe`、`configure_node`、`configure_provider`、`test_codex_app_server`、`triage_settings`、`configure_triage`、`test_webhook`、`create_decision_token`、`revoke_decision_token`、`relay_settings`、`configure_relay` 和 `share_link` 另要求管理设备或本机会话（`test_codex_app_server` 到 `revoke_decision_token` 的参数见 [Agent 直连 App Server](design/agent-direct-app-server.md)）。本机维护接口上的所有者在 Node 尚未加入个人网络时也能调用不属于某个网络的方法，例如 relay 设置和 `share_link`，公共节点和 bootstrap 节点因此不必建网；`confirm_writable`、`diagnostics` 这类方法仍回 `personal network is not installed`，`invite`、`approve`、`approve_recovery` 和 `veto` 要求管理设备，`revoke` 要求管理设备或撤销自己的客户端成员。

`node_join_check` 要求 `link`。网页还须提交一次性本机授权 `capability`，维护 socket 上的本机操作者不需要这项参数。Node 经 `vibeface/join/1` 向邀请所在 Node 发 `join_check`，转回其回答。本机操作者还可调用 `node_join_status`，只读取终端发起的加入状态，不启动、恢复或清除请求。`node_join_cancel` 按调用方匹配请求所有者：本机操作者只能取消终端发起的加入，网页只能取消同一 `capability` 发起的加入。取消先返回当前状态，是否完成由后续状态确认。管理设备已批准时，加入仍可能完成并返回 `joined`。CLI 命令见 [管理加入与恢复](cli.md#管理加入与恢复)。

加入使用承诺加短码。管理设备生成 ticket（入口 Node 在 `invite` 应答里给出的节点链接和一次性 secret，节点链接含最多 4 个直连地址和 home relay，见[两种链接](design/mesh.md#两种链接)），以 `vibeface://join/vibeface1…` 链接或同一链接的二维码交给新设备；Node 加入时先把票据里的地址和 relay 放进地址簿，入口的 relay 拿到邀请凭证，再查全网和配置的 relay，所以关闭全网或 bootstrap 节点连不上时也能连到入口；Core、网页、桌面端和手机 App 只接受这种链接和单独的 `vibeface1…` 票据。桌面端和手机 App 注册 `vibeface` scheme 打开链接，浏览器由用户粘贴。浏览器经本页的 `/api/client`、手机 App 经官方页面的 `/api/client` 连接，由该 Gateway 按设备编号转发，设备身份仍以 ticket 中的设备公钥核验。新设备提交 `commit = SHA256(public_key ‖ joiner_nonce)`，管理设备随后给出 `admin_nonce`，新设备再揭示 `joiner_nonce`，揭示值与承诺不符时请求作废。两端用双方公钥和随机数各自算出 6 位短码，本人核对一致后管理设备签名 `grant`。加入请求的视图带 `commit`。管理设备在发出 `admin_nonce` 前记下所见请求的设备公钥、`invite_id` 和 `commit`，揭示后自己核对承诺；新设备在揭示前记下 `network_id`、`admin_id` 和 `admin_nonce`。短码只用这些自己固定的值计算，入口之后改动任何一项，管理端不显示短码，新设备停止加入。ticket 默认 10 分钟过期，只能被一个加入请求消耗。

成员授权由管理客户端签署。已认证的 Bot 和工单业务请求交由相应节点校验，节点签署持久记录。

恢复包外层为 `{ version, network_id, envelope }`，加密正文为 `{ version, network_id, root_secret_key, genesis, checkpoints }`，`root_secret_key` 是当前恢复私钥，使用 Argon2id 与 XChaCha20-Poly1305。口令和明文恢复私钥不发给 Node。根恢复默认保留现有管理设备。根恢复和换恢复密码都先下载新恢复文件再提交，完成后旧文件失效。业务正文和项目文件不在恢复包中。

标准输入输出和 HTTP MCP 两个入口共用工具目录。Bot 对话进程不会获得工单执行权限。

## RPC 方法

当前客户端通过认证的 `rpc` 请求访问个人网络，`method` 和参数字段同级。可通过 `vibeface client --json capabilities` 获取 CLI 对照表。组网与授权另见[自动安装与组网](agent-setup.md)。下表对应 `apps/core/src/command.rs` 的业务方法。

| 方法 | 数据和行为 |
| --- | --- |
| `nodes`、`node_settings`、`probe_providers` | 查询节点、工作目录与已启用的本机代理。 |
| `configure_node`、`configure_provider` | 按权限修改节点或执行代理的设置。 |
| `bot_list`、`bot_get` | 按活动列出长期 Bot，按 `bot_id` 取得资料、消息、提议与关联工单。使用 `limit` 和 `before` 翻页。 |
| `bot_create`、`bot_update` | 创建或完整更新资料，包括职责、项目、长期记忆、Agent 及默认派发参数。更新还要求 `revision`。 |
| `bot_send` | 记录用户消息。`intent=chat` 执行受限的对话推理，`intent=ticket` 只生成待审草稿。 |
| `bot_decide` | 草稿生成节点只接受一次决定。`dispatch` 必须带已经审阅的完整 `draft` 和明确目标，`dismiss` 不带草稿。 |
| `ticket_create`、`ticket_list`、`ticket_get`、`ticket_logs`、`ticket_cancel` | 直接派发和管理工单，按需向执行节点请求本机日志。`ticket_list` 同时指定 `target_node` 和 `call_ref` 可核对原请求，不加状态筛选。本机没有记录时向原目标查询，无法确认时返回错误。 |
| `node_chat` | 临时对话，调用方传入上下文，不创建持久 Bot 消息。 |
| `pending_joins`、`approve_join` | 按权限处理加入请求。 |

Bot 写请求必须给出稳定的 `call_ref`。每次派发只在选定的设备上接受一个对应工单。遇到通信错误先读原操作，不要换设备或重建请求。Bot 资料、消息、决定和工单记录都进入 `ticket_log`，按作者序号和前条摘要验签。重放只更新查询表，不触发新的模型调用或执行进程。可检验的字段定义见 [Bot 协议](../../crates/protocol/src/bots.rs) 和[工单协议](../../crates/protocol/src/tickets.rs)。

Bot 资料的 `revision` 用于更新前核对。客户端比较新旧版本时按 `revision_order` 的字节顺序排列，它与本机投影采用相同的逻辑版本和签名节点顺序。列表的 `updated_at_ms` 只用于展示最近活动，不参与版本判定。

## 会话历史分页

`bot_get` 按一次提问及对应答复分组，依次返回较早至较新的内容。默认取最近 32 轮，最多 64 轮，并受响应字节预算限制。将 `next_before` 作为下一次请求的 `before` 读取更早内容。刷新旧页时按 `message_id` 合并消息、按 `proposal_id` 更新草稿和已关联结果。

## 写入保护

每个作者只签署自己的线性记录。其他节点按个人网络、有效成员及记录种类检查作者权限。对话中的执行报告依据已签名的决定和目标节点签名的工单结果生成。两者可能以不同顺序到达。只有决定、尚未见到工单时，状态为 `dispatching`，不能视为成功或失败。显式继续时沿用已批准的请求和目标，先确认实际收件状态。

## Node 之间的传输

### iroh Endpoint

每台 Node 运行一个 iroh 1.3 `Endpoint`，`SecretKey` 就是设备密钥。Endpoint 用 Minimal 预设、`MemoryLookup` 和 `RelayMode::Custom`：relay 来自 `network.relays`、本 Node 自己的 relay、成员签名地址记录里成员运行的 relay，以及从全网表选出的开放 relay，不使用 n0 公共 relay。同一个 relay URL 出现多次时合并为一条配置，带凭证的配置不会被无凭证的副本覆盖，地址簿和全网表里学到的裸 URL 也不会替换已配置的同一 relay 及其令牌。不向 n0 DNS 或 pkarr 发布地址；ticket 带入口 Node 的节点链接（设备编号、最多 4 个直连地址和 home relay）。成员地址来自个人网络内部交换的签名地址记录，其他设备的地址来自全网表，和已有 relay 路径合并后由 iroh 自动选择连接路径。连接优先直连，失败时经 relay 转发 QUIC 密文。

成员 Node 另在局域网用 mDNS 广播 `_vibeface._udp.local.`。实例名和 TXT 记录 `t` 都是标签 `hex(HMAC-SHA256(network_id, "vibeface:lan:v1\0" ‖ device_id ‖ hour)[..16])`，`hour` 是 Unix 毫秒除以 3600000 的 u64 大端字节；主机名为 `<标签>.local.`，SRV 端口是 iroh 实际监听的 UDP 端口，A 和 AAAA 是本机非回环网卡地址，网卡变化时自动更新；iroh 在该端口没有监听的地址族不广播。每到整点，同步循环在几秒内改用新标签重新登记，旧实例发出 mDNS 告别。收到的广播在拨号时才比对，用前一、当前和后一小时的标签匹配要拨的成员 Node，过了时间窗的标签自然失效。比对上的地址在 `connect` 中与地址簿和全网表提示合并；新出现或变化的广播只要属于当前成员 Node（不含自己），就立即唤醒与它的同步，同一 Node 每 10 秒最多唤醒一次；是否属于成员在收到时判定并记下，网络或成员变化时重新判定。只收私网 IPv4 和 ULA IPv6 地址，IPv4 在前，每条最多 4 个；拨号只用比对上的最新一条广播。最多保留 64 条广播，满时先删不属于成员 Node 的，再删最早收到的；收到告别或 SRV 记录过期后删除。Node 关闭网络时撤回自己的广播，最多等 1 秒让告别发出。`bind` 为具体地址的 Node 不启用 mDNS，尚未加入或已被移出网络的 Node（包括公共节点）不广播；mDNS 失败只记录日志，不影响 Node 运行。知道 `network_id` 和 `device_id` 的任何人（包括前成员和持有过邀请或恢复材料的人）都能算出并关联标签；标签只提示拨号地址，不是授权，小时轮换也不是撤销手段，成员资格仍由 QUIC TLS 证明的设备身份另行检查。

`Router` 按 ALPN 分发连接。私人 Node 请求每次占一条 QUIC 双向流，帧为 4 字节大端长度前缀加 JSON，单帧最多 16 MiB。`service` 的独立 Noise 帧和容量见[服务传输](#服务传输)。

| ALPN | 用途 | 接受的对端 |
|---|---|---|
| `vibeface/mesh-gossip/<network>/1` | 全网 iroh-gossip 主题 | 任意设备；不授予业务权限 |
| `vibeface/mesh/<network>/1` | 全网记录交换和按设备编号查询 | 任意设备；不授予业务权限 |
| `vibeface/sync/1` | `hello`、`membership`、`pull`、`forks`、`have` | 未撤销的成员 Node |
| `vibeface/blob/1` | 按哈希和偏移读取附件 | 未撤销的成员 Node |
| `vibeface/rpc/1` | 投递、派发、中断、App Server 操作转发、进度读取、地址簿交换、加入请求汇总 | 未撤销的成员 Node |
| `vibeface/client/1` | 网关转发的浏览器 Noise 会话，或手机 App 在局域网用临时密钥直接拨入的会话；每条流一个会话，帧为 `tag ‖ u32 BE 长度 ‖ 内容` | 任意设备，会话本身由 Noise 认证 |
| `vibeface/join/1` | 只开放 `join_check`、`join`、`join_status` 和 `join_withdraw` | 任意设备 |
| `vibeface/decision/1` | 经另一台设备送达会话的决定，目标核对决定令牌 | 任意设备，由决定令牌授权 |
| `vibeface/service/1` | 可选的公益和付费文件对象交付 | 已认证 PeerID，另验服务开关、条款、证明及对象授权，不要求成为私人成员 |

`sync`、`blob` 和 `rpc` 的每个请求带 `network_id`，与本机不一致时关闭连接。这些私人通道接受连接时按 `remote_id()` 核对成员资格，非成员 Node 被拒绝；成员目录变化时已接受的连接重新核对，对端不再是成员就关闭。撤销还会关闭到被撤销 Node 的出站连接并删除它的地址。公共节点不在任何个人网络里，私人 `sync`、`blob` 和 `rpc` 一律拒绝；显式启用文件交付时，只在独立 `vibeface/service/1` 上按服务规则接收。

历史上确为 Node 的被移除设备只可在 `sync` 上交换 `hello` 和 `membership`，每个 Node 跨连接只处理 1 个请求，本机共 4 个，每个请求含读取、处理和响应最多 10 秒，请求与撤销证明各限 256 KiB。它推来的签名治理事件仍可带来迟到否决；checkpoint 不从该通道安装，因此持恢复文件也不能推入倒签的找回或 rotation。每次先合入治理事件再检查当前成员资格，只有真正恢复为成员 Node 后才返回完整历史。仍被移除时只回复可独立验签的本次撤销证明，包含并发权限屏障所需的证据，不披露后续无关成员或名称。证明以最多 64 个 checkpoint、合计 1024 条治理事件为计算边界；超过边界、证明必须带上对方未以本次完整签名状态证明已知的后续授予或更名，或无法证明撤销时，明确拒绝而不回传全量。Hello 失败后，本机仍认定为成员的已认证对端可再接收一次纯 `membership` 交换，让合法迟到否决仍能收敛；本轮不算历史同步成功，下一连接重新同步。

### 同步

节点按作者交换日志头，收到 `have` 后可请求缺少的连续区间。成员变化和地址更新单独处理。接收记录时验证网络、作者、签名、序号和前条摘要，拒绝同一位置的冲突记录。具体可见范围见[换设备时哪些历史会同步](history-sync.md)。

### 网络变化

Node 在三种情况下认定网络变了：默认路由或带网关的物理网卡变化，home relay 换了或丢了，以及睡眠唤醒（每 5 秒比较一次墙钟和单调时钟，墙钟多走超过 10 秒）。默认路由看默认路由所在网卡；另外跟踪每块带网关的物理网卡，排除回环、点对点网卡、类型为隧道、PPP、SLIP、专有虚拟、网桥或点对点无线的网卡、描述含 `TAP-Windows`、`Wintun`、`WireGuard`、`OpenVPN`、`Tailscale`、`ZeroTier` 或 `VPN` 的网卡（Windows 的网卡名是 GUID），以及名称以 `lo`、`docker`、`br-`、`bridge`、`virbr`、`veth`、`vmnet`、`vboxnet`、`utun`、`tun`、`tap`、`wg`、`tailscale`、`zt`、`ipsec`、`ppp`、`gif`、`stf`、`awdl`、`llw`、`anpi` 开头的虚拟和隧道网卡，所以全隧道 VPN 把默认路由固定在隧道上时，底下的 Wi-Fi 或有线网切换也算变化，容器和虚拟机网桥增删不算。每块网卡比较网卡名、网关地址集合（不计 IPv6 链路本地路由器，但只有链路本地路由器的网卡仍算带网关；多路由器顺序和路由通告变化不算变化）和地址集合；网关 MAC 只在前后两次都已解析时参与比较，网关地址不变而这次 MAC 未解析时沿用上次已知的 MAC（只在 iroh 报告地址更新时重新比较），所以 MAC 晚于地址解析不算变化，在两个分配同一地址、网关地址也相同的网络间切换在新 MAC 解析出来时算变化。网卡地址不含回环和链路本地地址，IPv6 按 /64 前缀比较，所以临时地址轮换不算变化；STUN/QAD 反射地址和端口映射地址随 NAT 变动，不参与判断。地址变化写一条 `net.addresses` 日志。同一次变化后 1 秒内的地址和 relay 更新合并处理，地址和 relay 引起的变化距上一轮处理（含唤醒）至少 5 秒，期间的变化顺延到满 5 秒时处理，不丢弃；唤醒不受此限，还在等待的变化并入这次唤醒。处理时依次：通知 iroh `network_change` 重新探测路径；关闭本 Node 拨出的 SYNC 和 RPC 缓存连接，CLIENT 和 BLOB 连接交给 QUIC 迁移到新路径；结束所有对端的退避并立即同步，仍在失败的对端保持失败状态，直到同步成功；全网层立即重新入网、立即公告一次（见[全网](#全网)）；重选开放 relay，但距上次重选不足 60 秒时等到满 60 秒。请求在超时内没有回答时只关闭那一条连接，同一对端的其他连接不受影响。

一个请求没有得到对端的任何回答（超时或流中断）而连接仍未关闭时，只关闭这条连接，下一个请求重新拨号；转发到同一对端的客户端会话可能正在迁移到新路径，不一并关闭。对端回了错误的请求不关连接。写请求超时仍按结果未知处理，先对账，不当作失败重发。

直连换 IP 也计入 `path_changes`。`vibeface status` 和诊断包的 `network` 给出 `home_relays`（每个 `{url, connected}`）和 `last_change {at_ms, source}`，`source` 为 `addresses`、`home_relay` 或 `wake`；每个对端另有 `redials`（第一次之后再拨的同步连接数）和 `last_error`（同步仍失败时最近一次的原因）。

iroh 1.3 不能在运行中补绑定 socket：未配置 `bind` 时 IPv6 通配地址在启动时绑定失败，之后这次运行就只有 IPv4，mDNS 也不广播 IPv6，重启 Node 才会再试。`bind` 是具体 IP 时，该 IP 从本机消失后 Node 收不到 QUIC 流量，同样要在 IP 回来或改配置后重启。

### 地址簿

每台 Node 为自己签一条地址记录 `{ version, network_id, device_id, seq, endpoint, gateway_url, relay? }`，以 `address` 域签名，`seq` 严格递增。`gateway_url` 在启用网页时取 `public_url`。`relay` 只在本 Node 运行 relay 时出现，取 `relay_url`。成员把记录里的 `relay` 加入自己的 relay 候选；`endpoint` 里的 relay 只用于拨号，不加入候选，因为对方的 home relay 未必接纳本 Node。同步循环每 5 秒检查本机地址，变化后重签并唤醒同步；成员之间经 `rpc` 的 `addresses` 交换记录，最多保留 256 条。浏览器经 `entrances` 读取，用 WASM 验签，丢弃非成员、已撤销、其他网络和带路径或凭证的 `gateway_url`。浏览器为每台 Node 保存已接受记录的 `seq` 高水位，撤回地址的记录也保存，刷新后不接受更旧的记录。HTTPS 且主机不是回环、私网或单段名称的入口算公网，二维码只用公网入口。

### 节点间 RPC

已授权节点间优先使用直连，必要时经网关转发。发送写操作后丢失回执时，不能自动切换传输再次发送。`bot_decide` 转发给生成该提议的节点。目标设备上的 `check_draft_target` 和 `ticket_received` 只检查能否派发或是否收到原工单。只有 `ticket_dispatch` 会创建执行任务。执行输出日志留在执行设备，按需读取。

### Relay 与公共节点

启用 `relay_listen` 的 Node 运行 `iroh-relay` 服务。relay 接纳本 Node 自己、当前成员 Node，以及带有效邀请令牌 `SHA256("vibeface:relay:v1" ‖ invite_hash)` 的加入者，所以只能经这台 relay 连通的新 Node 要用运行 relay 的 Node 发出的邀请；配置了 `relay_operator_token` 时另外接纳持该令牌的设备，`relay_open` 时接纳任何设备。`relay_blocked` 里的设备一律拒绝，本 Node 与成员 Node 以外的连接超出 `relay_max_clients` 时拒绝，`relay_rate` 限制从每个连接读取的速率。relay 始终只监听回环，由本 Node 在 `relay_listen` 上接收 TCP 连接再转给它；设了 `relay_max_clients_per_ip` 时，同一 IPv4 地址或 IPv6 /56 超出上限的连接直接关闭。前置代理为每条连接生成随机的一次性私有绑定，替换首个请求自带的同名头，准入时必须消费有效绑定，成员 Node 也不例外。缺失、伪造、已消费或重复的绑定均拒绝，所以健康检查之后经 keepalive 或管线化发来的未绑定升级，以及绕过前置代理的未绑定后端连接，都不能接入 relay。转发的连接任一方向结束即关闭两端，客户端连接开启 TCP keepalive。relay 看不到内容，但能看到哪些设备连接它、彼此何时通信和流量大小。

公共节点是不加入个人网络的 Node，通常同时提供开放 relay（`relay_open`）和面向任何设备的浏览器转发（`forwarding.any`），并在全网记录里宣告 `relay` 和 `gateway` 角色。它不运行调度、执行和同步，不保存个人网络的事件或附件。显式启用文件交付后，独立 `delivery/` 可以暂存交付密文及服务账本，不授予私人网络权限。浏览器经它的 `/api/client` 按设备编号连到成员 Node，它转发 Noise 密文，看不到内容，但能看到浏览器地址、目标设备编号、时间和流量大小。部署步骤见[从外网访问](node.md#从外网访问)。

### 全网

`network.mesh` 开启时，Node 加入 iroh-gossip 主题 `SHA-256("vibeface:mesh:v1:" ‖ network)`，向全网宣告一条以设备密钥签名（域 `mesh-v1`）的记录 `{network, device_id, seq, ttl_s, addrs, relay_url, reachable, roles}`，并持有、转发、持久化所有 Node 的记录。Endpoint 绑定后在后台入网，本机 API、维护接口和局域网发现不等待它。记录格式、交换、入网顺序和 relay 选择见[全网层](design/mesh.md)。

接收端验签，核对网络名、有效期和大小后才入表；同一设备只留一条，新记录的 `seq` 必须不小于已持有记录的 `seq` 加 30 秒。表最多 65536 条，保存在数据目录的 `mesh.sqlite3`，保留 30 天内见过的记录，删除后从 bootstrap 节点重新入网。

`network.mesh.bootstrap` 的每一项是节点链接 `vibeface://node/<device-id>?addr=<host>:<UDP-port>&relay=<URL>`，最多 4 个 `addr`、1 个 `relay`，至少有其一；relay 只是拨号提示，不加入 relay 列表。`vibeface mesh share` 或 `share_link` 给出本机的节点链接。官方 bootstrap 节点由仓库文件 `config/public-bootstrap.json` 的 `issuer`、`udp_host`、`udp_port` 和 `relay_url` 生成，Core 用 `include_str!` 编入同一文件，不另抄一份。QUIC 握手证明对端就是这台设备，编号不符时连接失败。`vibeface mesh bootstrap add|remove` 改写这个列表，Node 运行时立即生效。

角色只说明一台设备愿意提供什么：`relay {url, access, rate, max_clients, offer?}`、`gateway {url}`、`service {service, offer?}`。采用方先验证：relay 用 `/generate_204` 和真实握手，网关请求 `<url>/api/info` 并核对设备编号；私网和回环地址只在 `network.mesh.allow_private` 时采用。运行 relay 的 Node 经 `configure_relay`（网页**公共转发**、`vibeface relay volunteer on|off`）开放 relay，请邻居从外部探测通过后才宣告 `relay` 角色。

网络变化时不等入网退避和 30 秒的公告间隔：立即向表里记得的 Node 和 bootstrap 节点重新入网，并立即公告一次。立即公告的记录日期按 30 秒间隔往后推，已持有的本机记录日期还在未来时这次不立即公告，以免记录日期越推越远。

`vibeface join` 和本机网页的 `node_join` 先用票据里的直连地址和 home relay，同时在全网表里查发出邀请的 Node，表里没有时问邻居，再加上配置的 relay；入口的 home relay 不开放时带邀请令牌，全网表里查不到入口时，没有配置令牌的 relay 也带邀请令牌。`vibeface status` 的 `Mesh` 和 `vibeface mesh status` 显示全网是否开启、网络名、记录数和邻居数。入网失败按退避重试，不影响个人网络内的功能。

## 可选文件交付

VDP-1 服务默认关闭，与私人 DAG、附件同步和 Agent 工作分开。公益没有钱包和链调用。付费只接受字面回环 HTTP RPC 的 `chain_id=31337`，部署和 proof profile 必须与程序固定值一致。它不接入主网或真实稳定币。配置字段、资金状态和结算规则见[文件交付实验参考](paid-delivery.md)。

### 客户端授权

加密客户端方法 `delivery` 使用 `op` 区分请求。`status`、`list`、`get`、`find_intent` 和 `read` 要求已验证的个人网络主体。写操作另要求来自当前成员目录、且 `manage=true` 的客户端，受限本机会话和 Agent token 不能代替它。除 `configure` 外，写操作还要求 Node 处于 `writable`。

| op | 主要参数和行为 |
| --- | --- |
| `status` | 服务开关、PeerID、钱包和接收 key 的公开状态、文件容量上限。 |
| `configure` | `enabled`、`charity_enabled`、`paid_enabled` 三个布尔值，不接收钱包口令、链或 prover 路径。 |
| `list`、`get` | 当前个人网络的订单列表，或精确 `order_id` 的详情。 |
| `find_intent` | 当前网络下精确 `intent_id` 的订单，返回 `{order: ...}` 或 `{order: null}`。 |
| `prepare` | UUID `intent_id`、`receiver_peer`、`provider_peer`、`mode`、`acceptance`、`name`、`content_base64`、`max_service_amount`、`max_gas_amount`。paid 另需已选预付预算的 `budget_id`，只接受 `acceptance:"recoverable"`。准备订单不授权预算分配。 |
| `confirm` | 原 `intent_id`，先持久化授权并返回，后台继续证明、预算分配和传输；返回不证明链上成功。 |
| `confirm_batch` | `intent_ids`：两个不同的原 prepared UUID；仅授权同一预算、合计最多两个窗口的付费发送订单，返回 `{orders}`。 |
| `accept` | 原 `order_id`，仅接收端接受，后台按已授权条款继续。 |
| `accept_batch` | `order_ids`：两个不同的原订单 ID；仅接收端授权同一预算、合计最多两个窗口的有效付费接收订单，返回 `{orders}`。 |
| `reconcile` | 原 `order_id`，核对原意图和原交易，不创建替代付款。 |
| `read` | 已接受订单的完整文件，返回 `name`、`content_base64`、`sha256` 和 `bytes`，不是新的接收授权。 |

批量请求仍发给加密客户端方法 `delivery`，其 `params` 分别为 `{"op":"confirm_batch","intent_ids":["<原 A UUID>","<原 B UUID>"]}` 和 `{"op":"accept_batch","order_ids":["<原 A order_id>","<原 B order_id>"]}`。必须使用原准备或接收记录中的身份，不能另造 ID 补齐批次。

P 的 `ready_windows` 表示已耐久收到 Hold 请求，不表示已经揭钥或付款。本人通过 `wallet budget flush --budget-id <budget_id>` 显式授权选中的窗口，后台才继续已有授权的 holdBatch、publication claim 和累计提款。`prepared`、排队状态或确认 ACK 都不能代替原链上的预算分配、Earned 和实际提款证据，详见[受保护预算结算](paid-delivery.md#hold批次揭钥和提款)。

订单按当前网络隔离。接收端和发送端的写授权在后台副作用前再次核对。撤销管理成员或配置变化会停止当前执行步骤；锁定钱包只能观察原交易。网络异常或结果未知时，按原 `intent_id`、`order_id` 和 `budget_id` 查询原记录与原链状态，不换 UUID、改价、重置 gas cap 或另建订单处理未知结果。改变业务内容须由本人明确创建新订单，不能通过重试切换原订单的公益/付费方式。公共节点上的 P 没有私人网络，后台仅按已接受的服务订单和本机预算发布 E、提款或对账。

### 服务传输

`vibeface/service/1` 在 QUIC 上使用独立 Noise 上下文 `vibeface:service:v1`，把会话 PeerID 绑定到对端。每条流处理一个请求，4 字节大端长度前缀，控制 JSON 最多 16384 字节。每个连接最多 64 条请求，服务同时最多 16 个连接，每个 PeerID 最多 2 个。默认关闭时拒绝服务连接。

服务操作包含公告、接收 key、报价、订单投递、对象授权与偏移、分块上传及读取、hold、open 和订单查询。付费对象 grant 绑定 P、调用 PeerID、订单、窗口、对象哈希、操作、最大字节数和截止。它不能复用为另一个对象或私人 RPC。分块大小为 8192 字节，持久偏移与对象账本共同提交；完整长度和 SHA-256 通过后才算完成。公益使用独立签名条款和对象授权，不构造虚假付费订单。

### 证明和恢复

规范 `DeliveryStatement` 为 47 个 ABI word，共 1504 字节，唯一声明为 `crates/delivery/abi/Statement.sol`。四种关系为 key binding、source、hold 和 open。profile 固定 guest image、schema、密码套件及窗口和资源上限。Native 测试、guest 执行和已验 Groth16 收据各自有不同的证据强度。

每窗口使用 ChaCha20-Poly1305 和 RFC 9180 HPKE。C 长度为窗口明文加 68 字节，E 长度为 80 字节。Source 校验全部签名和加密对应关系，hold 证明完整 C、接收私钥及同意，open 实际执行解封和解密。合约独立重建公开 statement，检查当前 registry、阶段、期限和固定结算地址。proof 不能替代链的当前状态或付款事实。

证明收据以 statement digest 固定本机任务路径，私密输入不进入 argv、日志、公共 fixtures 或 DAG。收据完成验证后原子发布，重启先验真并恢复原 seal。签名前在事务中固定 nonce、calldata 和 gas 预算，raw transaction 持久化后广播。结果未知只对账或在授权仍有效时重播同一字节。

接收 key 的注册、轮换和撤销只通过同用户维护 socket。注册、轮换和撤销均使用显式稳定 UUID，重试不能更换 action、gas、部署、profile 或 serial。状态读取不自动续期或重新启用 key，registry 确认前不宣称生效。旧 KeyId 私密材料保留，已 Held 窗口继续使用原 key，未 Held 的旧 serial 窗口按合约终止或退款。个人恢复文件和独立钱包备份都不包含这些订单解密材料，恢复必须保留完整 Node 数据目录。

## 通知和自动后续

节点通过 `changed` 通知客户端重新读取。同步的数据可供其他已授权设备继续对话。已结束的关联工单会在原对话显示结果摘要。读取报告不会额外调用模型，后续追问由用户或其授权的客户端主动发起。
