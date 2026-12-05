---
title: 安装与管理节点
description: 安装桌面 App，连接已有节点，或在自己的电脑上启用与管理 Node。
---

# 安装与管理节点

第一次使用可以先按[快速上手](quick-start.md)完成安装、建网和第一次对话。本文提供安装方式、后台服务和更新命令的详细说明。

## 使用桌面 App

从 `desktop-v<version>` Release 下载本平台的 Vibeface Desktop：macOS 使用 DMG，Windows 使用当前用户安装器，Linux 使用 AppImage。桌面包内已有对应平台的 Core、CLI 和客户端，无需先运行 CLI。

当前源码的桌面界面使用 GPUI。公开安装包以对应 Release 的源码提交和来源收据为准；源码改动、开发预览和已发布版本分别核对，不能把本分支构建等同于已经更新安装。

打开 App 时会扫描当前用户已有的本机 Node，优先选择上次连接且身份仍匹配的 Node，否则选择唯一运行中的可用 Node。已授权且能从系统安全存储解锁的桌面身份会尝试恢复连接。需要选择节点或解锁时，按「连接」页提示操作。已有 CLI 后台服务继续使用其原安装路径和数据目录，可从「本机 Node」启动已验证的服务。

没有已有节点时，可以选择“仅作控制端”，用邀请链接访问个人网络；也可以选择在这台电脑启用节点。点击“安装后台节点”后，App 会安装自己的当前用户服务，退出 App 后仍继续运行。“移除后台运行”会卸载服务并保留节点数据。

关闭窗口会保留托盘。明确退出只停止 App 自己启动的临时节点，已存在的外部节点和已安装的后台服务继续运行。iOS 和 Android 作为控制与访问入口，不在手机上运行 Node。各平台的关系见[App 架构](design/desktop-platforms.md)。

## 先核对安装包版本

本文对应拆分后的 CLI、Core 与 App。完整包需要同时含 `vibeface`、`vibeface-core` 和 `web/`，当前 main 的安装器会检查这个结构。

安装器只接受当前协议和 data epoch 的完整包。当前 data epoch 保持为 1；相同 epoch 且通过完整性检查的数据库继续使用，新增的派生性能索引由 Core 在验证后创建。Hourly 版本较旧本身不要求重建数据目录。数据格式或完整性不符合要求时，Core 会拒绝启动；先备份数据与身份并按诊断修复，不修改 epoch 或清空身份来绕过检查。组件包和单独程序不能替代完整包。需要从源码运行时，按[从源码准备当前版本](quick-start.md#从源码准备当前版本)操作。下面的安装和更新步骤以匹配的完整包已经发布为前提。

## 选择安装目录

本文的命令默认使用数据目录 `~/.vibeface`，可用 `--data-dir` 或 `VIBEFACE_DATA_DIR` 指定其他绝对路径，见[部署配置](deployment.md)。首次安装前设置安装目录和命令目录，例如：

```sh
export VIBEFACE_INSTALL_ROOT="$HOME/.local/share/vibeface"
export VIBEFACE_BIN_DIR="$HOME/.local/bin"
```

已有安装使用原来的路径，不要另建目录绕过更新。安装后将 `VIBEFACE_BIN_DIR` 加入 PATH，或用完整路径运行 CLI。

Vibeface 的完整 Rust 包包含 CLI `vibeface`、后台 Core `vibeface-core` 和 `web/` 静态 App。支持 macOS Apple Silicon、Windows x64、Linux x64 和 Linux ARM64；Linux 包需要 glibc。macOS 发布包的两个程序使用 Developer ID 签名并通过 Apple notarization。系统设置保持默认的“自动允许下载的已签名软件接收传入连接”且未阻止所有传入连接时，应用防火墙直接放行，安装和更新后不再询问。

### 检查 Linux 运行库

glibc 是 Linux 程序使用的系统运行库。可在准备安装的电脑上执行只读检查：

```sh
getconf GNU_LIBC_VERSION
```

输出 `glibc` 和版本号表示使用了 glibc；最低版本仍以当前安装包的 `RUNTIME-REQUIREMENTS.md` 为准。命令不可用或没有该输出时，先按发行版文档确认运行库，不要把它当作安装条件已经满足。使用 musl 的系统不属于当前 Linux 包的支持范围。

## npm 安装

Node.js 22+ 可通过 `latest`、`rc` 或 `hourly` 选择已公开的 CLI npm 渠道。例如安装 Hourly：

```sh
npm install -g @leaperone/vibeface@hourly
vibeface --version
vibeface
```

一个 npm 包包含四个平台的 CLI、Core 和 `web/` 资源，按本机平台启动 Rust CLI。无需安装期脚本、二次下载、Rust 编译器或构建工具。npm 不创建身份、配置 Provider、启动服务或开启自动更新。CLI 的 GitHub Release 发布成功后自动通过 OIDC 发布同一份 npm 包，流程与权限要求见 [CLI/npm 发布流程](releasing.md#安装与更新)。当前声明版本为 Hourly 时，也可从扩展 CI 的 `npm-package-<SHA>` artifact 下载 `.tgz`，使用 `npm install --global --prefix /absolute/isolated/prefix --ignore-scripts /absolute/path/leaperone-vibeface-<version>.tgz` 隔离安装。

`latest` 只代表正式 Stable 渠道。当前公开预览使用 `hourly`，不要用未带渠道的 `@latest` 代替 Hourly，否则可能拿到较早的正式或历史预览版本。

初始化后，下面的 `service` 命令也适用于全局 npm 安装。服务绑定 npm 包中固定的原生程序路径；不要把后台服务绑定到临时 `npx` 缓存，也不要在服务仍运行时移除或覆盖 npm 安装。迁移服务前先从原安装入口确认空闲并停止服务；npm 服务安装拒绝运行中的 updater、仍被运行中节点锁定或存在未完成更新记录的数据目录，通过后才移除同一目录绑定的旧受管更新定时器。安装期间持续持有同一更新锁，避免旧 updater 并发改写状态。存在 `update-pending.json` 时，先使用原受管安装的 `update apply` 恢复，再迁移服务。

npm 安装由 npm 更新，内建 `update apply`、`update check`、`update configure` 会提示使用 npm，`update status` 报告 npm 来源及关闭的自动更新。先等待操作结束并对账所有结果未知的写入，再停止后台服务、更新和重启：

```sh
vibeface service stop
npm install -g @leaperone/vibeface@hourly
```

再启动服务并核对状态：

```sh
vibeface service start
vibeface status
```

前台节点先正常退出再更新。更新不转换数据库，不跨数据 epoch 复用旧目录。卸载前先执行 `vibeface service uninstall`，再运行 `npm uninstall -g @leaperone/vibeface`；数据目录保留。

## GitHub 完整包安装

首次安装最新正式版，默认渠道是 Stable：

```sh
curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh | bash -s -- --install-root "$VIBEFACE_INSTALL_ROOT" --bin-dir "$VIBEFACE_BIN_DIR"
```

当前尚无 Stable Release，使用上述命令会明确失败。要安装开发预览版，请显式选择 Hourly：

```sh
curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh | bash -s -- --channel hourly --install-root "$VIBEFACE_INSTALL_ROOT" --bin-dir "$VIBEFACE_BIN_DIR"
```

安装器依赖系统 Bash、curl、tar、gzip 和 SHA256 工具，不需要 Python、jq、Rust 或 Node.js。它按数值版本选择已公开的渠道版本，不选择 rc，也不会因最新包缺少当前平台而退回旧版。网络或 GitHub API 限流失败会保留错误。

如需先检查脚本，再运行：

```sh
curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh -o install.sh
bash install.sh --help
bash install.sh --channel hourly --install-root "$VIBEFACE_INSTALL_ROOT" --bin-dir "$VIBEFACE_BIN_DIR"
```

安装器下载完整包和同名的 checksum 文件。通过 SHA256、包路径与构建信息检查后，安装器创建以下布局。包字段见 [CLI 包的构建信息](releasing.md#cli-包的构建信息)。

```text
<安装根目录>/releases/<version>/
<安装根目录>/current -> releases/<version>
<命令目录>/vibeface -> <安装根目录>/current/vibeface
```

下载完成后，把明确指定的 `--bin-dir` 加入 PATH，或直接使用该目录下的 CLI。第一次运行 CLI 初始化节点，再用 `vibeface service install` 注册用户服务和定时更新。SHA256 与包同由 GitHub 提供，不能替代独立发布签名。

已有 `current` 或同名 bin 文件时，安装器保留原文件并拒绝安装。安装器和更新器只跟踪 `cli-v` 发布线，不消费全局 `v<version>`、其他应用 Tag 或缺少完整清单的 Release。从旧统一产品 Tag 或旧安装布局切换时，先确认旧任务与更新已结束，关闭旧自动更新并停止旧服务，再安装到新的安装目录与命令目录，由新入口注册服务。保留原数据目录；Tag 调整不改变 data epoch。受管安装通过 `update apply` 升级，不能绕过正在运行节点的维护检查。更新和服务管理需要完整包。

从 Nightly 切换到 Hourly 不会自动完成：按 semver 规则 `hourly` 低于 `nightly`，更新器和桌面 App 会把新版本当作降级拒绝，新版本也不认识旧的 `nightly` 更新策略。停止旧服务后，删除数据目录中的 `update.json`，再用 `--channel hourly` 安装到新的安装目录与命令目录。数据目录保留，data epoch 不变。

自定义位置需使用绝对路径，并保持安装根目录和 bin 目录为普通目录：

```sh
bash install.sh --channel hourly \
  --install-root /absolute/path/to/vibeface \
  --bin-dir /absolute/path/to/bin
```

## 初始化与前台运行

```sh
vibeface --version
vibeface --help
vibeface
```

数据目录默认为 `~/.vibeface`，可用 `--data-dir` 或 `VIBEFACE_DATA_DIR` 指定，见[部署配置](deployment.md)。首次仅在空目录或不存在的目录中创建本机身份与配置，本机网页监听 `127.0.0.1:4790`，不允许执行目录，也不启用管理 Agent。个人 Node 在后台尝试默认公共发现与入口，局域网连接仍可独立使用。已有配置按原身份启动；损坏、非空未初始化或符号链接目录不会被重置。启动不自动输出配对秘密。

保持进程运行，在本机可信浏览器打开 `http://localhost:4790`。首屏选**新建我的网络**，填写这个节点的名称及恢复包口令（浏览器名称自动生成），下载并确认保存加密恢复包后创建个人网络，不需要复制终端邀请。已有网络的节点会尝试核验当前浏览器；新浏览器可使用本机自动访问，永久成员授权仍需原有成员邀请或恢复包。使用恢复包时，本机入口和初始化授权自动选取。

另一个节点加入已有个人网络时，不要在它的本机网页上建网。在管理设备的**添加设备**里选**节点**，生成加入链接，然后任选一种方式：在新节点的本机网页上选**加入已有网络**并粘贴链接；或者在新节点的终端执行 `vibeface join '<加入链接>' --name '<设备显示名称>'`。两种方式都不用停止 Node：Node 正在运行时，命令交给它加入。数据目录为空或不存在时，`join` 先按直接启动的默认配置初始化；要预设执行目录或 relay，可先运行 `vibeface init`。网页或终端显示 6 位安全码，在管理设备上核对一致后点**一致，允许**。中断后用同一链接和目录重试，沿用原请求。见 [添加自己的设备](node.md#添加自己的设备)。`vibeface access` 保留为本机网页的备用入口。

使用签名管理身份或可信本机会话进入工作区后，在**设置**中选择管理 Agent、模型和允许 Agent 访问的项目目录。默认 Agent 工作目录在首次保存时自动创建，无需编辑配置文件或重启 Node。编码执行和管理 Agent 仍需事先安装并登录对应 Provider，角色授权也必须满足要求。见 [配置管理 Agent](node.md#配置管理-agent)。

使用自定义数据目录可以直接执行 `vibeface --data-dir /absolute/path/to/data`。根 `--data-dir` 只用于直接启动；有子命令时，把该参数写在子命令后，例如 `vibeface status --data-dir /absolute/path/to/data`。混用根参数与子命令会报错，避免操作错误的数据目录。

要在首次启动前设置执行目录，使用显式初始化：

```sh
vibeface init --root /absolute/path/to/projects
vibeface
```

`init` 拒绝覆盖非空数据目录。显式 `vibeface serve` 只启动已初始化节点。已有节点先停止进程，再修改原 `config.json`，不要重新初始化身份。

Node 之间经 iroh 连接。不能直连的 Node 经个人网络中另一台 Node 运行的 relay 转发，在初始化时指定：

```sh
vibeface init --relay-listen 127.0.0.1:3340 --relay-url https://relay.example   # 运行 relay 的公网 Node
vibeface init --relay https://relay.example                                      # 其他 Node，可重复
```

显式设置写入 `config.json` 的 `network` 字段，之后修改该字段并重启。默认还会使用从全网表选出的开放 Relay（包括官方公共节点的 Relay），也可以指定自己的 Relay。更多说明见 [Node 之间的连接](node.md#node-之间的连接)。

relay 默认只接纳运行它的 Node、个人网络的成员 Node 和它所发邀请的加入者，加 `--relay-open` 才对任何设备开放，且必须同时设上限。还要给熟人用时，运行 relay 的 Node 加令牌，个人网络以外的 Node 带上同一令牌：

```sh
vibeface init --relay-listen 127.0.0.1:3340 --relay-url https://relay.example --relay-operator-token /path/to/relay-token   # 运行 relay 的公网 Node
vibeface init --relay https://relay.example --relay-token 'https://relay.example=/path/to/relay-token'                     # 其他人的 Node
```

自建公共节点、反向代理和令牌的处理见 [从外网访问](node.md#从外网访问)。

前台运行时日志同时写到数据目录的 `node.log`，用 `vibeface logs` 查看。`vibeface status` 显示写入状态和每台对端最近一次同步，出问题时先看 [排障](troubleshooting.md)。

## 用 CLI 管理后台服务

先停止前台进程，再安装当前用户的后台服务：

```sh
vibeface service install
vibeface service status
vibeface status
vibeface service stop
vibeface service start
vibeface service restart
```

macOS 使用 launchd 用户服务，Linux 使用 `systemd --user`，Windows 使用当前用户的计划任务。CLI 管理当前用户的一套节点服务。GitHub 受管安装通过固定的 `current` 路径启动；npm 安装通过 npm 包中固定的原生程序路径启动。卸载服务保留数据：

```sh
vibeface service uninstall
```

使用自定义数据目录时，在对应节点命令中显式传入 `--data-dir /absolute/path/to/data`。服务命令不能用另一个数据目录操作已绑定的节点服务。更多平台要求见 [作为后台应用运行](node.md#作为后台应用运行)。

## 选择更新渠道

本节只适用于 GitHub 受管安装。npm 安装按上面的 npm 命令更新。

更新器优先使用当前进程提供的 `GITHUB_TOKEN` 查询 GitHub API。在 macOS 上，未提供令牌时，更新器会尝试复用以默认 Homebrew 路径安装的 `gh` 的 GitHub 登录。遇到 `403 rate limit exceeded` 时，用运行节点的同一 macOS 账户执行 `gh auth status --hostname github.com` 检查登录状态。更新器不会将令牌保存到更新配置。

安装受管后台服务时会根据现有策略或安装包选定渠道，并注册每小时自动更新。新版 CLI 启动或重新启动受管后台服务时也会检查定时任务。用以下命令查看策略、查询可用版本或主动申请升级：

```sh
vibeface update status
vibeface update check
vibeface update apply
```

手动应用更新需已安装并运行用户服务，更新器才可取得维护租约并确认重启健康状态。首个正式版前若旧状态数据与新版不兼容、或需要跳过空闲检查与备份直接升级，可运行：

```sh
vibeface update apply --force
```

`--force` 不创建快照备份、不等待空闲租约，会在停服后清空本地状态数据（数据库、队列、缓存与日志等），同时保留 `identity.json`、`config.json`、TLS 证书、钱包/密钥、Provider 目录与更新配置；新版 Core 启动时会重建空数据库及匹配的 `bootstrap.json`。`--force` 不能与自动定时更新一起使用。需要选择渠道时，传入实际安装根目录：

```sh
vibeface update configure --channel hourly --install-root "$VIBEFACE_INSTALL_ROOT"
```

将来改用正式版：

```sh
vibeface update configure --channel stable --install-root "$VIBEFACE_INSTALL_ROOT"
```

Stable 不存在时不会切换 Hourly，更新器也不自动降级。每次 `update configure` 都必须传入实际安装根目录的绝对路径。更新行为、维护检查和备份边界见 [构建与发布](releasing.md#安装与更新)。


## 安装桌面应用

从同一个产品 Release 下载适合本机的 `vibeface-desktop-<version>-<target>`。macOS Apple Silicon 使用 `.dmg`，Windows x64 使用 `.exe` 安装器，Linux x64 和 ARM64 使用对应架构的 `.AppImage`。各平台也提供 `.zip`，以及校验摘要和来源收据。

桌面界面使用 GPUI，随附的 CLI、Core 和 Web 资源按各自的 Release 固定版本。扫描时优先复用已有节点，只有明确启动或安装新的本机节点时才初始化 Desktop 自有节点数据。正常退出时，后台服务继续运行。

支持自更新的桌面安装会在启动后及每小时检查本渠道的 `desktop-v` Release，在后台校验并下载更新。退出 Vibeface 后应用已准备的版本，下次打开即生效。可在「关于 Vibeface」查看状态。请将应用放在当前用户可更新的位置。

原生客户端有自己的身份。旧桌面页面的浏览器私钥不可导出，需要通过本人管理设备邀请或显式恢复加入；不静默导出身份、删除旧 profile 或改签未确认写入。已有 Node 数据保留。

Linux 需要 glibc、X11 或 Wayland 桌面会话与可用的 Vulkan 驱动。包内 `native-dependencies.json` 记录实际链接库和最低 glibc 符号要求；AppImage 不安装系统库或显卡驱动。`vibeface.desktop` 包含深链声明，实际注册由桌面集成或明确的用户安装完成。

Windows 安装器只安装到当前账户，不需要管理员、WSL、Git Bash 或开发者模式。未配置签名证书的 Hourly 明确标记为未签名开发预览。正式版必须通过签名验证。Desktop 通过已核对的 CLI 安装入口启动已有后台服务，更新仍由该安装渠道负责。

## 安装 Windows CLI 和 Core

Windows 完整包使用 `x86_64-pc-windows-msvc` 目标，包含 `vibeface.exe`、`vibeface-core.exe`、`web/` 和 `scripts/install-node-service.ps1`。保持整个目录完整。Windows 数据目录使用当前账户的 SID 权限，本机维护接口使用仅当前账户可访问的命名管道。

源码中的 `scripts/install.ps1 -Channel hourly` 安装最新包含 Windows 制品的 CLI Hourly，使用目录 junction 和 `.cmd` 启动入口。初始化后，运行 `vibeface service install` 注册当前账户的后台 Node 和定时更新任务。

CLI 更新器更新受管 Node 的 CLI 包。桌面 App 通过自己的发行包更新。
