---
title: 快速上手
description: 安装 Vibeface，创建个人网络，让第一台电脑上的 Bot 回答一条消息。
---

# 快速上手

本页用本机网页创建个人网络，验证第一次对话和工单。已有网络时，直接[添加另一台设备](onboarding.md#加入已有网络)。通过终端或 Agent 安装、建网和加入设备，见[自动化配置指南](agent-setup.md)。

## 准备一台电脑

- 使用 Apple Silicon Mac，或 Linux x64、Linux ARM64。Linux 需要 glibc（系统运行库），可先按[运行库检查](install.md#检查-linux-运行库)确认。Windows x64 请按[安装说明](install.md)准备，随后从第 2 步继续。
- 安装并登录 Codex、Claude Code 或 Antigravity，准备自己的模型服务和额度。
- 测试工单时，准备一个没有重要数据的练习项目。仅聊天可以跳过。

Vibeface 不提供模型账号，也不安装 Agent。

## 1. 安装 Hourly

Hourly 是持续更新的开发预览版。请使用 [Releases](https://github.com/leaperone/vibeface/releases) 中适合本机的完整安装包；下方安装器会自动选择平台并校验下载。

完整包把启动入口 `vibeface`（CLI）、后台组件 `vibeface-core`（Core）和网页界面 `web/`（App）放在一起，不需要分别组装。

当前数据格式编号（data epoch）是 1，它与软件版本号不同，用于判断数据目录能否使用。第一次运行使用新目录；已有安装先按[版本与数据检查](install.md#先核对安装包版本)核对，不要清空身份或修改格式编号来绕过检查。

有匹配的完整包时，首次安装可执行以下命令。已经安装时，不重复运行安装器，按[更新说明](install.md#选择更新渠道)管理现有安装。

没有匹配的完整包时，使用[从源码准备当前版本](#从源码准备当前版本)，再从第 2 步继续。

```sh
export VIBEFACE_INSTALL_ROOT="$HOME/.local/share/vibeface"
export VIBEFACE_BIN_DIR="$HOME/.local/bin"
curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh -o /tmp/vibeface-install.sh
bash /tmp/vibeface-install.sh --channel hourly \
	--install-root "$VIBEFACE_INSTALL_ROOT" \
	--bin-dir "$VIBEFACE_BIN_DIR"
export PATH="$VIBEFACE_BIN_DIR:$PATH"
vibeface --version
```

安装器校验下载包，安装 CLI、Core 和网页资源。看到版本号后，说明 CLI 可以启动。把命令目录加入自己的 shell 配置，才能在新终端继续使用 `vibeface`。平台选择、校验和其他安装方式见[安装与管理节点](install.md)。

首次初始化会加入[全网](node.md#全网)，Node 在后台经官方公共节点入网，从全网表里取开放 Relay，局域网直连仍优先。只使用自己的服务或局域网时，可在首次初始化使用 `--no-mesh`。已有节点按配置说明修改，不要重新初始化；加入个人网络仍需邀请和批准。

## 2. 启动并打开本机页面

```sh
vibeface
```

保持这个终端运行，在同一台电脑的浏览器打开 [http://localhost:4790](http://localhost:4790)。默认使用 `~/.vibeface` 保存本机身份和配置，只监听本机网页入口。首次启动不启用模型，也不授予项目目录。

手机里的 `localhost` 指手机自己，不能用它访问这台电脑。

## 3. 创建个人网络

1. 选择 **新建我的网络**，给这台电脑起一个能认出的名字。浏览器名称已有默认值，可以展开修改。
2. 设置恢复密码，按页面提示达到密码强度要求，再输入一遍确认。
3. 下载恢复文件，确认已保存，再点 **完成创建**。把恢复文件与密码分开保管。

浏览器、电脑和以后加入的设备分别拥有自己的身份。恢复文件用于找回管理身份，项目和聊天记录还需单独备份。

## 4. 配置一个能运行 Bot 的 Agent

打开 **设备与节点**，选中这台电脑，点 **探测代理**。在 **执行代理开关** 中输入 `codex`、`claude` 或 `antigravity`，点 **启用**。只启用你信任的程序。Bot 对话和工单都需要这项开关。

要试用工单，在 **允许的工作根目录** 中填写练习项目的绝对路径，点 **保存根目录**。工单能以宿主机权限运行命令和修改文件，根目录只限制起始目录。详见[配置 Agent 和项目目录](onboarding.md#配置-agent-和项目目录)。

## 5. 创建 Bot 并验证回答

在 **Bot 对话** 页点 **新建 Bot**，已有 Bot 时点列表旁的 **新建**。输入名称，选择刚启用的代理，模型可留空。点 **创建 Bot**，打开它的对话并发送一条消息。

> 我正在练习阅读项目的 README。应该先关注哪些信息？

看到完整回答后，说明这台节点能用所选 Agent 对话。若回复失败，检查运行 Node 的系统用户能否找到程序、登录并使用所选模型。

## 6. 试用一张工单

在同一对话中切换到 **生成工单草稿**，输入以下任务，点 **生成草稿**。

> 只读查看当前目录的 README，列出启动步骤。没有 README 时请说明，不要修改文件或运行项目。

核对草稿中的电脑、代理和工作目录，确认指向练习项目后点 **确认并派发**。打开关联工单查看结果，与项目文件对照。需要时点 **拉取日志**。只想试用对话时，可以忽略草稿。

## 接下来

- [首次配置与加入设备](onboarding.md)介绍怎样添加电脑、浏览器或手机。
- [日常使用指南](user-guide.md)介绍怎样维护 Bot 记忆、管理工单和换设备继续对话。
- [安装与管理节点](install.md#用-cli-管理后台服务)介绍怎样改用后台服务。
- [排障](troubleshooting.md)介绍怎样检查连接与执行异常。

### 从源码准备当前版本

匹配的安装包尚未发布时，先用 Git 获取源码。

```sh
git clone https://github.com/leaperone/vibeface.git
cd vibeface
```

按[源码构建工具](releasing.md#源码构建工具)准备环境，再构建并运行当前版本。

```sh
pnpm install --frozen-lockfile
bash scripts/build-web-crypto.sh
bash scripts/build-web.sh
cargo build -p vibeface -p vibeface-core --locked
export PATH="$PWD/target/debug:$PATH"
export VIBEFACE_APP_DIR="$PWD/apps/app/dist/client"
vibeface --version
```

后续步骤使用这个终端。这里启动的是本地源码构建，不是受管安装；先保持前台运行，不执行安装包专用的服务或自动更新步骤。

Desktop 另外需要 GPUI 图形工具链与平台开发库，版本及 hosted runner 配置见 [原生 Desktop action](../../.github/actions/native-desktop/action.yml)。Core/CLI 的最低 Rust 版本不能作为 GPUI 已通过编译的证明。Windows 原生组包使用 `python3 -B scripts/package-node-windows.py`，不执行 POSIX shell 组包脚本。
