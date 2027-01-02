# 官方服务容器

这里只消费已发布并校验过的 component，不编译产品，不发布 Release，也不调用外部部署仓库。

`core.Dockerfile` 的构建上下文包含 `component/`、`runtime.py` 和仓库的 `config/public-bootstrap.json`，guard 用后者核对公共节点身份。Core 制品只含原生程序和 `COMPONENT-INFO.json`。运行时使用 Ubuntu 24.04，兼容制品的 GLIBC 2.39 要求。

`static.Dockerfile` 的上下文包含 `component/`、`runtime.py` 和 `nginx.conf`。App 使用 `web/`，WWW 构建时传 `--build-arg STATIC_ROOT=site`。配置从制品生成。

```sh
python3 deploy/static-config.py --role app --component .artifacts/deploy/app/component --output .artifacts/deploy/app/nginx.conf
```

App 使用制品内 `_headers` 的 CSP 和缓存规则，保留 `/_shell.html` 回退，缺失 API、SDK 和资源返回 404。静态容器以 UID/GID 101 运行，只监听容器内 8080，由 Compose 映射到配置中的宿主回环端口。

远端需有 Docker Compose、Python 3.12 或更新版本和 systemd；静态角色另需 Nginx。脚本不启停宿主 systemd 服务；首次安装时只按文本读取 unit 文件和 drop-in 检查是否引用 `data_dir`，静态角色切换后执行 `systemctl reload nginx.service`，systemd 219（CentOS 7）即可。先导入镜像，再在宿主以 root 执行 `scripts/deploy-activate.py`。将 `deploy/` 放在该脚本同级目录或父目录。镜像参数必须是已导入的 `sha256:` image ID，不使用可移动 tag。

```sh
python3 scripts/deploy-activate.py --config /run/private/deploy.json \
  --image sha256:IMAGE_ID --tag core-v1.0.0 --version 1.0.0 --source-sha SOURCE_COMMIT
```

`--config -` 从标准输入读私有 JSON。公共示例中的名字、路径、身份和端口均需替换为实际配置。不要把私有 JSON 提交到仓库。

```json
{
  "project": "official-node",
  "role": "node",
  "deploy_dir": "/opt/apps/vibeface-node/production",
  "listen": "0.0.0.0:4792",
  "data_dir": "/opt/apps/vibeface-node/state",
  "tls_dir": "/opt/apps/vibeface-node/tls",
  "device_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "uid": 1001,
  "gid": 1001
}
```

不支持从宿主 systemd 服务自动迁移。首次容器激活前，须由维护者先完成数据交接；已有容器之间的更新由激活脚本负责。

每次配置一个服务，角色约束如下。

| role | 运行方式 | 额外配置 |
| --- | --- | --- |
| node | Core host network，官方公共节点：全网 bootstrap 节点、开放 relay 和浏览器接入，各有限额；文件描述符上限 65536；无静态 App、无 Nginx | 上例全部 Core 字段 |
| app | 静态 App，bridge network；浏览器直连公共节点，App 主机不转发任何接口 | 通用字段，另加 `nginx_config`、`server_name` |
| www | 静态 WWW，bridge network | 通用字段，另加 `nginx_config`、`server_name`，tag 使用 `www-v` 前缀 |

通用字段是 `project`、`role`、`deploy_dir`、`listen`。静态角色的 `listen` 是宿主回环端口；`node` 的 `listen` 是 `0.0.0.0:<端口>`，网页接口的 TCP 端口直接对公网只讲 TLS，前面没有代理，同号 UDP 端口是 iroh 端口，其他 Node 经它加入全网。可选 `public_url` 为 HTTPS origin，对 Core 校验现有配置中的相同值。`nginx_config` 应指向真实配置文件，例如 `/etc/nginx/conf.d/app.conf`；`server_name` 例如 `app.example.invalid`。脚本拒绝路径中的符号链接。Nginx 配置需有唯一匹配的 TLS server 和 `location /`。App 的已知静态 location 会切到容器，旧 App 的服务器级 CSP、缓存和版本头会移除。网页直接从浏览器连接公共节点的 `gateway_url`，App 主机不反代任何接口：其余非静态 location（包括 `/api/client`、`/api/info`、`/api/decision`）只能是 `return 404`，旧的反代规则、`/api/relay/grant`、`/bootstrap/` 和 relay 路由须先手动删除或改成 `return 404`，未知规则会拒绝激活。

公共节点对任何设备开放，guard 只接受各项都有上限的配置：`network.mesh.enabled` 开启；`relay_listen` 和 `relay_url` 已设、`relay_open` 开启且没有 `relay_operator_token`，`relay_rate` 不超过 4 MiB/s、`relay_max_clients` 不超过 128、`relay_max_clients_per_ip` 不超过 8；`forwarding.any` 开启，设了 `forwarding.rate` 和 `forwarding.per_ip`，没有 `forwarding.trusted_proxies`（浏览器直连，限额按真实对端地址计）；网页和 `tls` 开启，`tls_dir` 的证书和私钥以只读方式挂到数据目录的 `tls-cert.pem` 和 `tls-key.pem` 上、属主是 root，`public_url` 等于镜像里 `public-bootstrap.json` 的 `gateway_url`，`allowed_origins` 包含 `https://app.vibeface.dev`（官方 MCP 入口启用时另含 `https://vibeface.dev`，由 `www` 角色 Nginx 将 `= /mcp`、`^~ /oauth/`、`= /.well-known/oauth-protected-resource`、`= /.well-known/oauth-protected-resource/mcp`、`= /.well-known/oauth-authorization-server` 精确反代到 `https://node.vibeface.dev:4792`，并须开启上游 TLS 校验 `proxy_ssl_verify on`、`proxy_ssl_server_name on` 与 `Host vibeface.dev`；因公共节点保持 `trusted_proxies` 为空，`www` 入口经反代在公共节点侧共享 `www` 主机对端地址，须在 `www` Nginx 按真实客户端 IP 配置 `limit_req`/`limit_conn`；公共节点不持久化任何用户 MCP token 或 OAuth client）；没有 `manager` 和项目根目录；设备编号等于镜像里 `public-bootstrap.json` 的 `issuer`。不符合时停止激活。官方取值为每个 relay 连接上行 4 MiB/s、最多 128 个连接、同一地址最多 8 个，同时转发 32 个浏览器会话、另有 192 个排队、同一浏览器地址最多 8 个连接、每会话 256 KiB/s。这些是应用内的连接和速率限制。4 MiB/s relay 连接显式使用约 400 KiB 的突发桶。若宿主机还需限制 relay 总出口，应单独约束 TCP 3340，不覆盖其他服务使用的根队列规则。浏览器接入端口本身最多接 1024 个连接，同一地址（IPv4 地址或 IPv6 /56，与 relay 相同）最多 32 个，超出的连接不读直接关闭；TLS 握手 10 秒内未完成、请求头 20 秒内未读完（包括两个请求之间的空闲）的连接被关闭，升级成 WebSocket 后不受这个超时影响。这些值写在 Core 里，不随配置变化。数据目录在首次激活前按下面初始化：

```sh
vibeface init --data-dir /opt/apps/vibeface-node/state --listen 0.0.0.0:4792 --tls \
  --public-url https://node.vibeface.dev:4792 --allowed-origin https://app.vibeface.dev \
  --relay-listen 0.0.0.0:3340 --relay-url http://node.vibeface.dev:3340 \
  --relay-open --relay-rate 4194304 --relay-max-clients 128 --relay-max-clients-per-ip 8 \
  --forward-any --forward-sessions 32 --forward-queue 192 --forward-rate 262144 \
  --forward-per-ip 8
vibeface config set --data-dir /opt/apps/vibeface-node/state network.mesh.advertise '["84.54.3.78:4792"]'
touch /opt/apps/vibeface-node/state/node.lock
chown -R 1001:1001 /opt/apps/vibeface-node/state && chmod 0700 /opt/apps/vibeface-node/state
```

迁移已有节点时不要运行 `init`。先停止旧容器并关闭其自动重启，再复制完整数据目录、外部 TLS 文件与已验证镜像；保留设备身份，只修改目标主机的 `network.mesh.advertise`。新旧主机不能同时运行同一身份。回滚前先停目标节点，将其最新一致状态回迁，再启动旧节点。

容器里看不到宿主公网 IP，`network.mesh.advertise` 写明公网地址，全网记录和节点链接才带上它；guard 不检查这一项。镜像里只有 `vibeface-core`，没有 `vibeface` CLI，所以已部署的节点在容器里用 `python3` 读出 `/data/config.json`，加上 `network.mesh.advertise`，写临时文件后原子替换，保留原权限，再重启容器。先升级到认识这个字段的版本，再改配置；旧版读到未知字段会拒绝启动。

`init` 不建 `node.lock`，Node 第一次启动才建；激活脚本和 guard 都要求它已存在，用它做离线锁，所以初始化后手动建好。

`config/public-bootstrap.json` 的 `issuer` 必须是该数据目录的设备编号，`udp_host`、`udp_port` 是公共节点的公网 IP `84.54.3.78` 和上面的端口，`relay_url` 必须与上面的 `--relay-url` 相同，Core 用这四项生成默认 bootstrap 节点，每台默认入网的 Node 都把这个 relay 固定留在 relay 列表里；guard 只核对 `public_url` 等于 `gateway_url` 和设备编号等于 `issuer`，不核对 `relay_url` 和 UDP 地址，改动时两处一起改。`gateway_url` 是上面的 `public_url`，也是官方页面和 App 默认的接入地址。网页入口开启、`forwarding.any` 打开且 `public_url` 是公网 HTTPS 时 Node 宣告 `gateway` 角色；开放 relay 经邻居从外部探测通过后才宣告 `relay` 角色。`node.vibeface.dev` 只有一条指向 `84.54.3.78` 的 DNS-only A 记录（不开 Cloudflare 代理），浏览器、relay 和全网 UDP 都直连这台主机；`issuer` 还是占位时 guard 拒绝激活。`init` 打印的设备编号同时写进 node 配置的 `device_id`。

修改 `config/public-bootstrap.json` 只会改变之后构建的 Core 默认引导地址，不会改写已安装的客户端。旧客户端仍会携带旧 UDP 地址和同一个域名 relay 提示；切换时要分别验证目标 UDP 直连、域名 relay 重连，以及已配对客户端的实际连接。

`init --tls` 写的是自签占位证书，浏览器不信任它；部署后它只是挂载点，容器里看到的是 `tls_dir` 的文件。真实证书由宿主 root 的 acme.sh 向 Let's Encrypt 申请，写进 root 所有的 `tls_dir`，不碰 1001 可写的数据目录，因此不会被数据目录里的符号链接引到别处。HTTP-01 验证走宿主 TCP 80 上指向 `/var/www/acme` 的 webroot。先建好目录和两个文件，属主和权限此后保持不变：

```sh
install -d -o root -g 1001 -m 0750 /opt/apps/vibeface-node/tls
install -o root -g root -m 0644 /dev/null /opt/apps/vibeface-node/tls/tls-cert.pem
install -o root -g 1001 -m 0640 /dev/null /opt/apps/vibeface-node/tls/tls-key.pem
```

官方节点用域名，申请普通域名证书（90 天有效，acme.sh 自动续期）：

```sh
acme.sh --issue --server letsencrypt -d node.vibeface.dev -w /var/www/acme
acme.sh --install-cert -d node.vibeface.dev \
  --fullchain-file /opt/apps/vibeface-node/tls/tls-cert.pem \
  --key-file /opt/apps/vibeface-node/tls/tls-key.pem
```

自建节点没有域名时，用纯 IP 直连 `https://<IP>:4792`，申请 Let's Encrypt 的 IP 证书（`shortlived` profile，约 6 天有效，acme.sh 按 ARI 大约每 3 天续期），`--install-cert` 同上，只把 `-d` 换成该 IP：

```sh
acme.sh --issue --server letsencrypt -d <IP> --certificate-profile shortlived -w /var/www/acme
```

`tls-cert.pem` 是完整证书链，属 root、权限 0644；`tls-key.pem` 属 root:1001、权限 0640，容器用户只能读。`tls_dir` 属 root:1001、权限 0750。激活脚本在宿主上核对这些属主和权限，容器里的 guard 再核对两个文件来自只读挂载、属主是 root、组和其他用户不可写。两个文件按单文件 bind mount 挂进容器，挂载跟随 inode：续期必须原地改写文件内容。acme.sh 的 `--install-cert` 用 `cat >` 原地写，inode 不变，符合要求；不要用先写临时文件再 `mv` 替换的方式，否则容器继续看到旧文件，直到重新激活。Core 每次接受连接时检查这两个文件，内容变化后重新加载，不需要重启容器，也不需要 reloadcmd；证书与私钥暂时不配对（例如只写完一个）时继续用旧证书，5 秒后再试。

**必做：提供商安全组和宿主防火墙。** TCP 4792（浏览器接入，只讲 TLS）、UDP 4792（iroh 与全网）和 TCP 3340（relay）对公网开放；TCP 80 供 acme.sh 签证书。脚本不改提供商安全组或宿主防火墙，首次激活前按实际配置放行并核对。

Core 数据目录必须已经初始化，权限为 0700，UID/GID 与配置一致。`tls_dir` 按上文准备好，不在数据目录或 `deploy_dir` 里面。脚本使用只读挂载校验身份、配置、epoch、TLS 文件和制品信息。之后分两种情况：

- 已有容器部署（`deploy_dir` 里有 `current.json`）：旧容器的维护租约成功后才停它。Core 角色只要求旧容器在记录的镜像上运行，不要求健康检查通过，因为新版的配置格式可能在激活前已经写入，旧程序的健康检查会重读配置而失败；租约回应核对运行中 Core 的设备编号。这时自动回滚的旧容器也读不了新配置，需要手动恢复激活前在本地留档的配置。
- 没有 `current.json`，即首次容器安装：要求本项目没有正在运行的容器，并且宿主 systemd unit 文件和 drop-in（`/etc`、`/run`、`/usr/local/lib`、`/usr/lib`、`/lib` 下的 `systemd/system`）的任何字段都没有引用 `data_dir`；有引用就拒绝激活，要求维护者明确完成迁移。不停任何宿主进程。

然后取 `node.lock` 离线备份到私有 `deploy_dir`（gzip 使用最快的压缩级别，缩短停机时间），再用 Compose 启动新容器并检查健康。容器的 bind mount 禁止自动创建源目录。整个过程不执行 init、不修改配置、不迁移 epoch、不重置数据。

激活日志和 Compose 文件留在私有 `deploy_dir`。普通激活确认后删除旧 Nginx 文件、离线备份、其他旧 release 目录和上一版镜像。获批的 Node 新表升级会校验离线备份，保留它直到下一次成功切换。只有离线核对通过且新表仍为空时才会自动撤销新增对象，遇到新数据先对账。详见[服务部署说明](../packages/docs/service-deployments.md)。镜像健康需同时满足容器 running/healthy 与 Core inspect 的 running、版本和 device ID。失败时先停新容器，再恢复旧容器，并恢复 Nginx；全新安装没有旧服务，只停新容器；不会自动覆盖现有数据。中断后的非终态日志会先回滚并退出，检查旧服务后可重跑原命令。新容器无法确认停止时拒绝启动旧进程。确认后的同一请求会再次核对实际容器健康。

正式部署 Node 时，runner 用现有固定 SSH 主机密钥读取目标宿主机的部署回执，并在锁内校验当前容器。排练从这份回执指定的 Core tag 和来源 SHA 开始；没有现有受管部署及旧 systemd 服务时才验首装，SSH 或回执错误均停止；已有部署记录但当前回执丢失或损坏时也不视为首装。若发现未完成的激活 journal，沿用原自动回滚逻辑，回滚后停止这一轮。dry run 不联网到部署机，仍以候选发布时间之前最近的完整 Core Release 做参考。

排练用已校验制品启动旧 fixture，原子写入候选 Core 的完整配置，激活后重复确认，核对原身份、bootstrap、epoch 和数据库初始化记录都保留。如果目标已在候选版本，只验该制品能启动和重复激活。fixture 只替换镜像里的 bootstrap anchor，使用回环地址及新建数据；不做兼容迁移。正式激活须有当前候选的成功排练回执，并在同一部署锁内重查实际前身；如果 tag 或来源 SHA 变了，在停止旧容器前拒绝。

本地验证入口均不访问生产服务。

```sh
python3 deploy/runtime.py self-test
python3 deploy/static-config.py --self-test
python3 scripts/deploy-activate.py --self-test
```

导入流程先校验传输归档的 SHA-256，再核对 Docker 返回的唯一不可变 ID 与调用方指定的 `--image` 严格一致。ID 不一致时在停止服务或修改部署数据前拒绝激活，不改用导入结果。
