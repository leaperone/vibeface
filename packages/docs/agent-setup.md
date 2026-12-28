---
title: 自动安装与组网
description: 让人或 Agent 在没有浏览器和交互终端的环境中安装、初始化、创建个人网络并加入设备。
---

# 自动安装与组网

人和 Agent 共用同一套身份和权限。可以在终端分步操作，也可以用程序调用下列命令。只有第一台电脑需要创建个人网络。其他电脑用邀请加入，只负责访问的客户端则用 `enroll`。

示例中的 A 是第一台电脑，B 是要加入的电脑。两个进程间的邀请和安全码由你通过可信渠道传递。管理端要取得**加入端独立算出的安全码**，即使两端都由脚本控制，也要按设备编号匹配请求。

## 1. 安装并找到可执行文件

先按[安装说明](install.md)取得对应版本的安装脚本。以下 Bash 示例要求 `jq`，也可以用调用方自己的 JSON 解析器。变量 `INSTALL_ROOT`、`BIN_DIR` 分别指定安装目录和命令目录，都要用绝对路径。

```bash
set -euo pipefail
umask 077
receipt=$(bash install.sh --json --channel hourly \
  --install-root "$INSTALL_ROOT" --bin-dir "$BIN_DIR")
VF=$(printf '%s' "$receipt" | jq -er 'select(.status == "installed") | .cli')
"$VF" client --json capabilities | jq '.onboarding'
```

Windows 使用 PowerShell 安装器。安装目录和命令目录需使用完整路径。

```powershell
$receipt = & .\scripts\install.ps1 -Json -Channel hourly -InstallRoot $InstallRoot -BinDir $BinDir
if ($LASTEXITCODE -ne 0) { throw 'Vibeface installation failed' }
$VF = ($receipt | ConvertFrom-Json).cli
& $VF client --json capabilities
```

安装回执包含 `version`、`target`、`cli` 和参数数组 `next_command`。可直接使用 `cli` 返回的路径，无须改 PATH。安装不会启动服务、创建身份或覆盖已有安装。已有安装先用原入口执行 `update status` 检查来源。

## 2. 初始化并启动 A 和 B

在两台电脑各执行一次。为 `DATA` 指定本机独立的绝对路径，不要跨电脑复制身份。新建目录应为空。初始化后由进程管理器保持 `serve` 运行。

```bash
"$VF" init --json --data-dir "$DATA" --no-mesh
"$VF" serve --data-dir "$DATA"
```

`--no-mesh` 适合能直接互通的设备。使用默认公共发现时去掉它。只让本机程序访问且不提供网页时，初始化可另加 `--no-web`。此时本机 CLI 仍可通过回环地址访问，其他电脑不能直接使用这台机器的 Web 地址。

在另一条进程通道轮询状态，设置超时。等到 `status` 为 `running`，校验 `device_id` 与初始化回执一致后再继续。

```bash
"$VF" status --json --data-dir "$DATA"
```

首次初始化时，回执的 `disposition` 为 `initialized`。用上面的参数重跑会返回 `already_initialized`，保留设备身份和配置。若收到 `error.code == "init_config_conflict"`，核对回执中列出的参数。不要删除数据目录再试。初始化完成后还需要创建或加入个人网络。

脚本合并多份配置时，同一 Agent 的 `--bin` 和同一中继的 `--relay-token` 都以最后一次指定的值为准。每个令牌文件都必须可读且格式正确，地址必须匹配本次命令中的 `--relay`。若脚本和服务的环境不同，建议给 `--bin` 传绝对路径，避免两次找到不同的同名程序。使用默认模型时可以省略 `--model`。

### 可选的设备发现和中继

设备发现只交换地址和可用服务。发现链接可能包含内网地址，只交给需要连接的设备。个人网络仍需单独邀请、核对短码和批准。能直连时可以保留上面的 `--no-mesh`，跳过本节。

若要自行指定发现网络，在两台新设备上初始化时用相同的 `--mesh-network "$NAME"` 代替 `--no-mesh`。自定义名称不会使用默认公共引导节点。若只在受信任的内网中交换私有地址，可在两端启动前执行以下命令。检查回执中的 `restart_required`，为真时需重启 Node 使改动生效。

```bash
"$VF" config --json --data-dir "$DATA" set network.mesh.allow_private true
```

启动后在 A 取节点链接，将 `link` 传给 B。此链接用于发现，不能代替第 4 步的邀请。

```bash
"$VF" mesh --data-dir "$DATA" share --json | jq -er '.link'
```

在 B 把收到的链接存为 `NODE_LINK`。添加引导节点后，检查 `status` 和 `records` 中的网络、相邻设备和在线状态。中继是否连通要看 `status` 返回的 `home_relays[].connected`，分享链接只提供候选地址。移除引导节点时用 A 的 `device_id`，该操作不会撤销个人网络成员。

```bash
"$VF" mesh --data-dir "$DATA" bootstrap --json add "$NODE_LINK"
"$VF" mesh --data-dir "$DATA" status --json
"$VF" mesh --data-dir "$DATA" records --json
# 不再用 A 引导发现时执行
"$VF" mesh --data-dir "$DATA" bootstrap --json remove "$A_DEVICE_ID"
```

需要自建私有中继时，在提供中继的 Node 初始化时指定 `--relay-listen "$LISTEN"` 和可达的 `--relay-url "$URL"`。如需允许其他设备凭令牌连接，再指定 `--relay-operator-token "$TOKEN_FILE"`。使用方初始化时用 `--relay "$URL" --relay-token "$URL=$TOKEN_FILE"`。令牌文件只含一行 64 位十六进制字符，必须私密传递。网页转发权限和中继准入分别管理。接通中继不会获得个人网络或派单权限。

## 3. 在 A 创建个人网络

为管理客户端指定独立的 `CLIENT` 目录。由密钥管理器事先提供两个仅当前用户可读的普通文件，`CLIENT_PASS` 用于解锁客户端，`RECOVERY_PASS` 用于保护恢复文件。每个文件包含一行 UTF-8 口令，使用不同的高强度随机值。Unix 文件权限可设为 `0600`。也可用 `--passphrase-fd` 和 `--recovery-password-fd` 传入独立的受保护通道。

```bash
manager=("$VF" client --json --data-dir "$DATA" --client-dir "$CLIENT" \
  --passphrase-file "$CLIENT_PASS")
"${manager[@]}" create-network --name "管理终端" --node-name "电脑 A" \
  --recovery-file "$RECOVERY" --recovery-password-file "$RECOVERY_PASS"
"${manager[@]}" status
```

`RECOVERY` 是尚不存在的输出文件。核实 `state` 为 `applied`，保存 `network_id`，用 `backup_sha256` 校验备份。将恢复文件和恢复密码分开保管。若建网时中断，先查看状态和操作记录。有未完成记录时，沿用原身份、文件和密码继续。

```bash
"${manager[@]}" identity-plan --recovery-password-file "$RECOVERY_PASS" status
"${manager[@]}" identity-plan --recovery-password-file "$RECOVERY_PASS" resume
```

## 4. 邀请 B

在 A 指定仅当前用户可访问的输出目录，`INVITE` 必须是新文件。将文件内容私密地交给 B。不要把链接放进命令行、聊天、工单或日志。

```bash
"${manager[@]}" invite --secret-output "$INVITE"
```

在 B 上检查邀请，只有 `invite` 为 `open` 时才发起加入。这里的 `DATA` 指 B 的目录。先保存 B 的 `device_id`、加入请求编号和状态。传给管理端的设备编号应来自 B 自己的初始化回执。

```bash
"$VF" client --json --data-dir "$DATA" node-join-check - < "$INVITE" |
  jq -e '.invite == "open"' > /dev/null || exit 1
"$VF" join --json --data-dir "$DATA" --name "电脑 B" --no-wait - < "$INVITE"
```

邀请检查不会提交加入申请。收到 `used` 或 `expired` 时停止。若检查超时，先确认 A 仍在运行、B 能访问 A 的 UDP 地址或中继，再用原邀请检查。网页能打开只说明 HTTP 入口可用。详见[配置网络入口](deployment.md#配置网络入口)。

在 A 查询请求。只选择设备编号与 B 相符的单个请求，检查名称、类型和邀请。将该请求的 `join_id` 赋给 `JOIN_ID`。若没有匹配项，稍后再查，不要批准队列里的第一项。

```bash
"${manager[@]}" requests
"${manager[@]}" confirm-join "$JOIN_ID"
```

在 B 轮询原请求，等到 `code_saved` 为真。下面的命令将短码直接写入私有文件，不会在标准输出中打印。文件生成后，后续查询去掉 `--code-output` 并妥善保护输出。

```bash
"$VF" client --json --data-dir "$DATA" node-join-status --code-output "$CODE"
```

通过受保护的独立通道把 B 的短码交给 A。A 用收到的文件批准。短码不符时命令会失败，请停止并检查设备，必要时用 `approve "$JOIN_ID" --reject` 拒绝。

```bash
"${manager[@]}" approve "$JOIN_ID" --code-file "$CODE"
"${manager[@]}" nodes
```

在 B 继续读取 `node-join-status`，直到 `status` 为 `joined`。在 A 检查两个设备编号都在同一网络。用完即移除私密的临时邀请和短码。若断线，只查询原请求，避免反复发起加入。

加入成功表示成员身份已生效。设备交换地址和同步记录可能稍后才完成。派发前，在 `client --json nodes` 中按 `device_id` 确认目标在线，按需等待原 Bot 出现在另一端。远程查询失败时可以在截止时间内重查，不能把连接失败当作工单不存在。

## 5. 只加入一个客户端

不运行 Node 的 Agent 也可以有自己的客户端身份。在 A 另发一份邀请。在新客户端设置独立的 `CLIENT` 和 `CLIENT_PASS`，并把 `GATEWAY` 设为可信且可达的入口地址。跨公网使用 HTTPS。

```bash
visitor=("$VF" client --json --client-dir "$CLIENT" --passphrase-file "$CLIENT_PASS")
"${visitor[@]}" --url "$GATEWAY" enroll --name "自动化终端" --no-wait - < "$INVITE"
"${visitor[@]}" enroll --resume --no-wait --code-output "$CODE"
```

沿用上面的批准步骤，用 `client_id` 匹配请求。管理端发起确认后，在加入端重复读取 `enroll --resume --no-wait`，可用 `--code-output` 保存一次短码，再私密地交给管理端。批准后继续读取同一请求，直到 `joined` 为真。用 `client --json status` 查看所属网络和权限。默认加入的客户端没有管理权。

## 处理错误和重试

- `--json` 成功时从标准输出读取 JSON。非零退出时读取标准错误中的 `error.code`、`error.message` 和可选的 `error.action`，无需解析终端提示。
- 缺少口令、文件权限过宽、输出文件已存在或短码不匹配时先修正输入。不要删除已有身份、恢复文件或覆盖安装来消除错误。
- 等待批准时用有截止条件的轮询。需要退出时，Node 使用 `client node-join-cancel`，客户端使用 `client withdraw-enrollment`。仅在客户端申请从未发出或已明确结束时，才可用 `client discard-enrollment` 移除本地申请记录。
- 客户端查询遇到 `error.code == "enrollment_ended"` 时停止轮询，核对 `error.join_id`。首次收到终态时，`error.status` 区分 `rejected`、`expired` 和 `withdrawn`，已关闭的本地记录返回 `closed`。清除已结束的申请后，可沿用客户端身份接收新邀请。
- 接入后，人和 Agent 都可[使用同一个 Bot 和工单](cli.md)。模型登录、可用目录和执行权限由执行设备单独管理。
