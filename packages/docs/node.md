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

Bot 采用当前接入节点启用的 Agent 回复对话。每张工单另选执行节点、工作目录和 Agent。两者都只使用该电脑上的本机程序与登录。需要准备执行环境时，见[配置 Agent 和项目目录](onboarding.md#配置-agent-和项目目录)。

当前共享 Bot 和工单支持 `codex`、`claude`、`antigravity`。在执行电脑上准备对应的 CLI 与登录。可通过 `vibeface node settings` 查看设置，按[首次配置说明](onboarding.md#配置-agent-和项目目录)启用代理和项目目录。设备发现能列出更多程序，能探测到程序不代表它已经接入工单执行器。

| 操作 | 代理权限与上下文 |
| --- | --- |
| 长期 Bot 讨论 | 当前连接的节点提供该 Bot 的资料、记忆、近期对话和已关联结果。使用受限参数启动单次进程，不授予项目执行权限。 |
| 整理工单草稿 | 明确选择起草时，直接从输入生成草稿，无需调用代理。 |
| 执行工单 | 指定的电脑验证目录和代理。每张新工单启动独立进程，可操作宿主机，详见[执行权限](privacy-security.md#执行权限与项目目录)。 |

## 添加自己的设备

每个 Node 和每个浏览器有独立密钥，设备编号就是设备公钥。本人设备列表来自已签名的成员目录，设备名称、IP 和中继返回的地址不证明所有权。

在管理设备打开**添加设备**，页面随即生成一条 `vibeface://join/vibeface1…` 加入链接和同一链接的二维码；已有设备在申请加入时先列出申请，不自动生成，需要时再点**生成链接**。链接只由桌面端和手机 App 打开，二维码下方提示“用手机 App 扫码”；只有浏览器的设备在 `https://app.vibeface.dev`、自建公共节点或成员 Gateway 的网页上粘贴链接或单独的 `vibeface1…` 票据加入。票据含发出邀请的 Node 的节点链接（设备编号、最多 4 个直连地址和 home relay）和一次性 secret；浏览器不能直连，不用其中的地址，经本页的 Gateway 按设备编号转发过去；桌面端和手机 App 先直连其中的地址，连不上再走 Gateway。链接含一次性 secret，只交给自己的设备。新浏览器填入链接时，先向发出邀请的 Node 问一次链接还能不能用；已用过或已过期就直接说明，不用等填完名称。这一问不占用链接，之后的批准和安全码比对照常进行。确认名称后显示 6 位安全码和“等待批准”。管理设备上出现“X 想加入”和同一个安全码：一致就点**一致，允许**，浏览器可同时勾选**设为管理员**；不一致或不认识的请求点**拒绝**，该请求随即作废。只有发出链接的面板会自动开始比对，其他管理页面需先点**显示安全码**。新设备伪造或替换随机数时请求也会作废。

App 扫码后先直连票据里发出邀请的 Node 的地址，连不上再经当前配置的 Gateway 按设备编号转发过去，所以只在本机或局域网监听、不在全网的 Node 也能被同一网络里的 App 加入；局域网直连见 [手机 App 局域网直连](#手机-app-局域网直连)。手机浏览器打不开本机或局域网地址；要在外网用手机浏览器加入，见 [从外网访问](#从外网访问)。`localhost` 与 `127.0.0.1` 仅指向各自本机。

在另一台电脑上先安装并初始化 Node。加入已有网络时，在管理设备生成邀请，在新电脑的本机网页选择 **加入已有网络**。也可以使用 [CLI 无交互加入](agent-setup.md)，把邀请交给新设备的标准输入。

```sh
vibeface join --name "工作电脑" --json --no-wait - < "$INVITE"
```

管理设备按请求编号和设备编号找到这次申请，发起短码确认。加入设备提供独立算出的六位安全码，两端一致才批准。签名成员目录生效后，新设备才能同步个人历史。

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

`--no-web` 关闭公开 HTTP 监听、网页和浏览器会话。本机回环地址上的 `/api/client` 仍可接受无浏览器来源的原生客户端 WebSocket 连接，客户端需要照常完成身份认证。本机维护接口继续运行。不要把本机控制端口反代到公网。

后台服务要保持关闭网页时，在 `init` 时传入 `--no-web`，或把 `config.json` 的 `web_enabled` 设为 `false` 后重启。直接启动和 `serve` 的开关只影响本次运行。

## 命令行管理

本机操作者通过受操作系统保护的维护接口管理当前节点。已加入的 CLI 客户端使用独立密钥，管理网络还需要管理授权。Agent 可以通过 `vibeface client --json capabilities` 读取可用命令。首次操作见[自动安装与组网](agent-setup.md)。

| 命令 | 用途 |
| --- | --- |
| `init`、`serve`、`status` | 初始化本机身份、保持节点运行、读取状态 |
| `node settings`、`node configure`、`config set` | 查看节点设置、更改允许的目录或配置 |
| `provider configure`、`provider probe`、`provider models` | 配置本机 Agent，检查可用性和模型 |
| `client create-network`、`client identity-plan` | 创建个人网络，处理尚未完成的身份操作 |
| `client invite`、`client requests`、`client confirm-join`、`client approve` | 创建邀请、匹配申请、确认短码并批准或拒绝 |
| `join`、`client node-join-status` | 让另一台电脑加入，查询加入进度 |
| `client enroll`、`client status` | 加入一个独立客户端，检查成员权限 |
| `bot list/create/get/update/send/decide` | 管理长期 Bot 资料、记忆、对话和工单草稿 |
| `ticket list/create/get/logs/cancel` | 直接派单、查询结果和日志、取消工单 |
| `chat` | 发起一次无共享历史的临时对话 |
| `mcp` | 通过标准输入输出向外部 Agent 提供工具 |

每个命令的参数可通过 `--help` 查询。需要从程序调用时，见[在终端使用 Bot 和工单](cli.md)。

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

授权节点通过签名的线性历史同步 Bot 和工单。每个作者有独立的序号和前一条记录的摘要。接收方校验签名与成员身份，只补齐缺少的记录，详见[共享历史](history-sync.md)。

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

在 **Bot 对话** 中新建 Bot，填写项目、职责和长期记忆，选择当前连接节点已启用的 Agent。普通聊天只生成回复或工单草稿。显式选择 **生成工单草稿** 时无需调用模型。

核实草稿中的目标电脑、任务、代理和目录后再派发。也可以在 **工单** 中直接创建。执行节点会检查允许的根目录和已启用的 Agent。执行过程日志留在该节点，结果同步到个人网络。关联 Bot 的工单还会出现在原对话中，可继续追问。见[对话中的工单](chat-tasks.md)。

## 待核对

网络中断后，先读取原记录。同步、刷新和重启只恢复状态，不启动新任务。工单草稿的决定由生成它的节点记录。该节点暂时离线时，可从其他已同步的节点继续对话，待原节点可达后再处理草稿。

已确认的草稿如果还没收到执行设备的回执，选择 **检查并继续派发** 会先查询原设备，只有收到明确的未接收结果才用原编号补发。已结束的工单可以显式创建新的执行。命令行处理方式见[结果未知时](cli.md#结果未知时)。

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

自动更新使用当前账户的定时服务。macOS 在载入时启动 Node，更新器每 3600 秒检查一次。Linux systemd 用户定时器和 Windows 计划任务每小时检查。Linux 退出登录后能否继续运行取决于 lingering。节点停止、忙碌或有待核对结果时会推迟更新。更新日志位于数据目录的 `update.stdout.log` 与 `update.stderr.log`，`vibeface service status` 可查看定时任务状态。

macOS 更新器在首次执行候选 CLI 和 Core 前，分别核对 Developer ID、开发团队、程序标识、强化运行时和 Apple 公证。受管安装的服务启动、升级健康检查和维护确认都使用安装根目录下固定的 `service-runtime/vibeface-core`。运行前核对当前包，内容变化时用原子替换切换或回退。系统仍可能在访问外接盘上的项目时询问授权。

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

备份时单独保管每台设备的私钥与数据目录。不要同时运行同一身份的两份副本。恢复后先确认设备身份、成员目录和共享记录完整，再继续操作。

业务历史和成员信息使用 `node.sqlite3`。每台节点独立签署按序号连接的记录，包含 Bot 资料和记忆、对话、草稿决定以及工单的创建和结果。日志文件只保存在执行设备。仓库中的 `apps/core/schema.hcl` 和 `apps/core/migrations/1_initial.sql` 描述当前结构。首个正式版前不提供旧格式的自动迁移。详见[安装包和数据格式](install.md#先核对安装包版本)。
