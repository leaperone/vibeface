---
title: 配置并部署 Node
description: 配置数据目录、网络边界与公共节点。
---

# 配置并部署 Node

先为每台 Node 选择数据目录、程序安装目录和需要启用的集成。下文的 `<...>` 都是占位符，运行前替换成部署环境中的实际值。配置保存在本机，不提交到仓库。部署前先了解 [Agent 分工](bot-and-execution.md) 与 [隐私和执行权限](privacy-security.md)。

## 选择要部署的应用

普通本机使用安装完整发行包即可，见[快速上手](quick-start.md)。需要自己托管时，先区分部署对象：

| 部署对象 | 产物与用途 |
| --- | --- |
| 门户 `apps/www` | `pnpm --filter vibeface-www run build` 生成 `apps/www/dist/client`，用于介绍与文档。 |
| 网页 App `apps/app` | `bash scripts/build-web-crypto.sh` 后运行 `bash scripts/build-web.sh`，生成 `apps/app/dist/client`，用于连接已有 Core。 |
| Core `apps/core` | `vibeface-core` 后台，拥有本机身份、数据与运行中的任务。 |
| CLI `apps/cli` | `vibeface` 管理命令，启动 Core、安装服务及管理更新。 |

工具链见[源码构建工具](releasing.md#源码构建工具)。`apps/mobile` 是单独构建的原生客户端，不是网页 App 的构建产物。

## 独立托管网页 App

将同一提交生成的 `apps/app/dist/client` 整个目录部署到可信的静态 HTTPS 站点。App 不包含 Core，不需要在静态站点运行 Rust 后台或 Node.js 网页服务。用户仍需自己的 Core 和设备授权。

静态主机必须保留 JS、WASM 和图标等文件，并把不存在的页面路由回退到 `/_shell.html`。构建目录的 `_redirects` 提供此规则，也为 `/api/*` 和 `/sdk.v1.*` 保留 404；这些不是静态站点自己实现的后台接口。按 `_headers` 配置安全头与缓存规则。使用其他服务器时配置等效规则，不能把缺失的 API 请求也回退成 HTML。

Core 默认只接受配置允许的网页来源。独立 App 的 HTTPS origin 需要加入目标 Core 的 `allowed_origins`，并具备浏览器可访问的可信 HTTPS/WSS 入口；具体字段见下文[配置网络入口](#配置网络入口)。不要因为静态页面能打开，就认定它已经能连接本机回环 Core。浏览器安全上下文、来源检查和设备加入批准仍然生效。

本地完整发行包把静态文件放在两个二进制文件旁边的 `web/`。Core 直接读取该目录；源码运行时可用 `VIBEFACE_APP_DIR` 指定同提交生成的 `apps/app/dist/client`。这只是选择文件位置，App 仍不包含或启动 Core。

公共节点是不加入个人网络的 Core 配置，按配置提供 relay 和浏览器转发，并在全网里宣告这些角色，不提供用户的执行环境，见[从外网访问](node.md#从外网访问)和[全网](node.md#全网)。`www.vibeface.dev` 的门户部署不等于独立 App 或公共节点已经部署。

## 指定数据目录

默认数据目录是 `~/.vibeface`。要使用其他目录，在命令中传入 `--data-dir '<数据目录的绝对路径>'`，或设置环境变量：

```sh
export VIBEFACE_DATA_DIR='<数据目录的绝对路径>'
vibeface init
vibeface serve
```

读取或写入 Node 数据的命令依次使用 `--data-dir`、`VIBEFACE_DATA_DIR` 和 `~/.vibeface`，路径必须是绝对路径。取不到 `HOME` 或 `HOME` 是相对路径时报错，需显式指定目录。直接运行 `vibeface` 只在所选目录为空或不存在时初始化。程序不使用当前目录。

网页 HTTP 入口默认监听回环地址，Node 间 iroh UDP 传输默认绑定全接口。默认不开放项目目录，不启用执行 Provider，也不扫描其他应用的会话。新任务可用目录通过初始化参数 `--root '<项目的绝对路径>'` 或有管理权限的设备设置配置；这不是操作系统沙箱。

## 选择设备名称

在建网页面填写设备名称。程序建网时通过 `client create-network --node-name` 指定名称。另一台已运行的 Node 可以从标准输入读取邀请，并立即返回加入请求编号。

```sh
vibeface join --json --name '<设备显示名称>' --no-wait - < "$INVITE"
```

发出申请后仍需管理端核对安全码并批准。完整命令、凭据通道和中断恢复见[自动安装与组网](agent-setup.md)。

## 配置本机 Agent

在参与聊天或执行的电脑上安装并登录 Codex、Claude Code 或 Antigravity。后台服务的程序路径、环境和登录状态可能与当前终端不同。通过 `vibeface node settings` 查看本机允许的目录，通过 `vibeface provider probe` 检查所选代理。在[配置 Agent 和项目目录](onboarding.md#配置-agent-和项目目录)中启用需要的代理。密钥留在本机，避免放进命令历史、共享记忆和工单。

Bot 资料和对话从个人网络同步。每个回复和每张新工单由相应设备启动单次进程。无需部署常驻的模型服务、导入私人终端会话或安装观测脚本。执行前核对目标设备、工作目录和任务内容，见[对话与执行权限](privacy-security.md#执行权限与项目目录)。

## 配置网络入口

网页 HTTP 入口的默认回环监听适用于本机浏览器。需要其他设备访问网页入口时，明确配置监听地址和外部访问 URL。非回环监听必须提供 `--public-url`。运行 relay 时必须同时提供 `--relay-listen` 和 `--relay-url`。Node 间的 iroh UDP 传输默认绑定全接口，不能把网页回环监听当作它的网络边界。

公网部署使用 HTTPS 反向代理，将网页和 WebSocket 请求转发到配置的回环监听地址。域名、证书、防火墙和 relay 地址都属于部署配置。具体角色配置见 [从外网访问](node.md#从外网访问)。

官方拓扑只有两部分：`app.vibeface.dev` 是静态网页，不转发接口；公共节点 `node.vibeface.dev` 是指向 `84.54.3.78` 的 DNS-only A 记录，不经代理，是全网的默认 bootstrap 节点（UDP 4792），提供开放 Relay 和浏览器接入 `https://node.vibeface.dev:4792`，网页的 `/api/client`、`/api/info` 和 `/api/decision` 直接连它，证书是宿主 acme.sh 续期的 Let's Encrypt 域名证书。自建节点可以不用域名，按纯 IP `https://<IP>:4792` 直连，配 Let's Encrypt 短期 IP 证书。公共节点的设备编号、UDP 地址、`relay_url` 和 `gateway_url` 写在 `config/public-bootstrap.json`：Core 编入这个文件，只用设备编号、UDP 地址和 `relay_url` 生成默认 bootstrap 节点；网页和 App 构建时经 `packages/client` 导入它，只用 `gateway_url`；部署 guard 用它核对公共节点的设备编号和 `public_url`。`deploy/README.md` 的初始化命令要写同样的地址。官方页面与手机、桌面 App 以 `gateway_url` 为默认接入地址，由 Node 提供的页面用该页面自己的 origin，用户可在设置里改。自建公共节点使用各自明确配置的地址与身份，个人 Node 可用 `--bootstrap` 经它入网。


## 安装程序和后台服务

选择安装目录后执行安装脚本：

```sh
export VIBEFACE_INSTALL_ROOT='<程序安装目录的绝对路径>'
export VIBEFACE_BIN_DIR='<命令目录的绝对路径>'
bash install.sh --channel hourly --install-root "$VIBEFACE_INSTALL_ROOT" --bin-dir "$VIBEFACE_BIN_DIR"
```

初始化后安装原生后台服务和自动更新：

```sh
vibeface service install
```

服务使用部署时选定的程序和数据目录。不要依赖交互式 shell 的 PATH；后台 Provider 建议使用绝对程序路径。macOS 使用当前用户的 LaunchAgent，Linux 使用当前用户的 systemd 服务，服务管理器的标准目录由平台决定。

## 从源码生成分发包

```sh
bash scripts/build-web-crypto.sh
bash scripts/build-web.sh
bash scripts/package-node.sh
```

前两个步骤清理各自的输出目录，再记录相关源码和输出文件摘要。后续步骤校验来源、文件内容和完整文件清单，拒绝过期或多余资源。原生程序每次重新构建，不提供跳过构建的打包入口。只打包受版本控制的文档，忽略目录中的私有笔记不会进入发布包。

完整工具版本和平台验收要求见 [构建与发布](releasing.md)。
