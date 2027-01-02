---
title: 在终端使用 Bot 和工单
description: 用 CLI 或 MCP 创建长期 Bot、接续对话、审阅草稿和直接派发工单。
---

# 在终端使用 Bot 和工单

CLI 使用与网页、移动端和桌面端相同的个人网络。你可以在手机上开始讨论，让 Agent 从终端读取同一段对话，也可以绕过 Bot 直接派发工单。

## 准备客户端身份

还没有个人网络，或需要把另一台电脑、客户端接入时，按[自动安装与组网](agent-setup.md)操作。人工使用可在终端按提示输入口令。程序使用 `--json` 和私有口令文件或文件描述符，全程无需浏览器。

下列 Bash 示例中，`VF` 是安装回执中的 CLI 路径，`CLIENT` 是已加入的客户端目录，`CLIENT_PASS` 是解锁口令文件。可用 `--profile` 在同一目录下隔离多个身份。默认使用该身份记住的入口。指定 `--url` 和 `--node` 可以选择访问入口和连接的节点，工单的执行电脑另由 `--target-node` 选择。

```bash
auth=(--json --client-dir "$CLIENT" --passphrase-file "$CLIENT_PASS")
"$VF" client --json capabilities
"$VF" client "${auth[@]}" status
"$VF" client "${auth[@]}" nodes
```

## 与同一个 Bot 聊天

从节点清单中选一台电脑，把它的 `device_id` 赋给 `TARGET`，把这台电脑允许的项目绝对路径赋给 `WORKDIR`。各次写入分别生成并保存唯一的请求编号，例如 UUID。不要把口令、模型密钥或邀请填入对话、参数或记忆。

```bash
"$VF" bot "${auth[@]}" list
"$VF" bot "${auth[@]}" create --name "发布助手" --agent codex \
  --instructions "帮助我审阅测试结果" --project "桌面应用" \
  --memory "报告中注明测试平台" --target-node "$TARGET" --cwd "$WORKDIR" \
  --call-ref "$CREATE_REF"
```

取返回的 `bot_id` 作为 `BOT`。创建只保存资料。发送消息后，节点先保存本轮提问，再在后台生成回答。客户端退出不会取消本轮。

```bash
"$VF" bot "${auth[@]}" send "$BOT" --content "发布前应该检查哪些项目？" --call-ref "$SEND_REF"
"$VF" bot "${auth[@]}" get "$BOT" --limit 20
```

检查 `messages` 中用户消息的 `call_ref`。有 `pending` 时，稍后再读，模型错误会以 `role: error` 显示。读取旧消息时将 `next_before` 原样传给 `get --before`。修改资料使用 `bot update "$BOT" --revision "$REVISION"`，提供全部要保留的设置和新的 `--call-ref`。版本冲突时先重新读取。

`vibeface chat` 用于临时的单次对话，不会追加到共享 Bot 历史。

## 审阅工单草稿

普通对话可以产生建议。已明确需要工单时，用 `--intent ticket` 起草。节点会调用模型，结合近期对话整理草稿，确认前不执行任务。信息不足时，回复会说明还没有生成工单。

```bash
"$VF" bot "${auth[@]}" send "$BOT" --intent ticket \
  --content "运行项目单元测试并汇总失败项" --call-ref "$DRAFT_REF"
"$VF" bot "${auth[@]}" get "$BOT"
```

在回复的 `proposals` 中找到 `pending` 草稿，把 `proposal_id` 赋给 `PROPOSAL`。核实或修改标题、任务、目标设备、目录、执行代理和可选模型后，明确派发。

```bash
"$VF" bot "${auth[@]}" decide "$BOT" --proposal-id "$PROPOSAL" --decision dispatch \
  --title "单元测试" --prompt "运行项目单元测试并汇总失败项" \
  --cwd "$WORKDIR" --target-node "$TARGET" --agent codex --call-ref "$DECIDE_REF"
```

若决定忽略，使用 `--decision dismiss`，只提供 Bot、草稿和请求编号。每个草稿只能决定一次。生成草稿的节点需要在线才能接受决定。工单状态和结果会回到原对话。

## 直接派发和查询工单

独立工单不依赖 Bot。下面的 `create` 会立即请求执行，只有在确认需要创建新工单时才运行。

```bash
"$VF" ticket "${auth[@]}" create --title "检查构建" --prompt "构建项目并报告结果" \
  --target-node "$TARGET" --cwd "$WORKDIR" --agent codex --call-ref "$TICKET_REF"
"$VF" ticket "${auth[@]}" list
```

取返回的 `ticket_id` 作为 `TICKET`。查询详情和执行日志，必要时取消。

```bash
"$VF" ticket "${auth[@]}" get "$TICKET"
"$VF" ticket "${auth[@]}" logs "$TICKET" --tail
"$VF" ticket "${auth[@]}" cancel "$TICKET" --reason "停止本次执行"
```

执行代理支持 `codex`、`claude`、`antigravity`。运行工单会启动具有宿主机操作权限的程序。允许的目录只限制起始位置，见[执行权限与项目目录](privacy-security.md#执行权限与项目目录)。

## 结果未知时

连接中断或收到 `error.code=outcome_unknown` 后，先读原 Bot 或查原工单，不要直接换编号再发。用原目标和请求编号查回执，无需翻页。Bot 写入和新建工单在收到未知结果时，会在 JSON 错误中返回 `error.method`、`error.call_ref` 和 `error.target_node`。Bot 操作的目标是接入节点，独立工单的目标是执行电脑。自动化程序应在发送前自行生成并保存 `--call-ref`，这样即使进程提前退出也能继续查询。若本机还没有记录，系统会向原目标查询。查询失败时继续保留原请求，不能据此判定工单不存在。工单日志只在执行电脑上，读取时需要连到它。

```bash
"$VF" ticket "${auth[@]}" list --target-node "$TARGET" --call-ref "$TICKET_REF"
```

| 原操作 | 如何确认 |
| --- | --- |
| 创建或更新 Bot | 查看资料中的 `call_ref` 和 `revision`。 |
| 发送消息 | 在原接收节点读取消息和请求编号，另一台电脑可能还没同步。 |
| 派发草稿 | 查草稿的 `decision_ref`、`ticket_id` 和 `ticket`。处于 `dispatching` 时，只有主动用原参数和原编号继续，才会向目标确认收件并在缺失时补发。 |
| 独立派单 | 查询目标节点上的原工单。已核实需要重试原请求时，保持目标、参数和请求编号不变。想让已结束任务再执行一次，另建工单。 |

## 接入外部 MCP 客户端

`vibeface mcp` 提供标准输入输出服务。使用已加入的客户端目录和 `--passphrase-file` 或 `--passphrase-fd`。不要在 MCP 的标准输入中传入口令。远程服务使用支持认证的 `/mcp`，在本机通过 `vibeface mcp token create --label "工具客户端" --secret-output "$TOKEN_FILE"` 创建令牌，用 `mcp token revoke` 撤销。

通过 `tools/list` 读取参数约束。两种接入都支持 `vibeface_bot_list`、`vibeface_bot_create`、`vibeface_bot_get`、`vibeface_bot_update`、`vibeface_bot_send` 和 `vibeface_bot_decide`，以及独立的 `vibeface_ticket_*` 工具。请检查 `isError` 和 `structuredContent`。若收到 `structuredContent.error.code=outcome_unknown`，先查询原请求的回执。安装和本机身份初始化使用 CLI，不能用远程工具绕过设备授权。

`vibeface bot list` 会自动取完列表并按最近活动排序。直接调用 MCP 的 `vibeface_bot_list` 时，首个请求用空对象。返回 `next_after` 时，用它作为下一次的 `after`。没有后续游标时停止。
