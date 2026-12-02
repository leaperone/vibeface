---
title: 部署与使用 Node
description: 管理自己的设备、个人网络和本机 Agent。
---

# 部署与使用 Node

本文的命令默认使用数据目录 `~/.vibeface`，可用 `--data-dir` 或 `VIBEFACE_DATA_DIR` 指定其他绝对路径，见[部署配置](deployment.md)。涉及安装的步骤还使用 `VIBEFACE_INSTALL_ROOT` 和 `VIBEFACE_BIN_DIR`，先设置这两个变量。

本文是设备、Provider 和网络的详细配置参考。第一次使用先看[快速上手](quick-start.md)，加入或恢复设备看[首次配置](onboarding.md)，处理日常任务看[使用指南](user-guide.md)。Bot 分工与本机复用见 [Bot 与任务执行](bot-and-execution.md)。HTTP 与同步协议见 [协议参考](node-protocol.md)，出问题时见 [排障](troubleshooting.md)。

## 安装制品

选择对应操作系统与 CPU 架构的 `vibeface-<version>-<target>.tar.gz`，先校验同名 `.sha256` 文件，再解压。

```sh
shasum -a 256 -c vibeface-<version>-<target>.tar.gz.sha256
tar -xzf vibeface-<version>-<target>.tar.gz
cd vibeface-<version>-<target>
./vibeface --help
```

包内包括 `vibeface` CLI、`vibeface-core`、`web/` 静态网页、文档和用户级服务安装脚本，不包含模型凭证或 Provider 程序。CLI 启动同包 Core；App 本身不打包后台。

从源码生成包时，先按[源码构建工具](releasing.md#源码构建工具)准备环境，再构建浏览器资源和本机运行包。安装发布包可直接使用包内的浏览器资源。

```sh
bash scripts/build-web-crypto.sh
bash scripts/build-web.sh
./scripts/package-node.sh
```

`--target` 指定 Rust target，仍需本机具备相应工具链。此选项不保证跨平台编译成功。打包始终重新构建原生程序，并校验 Web 与 WASM 的来源和完整文件清单。

验收源码制品时，使用干净 checkout 重新构建，核对包内 `BUILD-INFO.json` 的 `source_commit` 与验收 SHA 一致，再验证真实 SDK 调用和后台回报。包的来源校验见 [CLI 包的构建信息](releasing.md#cli-包的构建信息)。

## 初始化首台设备

数据目录默认为 `~/.vibeface`，可用 `--data-dir` 或 `VIBEFACE_DATA_DIR` 指定，见[部署配置](deployment.md)。首次运行仅在空目录或不存在的目录初始化，不授予执行目录或启用 Provider。根 `--data-dir` 用于直接启动；有子命令时使用子命令自己的 `--data-dir`，两种位置不能混用。显式 `serve` 要求已初始化。

`--root` 指向本机 Agent 可选择的现有绝对项目目录，可重复指定。省略时没有项目目录。

```sh
./vibeface init \
    --root /absolute/path/to/projects
./vibeface serve
```

`init` 创建本机独立密钥、配置及一次性本机接入材料，不注册网站账号，也不把个人根私钥放进 Node。在本机可信浏览器打开 `http://localhost:4790`，网页自动读取本机设置。首屏选**新建我的网络**，填写这个节点的名称及恢复包口令（浏览器名称自动生成），下载并确认保存加密恢复包后创建网络，无需终端接入链接。

客户端独立生成个人根身份和自己的设备身份，签署首个成员目录。Node 验证一次性本机授权后安装该目录，日常连接使用客户端设备密钥。已有网络的节点提供当前入口；新浏览器可使用本机自动访问，永久成员授权仍需原有成员邀请或加密恢复包。本机恢复自动填入目标及所需初始化材料。要加入已有个人网络的 Node 不在网页上建网：在它的本机网页选**加入已有网络**并粘贴加入链接，或用 `vibeface join` 加入，见 [添加自己的设备](#添加自己的设备)。

`./vibeface access` 保留为备用入口。不要公开它输出的初始化链接。后续连接自动核验设备编号和成员授权，不输入账号密码。个人根私钥留在可信客户端及加密恢复包，不作为节点间的长期共享密码。

网页 HTTP 入口默认只监听本机，Node 间 iroh UDP 传输默认绑定全接口。`http://127.0.0.1:4790` 和 `http://localhost:4790` 可用于本机初始化。`http://0.0.0.0:4790` 可打开服务，但不能自动取得初始化授权。保存密钥的网页客户端必须处于浏览器认可的安全上下文，推荐固定使用 `http://localhost:4790` 或可信 HTTPS 页面。

`init` 不覆盖现有身份和配置。数据目录默认为 `~/.vibeface`，可用 `--data-dir` 或 `VIBEFACE_DATA_DIR` 指定，包含本机身份、配置、私有授权记录和 `node.sqlite3`。不同 Node 使用独立数据目录，同一目录同时只允许运行一个进程。

### 本机自动访问

个人网络建立后，`local_auto_access` 默认开启。在本机打开当前节点的 localhost 网页，先尝试原有签名身份。需要本机会话时，在桌面应用里点击**打开本机访问**，或在终端运行 `vibeface access` 并打开它输出的链接：两者都以数据目录所有者的身份取得短期入口并导航到独立回环页面，无需配对新的永久成员；直接在浏览器输入地址打开的 localhost 页面没有这份所有者凭据，拿不到启动材料。一次性 token 放在 URL fragment 中，页面清除后兑换绑定浏览器 Noise 公钥的 HttpOnly 会话。会话保存在数据目录的 `local-sessions.json`（只存 cookie 摘要），Node 重启后刷新页面即可继续，无需重新兑换；会话失效或本机访问被关闭后，重新打开本机网页并点击该入口。本机会话在网页顶部显示为“本机管理”；网页入口是回环地址时，点其中的**加入**会转到 `http://localhost:<listen 端口>/join` 加入，让浏览器身份留在之后常用的地址上；`serve` 在网页只听回环或全部接口时也只打印这个地址。

`vibeface access` 是桌面应用之外的备用方式，它输出的链接直接打开 `http://127.0.0.1:<local-listen 端口>` 的回环页面并开本机会话。常用的 `http://localhost:<listen 端口>` 是另一个 origin，浏览器存储各自独立，已在那里加入的身份不受影响。

本机会话可使用本机业务、配置本机 Agent 和项目目录，并通过正常授权路由发送任务；不能签署成员授权、登录其他 Node 或替代网络管理客户端。已有签名管理身份继续保留管理权限。

可在网页的设备设置关闭本机自动访问，也可在本机执行 `vibeface access --disable`。`vibeface access --enable` 重新开启并输出本机入口。命令经同一用户才能访问的维护 socket 交给运行中的 Node，立即生效，无需改配置或重启；Node 未运行时只写入配置，启动后生效。初始化时加 `--no-local-auto-access` 可直接关闭。关闭会撤销已有本机会话和待兑换 token；普通配对身份仍可使用。重新开启不恢复旧凭据。

本机会话兑换使用固定回环端口 `local_listen`（默认 `127.0.0.1:4791`），重启后本机 origin 和浏览器存储不变；端口被占用时 `init` 先报错并提示用 `--local-listen` 更换，不写数据目录。设置请求须来自实际 loopback、带字面 Host 和精确 Origin、不含转发头，并带数据目录 `local-access.json` 里的所有者凭据，才能取得一次性初始化邀请或短期启动材料；匿名本机网页只得到状态，回环连接本身不证明 OS 账户。一般公开请求仅伪造 `Host: localhost` 或代理头不能取得本机访问权。自动访问关闭时仍使用签名成员邀请或恢复包。反向代理应只转发公开 listener。

## 配置管理 Agent

协调 Agent 理解用户指令，用宿主 SDK 的 Shell 和文件工具读取本机，通过 Node 的 `dispatch_work` 工具派发工作来修改代码：交给本机打开了执行任务的 Agent，或把任务交给另一台设备的协调 Agent（Bot），由它在那台设备上执行并回传结果，所以接任务的设备要运行 Bot。SDK 会话缓存与共享聊天分开保存。`manager.workspace` 是 SDK 的本机工作目录，项目选择来自 `roots`。

通过 `manager.model` 选择账户实际可用的模型。`auto` 或默认模型不保证响应速度，实际延迟取决于 Provider、模型和网络。

在签名管理浏览器或可信本机会话打开设备详情页的 **Bot 与任务**。Codex、Cursor、Claude Code、pi 和 opencode 各占一行：打开某一行的 **运行 Bot** 开关，由它运行 Bot，关掉即关闭 Bot；各行的 **执行任务** 开关控制本机执行任务，Bot 和执行任务可分别选择；没有 Bot 时打开执行任务会让这个服务同时运行 Bot，因为派来的任务由 Bot 接下。服务的**设置**分别展开**运行 Bot**与**执行任务**的模型配置，两个角色独立保存；连接方式、Bot 工作文件夹、程序路径和环境变量收在**设置 → 高级**里，出问题时自动展开。允许 Agent 访问的项目目录在**可用文件夹**里。默认 Agent 工作目录为当前数据目录下的 `manager-workspace`，首次选择 Bot 时自动建立为私有目录。自定义工作目录须已存在，且与项目编辑目录分开。修改只影响当前节点的本机配置，新操作立即读取，已运行任务不会重启或自动取消。

网页在每个服务那一行列出所需程序和准备状态。Codex 打开执行任务且选择由 Vibeface 启动时，Node 启动私有 App Server，但不会安装 Provider、执行账户登录、调用模型或扩大节点角色。程序可用也不代表 Provider 已登录。确认安装和授权前提后，再通过真实对话核验。下面的初始化参数是可选备用方式，字段说明见 [本机配置](node-protocol.md#本机配置)。

### 使用 Cursor CLI

Node 使用已安装的官方 Cursor Agent CLI，通过 ACP 复用 `agent login` 的已有订阅登录。网页显示设备的 **AI 服务** 时自动发现并检查 Cursor，也可点**自动接入**或显式配置程序绝对路径。发现结果会保存，已有有效自定义 CLI 保持选择；不支持的旧 SDK Bridge 选择会重新发现官方 CLI。Vibeface 不安装 Agent，不自动执行登录。

```sh
./vibeface init \
    --root /absolute/path/to/projects \
    --manager cursor \
    --workspace /absolute/path/to/manager-workspace \
    --model auto \
    --bin cursor=/absolute/path/to/agent
```

此命令用于尚未初始化的 Node。Cursor 请求只使用本机 CLI 当前登录的订阅账户；Node 不接收、导入或传递 CURSOR_API_KEY、CURSOR_AUTH_TOKEN 或 credential-store 覆盖。检查只观察 CLI 状态并初始化私有空会话和模型目录，不发送模型提示。需要本人登录时，设备页提供官方登录命令。登录后返回网页会重新检查认证和模型，不自动启用 Bot 或执行任务。

每个 Bot 和任务 owner 使用私有 ACP 配置、数据和 Node journal。各轮使用独立进程，同一 owner 串行，不同 owner 可并行。Node 工具经私有回环 MCP 入口使用当前 attempt 认证，保留网络、聊天、任务和写操作去重边界。CLI 自身的用户及项目 MCP、规则与 hooks 仍按官方行为加载。

任务先保存会话归属和提交凭证，再发送提示；终态先落盘后报告完成。ACP 没有持久原生 run 查询，断流后缺终态的提交保持待核对，不重发。历史加载只用于明确的后续回合，历史消息不会算作新回复。只有原 prompt 返回 cancelled 才确认停止，结束进程不能替代。任务支持文本与模型选择，运行中插话仍排队。

认证镜像与目录的厂商契约边界见[本机接入设计](design/local-provider-onboarding.md)。

### 使用 Codex SDK

安装 Codex 后，按下面的示例初始化运行 Codex Bot 的 Node。要使用已经运行的 App Server，在 `init` 命令中另加 `--codex-socket '<App Server socket 的绝对路径>'`。已有 Node 的设置见[配置 SDK 与 App Server](deployment.md#配置-sdk-与-app-server)。

```sh
./vibeface init \
    --root /absolute/path/to/projects \
    --manager codex \
    --workspace /absolute/path/to/manager-workspace
```

可用 `--model` 指定模型，省略时使用 Codex 配置中的默认模型。需要在 Node 私有目录登录时，按设备 **AI 服务** 中的[认证命令](deployment.md#为-node-私有目录登录)操作。

Bot 通过本机 `vibeface tool` 命令调用限定到当前网络和聊天的协调工具，Codex 等 CLI 工具的令牌和地址经线程的 Shell 环境传入，Cursor 使用当前 attempt 的 MCP bearer。Provider 凭据按官方 CLI 认证途径使用，不进入 Node 工具载荷或共享记录；各 Provider 不承诺相同的系统隔离。

### 使用 Claude Code、pi 或 opencode

三者都像 Codex 一样经 `vibeface tool` 调用协调工具，Bot 和执行任务都能用。Node 在本机运行它们，不安装、不登录。先安装所选程序。Claude Code 与 OpenCode 使用 Node 私有目录。Claude 可在私有登录明确未建立时借用本机 CLI 的访问令牌，保留原 CLI 的刷新权；OpenCode 仍使用私有登录。需要登录时按设备 **AI 服务** 提供的命令在这台电脑上操作，再点**检查可用性**。pi 只隔离会话目录，继续读取用户本机认证配置。已有显式认证环境仍按对应 Provider 使用。

| 产品 | 程序 | 登录 | Node 怎么运行 |
|---|---|---|---|
| Claude Code | `claude` | 先用私有登录；明确未登录时借用本机 CLI 访问令牌，或使用现有认证环境。**AI 服务** 提供带私有 `CLAUDE_CONFIG_DIR` 的 `claude auth login` | 每轮和每个任务一个 `claude -p` 进程，`bypassPermissions` |
| pi | npm 包 `@earendil-works/pi-coding-agent` 的 `pi` | pi 里的 `/login`，或所用服务的密钥变量 | 每轮和每个任务一个 `pi --mode rpc --no-extensions` 进程 |
| opencode | `opencode` | **AI 服务** 提供带私有 XDG 与 DB 路径的 `opencode --standalone auth login`，或现有认证环境 | 回环地址上的一个 `opencode serve`；Node 建的会话允许全部工具、拒绝提问，规则排在本人配置之后。Bot 的常驻指令写入会话指令条目（`PUT /api/experimental/session/{id}/instructions/entries/vibeface`），新建会话或恢复会话需要重发指令时写入，压缩上下文不丢；opencode 没有该接口（404/405）时回合失败并提示升级。子 Agent 的会话不带这些规则 |

#### opencode 自定义模型服务

不想登录 opencode 账户时，可以在 opencode 的**设置 → 自定义模型服务**里填一个兼容 API 的端点：协议（`openai_compatible`、`anthropic` 或 `openai`）、Base URL、API Token 和至少一个模型名。保存后 Node 在下一轮重启自己的 `opencode serve`，Bot 和执行任务的模型写成 `custom/<模型名>`。Token 只能写入、不回显，存在本机私有 `config.json` 的 opencode Provider 变量里，变量名为 `OPENCODE_ENDPOINT_API_KEY`，不进共享记录或工具载荷。Token 不能含引号、反斜杠、`{`、`}` 或空白；不填 Token 时认证头带固定值 `no-token`，不会回落到本机的 `OPENAI_API_KEY` 或 `ANTHROPIC_API_KEY`，适合本机 Ollama、LM Studio 一类服务。Base URL 不能带账号密码，Base URL 和模型名都不能含 `{`、`}`。配置了自定义模型服务后不再提示 opencode 登录。CLI 用同一个入口：

```bash
printf '%s' '{"opencode_endpoint":{"protocol":"openai_compatible","base_url":"https://api.example.com/v1","models":["model-a"],"api_key":"<Token>"}}' \
  | vibeface provider configure opencode -
```

`opencode_endpoint` 省略 `api_key` 时保留已存的 Token，给 `null` 时删除；整个 `opencode_endpoint` 为 `null` 时删除端点和 Token。

程序先使用保存的路径和 PATH，再查 Node 的 PATH、常见用户目录、Homebrew、npm/Volta/Bun/NVM 安装。npm wrapper 的启动环境会补齐所需 Node；必要时只向登记登录 shell 查询 PATH。自定义安装仍无法发现时，在设置里填程序绝对路径和所需 PATH。

模型留空时用各自的默认模型；opencode 写成 `provider/model`。Codex 和 pi 可在检查状态后提供模型列表，网页和手机保留手填模型。目录未取得或不完整时，不会清空已有配置。登录未确认时显示提醒并允许尝试，只有程序缺失、明确需要登录等已确认的问题才阻止发送。Claude Code 的进度按整条消息更新，活动回复中的补充输入走原生 steer，并区分接纳、归属和结果未知。

`dispatch_work` 的 `thread` 只接受本机任务跑过的 Claude Code、pi 或 opencode 会话；本人自己开的会话不接任务。opencode 会话里还有未结束的工作（在跑、发送结果未知或待确认）时，新工作以 `writer_busy` 被拒，不发送；能确定是哪项工作占用时，错误里点名它。不给 `agent` 时沿用该会话里工作用过的产品。

### 回答本人自己开的会话

`vibeface hooks install` 写入各产品的监听入口，已打开的会话重启后加载。Codex 默认写入 `<data-dir>/providers/codex/hooks.json`，Claude 默认写入 `<data-dir>/providers/claude/settings.json`；pi 和 opencode 的扩展仍写入本机用户目录。给 `--home <目录>` 时，这四种产品的文件全部写在该目录下，Codex 的在 `<目录>/.codex`，不看 `CODEX_HOME`：

| 产品 | 写入 | 协调 Agent 能回答 |
|---|---|---|
| Codex | `<Codex 目录>/hooks.json` | 只上报 `Stop` 和 `PermissionRequest`，不挂起；App Server 上的请求由 Node 挂起，协调 Agent 用 `vibeface respond` 回答，需要本人决定时提问，答案经私有回答控制递交 |
| Claude Code | `.claude/settings.json` 的 hooks | 权限请求和提问 |
| pi | `.pi/agent/extensions/vibeface.ts` | 一轮结束后替本人发下一条消息；本人已接着输入时丢弃 |
| opencode | `.config/opencode/plugins/vibeface.ts` | 权限请求和提问 |

hook 挂起的请求由协调 Agent 经 `vibeface requests` 和 `vibeface respond` 处理；30 秒内既没回答也没提问时，请求交回原程序，由本人在终端处理。

### 转发到外部聊天

**设置 → 会话等你时 → 转发到外部聊天**把需要本人决定的提问发给自己的外部聊天，例如 Grok Bot。外部聊天只要能接收 HTTPS POST 即可。

- **地址**：外部聊天接收消息的 HTTPS 地址，由它所在的平台或自建服务提供。
- **密钥**：自己生成的随机串，至少 16 个字符。外部聊天那边填同一串，用来确认消息来自本人的设备。

Node 把每个事件作为 JSON 正文 POST 到该地址，附带 `X-Vibeface-Event-Id`、`X-Vibeface-Timestamp` 和 `X-Vibeface-Signature: v1=<hex>`。签名是以密钥对 `<timestamp>.<正文>` 计算的 HMAC-SHA256。事件格式见 [聊天里的提问与回答](design/questions-in-chat.md)。**测试**发送一条 `test: true` 的事件。返回 2xx 视为送达；超时、408、429 和 5xx 稍后重试，其他状态或多次失败记为失败。

要让外部聊天代你回答，展开**让外部聊天代你回答**，复制地址并生成授权码。外部聊天发送 `POST <地址>`，带 `Authorization: Bearer <授权码>`，正文为 `{device_id, question_id, choice?, text?}`，`choice` 与 `text` 二选一。授权码只显示一次，只能回答提问，可随时撤销。

## 添加自己的设备

每个 Node 和每个浏览器有独立密钥，设备编号就是设备公钥。本人设备列表来自已签名的成员目录，设备名称、IP 和中继返回的地址不证明所有权。

在管理设备打开**添加设备**，页面随即生成一条 `vibeface://join/vibeface1…` 加入链接和同一链接的二维码；已有设备在申请加入时先列出申请，不自动生成，需要时再点**生成链接**。链接只由桌面端和手机 App 打开，二维码下方提示“用手机 App 扫码”；只有浏览器的设备在 `https://app.vibeface.dev`、自建公共节点或成员 Gateway 的网页上粘贴链接或单独的 `vibeface1…` 票据加入。票据含发出邀请的 Node 的节点链接（设备编号、最多 4 个直连地址和 home relay）和一次性 secret；浏览器不能直连，不用其中的地址，经本页的 Gateway 按设备编号转发过去；桌面端和手机 App 先直连其中的地址，连不上再走 Gateway。链接含一次性 secret，只交给自己的设备。新浏览器填入链接时，先向发出邀请的 Node 问一次链接还能不能用；已用过或已过期就直接说明，不用等填完名称。这一问不占用链接，之后的批准和安全码比对照常进行。确认名称后显示 6 位安全码和“等待批准”。管理设备上出现“X 想加入”和同一个安全码：一致就点**一致，允许**，浏览器可同时勾选**设为管理员**；不一致或不认识的请求点**拒绝**，该请求随即作废。只有发出链接的面板会自动开始比对，其他管理页面需先点**显示安全码**。新设备伪造或替换随机数时请求也会作废。

App 扫码后先直连票据里发出邀请的 Node 的地址，连不上再经当前配置的 Gateway 按设备编号转发过去，所以只在本机或局域网监听、不在全网的 Node 也能被同一网络里的 App 加入；局域网直连见 [手机 App 局域网直连](#手机-app-局域网直连)。手机浏览器打不开本机或局域网地址；要在外网用手机浏览器加入，见 [从外网访问](#从外网访问)。`localhost` 与 `127.0.0.1` 仅指向各自本机。

添加另一个节点时，不要在新机器的本机网页上建网。先在电脑或服务器上安装 Vibeface，见[安装](install.md)。管理设备的**添加设备**选**节点**，有两种方式：

- 主方式：点**复制链接**，在新机器的本机网页选**加入已有网络**并粘贴。Node 保持运行，网页显示安全码并等待批准。没能加入时，网页用与命令相同的话说明原因和下一步；网络中断后再点**加入**，Node 沿用原请求，不重新创建。
- 终端方式：点**复制命令**，在新机器的终端执行，Node 运行与否都可以。Node 正在运行时，命令交给它加入，加入后它直接开始同步，不用重启。数据目录为空或不存在时，`join` 先按直接启动的默认配置初始化；要预设执行目录或 relay，可先运行 `vibeface init`。命令的完整写法：

```sh
vibeface join 'vibeface://join/vibeface1…' --name '<设备显示名称>'
```

链接也可以是单独的 `vibeface1…` 票据。CLI 先拨票据里的直连地址和 home relay，同时在[全网](#全网)表里查目标，表里没有时问邻居，再加上配置的 relay。所以新机器关闭全网、换了网络名，或 bootstrap 节点连不上时，也能连到发出邀请的 Node。票据没有地址、全网里找不到目标、也没有配置 relay 时，`vibeface join` 直接报错。

Node 复用新 Node 已配置的 `network.relays`，并加入票据里和全网表里入口 Node 的 home relay。邀请令牌让入口 Node 自己的私有 relay 认得新 Node：票据里的 relay 没配令牌时带邀请令牌；在全网表里找到入口时，它没配令牌的 home relay 带邀请令牌，这台 relay 是全网里的开放 relay 时不带，其他已配置的 relay 不带；找不到入口时，没配令牌的 `network.relays` 都带邀请令牌。配了令牌的 relay 始终用自己的令牌，开放 relay 不看令牌。使用同一 relay 要求两端都能到达它并具备对应授权。全网表只提供地址提示，不授予私有 relay 使用权。

命令显示 6 位安全码并等待批准；在管理设备上比对安全码一致后点**一致，允许**，命令完成加入。Node 原本没在运行时，再启动它（后台服务用 `vibeface service start`）。`--name` 必须明确指定设备名，不读取系统主机名。设备名和已有设备或进行中的请求重名时，Node 自动加序号，例如“我的电脑 2”，重试同一请求沿用该名称。连接中断或按了 Ctrl-C 时，用同一链接、名称和目录重跑，命令先核对原请求，不重新创建；Node 正在运行时，按 Ctrl-C 不会取消加入，批准后照样完成。链接已用过、过期或被拒绝时，命令说明原因，请在管理设备上重新生成链接。

任何管理设备都能撤销设备，也能在设备详情页把已加入的浏览器或手机设为管理设备或取消，至少保留一台。设为管理设备立即生效；取消要先确认，确认里写出之后还剩几台，只剩 1 台时提醒它丢了或清了数据就只能用恢复文件找回。管理设备不能取消自己的管理权限，所以网络里始终至少有一台。在设备详情页点设备名可以给任何一台自己的设备改名，改名同样由管理设备签名。浏览器或手机在设置里断开时会撤销自己并删除本机设备密钥，之后要用加入链接作为新设备加入；唯一的管理设备不能这样断开，需先把另一台设备设为管理设备。Node 不代替本人签署授权，Agent 不能添加设备、扩大权限或撤销设备。浏览器设备私钥不可导出，清除站点数据后需要重新加入。

## 开放局域网入口

`listen` 决定实际监听网卡，`public_url` 是展示使用的主入口，`allowed_origins` 是额外允许的网页入口。修改以下字段并保留其他配置，然后重启：

```json
{
    "listen": "0.0.0.0:4790",
    "public_url": "http://192.168.1.10:4790",
    "allowed_origins": [],
    "allow_insecure_lan": true
}
```

将示例 IP 替换为本机 LAN 地址，并在防火墙允许入站连接。只在本机使用时，保留默认回环监听，不必开放 LAN 或公网。

手机使用实际 LAN IP，不能用 `0.0.0.0` 作为远程地址。本机别名仍可访问。额外 IP 或域名加入 `allowed_origins`。初始化时也可重复传入 `--allowed-origin`。

所有 origin 必须是完整的 HTTP 或 HTTPS 地址，不含路径、查询参数或凭证。同一主机和端口不能同时配置 HTTP 与 HTTPS。Node 检查请求 Host 和 Origin，允许一个地址不会自动开放端口或防火墙。

局域网 HTTP 页面能打开，不代表它能安全保存客户端私钥。浏览器不把普通 LAN HTTP 当作安全上下文。使用自己的可信 HTTPS 客户端或本机 localhost 页面连接 Node，不降低设备认证。HTTPS 页面访问远端时需要 HTTPS/WSS 入口，可通过可信的 HTTPS 中继建立该路径。端到端 Noise 保护业务通道，HTTPS 还保护网页代码的下载来源。

## 手机 App 局域网直连

手机 App 和 Node 在同一局域网时，不经网页入口，直接用 iroh QUIC 连这台 Node，再在这条连接上做和网页入口相同的 Noise 握手，由设备密钥证明对方就是要连的 Node。App 每次启动换一个临时的 QUIC 密钥，不用 relay。网页没有这条路径。

- App 在前台时收听 Node 的 mDNS 广播；iOS 每分钟重新解析一次地址，Android 14 及以上跟随地址变化，更早的 Android 等 Node 整点换标签时更新（见 [Node 之间的连接](#node-之间的连接) 的“局域网发现”），用个人网络编号和已知 Node 的设备编号比对标签，认出本人的 Node 和它当前的地址；退到后台就停止。
- 重连顺序：当前 Node 的局域网直连、当前网页入口、局域网里看到的其他本人 Node、其他网页入口，最后是“接入地址”（默认官方公共节点，可在设置里改）。局域网直连每次最多等 2 秒，只剩一种可试时等 10 秒。拨号会在 TLS 里明文带上对方的设备编号，所以 App 不盲拨没看到的地址；只有没有任何网页入口可试时，才按上次连上或 Node 签名记录里的地址试一次。
- 已经经网页入口在线时，一发现当前连着的这台 Node 出现在局域网，就先试连一次。只要 App 在前台、仍经网页入口连接，且还能看到这台 Node，就每分钟再试一次；退出网络或恢复出厂时，试连随即取消。成功后最多等 30 秒让进行中的请求返回，再切到直连；仍有请求未返回、正在做需要确认的操作或试连失败时，保持当前连接。
- 扫码加入时，App 先直连票据里发出邀请的 Node 的地址（每次最多等 2 秒，不用其中的 relay），连不上再经“接入地址”按设备编号转发。这些地址是邀请方自己给的，所以不受“不盲拨”限制。
- 直连时连接状态显示“局域网直连”。

Node 不需要额外配置，只要已加入个人网络、`bind` 不是具体地址，防火墙放行局域网内 UDP 5353 组播和 iroh 的 UDP 端口。

iOS 第一次在局域网里查找或连接电脑时，会询问是否允许 Vibeface 访问本地网络。不允许时 App 只能走网页入口；之后可在 iOS **设置 > 隐私与安全性 > 本地网络**里打开。

## 从外网访问

手机或另一台电脑要从外网打开网页，需要一个 HTTPS 页面，以及一台按设备编号把浏览器会话转发给你的 Node 的 Gateway。有三种做法：

- **官方公共节点（默认）**：打开 `https://app.vibeface.dev`。新初始化的 Node 默认加入[全网](#全网)，官方公共节点在全网表里按设备编号找到它，不需要令牌或任何服务器。见下文 [官方公共节点](#官方公共节点)。
- **自建公共节点**：在有公网地址的机器上运行一个不加入个人网络的 Node，提供网页、relay 和浏览器转发，不保存个人网络的事件或附件。个人设备不需要入站端口。
- **成员 Gateway**：让公网机器上的 Node 作为普通成员加入个人网络，同时提供网页，见本节末尾。

### 官方公共节点

官方公共节点是一台不加入任何个人网络的普通 Node，域名 `node.vibeface.dev` 只是指向 `84.54.3.78` 的 DNS-only A 记录，没有代理。它是全网的默认 bootstrap 节点，同时在全网记录里宣告 `relay` 和 `gateway` 角色，各有上限：

- **Bootstrap 节点**：UDP `84.54.3.78:4792`。它的设备编号、地址和 relay 固定在仓库的 `config/public-bootstrap.json`，Core 编入同一文件。
- **开放 relay**：`http://node.vibeface.dev:3340`，显式开放，不要求令牌；每个连接每秒最多上行 4 MiB，突发桶约 400 KiB，同时最多 128 个连接，同一来源地址（IPv6 按 /56 计）最多 8 个；整台 relay 的总出口可按需在宿主侧另设限速，部署时单独核对。
- **浏览器接入**：`https://node.vibeface.dev:4792`，即 `config/public-bootstrap.json` 的 `gateway_url`。`https://app.vibeface.dev` 只提供静态网页，网页里的 `/api/client`、`/api/info` 和 `/api/decision` 直接连这个地址，它的 `allowed_origins` 包含 App 的 origin。这个端口只接受 TLS，证书是 Let's Encrypt 签给这个域名的证书，由宿主续期后写进数据目录，Node 不重启就换用新证书。浏览器直连，限额按 TCP 对端地址计。它把浏览器会话转发给任何设备，同时转发 32 个，另有 192 个排队，同一浏览器地址最多保持 8 个连接，每个会话每秒最多 256 KiB。

`vibeface init` 和首次直接启动在空数据目录里把官方公共节点写成 `network.mesh.bootstrap`。Node 启动后在后台经它加入全网并宣告自己的记录，本机网页、维护接口和局域网发现不等待它。Node 从全网表里选经验证的开放 relay 作为候选，所以直连不通的设备之间也能经公共节点的 relay 连通。浏览器在官方页面按设备编号连接，公共节点在全网表里找到这台 Node，转发 Noise 密文；它能看到浏览器地址、目标设备编号和流量大小，看不到内容。

`vibeface status` 的 `Mesh` 一行显示全网是否开启、记录数和邻居数，`vibeface mesh status` 显示详情。入网失败不影响本机使用和局域网内同步，只是外网设备暂时找不到它。

公共节点看不到对话内容，个人网络仍按邀请和成员目录授权；一台公共节点服务多个人的 Node，各人的网络互不相通。转发名额用完时，新的浏览器会话排队，页面显示“排队中，第 n 位”；队列也满时，页面显示“访问地址正忙”；同一浏览器地址的连接已满时，新连接直接被拒，页面显示“连不上这个节点”。

不想加入全网时，初始化加 `--no-mesh`；只想换入网起点时，用 `--bootstrap '<节点链接>'` 指向你认识的第一台 Node，见[全网](#全网)。

### 自建公共节点：Linux 服务器加 nginx

下面以一台 Linux 服务器为公共节点，域名为 `vb.example.com`。个人电脑运行加入个人网络的 Node。

1. 域名解析到服务器的公网地址，用 certbot 或其他方式为它签发证书。

2. 在服务器上初始化公共节点并启动。网页监听 `127.0.0.1:4790`，relay 监听 `127.0.0.1:3340`，两者都只对 nginx 开放；iroh 用同号 UDP 4790，直接对公网开放，其他 Node 可以把它当 bootstrap 节点：

   ```sh
   export VIBEFACE_NODE_DATA_DIR='<公共节点数据目录的绝对路径>'
   vibeface init --data-dir "$VIBEFACE_NODE_DATA_DIR" \
       --public-url https://vb.example.com \
       --forward-any \
       --relay-listen 127.0.0.1:3340 --relay-url https://vb.example.com \
       --relay-open --relay-rate 65536 --relay-max-clients 512 \
       --forward-sessions 32 --forward-queue 192 --forward-rate 262144 \
       --forward-per-ip 8 --trusted-proxy 127.0.0.1
   vibeface serve --data-dir "$VIBEFACE_NODE_DATA_DIR"
   ```

   `init` 打印设备编号，它的节点链接就是 `vibeface://node/<设备编号>?addr=vb.example.com:4790&relay=https://vb.example.com`；服务运行后 `vibeface mesh share` 打印它当前的节点链接。UDP 端口必须能从公网直接访问，不能用 HTTP 反向代理替代。它默认加入全网，开放 relay 和网页入口在外网探测通过后宣告给所有 Node。`--relay-open` 让 relay 接纳任何设备，必须同时设上限：`--relay-rate` 是 relay 每秒从每个连接读取的字节数，`--relay-max-clients` 是个人网络以外的同时连接数。`--relay-max-clients-per-ip` 限制同一来源地址的连接数，只用于直接对外的 relay 端口；经 nginx 反代时 relay 看到的来源都是回环地址，不要设它。`--forward-sessions`、`--forward-queue` 和 `--forward-rate` 是同时转发的浏览器会话数、排队数和每个会话每秒的字节数；`--forward-per-ip` 是同一浏览器地址最多同时保持的 `/api/client` 连接数，含目标为本 Node 的会话，地址取自 `--trusted-proxy` 所列反代发来的 `X-Real-IP`。只给自己和熟人用时去掉 `--relay-open`，见 [私有 relay](#私有-relay)。确认能用后按 [作为后台应用运行](#作为后台应用运行) 安装服务。

3. nginx 把 relay 的三个路径转给 relay 端口，其余转给网页端口，两者都允许 WebSocket 升级：

   ```nginx
   map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
   }

   server {
    listen 443 ssl http2;
    server_name vb.example.com;
    ssl_certificate     /etc/letsencrypt/live/vb.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/vb.example.com/privkey.pem;

    location ~ ^/(relay|ping|generate_204)$ {
        proxy_pass http://127.0.0.1:3340;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header Forwarded "";
        proxy_set_header X-Forwarded-For "";
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 1h;
    }

    location / {
        proxy_pass http://127.0.0.1:4790;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header Forwarded "";
        proxy_set_header X-Forwarded-For "";
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 1h;
    }
   }
   ```

   `Host` 必须与 `public_url` 的主机名一致。Core 只在 TCP 对端列在 `--trusted-proxy`（`forwarding.trusted_proxies`）里时读取单个 `X-Real-IP`，用它按浏览器地址限制连接数和 `/api/decision` 的预算，忽略 `Forwarded` 和 `X-Forwarded-For`。decision 预算是每台 Node 同时最多处理 16 个 decision 请求，每分钟最多记 256 个来源、每来源 12 次（IPv6 按 /56 计），超出回 429；经反代而没设 `--trusted-proxy` 时，所有 decision 都记在回环这一个来源上。反代必须覆盖 `X-Real-IP` 并清空这两个转发头，后端仅监听回环地址。域名经过 CDN 时，先用官方 CDN IP 段限制 `set_real_ip_from` 的信任来源，再让 `$remote_addr` 表示经过校验的客户端地址。

4. 在个人电脑上初始化 Node 时经它入网，然后启动：

   ```sh
   vibeface init \
       --root /absolute/path/to/projects \
       --bootstrap 'vibeface://node/<公共节点设备编号>?addr=vb.example.com:4790&relay=https://vb.example.com'
   vibeface serve
   ```

   Node 经这台公共节点加入全网，从表里取到它宣告的开放 relay 作为候选，不需要令牌。

5. 在个人电脑上打开 `http://localhost:4790` 建网。之后**添加设备**生成 `vibeface://join/…` 链接和二维码。手机 App 扫码后确认名字，在个人电脑上核对 6 位安全码并点**一致，允许**。只用手机浏览器时，打开 `https://vb.example.com`，点**扫码加入**扫描**添加设备**里的二维码，或粘贴链接。

公共节点只转发浏览器与个人电脑上的 Node 之间的 Noise 密文，看不到对话内容，也不保存个人网络事件或附件；它能看到浏览器地址、目标设备编号和流量大小。另行启用文件交付服务时，它还会独立暂存交付密文，见[可选文件传输](#启用可选文件传输)。`config.json` 的 `network.relay_blocked` 列出 relay 拒绝的设备编号，修改后重启生效。

### 私有 relay

不加 `--relay-open` 的 relay 只接纳它自己、所在个人网络的成员 Node 和持有它所发邀请的加入者。还要给熟人的 Node 用时，用 `openssl rand -hex 32` 生成 64 个十六进制字符的令牌，存成权限 600 的文件，初始化 relay 所在的 Node 时加 `--relay-operator-token <令牌文件>`，relay 另外接纳持该令牌的设备，持错误令牌的 Node 连不上。

其他人的 Node 用 `--relay <URL> --relay-token '<URL>=<令牌文件>'` 初始化，`init` 把令牌写进 `config.json` 的 `network.relays`。令牌决定谁能使用这台 relay，不要放进聊天或代码仓库。令牌泄露时，停掉 relay 和使用它的 Node，换上新令牌再依次启动。

### 成员 Gateway

公网机器上的 Node 也可以作为普通成员提供网页：

1. 准备域名并解析到这台机器，例如 `vibe.example.com`。
2. 用 Caddy 或 nginx 签发证书，把 `https://vibe.example.com` 整站反代到本机 `127.0.0.1:4790`，并允许 WebSocket 升级。Caddy 只需一行：`vibe.example.com { reverse_proxy 127.0.0.1:4790 }`。
3. 在这台 Node 的 `config.json` 设置 `"public_url": "https://vibe.example.com"`，重启。
4. 用 `vibeface join` 让这台 Node 加入个人网络，之后管理设备生成邀请时会使用它的公网地址并显示二维码。

成员 Gateway 保存个人网络的完整副本，只把浏览器转发给本网络的 Node。反代只转发公开 listener，不要转发本机会话的 `local_listen`。浏览器只经 `/api/client` 跨源连接，其他路径仍要求同源。

## 不提供网页

默认启动网页。只运行节点传输、同步、Agent 与本地工具时，执行 `vibeface serve --data-dir /absolute/node-data --no-web`。直接启动同样支持 `vibeface --data-dir /absolute/node-data --no-web`。

`--no-web` 不绑定浏览器公开 listener，不提供网页、浏览器会话或浏览器转发。本地 hook、分诊、日志、SDK 工具和维护接口继续运行。其他设备仍可经个人网络连接这个 Node。关闭后不发布本机网页入口；公共节点和其他成员 Gateway 仍可转发到这个 Node。

后台服务要保持关闭网页时，在 `init` 时传入 `--no-web`，或把 `config.json` 的 `web_enabled` 设为 `false` 后重启。直接启动和 `serve` 的开关只影响本次运行。

## 命令行管理

网页能做的设置和管理都有对应命令，分两种身份：

- **本机操作者**：在这台电脑上、经只有同一用户能访问的维护 socket 调用运行中的 Node，权限同本机网页，不需要网页或 cookie。能改本机设置、Provider、relay，能读数据；不能签成员授权。
- **管理客户端**（`vibeface client`、`bots` 的写操作）：CLI 自己的设备密钥，像浏览器一样经邀请加入、双方核对短码、由管理设备签发授权，之后签它自己的写操作。Node 从不替任何人签成员授权，所以邀请、批准、撤销和恢复必须走管理客户端。

| 命令 | 身份 | 用途 |
|---|---|---|
| `call <method> [json]` | 本机操作者 | 直接调用一个客户端方法；需要管理客户端签名的 `invite`、`approve`、`grant`、`revoke`、`veto`、`approve_recovery`、`recover`、`recovery_state`、`join`、`join_withdraw` 和不带 `join_id` 的 `join_status` 被拒绝，`subscribe`、`log`、`local_access`、`node_join` 不经维护 socket 提供 |
| `config set <key> <value>` | 本机操作者 | 改 `config.json` 一项。值按 JSON 解析，不是 JSON 时当字符串；`null` 恢复默认；全网配置使用 `network.mesh.*`。按加载时的规则校验，不接受 token 和 `provider_env`；值写 `-` 时从标准输入读。Node 运行中时回复带 `restart_required: true`，重启后生效 |
| `node settings / configure / write-state / confirm-writable / diagnostics / rejoin` | 本机操作者 | 项目目录（`--root`、`--no-roots`）、本机 Bot（`--manager <JSON>`、`--no-manager`）、恢复后确认可写、诊断包、被移出后重新开始 |
| `provider configure / probe / models / test-codex` | 本机操作者 | 改 Provider（`codex`、`claude`、`opencode`、`cursor`、`pi`）设置、检查就绪、列模型、测 App Server；`configure` 的 JSON 写 `-` 时从标准输入读，带 API key 的 `env` 用这种方式传 |
| `bots list / memory` | 本机操作者 | 列 Bot、读一条记忆 |
| `bots create / delete / set-primary / set-project / schedule / remember / forget` | 管理客户端 | 用客户端密钥签名的 Bot 写操作 |
| `delivery status / list / get / providers` | 本机操作者 | 交付状态、订单和全网里提供交付的 Node |
| `relay status / volunteer on / off` | 本机操作者 | 见[公共转发](#公共转发) |
| `triage settings / configure / test-webhook / create-token / revoke-token` | 本机操作者 | 分诊、webhook 和决定 token；token 只显示一次 |
| `mesh status / records / share / bootstrap add / remove` | 本机操作者 | 见[全网](#全网) |
| `client create-network / enroll / status / invite / requests / approve / grant / revoke / recovery approve / veto / recover / call` | 管理客户端 | 建网、加入、成员管理、恢复，`call` 以客户端身份调用任意方法 |

管理客户端的密钥默认在 `~/.vibeface-client/client.json`（`--client-dir` 或 `VIBEFACE_CLIENT_DIR`），用口令经 argon2id 和 XChaCha20-Poly1305 封存。口令在终端输入，自动化用 `--passphrase-fd`。客户端经 HTTP Gateway 的 `/api/client` 连接，默认用本机 Node 的 Gateway，`--url` 指定其他 Gateway，所以目标 Node 或中转的 Gateway 必须开着网页。

不开浏览器初始化首台设备：

```sh
vibeface init --root /absolute/path/to/projects
vibeface serve
# 另一个终端
vibeface client create-network --recovery-file /absolute/path/vibeface-recovery.json --node-name 工作站
vibeface provider probe codex
```

`create-network` 用 `init` 留下的一次性本机授权，只能在 Node 所在电脑运行；恢复文件路径必须不存在，口令和恢复包口令都在终端输入。建网应答丢失时，客户端改问 Node 是否已用这次的网络编号建好，是就照常记下，否则报原错误。

让另一台电脑上的 CLI 成为管理客户端：

```sh
vibeface client invite                             # 已有管理客户端，输出十分钟内有效的一次性链接
vibeface client enroll - --name 笔记本 < 链接文件   # 新电脑，链接写 - 时从标准输入读；显示短码并等待批准
vibeface client requests                           # 已有管理客户端
vibeface client approve <join_id> --code <短码>     # 加 --manage 授予管理权限，--reject 拒绝
```

开放本机 relay 给全网：

```sh
vibeface relay volunteer on --rate 32768 --max-clients 64
vibeface relay status
```

## Node 之间的连接

Node 之间经 [iroh](https://www.iroh.computer/) QUIC 互连，设备编号就是 iroh 的 `EndpointId`，连接由 QUIC TLS 证明对端身份，再按成员目录授权。非成员的连接被拒绝。不使用 n0 的 DNS 和 pkarr 地址发布。成员 Node 的地址来自个人网络内部交换的签名地址记录；默认开启的[全网](#全网)表另外提供任何 Node 的直连地址和 home relay。同一局域网内的 Node 还经 mDNS 互相找到当前地址，见下文“局域网发现”。

每台 Node 定期为自己签一条地址记录，内容是 iroh 地址（relay URL 和直连 IP）、网页入口 `gateway_url`，以及它自己运行的 relay。成员只把对方自己运行的 relay 加为候选。同步时双方交换记录，地址变化后几秒内传到其他成员。浏览器从当前入口读取这些记录，自己验签后作为可切换的访问地址，见下文“多个访问地址”。

**局域网发现**。路由器给 Node 换了 IP 后，其他 Node 手里的地址记录要等下一次同步才更新，没有 relay 时双方可能再也连不上。所以成员 Node 在局域网用 mDNS 广播 `_vibeface._udp` 服务，同时收听其他 Node 的广播。广播的实例名、主机名和 TXT 记录 `t` 都是同一个标签，由个人网络编号、设备编号和当前小时算出，每小时更换，不含设备名称、设备编号或网络编号。成员 Node 用自己的成员目录比对标签，前后一小时的标签也算数，以容忍时钟误差。比对上的广播地址只作为拨号提示，和地址簿里的地址一起交给 iroh，并让这台 Node 立即和对方同步一次，同一 Node 10 秒内最多触发一次。对端身份仍由 QUIC TLS 证明。旁人可以重放标签，所以提示只收私网地址，同一 Node 只用最新一条广播的最多 4 个地址，广播表满时先删不属于成员的，再删最早收到的。只广播 iroh 在同一端口上监听的地址族。本机网卡地址变化后几秒内重新广播，Node 正常退出时发出 mDNS 告别；对方发出告别或约两分钟不再应答后，提示随即删除。

把 `bind` 设为具体地址（例如 `127.0.0.1`）的 Node 不启用局域网发现，尚未加入或已被移出个人网络的 Node 不广播。mDNS 无法启动时只记一条警告，Node 照常用其他地址连接。防火墙需放行局域网内 UDP 5353 端口的组播（IPv4 `224.0.0.251`、IPv6 `ff02::fb`）和 iroh 的 UDP 端口。

两台 Node 不能直连时经 relay 转发。relay 只转发 QUIC 密文；默认只接纳本 Node、当前成员 Node 和持有本 Node 所发邀请的加入者，设了 `relay_operator_token` 时另外接纳持该令牌的设备，`relay_open` 时接纳任何设备，见 [私有 relay](#私有-relay)。不使用 n0 公共 relay。网络设置在 `init` 或首次直接启动时写入 `config.json`，之后用 `vibeface config set` 修改，重启生效；`vibeface mesh bootstrap` 和网页的**公共转发**不用重启：

| 参数 | `config.json` 路径 | 作用 |
|---|---|---|
| `--relay <URL>` | `network.relays` | 其他 Node 的 relay，写成 `{"url": …}`，可重复，最多 16 个 |
| `--relay-token <URL>=<FILE>` | `network.relays[].token` | 某个 `--relay` 要求的令牌，从文件读取 |
| `--relay-listen <ADDR>` | `network.relay_listen` | 运行 TCP relay |
| `--relay-url <URL>` | `network.relay_url` | 其他 Node 访问本 relay 的 URL，必须明确提供其他 Node 可访问的 URL |
| `--relay-operator-token <FILE>` | `network.relay_operator_token` | 个人网络以外的设备出示这个令牌即可使用本 relay |
| `--relay-open` | `network.relay_open` | 本 relay 接纳任何设备，必须同时设 `relay_rate` 和 `relay_max_clients`，不能与运营者令牌同用 |
| `--relay-rate <BYTES>` | `network.relay_rate` | relay 每秒从每个连接读取的字节数，默认不限 |
| `--relay-max-clients <N>` | `network.relay_max_clients` | relay 同时保持的个人网络以外的连接数，默认不限 |
| `--relay-max-clients-per-ip <N>` | `network.relay_max_clients_per_ip` | 同一来源地址（IPv6 按 /56 计）同时保持的 TCP 连接数，含成员，默认不限 |
| 无 | `network.relay_blocked` | relay 拒绝的设备编号 |
| `--no-mesh` | `network.mesh.enabled` | 不加入全网；`init` 默认加入 |
| `--mesh-network <NAME>` | `network.mesh.network` | 全网名称，默认 `vibeface`；换名时不带默认 bootstrap 节点 |
| `--bootstrap <LINK>` | `network.mesh.bootstrap` | 你认识的第一台 Node 的节点链接 `vibeface://node/<device-id>?addr=<host>:<UDP-port>&relay=<URL>`，可重复，最多 16 个，替换默认的官方公共节点 |
| 无 | `network.mesh.allow_private` | 采用私网和回环地址上的 relay 与网关，默认关闭 |
| 无 | `network.bind` | iroh 的 UDP 监听地址，默认在 `listen` 的端口上监听全部 IPv4 和 IPv6 网卡 |

浏览器转发的设置在 `config.json` 顶层的 `forwarding`：`--forward-any`（`any`）转发给任何设备，默认只转发给本网络的 Node；`--forward-sessions`（`sessions`）是同时转发的会话数，默认 256；`--forward-queue`（`queue`）是等待名额的会话数，默认 0，两者之和最多 256；`--forward-rate`（`rate`）是每个会话每秒的字节数，默认不限；`--forward-per-ip`（`per_ip`）是同一浏览器地址（IPv6 按 /56 计）在 `listen` 上最多同时保持的 `/api/client` 连接数，含目标为本 Node 的会话，超出时在升级前回 HTTP 429，默认不限；`--trusted-proxy`（`trusted_proxies`，可重复）列出反代的地址，只有来自这些地址的连接才按单个 `X-Real-IP` 认定浏览器地址，其余以 TCP 对端为准；`/api/decision` 的预算（同时 16 个、每分钟 256 个来源、每来源 12 次）按同一地址认定。

`--tls`（顶层 `tls`）让 `listen` 只接受 TLS，要求 HTTPS 的 `public_url`。`init` 为 `public_url` 的主机名或 IP 生成自签占位证书 `tls-cert.pem` 和私钥 `tls-key.pem`；浏览器直连时把它们换成 CA 签发的证书链和私钥（例如 acme.sh `--install-cert`，见 [`deploy/README.md`](../../deploy/README.md)）。Node 在文件变化后的下一个连接重新加载，不需要重启；证书和私钥不配对或无法解析时继续用上一对，5 秒后再试。

公网 Node 承担 relay 角色。例如在服务器上用反向代理把 `https://relay.example` 转到本机 `127.0.0.1:3340`，并允许 WebSocket 升级：

```sh
vibeface init \
    --relay-listen 127.0.0.1:3340 --relay-url https://relay.example \
    --public-url https://vibe.example
vibeface join '<管理设备给出的加入链接>' --name '<设备显示名称>'
```

个人设备上的 Node 用 `--relay https://relay.example` 初始化，无需入站端口。邀请票据含入口 NodeLink；直连不通时，加入者还可在全网表查入口 Node 的 home relay，查不到时用已配置的 relay。这台 relay 不开放时只认本 Node 登记的邀请，所以只能经 relay 连通的新 Node 要用运行 relay 的那台 Node 发出的邀请加入。

公网 Node 也是普通成员，可同时运行调度或执行。relay 不读取会话内容，也不给其他设备增加任何权限。不想让公网机器保存个人网络数据时，改用 [自建公共节点](#从外网访问)。

历史按每台设备一条签名日志同步：双方交换版本向量，只拉对方缺的区间，入库前逐条验签并去重，中断后从已入库的位置续拉。对端重启后，它发来的同步请求带新的启动编号，本机随即关闭旧连接并重新同步，不等 QUIC 空闲超时。同步只写入历史和投影，不会重新执行历史中的操作；调度和执行只发生在被指定的 Node 上，见[事件 DAG 协议](node-protocol.md#事件-dag)。

网页按 1 MiB 分块把附件上传到当前入口 Node，入口重启后从已落盘的位置继续，消息只引用附件的 hash 和大小。附件下载的已收部分保存在本机私有暂存文件。断线或重启后，Node 重新核验授权并从已保存的位置继续；只有最终大小和 hash 校验通过的完整附件才能使用。暂存最多占用 256 MiB、64 个对象。连接恢复只继续传输，不重发业务操作。

## 启用可选文件传输

文件交付默认关闭，不影响已有会话同步和附件。节点发现免费，免费传输不需要钱包。付费交付只供本机 `31337` 测试链使用，不要转入真实资产。验收条件、费用和恢复边界见[文件交付实验参考](paid-delivery.md)。

S 是发送 Node，R 是接收 Node，P 是服务 Node。

1. 在 S、R 各自的可信网页管理客户端打开**设置 → 实验室**，开启**文件传输实验**，点击**打开文件传输**，在**传输设置**确认**免费传输**已开启。本机自动访问会话只能查看，须使用已加入个人网络且有管理权限的客户端操作。
2. 在 P 上启用相同服务。P 可以是不入个人网络的公共节点。公共节点没有管理网页，通过本机所有者命令应用以下 JSON 文件。命令要求对应 Node 正在运行。

   ```json
   {
       "enabled": true,
       "charity_enabled": true,
       "paid_enabled": false
   }
   ```

   ```sh
   vibeface wallet --data-dir /path/to/node-data configure /path/to/delivery-charity.json
   ```

3. 确保 S、R 和 P 能按 PeerID 建立连接。三台都加入[全网](#全网)（默认）即可：P 在全网记录里宣告 `service` 角色，S 和 R 按 PeerID 在全网表里找到对方和 P 的地址。关闭全网的 Node 只能沿用已有地址和 relay。

4. 在 S 的传输页面选择文件，在**接收方的连接 ID**和**中转设备的连接 ID**分别填写 R、P 的 PeerID，点击**下一步**，核对后点击**确认发送**。S 所在个人网络还有其他电脑时，页面先显示**发给**：R 是其中一台就直接选它；否则展开**发给别人的设备**再填写。当前原文件上限为 130816 字节。
5. 在 R 的传输页面选择该订单，点击**接收文件**，完成后点击**保存文件**。Web 把已核对文件交给浏览器保存，Mobile 写入并再次核对后提供分享副本。

断线或进程重启后，保留原订单并点击**检查进度**。不要通过另建订单处理未知结果。公益收据不表示链上解密证明，也不表示真人阅读。

付费实验还需按[proof 构建说明](../../crates/delivery/proof/README.md)配置 Linux prover，并按[合约说明](../../contracts/delivery/README.md)固定本机测试部署。仅切换网页开关不能创建这些配置。完整进程验收见[e2e 的受保护付费模式](e2e.md#验证受保护付费交付)。

在已启用服务的本机 Node 上管理独立钱包，口令由 TTY 关闭回显输入。以下命令不接受网页远程口令。

```sh
vibeface wallet --data-dir /path/to/node-data create
vibeface wallet --data-dir /path/to/node-data unlock
vibeface wallet --data-dir /path/to/node-data status
vibeface wallet --data-dir /path/to/node-data lock
vibeface wallet --data-dir /path/to/node-data backup /path/to/new-wallet-backup.json
```

自动化可用 `--passphrase-fd` 从所有者私有文件或管道读取口令。不要把口令写进命令参数或环境变量。钱包每次重启都保持锁定，损坏时显示 `unavailable`，只能在本机从独立备份恢复，不能覆盖创建。

钱包备份和个人恢复文件都不包含订单接收私钥。停掉 Node 后备份完整数据目录，尤其是整个 `delivery/`。注册、轮换和撤销接收密钥的命令及原意图重试规则见[接收密钥和恢复材料](paid-delivery.md#接收密钥和恢复材料)。

## 全网

每台 Node 默认加入同一张全网表：向全网宣告一条自己签名的记录，内容是设备编号、直连地址、home relay 和它提供的角色（`relay`、`gateway`、`service`），同时保存并转发所有 Node 的记录。iroh 拨号时先查本地表，表里没有时问邻居。记录里的 IP 对全网可见。全网不合并个人网络，也不授予成员权限；加入仍需邀请和批准。协议见[全网层](design/mesh.md)。

`init` 和首次直接启动把官方公共节点写成默认 bootstrap 节点，地址由 `config/public-bootstrap.json` 的 `issuer`、`udp_host`、`udp_port` 和 `relay_url` 生成：

```text
vibeface://node/<issuer>?addr=84.54.3.78:4792&relay=http://node.vibeface.dev:3340
```

表保存在数据目录的 `mesh.sqlite3`。重启后先用旧表里的 Node 入网，bootstrap 节点不可达也能回到全网。任何在表里的 Node 都能当入网起点，官方公共节点只是默认值。

- `--no-mesh`：不加入全网，只用个人网络内的地址、局域网发现和配置的 relay。
- `--bootstrap <LINK>`（可重复）：换成你认识的第一台 Node，取它的节点链接。任何 UDP 端口或 relay 能从这里访问的 Node 都可以。
- `--mesh-network <NAME>`：加入另一张独立的表，不带默认 bootstrap 节点，一般同时给 `--bootstrap`。

```sh
vibeface mesh status
vibeface mesh records --role relay
vibeface mesh share
vibeface mesh bootstrap add 'vibeface://node/<设备编号>?addr=<主机>:<UDP 端口>'
vibeface mesh bootstrap remove <设备编号>
```

两种 `vibeface://` 链接用途不同：节点链接 `vibeface://node/<设备编号>?addr=<主机>:<UDP 端口>&relay=<URL>` 说明一台 Node 是谁、在哪里，最多 4 个 `addr`、1 个 `relay`，公开无妨，用作 bootstrap；加入链接 `vibeface://join/vibeface1…` 加入个人网络，含一次性 secret，只交给自己的设备。`vibeface mesh share` 打印运行中的 Node 的节点链接，网页设备页「公共转发」旁的「节点链接」显示同一条并可复制。格式见[两种链接](design/mesh.md#两种链接)。

`mesh bootstrap add|remove` 写入 `config.json` 的 `network.mesh.bootstrap`，Node 运行时立即改用新列表。开关全网或换网络名时，用 `vibeface config set network.mesh.enabled false` 或 `vibeface config set network.mesh.network <名称>` 后重启 Node，不要重新运行 `init`，也不需要重新创建个人网络。

Node 从整张表里抽取开放 relay 并行验证，先按历史通过次数、再按延迟取最好的 8 台加入候选，同一网段（IPv4 /24、IPv6 /48）只取 1 台，iroh 从中选 home relay。配置的 relay、本个人网络成员的 relay、bootstrap 节点的 relay 和自己的 relay 始终保留。私网和回环地址上的 relay 与网关默认不用，`network.mesh.allow_private` 打开后才用，供局域网和测试使用。

网卡上看不到公网地址的 Node（如云主机上的容器）用 `vibeface config set network.mesh.advertise '["<公网 IP>:<UDP 端口>"]'` 宣告它，最多 8 条，排在全网记录和节点链接的最前面，重启后生效。见[两种链接](design/mesh.md#两种链接)。

全网不保证所有 NAT 类型都能直连。对称 NAT、UDP 被封锁或双方没有可用直连路径时，业务流量经 relay 转发，Node 自动选择。

### 公共转发

运行 relay 的 Node 可以把它开放给全网：网页设备页的**公共转发**开关，或 `vibeface relay volunteer on|off`（`--url`、`--listen`、`--rate`、`--max-clients`、`--max-clients-per-ip` 改地址和限额，不给的保持不变），`vibeface relay status` 查看状态。打开后 relay 接纳任何设备，默认每个连接 16 KiB/s、最多 128 个连接、同一地址最多 8 个，地址和限额可在同一卡片修改。它先请邻居（最多 3 台）从外网探测 relay 地址，通过后才在记录里宣告 `relay` 角色。关闭后从记录里移除，并撤掉打开时设的开放和限额；只为公共转发运行的 relay 连同监听和 URL 一起停掉，`relay_operator_token` 和屏蔽列表保留，有屏蔽列表时 relay 继续为本个人网络运行。relay 只转发 QUIC 密文，运营者能看到连接的设备编号、地址和流量大小。

## 多个访问地址

每台启用 Gateway 的 Node 都是同一个人网络的一个访问地址。浏览器连上任意一台后，会经它连到目标 Node：Noise 握手仍在浏览器和目标之间完成，中间的 Gateway 只转发密文；目标不是本网络成员时，Gateway 回“目标不在我的设备里”。

加入链接和最后的重连都按设备编号经“接入地址”找到目标。官方页面和手机 App 默认用官方公共节点的 `gateway_url`，Node 自己提供的页面默认用本页的 origin；在连接页或设置 → 高级 → 连接 → 接入地址可以改成自己的 Gateway，地址只存在这台设备上，“恢复默认”清除它。

左下角的连接状态显示在线、切换中或离线，点开可看到当前访问地址和其他可切换的地址，每个地址标明“公网”或“仅本机或局域网”。只有带公网 HTTPS `gateway_url` 的地址算公网，邀请的二维码只用公网地址。

当前访问地址断开时，页面先重试它，再按最近成功的顺序试其他地址，不需要重新加入或刷新。还没确认送达的消息保存在浏览器 IndexedDB 中，切换后用原来的签名原样重发，Node 按消息编号去重，调度 Node 只执行一次。同一浏览器的多个标签页由其中一个负责重发和探测入口，其他标签页跟随它切换。页面所在 origin 的 Gateway 不可达时，刷新后应用外壳从 service worker 缓存打开，再经其他访问地址恢复会话。

成员 Gateway 的 origin 自动被其他成员的 `/api/client` 接受，无需逐个写进 `allowed_origins`。撤销一台 Node 后，其他 Gateway 不再转发到它，浏览器也不再把它列为访问地址。

## 创建机器人并处理结果

连接自己的设备后，创建一个有名称的机器人，按需填写职责和项目。进入机器人即可直接聊天，每个机器人保留自己的长期历史。创建机器人只保存定义，不启动模型；首次发消息时，程序选择已授权且可用的聊天 Agent。

机器人定义、聊天历史和本机 SDK 会话分开保存。机器人项目配置只是执行偏好，不授予目录或设备权限；执行时仍检查 Node 真实授权。多个机器人可以使用同一 Node 的 SDK 配置，但不共用聊天历史或本机 SDK 缓存。设备、连接和恢复在设置中。

普通查询可以直接回答，本机工作使用 SDK 的宿主工具，远端工作通过 Agent 任务消息委派。日常操作不需要创建任务单、打开执行会话或选择调度器。进展、补充输入和结果都回到原机器人的聊天。

会话的调度设备由本人在建会话时签名指定，每次更换都写一条带本人签名、epoch 加一的负责人记录（`set_owner`）。调度设备离线而当前连接的设备能运行管理 Agent 时，聊天里出现“X 离线，对话在等它”，点**换到 Y**（Y 是当前设备的名称）即可换过来，排队的消息在新设备上继续回复。新调度设备只按共享记录和上下文检查点重建上下文，不重放已经执行的工作。旧调度设备看到更换后会停下正在进行的回复，并拒绝它之后的工具调用。每个定时时刻由当时的调度设备在共享记录里领取，本机已有有效领取记录的时刻不再排队；错过太久而跳过的时刻也会领取。每个定时任务只看最新到期的时刻：同一时刻只领一次；上一次运行还在排队时不领新时刻，错过的中间时刻并入最新到期的那个；晚于 10 分钟的时刻只记领取并跳过；会话队列满 256 项时也不领。上一次运行已经开始则不等待，所以 Parallel 的 Provider 在 `machine_slots` 允许时，同一定时任务的不同时刻可以重叠运行；Serial 的 Provider 仍串行。新设备不领取早于或等于换负责人记录时间的时刻，并等待 5 分钟接管宽限期，让旧设备同步领取记录。schedule 定义、启停和接管时间使用事件首次在本机落库的 `seen_at_ms`，不受写入方时钟偏差影响。旧设备断网超过宽限期且尚未得知负责人变更时，新旧设备仍可能执行同一时刻。详见 [Schedule](design/agent-capabilities.md#1-schedule)。

发送后先看状态。`pending_delivery` 表示入口已保存消息，正在投递给原调度设备；只有目标持久入队后才是 `queued`。排队不表示模型已开始，`running` 才表示已跨过 SDK 启动边界。目标离线、能力不满足或回执丢失时，保留原目标与消息身份核对，不自动改派另一台设备。请求没能发出去的投递最多保留 7 天，之后停止投递，本机把它记为已取消（“一直没能送到负责这个对话的设备，已停止投递”），需要时重新发送；目标可能已经收到的投递不受这个期限影响，继续按原身份核对。

管理 Agent 忙时，追加消息进入持久队列。尚未开始的本人消息优先于工作结果等后续轮次，同一 Bot 的主聊天一次只运行一个管理轮。独立 Agent task 各有本机 session 和 Memory staging writer，定时 routine 每次使用独立临时 session，不复用主聊天的 token、Context 或原生历史。管理轮派发工作后即结束，不等待工作；工作结束时它的结果作为新的一轮入队，Agent 汇报并可继续派发。关闭网页不会停止 Node 上的工作，但执行设备关机、休眠或断网会影响推进。

`vibeface tool` 供正在运行的 Bot 轮次调用。Node 为该轮注入工具地址和 `VIBEFACE_TOOL_TOKEN`，并在轮次结束后撤销权限。普通终端不会继承这份令牌。不要从其他会话读取或复制令牌，也不要把已登录网页的凭据用于工具入口。

要交办新工作，请用已加入个人网络、持有成员签名身份的浏览器打开 Bot 聊天，发送包含目标、项目目录和范围的新任务，让 Bot 在新一轮调用 `dispatch_work`。浏览器尚未加入时，先按[添加自己的设备](#添加自己的设备)完成客户端加入和批准。普通终端可读取状态、配置本机，例如 `vibeface node settings`、`vibeface node configure`；本机操作者权限和本机管理 cookie 都不能代替成员签名派发。

需要停止时，区分以下动作：

- **停止当前回复**只请求取消当前管理轮，并撤销该轮的 Node 工具权限。已输出的部分回复保留为一条标记“已停止”的回答。取消待确认时不能当作已经停止，也不停止已派发的工作。
- **停止工作**作用于选中的工作，中断它的原生 turn，并一并停止它委派出的工作。任何入口都能停止其他设备上的工作。停止请求先存在本机再发送，直到工作结束都不会放弃：目标离线时入口以 3 秒起、最长 1 分钟的间隔持续投递，设备上线后照样收到并停下；执行设备在 `turn/interrupt` 失败或重启后先读回合再重发，回合已结束就不再中断。页面显示“停止中”，30 秒仍未确认显示“还在尝试停止”。执行器接受中断后 30 秒回合仍未结束时再读一次：仍在运行就再发，读不到则进入待核对。

Codex、Claude Code、pi 和 OpenCode 的活动输入走各自原生补充路径。每条输入区分设备保存、执行设备接纳、服务接受、实际回合归属和结果未知，不能仅凭提交成功显示 Bot 已读。完整附件按同目标顺序交付。当前 Cursor ACP 适配器未提供原生 steer，活动补充仍有缺口。Codex 线程创建时把本轮工具令牌和本机工具地址写进 Shell 环境，续接同一线程沿用该令牌；每次使用仍核验当前 attempt 和权限围栏。Node 重启沿用上次的工具端口，端口变化时 Codex 开新线程；Claude Code、pi、OpenCode 和 Cursor 每轮重新拿到工具地址，原会话继续使用。Codex 以 App Server 回合结束确认停止。Claude Code、pi 和 OpenCode 以 Provider 终态或受管进程退出确认，Cursor 须 Provider 终态。停止得到确认时保留 native session，下一轮接着用；无法确认时进入待确认并保留部分回复，native session 作废，下一轮重建。停止回复与停止已派发工作分别操作。

Agent 通过 Node 的 `dispatch_work` 工具派发工作，例如 `vibeface tool dispatch_work --json '{"title":"跑测试","prompt":"...","cwd":"...","call_ref":"REF","target_node":"<设备编号>"}'`。`title` 是给本人看的几个字，任务卡片以它为名，`prompt` 放在详细信息里。省略 `target_node` 时派发到本机，由 `agent` 指定的产品执行。即使启用了多个执行产品，也可省略 `agent`：新工作优先使用当前 Bot 的产品，未启用该产品执行时选第一个已启用的产品；带 `thread` 或 `continues` 时沿用原工作的产品。Codex 工作由 CLI 先向 Node 登记，再直接连本机 App Server 开线程、以完全访问（`approvalPolicy=never`、`danger-full-access`）发一个 turn，Node 记录并观察它。`target_node` 是另一台设备时，任务交给那台设备的协调 Agent，作为它的一轮执行，由它在本机派发，不能再向其他设备派发；远端任务由目标 Bot 选择并冻结模型。`continues` 填原工作编号时，在原工作的 thread 上继续；`thread` 填本机已有线程时，消息进入该线程，与 `continues` 互斥。目标 Node 核对派发方仍是成员且处于进行中的调度轮次，并要求 `cwd` 位于目标自己 `config.json` 的 `roots` 内，不满足时拒绝，页面显示“未接收”。同一轮用同一 `call_ref` 重试得到同一工作，不会启动第二个 turn；结果不明时用 `call_lookup` 查询。另一台设备 30 分钟还没接收任务时，Node 给派发的 Bot 写一条一次性提醒，由它告诉本人任务还没送到；派发仍显示“等设备接收”并继续投递，不重发，也不改变状态。工作结果无法确认满 5 分钟仍没有结清时，同样提醒一次，说明它在等本人确认；本人确认后 Bot 照常收到结果。

协调 Agent 的 Shell 完全访问本机，可以改文件、跑 git 和 gh。它用 `vibeface codex call <method> [json]` 调用 App Server 的读取和线程管理方法，开始、引导或停止回合的方法（`turn/start`、`turn/steer`、`turn/interrupt`、`thread/start`、`thread/fork`、`thread/compact/start`、`thread/shellCommand`、`thread/revert`、`thread/inject_items`、`review/start`）一律拒绝，改用 `dispatch_work`、`codex send` 和 `interrupt_work`，让每个回合都是 Node 登记过的工作；`vibeface codex send <thread> <text> --id <id>` 给已有会话插话（回合进行中时 steer，否则开新回合）。向本人已有会话发送时，见 [Codex App Server 配置](node-protocol.md#codex-app-server-配置)。这条消息是本轮的一项工作，与 `dispatch_work` 相同：发送前向 Node 登记，`--id` 即 `call_ref`，Node 观察它所在的回合，结束后结果作为 `work_result` 轮回到 Bot；同一轮同一 `--id` 再次执行只回读、绝不重发，换了内容或会话则拒绝。Node 发送前读取并规范化线程的真实目录，核对它位于本机 `roots` 内。给出 `cwd` 时还须与真实目录一致。它只能在 Bot 的一轮里运行，因为它要用这一轮的工具令牌；Cursor 的 Shell 没有这个令牌，Cursor 回合用带 `thread` 的 `dispatch_work` 工具做同样的事。`vibeface codex watch <thread>` 查看事件，`vibeface log <level> <message> --conversation <id>` 把它遇到的问题写进 Node 日志（经本机监听器的 `/api/log`，边界与 `/api/hooks`、`/api/triage` 相同：回环来源、无 `Origin`、无转发头，并带数据目录 `local-access.json` 里的所有者 bearer，命令按该文件记录的 origin 发请求；同一 OS 账户的完整 Shell 本就能读这个文件，所以这不是进程沙箱隔离）。

Codex 默认 bypass，正常不会发起请求。仍发起的请求（审批、提问、登录等）由 Node 挂起并立即唤醒协调 Agent：它用 `vibeface requests` 查看，`vibeface respond <request_id> '<result-json>'` 回答，同一请求只回答一次。需要本人拍板时，它用 `vibeface triage raise --event-id <ID> --request-id <请求> --question <问题>` 在拥有该会话的 Bot 聊天里提问，按项目设置也经 webhook 转发 Grok Bot。挂起的审批只用 Node 给出的“允许本次”（原请求支持时）和“拒绝”，`--choice` 不用于挂起的审批；不带 `--request-id` 的普通提问必须给 2 到 3 个互不相同的选项。提问挂住请求直到有回答。本人答案沿独立私有控制队列回到原执行设备，不等待被挂起 Task 的 scheduler 槽位。基础审批只按原请求动作递交，文字题由捕获配置的新协调会话按原题型整理。普通问题仍在原 Task 或 Main 排后续轮，未知结果只查询。没有协调 Agent，或它 120 秒内既没回答也没提问时，Node 按方法拒绝并记录。等待回答的 hook 挂起的请求同样经 `vibeface requests` 和 `vibeface respond` 处理，30 秒内没有回答时交回会话自己决定。没有协调 Agent 时分诊事件直接丢弃。协调 Agent 每次启动分诊都预占一次额度，上限同为 `daily_decision_limit`，但与 Bot 的自动轮次分开记账，不占它们的额度。本人显式回答原请求的私有回答控制不受预算暂停影响，仍计入分诊次数。额度用完时保留未审阅事件，尚未得到本人答案的挂起请求仍按原期限兜底；额度恢复后只重新审阅事件，不重放原工具或已执行的工作。只有当前进程确认模型未启动时才退还原日额度；启动后失败、结果未知或 Node 重启时不退款，也不自动重跑该批事件。设置和诊断包显示已用额度、上限、下次尝试时间，以及待审阅、处理中和结果未知的事件数。协调 Agent 能看到拥有该会话的 Bot 的说明开头和最新记忆，各有长度上限。hook 挂起的 `continue` 只在执行本人已要求的事时代发；下一步需要本人决定、难以撤销或需要本人未给的授权时，改为提问。不是 Bot 发起的交互会话由运行它的设备归给主 Bot；Bot 每轮能看到名下的会话，自己判断后用 `hand_over_session` 转给其他 Bot 或不再关注；`codex exec`、子代理等后台会话不处理，见 [聊天里的提问与回答](design/questions-in-chat.md)。

在设备设置中开启 Codex Bot 或任务执行，并检查程序路径。也可以让 Bot 用 `propose_provider_config` 提议 App Server socket、会话扫描目录或可用文件夹（`roots`），再在聊天中批准。首次开启 Codex Bot 时，设备设置同时开启任务执行，并可添加家目录下建议的项目文件夹（`node_settings.suggested_roots`）。验证时查看聊天中工作的实际状态。配置字段和默认行为见 [Codex App Server 配置](node-protocol.md#codex-app-server-配置)。

App Server 重启或重连后，Node 只读复查未结束的工作，不重发旧指令。读不到原 turn 的工作标为“待核对”，由本人附证据结清。目标设备在线但已没有原工作记录时也一样：缺少记录不等于没执行，Node 不重新派发，只接受本人签名的一次结清。

普通执行的终态结果自动送回原聊天，协调 Agent 以完整权限汇报，可以继续派发工作。

普通进度和通知不调用管理模型。`daily_decision_limit` 只限制当前 Node、当前个人网络在 UTC 当天非本人触发的管理调用，本人主动聊天不消耗这个额度。协调 Agent 的分诊唤醒按同一上限另行计数。失败的调用也可能消耗已预留次数。各 Node 分别记账，不构成全网 token 或费用硬上限。额度耗尽时，原始结果和通知仍保留；要用这份额度的回合（工作结果汇报、Bot 间消息、定时任务和 Agent task）留在队列里，显示“等待每日自动回合额度恢复”（`budget_exhausted`），UTC 次日额度恢复后继续，不记为失败，也不挡住本人的消息。

Codex 结束一轮不等于交付目标已经达成，由本人核对产物后确认。停止回复不会自动停止已经运行的进程，仍需核对后台工作的实际状态。

未读提醒保留原 Bot Main、Task 或频道目标。无法确定来源时保留未知，不默认跳回主聊天。普通通知不消耗模型调用；浏览器提醒取决于浏览器支持与设置中的通知权限。关闭网页后没有独立的手机推送服务。

从另一台入口打开原会话，可只读观察原管理节点和执行节点的临时进度。重连后读取持久状态，缺失的临时文字不会触发重做。缓存状态会标明新鲜度，离线时不能据此确认远端仍在运行。长文本结果可在聊天中展开或下载；尚未同步的附件需等待原副本可达，只有哈希不能补回正文。

## 待核对

网络断开或进程中断后，工作可能已经执行，但回执未保存。Node 不自动重新调用 SDK 或向其他设备重复派发，而是把无法确认的工作列入聊天中的同一个待核对列表。

管理 SDK 已返回明确结果时，Node 先将最终结果保存到本机。历史依赖暂未补齐或最终事件暂时写入失败时，只补发最终记录，不重新调用 SDK。

管理轮重启或 SDK 进程退出无法确认时，原轮进入终态 `interrupted`，不重跑原触发，也不冻结会话。协调 Agent 可以完全访问宿主机；Codex 使用 `danger-full-access`，Claude Code 使用 `bypassPermissions`。封存 Node 工具权限不能证明未确认退出的进程已停止，也不能收回宿主工具权限。原生工作经 `dispatch_work` 登记后单独观察。因此仍登记一条管理进程待核对，关联它的进程组、原生 turn 和 Agent 任务。原生 turn 结果未知时登记原生待核对。同一工作只显示一条待核对：另一台设备代为执行的任务结果未知时，只显示该工作的一条，结清它时一并结清那一轮管理进程。详细边界见 [执行权限与项目目录](privacy-security.md#执行权限与项目目录)。

每条待核对记录有三个选择：「不确定，再查一次」只读查询原设备，管理进程项只确认进程组是否已退出，原生项补查原 turn；「做完了」和「没做完」由本人检查实际进程、项目产物和外部副作用后提交，备注可选。工作的选择带本人签名，成为该工作的结果，其他入口看到同一结果。原 turn 的结果可读时直接显示。进程运行期间对本机服务的副作用只能由本人确认。模型不能结清待核对，确认也不重放原任务。失联不能证明远端进程已停止。

A 已派发 B 后掉线时，从 C 打开原业务会话，等待 DAG 补齐，再核对 B 的实际执行状态。缺失历史、App Server 不可达和结果未知分别显示，不能通过创建同名新任务代替恢复。

本机 scheduler 按 Provider descriptor 检查实际 Bot/provider instance 的并发能力。Serial instance 的回合互斥，其他 Bot 可并行；Parallel instance 可同时运行主聊天和独立 task。`config.json` 的 `scheduling.machine_slots` 默认 4，限制本机所有 Bot 协调回合；`scheduling.task_limit` 默认 2，限制单个 Bot 的并行 Agent task。两者不限制独立编码工作的执行器。结果未知的回合继续占用它原来的那一个 slot，先核对再释放。排队状态按真实 gate 显示当前回合、steer 核对、Provider 串行、task 上限、机器 slot、待核对、启动重试或每日额度用完。本人消息、回答和业务 Task 优先于后台触发；同一类里，最早受理的任务仍在排队的会话先开始，会话内按 sequence；受阻 task 不挡住可运行的本人消息。全机共用一个顺序，因为机器 slot 和 task 上限由所有会话共享。领取前的准备失败不会让任务一直占住队首：等待无法恢复的情况（任务受理时的 AI 服务已不是本机 Bot、任务记录已不在、任务目录已失效或被收回）直接以未开始的失败结束，并写出失败回复；其他准备失败从 10 秒起翻倍退避，最长 5 分钟，退避期间该会话显示 `start_retry`，其他会话照常领取，连续 6 次失败后同样以失败结束。任务受理的 AI 服务换掉后，该任务会话里仍在排队的回答和后续触发一并以失败结束，不再因任务已结束而保留。业务 Task Assignment 在本机核验已声明资源目录冲突，同目录写任务需要等待。`dispatch_work` 派出的新工作也一样：目录正被另一项工作、Assignment 或其他 Bot 的回合使用时，它保持已接收并显示“等待正在使用的工作目录释放”，占用方结束后按等待先后自动启动，等待中可以随时停止；发进已有会话的工作（`thread`）不排队，仍被拒绝。该约束不构成跨设备全局文件锁。要让多项工作同时修改同一个 git 项目，给 `dispatch_work` 加 `isolation: "worktree"`：Node 在数据目录的 `works/<work_id>/` 下从项目当前 HEAD 新建分支 `vibeface/<work_id>` 和独立 worktree，工作在其中运行，不与其他工作抢目录。Node 不合并也不删除它，工作结果里带 worktree 路径和分支，由 Bot 审阅后合并或丢弃；未提交的改动不会进入新 worktree。非 git 项目仍用独立根目录隔离。

浏览器在 IndexedDB 中逐条保存输入、附件和设备签名。入口确认保存后由入口继续投递，客户端回读原消息的逐阶段状态；历史确认接纳后才清理普通本地记录。拒绝和未知项保留原身份，查询结果未知不重发。只有明确未开始且 Node 允许重试的失败输入，才显示“重试原输入”，用新的签名 Release 继续原任务。取消的输入不能复活。详细回执与幂等边界见 [可靠调度回执](node-protocol.md#可靠调度回执)。

## 作为后台应用运行

`vibeface` 是节点主进程，也是本机管理 CLI。先用前台 `serve` 确认配置，再按 Ctrl-C 停止前台进程，安装用户级服务：

```sh
vibeface service install
vibeface status
vibeface service status
```

GitHub 受管安装通过安装根目录下固定的 `current/vibeface` 启动，并注册每小时自动更新。npm 安装通过包内固定的原生程序路径启动，更新由 npm 管理。受管服务会使用已保存的安装根和渠道，首次安装时可从正在执行的受管包确定。

每个系统用户管理一个 Node 服务。各服务命令核对 `--data-dir` 与已安装服务一致，再操作该服务。省略参数时使用 `VIBEFACE_DATA_DIR`，未设置时使用 `~/.vibeface`。管理其他数据目录时显式传入绝对路径。

`status` 通过私有维护 socket 检查运行中的 Node，并核对设备编号，不要求安装服务。它输出设备编号、监听地址、运行版本、写入状态（`Writes`），以及每台其他成员 Node 最近一次同步是否连上、直连还是经中继、往返时间和多久之前完成（`Peer`）。`status --json` 输出同样内容，不输出接入授权材料。已停止或无法连接时返回非零退出码。`vibeface health` 经同一 socket 读取 Node 健康检查发现的问题和最近 1 小时的 warn、error 统计，见 [排障](troubleshooting.md#看健康检查)。`service status` 则展示 launchd 或 systemd 的 Node 和更新服务状态。各项含义见 [排障](troubleshooting.md)。

```sh
vibeface status --json
vibeface service stop
vibeface service start
vibeface service restart
```

macOS 使用当前登录用户的 launchd agent，Linux 使用 `systemd --user`，Windows 使用当前用户的计划任务。Node 无论前台还是后台都把 info 级日志写到数据目录的 `node.log`（JSON lines，用 `vibeface logs` 查看）；后台运行时 macOS 的 `service.stderr.log` 和 Linux 的用户 journal 只剩崩溃输出。退出登录后仍需运行的 Linux 主机，由管理员按主机策略启用该用户的 lingering。

后台服务不保证继承终端的 PATH 或临时环境变量。在 `config.json` 使用 Provider 的绝对路径，并通过对应服务管理器配置模型凭证。安装脚本不保存或复制密钥。

卸载同时移除 Node 服务和更新定时服务，不删除身份、配置和历史：

```sh
vibeface service uninstall
```

## 选择更新渠道

自动更新需要完整发布包与受管安装目录。固定的 `current` 符号链接指向当前包，Node 用户服务也通过该路径启动。首次安装方式见 [构建与发布](install.md#github-完整包安装)。

选择 Stable 渠道：

```sh
"$VIBEFACE_INSTALL_ROOT/current/vibeface" update configure \
    --install-root "$VIBEFACE_INSTALL_ROOT" \
    --channel stable
```

将 `stable` 改为 `hourly` 可跟随开发预发布。Stable 尚无正式版时会等待。切换渠道只考虑新于当前安装的版本。

查看策略和最近结果、主动检查或立即尝试升级：

```sh
"$VIBEFACE_INSTALL_ROOT/current/vibeface" update status
"$VIBEFACE_INSTALL_ROOT/current/vibeface" update check
"$VIBEFACE_INSTALL_ROOT/current/vibeface" update apply
```

`check` 只查询与校验版本信息。`apply` 仅安装声明与当前数据格式兼容的包，需要安全的空闲窗口。待投递消息、排队与活动管理轮、活动任务和待核对记录都会阻止安装，先完成或核对原任务，不需要关闭网页。升级不会调用模型或修改 Provider 密钥。

自动更新使用当前账户的定时服务。macOS 在载入时及每小时检查。Linux systemd 用户定时器和 Windows 计划任务每小时检查。Linux 退出登录后能否继续运行取决于 lingering。节点停止、忙碌或有待核对结果时会推迟更新。更新日志位于数据目录的 `update.stdout.log` 与 `update.stderr.log`，`vibeface service status` 可查看定时任务状态。

更新器先核对包和存储兼容声明，再停止 Node 并切换 `current`。新进程健康检查失败时只恢复上一份程序入口，不自动还原数据库；会话、身份、配置和凭证仍保存在原数据目录。校验、网络和安装失败可通过 `update status` 与更新日志查看。

新进程通过健康检查并开放接单后才消费队列。存在新版本未处理的调度记录时，不支持任意手动复制旧程序降级；受管回退限于尚未开放接单或已经安全排空的状态。DAG 同步和恢复只补历史、重算视图，不从历史重新生成执行。

## 备份与恢复

建网时网页生成加密恢复文件，下载并确认与密码分开保存后才建网。之后在管理设备的**设置 → 安全 → 恢复密码**，用当前恢复文件和旧密码换新密码，同时下载新文件，旧文件随即作废；网页不单独导出恢复文件。密码只保护恢复材料，不发送给 Node，不作为节点连接密码。

网页建网和换恢复密码时，新恢复密码都要输入两遍，两遍不一致不能继续；手机换恢复密码时新密码只输一次。网页和手机按同一规则检查是否足够强，输入框下方用图标和一个词显示强度（太弱、可用、较强），太弱的不接受：

- 少于 8 个字符。
- 常见密码（如 `password`、`iloveyou`，结尾加数字或符号也算），只有 3 种以内的字符，或键盘、数字、字母上的连续一串（如 `12345678`、`qwertyui`、`abcdefgh`，正反都算）。
- 少于 12 个字符且只用字母、数字、其他字符中的一类。

16 个字符以上，或 12 个字符以上且混用两类，显示较强。设置 → 安全显示管理设备有几台、有没有等待生效的找回，以及当前恢复密码的设置日期。

恢复包包含个人网络的恢复签名身份与成员授权记录，用于建立新的管理授权。客户端恢复时生成新的设备密钥，不复制丢失设备的日常身份。更换成员目录的找回先保存新恢复文件再提交，默认有 48 小时等待期，原目录中的有效管理设备可否决，也可在提醒卡片上点“立即生效”并再次确认。发起方不能撤回。等待期间，管理设备的网页每个页面顶部都有红色横条，侧栏“消息”显示红色盾牌，消息首页待处理分区里的卡片可以**拦下**。卡片上的**是我，收起提醒**只在这台设备本次打开期间收起提醒，不放行，找回仍在等待期结束后生效；设置 → 安全仍显示它。发起找回的页面每 10 秒查一次结果，被拦下或生效后自动更新。等待记录只保存在发起找回的网址里，换一个网址（如从本机端口换到网页端口）打开看不到，要在原网址查看。恢复生效后使用更高的授权 epoch，获知生效记录的 Node 拒绝过期授权。只轮换恢复密钥的操作立即生效，详见 [撤销与恢复](privacy-security.md#撤销与恢复)。

恢复身份不会自动找回聊天正文、工程文件或 Codex 会话的隐藏状态。业务历史仍需可达的授权副本或独立数据备份，详见 [同步与备份](history-sync.md#同步与备份各自负责什么)。缺少材料时明确停止，不创建看似相同的新身份替代原网络。

从备份、快照或旧磁盘恢复的 Node 启动后先与其他成员 Node 对齐，每台其他 Node 都确认它没有漏掉以前写过的内容才开始写入；还没确认的 Node 都连不上时保持只读，由本人在网页上确认“不是从备份恢复的”后才写。同一数据目录的两份副本都写了内容时，两份都停止写入，分叉后的内容在移除这台设备前都不计入；移除时保留当前连接的电脑上的那份，再用新数据目录重新加入。处理方法见 [排障](troubleshooting.md#写入状态)。

在**我的设备**中移除丢失设备。收到签名撤销记录的端点拒绝后续操作，已建立会话也重新验权。离线分区收到记录前不能立即生效，撤销不能抹除对方已经读过的数据，也不强制停止已运行的外部进程；移除前的确认会说明“它已经拿到的内容删不掉”。被移除设备上还没有结果的工作由会话的调度设备记为待确认（“设备已移除，结果无法确认。”），由你确认做完没有，不会一直挂起，也不会当作没执行；还在等它接收的派发显示“结果未知”，Bot 会收到一次通知。

停掉 Node 后备份完整数据目录，保留 SQLite 数据库及未合并的 WAL。模型 key、本机私钥、原生会话正文和本地私有存储留在本机，不进入共享 DAG。任务的安全 thread/turn 标识可随工作记录共享，用于结果查询。完整目录备份含敏感信息，按本机凭证保管。不要复制运行中的 SQLite 文件来实现节点同步。

存储使用 `rusqlite`，没有 ORM。设备授权、配对回执和业务记录共用单一 `node.sqlite3` 及同一个 Store 事务。Atlas HCL 为 `apps/core/schema.hcl`，唯一 initial SQL 和校验清单位于 `apps/core/migrations/`。数据格式为 epoch 1，数据库 `user_version` 为 1，直接初始化最终结构，不提供库迁移。不同 epoch 的程序和数据目录不能混用。Core 同时校验所需表和列；即使同为 epoch 1，缺少当前字段的旧库也会被拒绝，不自动补列或清空目录。每条事件的本机因果索引区分实际日志分叉，不以同作者的最大序号代替已知事件。该索引不进入签名事件或同步协议，投影重建也不重放执行。交付账本 `delivery/service.sqlite3` 也仅接受 `user_version=1`，只在空库中创建 `apps/core/src/delivery/schema.sql` 的最终结构。监控历史正文、附件和服务日志的磁盘占用。
