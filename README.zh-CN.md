<div align="center">

# Vibeface

**跨设备和 Bot 继续对话，把工单交给自己指定的电脑执行。**

[English](README.md) · [简体中文](https://github.com/leaperone/vibeface/blob/main/README.zh-CN.md)

[![CI](https://github.com/leaperone/vibeface/actions/workflows/ci.yml/badge.svg)](https://github.com/leaperone/vibeface/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/leaperone/vibeface?include_prereleases&label=release)](https://github.com/leaperone/vibeface/releases)
[![Platforms](https://img.shields.io/badge/platform-macOS%20arm64%20%7C%20Windows%20x64%20%7C%20Linux%20x64%20%7C%20Linux%20arm64-lightgrey)](packages/docs/install.md)

</div>

> [!NOTE]
> Vibeface 目前通过 Hourly 渠道发布预览版。Core 每小时检查发布，客户端发布每天洛杉矶时间 18:00 启动。正式版发布前，协议、数据格式和 API 调整不保留向后兼容。同一网络里的电脑需要使用同一版本。

## 目录

- [可以做什么](#可以做什么)
- [快速开始](#快速开始)
- [添加另一台设备](#添加另一台设备)
- [全网](#全网)
- [隐私与权限](#隐私与权限)
- [使用文档](#使用文档)
- [从源码构建](#从源码构建)
- [仓库结构](#仓库结构)
- [参与贡献](#参与贡献)
- [许可证](#许可证)

## 可以做什么

- 按项目或职责创建多个长期 Bot，分别设置指令和长期记忆。
- 换到同一个人网络内已同步的节点，打开原 Bot 接着聊。
- 在对话里核对工单草稿，或在 **工单** 中直接新建。派发前指定电脑、执行代理和工作目录。
- 在网页、桌面或手机上查看状态、拉取日志或取消工单。关联 Bot 的工单会把结果带回原对话，方便追问。

Bot 对话和工单执行支持 Codex、Claude Code 和 Antigravity。每台需要使用 Agent 的电脑都要单独安装并登录。项目文件、依赖和登录状态留在各自的电脑上。

## 快速开始

通过命令行或委托 Agent 部署时，按[自动化配置指南](packages/docs/agent-setup.md)安装、初始化、建网、发邀请、核对安全码并续办中断的加入请求。

以下命令适用于 Apple Silicon Mac 和使用 glibc 的 Linux x64、ARM64。Windows x64 请看[安装与更新](packages/docs/install.md)。

1. 安装 Hourly。安装器自动选择并校验本机平台的完整包：

   ```sh
   curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh | bash -s -- --channel hourly --install-root "$HOME/.local/share/vibeface" --bin-dir "$HOME/.local/bin"
   export PATH="$HOME/.local/bin:$PATH"
   vibeface --version
   ```

2. 启动 Node，也就是连接这台电脑的本机服务：

   ```sh
   vibeface
   ```

3. 在这台电脑的浏览器打开 `http://localhost:4790`。
4. 创建个人网络，下载恢复文件，并妥善保存恢复密码。
5. 打开 **设备与节点**，选中这台电脑，点 **探测代理**，在 **执行代理开关** 中启用已登录的 Agent。需要操作项目时，在目标电脑的设置里保存允许的工作根目录。
6. 在 **Bot 对话** 中用这个 Agent 新建 Bot，发送测试消息。需要执行时，核对工单草稿后点 **确认并派发**，也可以在 **工单** 中直接新建独立工单。

数据目录默认为 `~/.vibeface`，首次运行只初始化不存在或为空的目录。完整步骤见[快速上手](packages/docs/quick-start.md)。

将 `~/.local/bin` 加入 shell 配置，便于在新终端使用 `vibeface`。已有安装通过 `vibeface update` 更新，通过 `vibeface service` 管理后台服务，不重复运行安装器。更新配置和其他安装方式见[安装与更新](packages/docs/install.md)。

已有 Node.js 22 或更新版本时，也可用 `npm install -g @leaperone/vibeface@hourly` 安装 CLI；这种安装由 npm 管理更新。当前公开预览应显式使用 `@hourly`，`@latest` 仅用于正式 Stable。

## 添加另一台设备

在管理设备的 **设备与节点** 中点 **添加设备**。新客户端可扫码或粘贴一次性链接。添加节点时，在新电脑的本机页面选 **加入已有网络**。已将链接单独保存在私有文件中时，也可以在新电脑运行以下命令。

```sh
vibeface join - --name '第二台电脑' < invitation.txt
```

在管理设备上找到对应申请，点 **显示安全码**。核对设备和两边的 6 位安全码，一致后再批准。详见[首次配置](packages/docs/onboarding.md)。

## 全网

每台 Node 默认加入同一张全网表：宣告一条自己签名的记录，内容是设备编号、直连地址、home relay 和它提供的角色，并保存其他 Node 的记录。官方公共节点是一台不加入任何个人网络的普通 Node，是默认的 bootstrap 节点，同时提供开放 Relay 和浏览器接入，各有很小的上限。它的设备编号、UDP 地址和 Relay 固定在 [`config/public-bootstrap.json`](config/public-bootstrap.json)：

```text
vibeface://node/<issuer>?addr=84.54.3.78:4792&relay=http://node.vibeface.dev:3340
```

新建的个人 Node 默认经它发现其他设备。需要指定中继时，初始化加 `--relay <URL>`，用 `vibeface mesh status --json` 的 `home_relays[].connected` 确认连接。`https://app.vibeface.dev` 直接连它的浏览器接入地址 `gateway_url`（`https://node.vibeface.dev:4792`），再按设备编号连到你的 Node，也可以在连接设置里换成自己的 Gateway；局域网直连仍优先。它只转发密文，能看到地址、设备编号和流量大小。首次初始化时可用 `--no-mesh` 不加入全网，或用 `--bootstrap <节点链接>` 经你认识的第一台 Node 入网（`vibeface mesh share` 打印运行中 Node 的节点链接）。配置方法、可见元数据和连接限制见[全网](packages/docs/node.md#全网)。加入个人网络仍需邀请和批准。

## 隐私与权限

- 新设备加入私有网络需要你批准。只添加你信任的设备。
- 连接经过加密。公共节点只转发加密流量，不会因此成为网络成员。
- Bot 设置、长期记忆、聊天和工单会同步给授权节点，请勿在其中填写密钥。
- 已授权的电脑和你选择的模型服务会处理任务内容。连接加密不等于磁盘文件加密。
- 派发工单后，Agent 能以宿主机权限运行命令、修改文件。根目录设置只限制起始目录。
- 任务结果未知时，先核对原任务再决定是否重发。同步历史不会重新启动旧任务。

启用项目访问前，请阅读[隐私与安全](packages/docs/privacy-security.md)。

## 使用文档

详细指南目前以中文提供。

| 文档 | 用途 |
| --- | --- |
| [快速上手](packages/docs/quick-start.md) | 安装并完成第一次对话。 |
| [日常使用](packages/docs/user-guide.md) | 管理 Bot、记忆、工单和电脑。 |
| [终端客户端](packages/docs/cli.md) | 从终端操作 Bot 和工单。 |
| [产品概览](packages/docs/overview.md) | 了解用途和功能边界。 |
| [Bot 与任务执行](packages/docs/bot-and-execution.md) | 配置对话与工单使用的 Agent。 |
| [历史同步](packages/docs/history-sync.md) | 查看同步范围，以及如何换电脑继续。 |
| [安装与更新](packages/docs/install.md) | 管理安装包、后台服务和更新。 |
| [排障](packages/docs/troubleshooting.md) | 诊断连接和任务问题。 |
| [Node 参考](packages/docs/node.md) | 配置连接、Agent 和恢复。 |
| [CI](packages/docs/ci.md) | 查找改动需要的检查。 |

[文件交付](packages/docs/paid-delivery.md)是实验功能，默认关闭。付费交付只使用本机测试链，不处理真实资产。

## 从源码构建

先按[源码构建工具](packages/docs/releasing.md#源码构建工具)准备环境，再构建和打包 Core 与 CLI。

```sh
bash scripts/build-web-crypto.sh
bash scripts/build-web.sh
bash scripts/package-node.sh
```

平台安装包输出到 `.artifacts/packages/`。运行方法见[源码配置](packages/docs/quick-start.md#从源码准备当前版本)，打包细节见[发布说明](packages/docs/releasing.md)。

## 仓库结构

```text
.
├── apps/
│   ├── app/         # 网页应用
│   ├── cli/         # 命令行
│   ├── core/        # Node 本机服务
│   ├── desktop/     # GPUI 原生桌面 App
│   ├── mobile/      # iOS 和 Android 应用
│   └── www/         # 公共网站
├── crates/          # 共享 Rust 库
├── packages/
│   ├── client/      # 共享应用客户端
│   ├── docs/        # 用户和开发者指南
│   ├── secure-native/ # 移动应用使用的 Rust 加密绑定
│   └── theme/       # 共享样式
├── config/          # 官方公共节点地址
├── contracts/       # 实验性文件交付合约
├── deploy/          # 官方服务的容器部署
├── scripts/         # 构建、打包和验证工具
├── tests/           # 测试夹具和端到端测试
└── install.sh       # 安装脚本
```

## 参与贡献

在 [Issues](https://github.com/leaperone/vibeface/issues) 中附上平台、`vibeface --version` 和相关的 `vibeface status` 输出。分享日志前请移除凭证和个人数据。

提交 PR 时从 `main` 创建独立分支，运行与改动相关的检查。所需检查见 [CI](packages/docs/ci.md)。

## 许可证

仓库目前没有 `LICENSE` 文件。在协议发布前，代码默认保留所有权利。

原生 GPUI Desktop 使用 `.github/actions/native-desktop/action.yml` 中单独固定的工具链与平台库。仓库有 Web、CLI、Core、Desktop、Mobile 与独立官网六个应用，不能用 Core 最低 Rust 版本代替 Desktop 编译证明。
