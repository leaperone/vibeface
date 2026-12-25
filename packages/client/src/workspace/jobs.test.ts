import assert from 'node:assert/strict'
import test from 'node:test'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { mergeOwnerJobs, parseHistoryPage } from './model.ts'
import { inJobGroup, jobGroups, isJobState } from './types.ts'
import { addDeviceCopy, appearanceCopy, deviceCopy, joinCopy, nodeJoinCopy, passwordCopy, recoveryCopy, setUpOnManager, waitingCopy } from '../identity/copy.ts'
import { avatarPickerCopy } from '../avatar/pick.ts'
import { connectionCapsuleLabels } from '../lib/link.ts'
import { contactCopy } from '../chat/contact.ts'
import { inputIntentLabel, speakerName, unnamedBot } from '../chat/protocol.ts'
import { cancelHistoryLabel, loadMoreHistoryLabel } from './history.ts'
import { transferCopy } from '../delivery/model.ts'
import { botCopy, changeCopy, folderLabels } from './bot-settings.ts'
import { activityCopy, channelCopy, collaborationCopy, contextBytesLine, contextCopy, contextDynamicFingerprintLine, contextGenerationInvalidated, contextStableFingerprintLine, conversationCopy, deliveryUnknownMark, memoryControlCopy, memoryPreferenceCopy, memorySourceEventLine, memoryVersionLine, reportProblemCopy, streamingFallbackLabel, summaryStepLabels, workCopy, workStopLabel } from './labels.ts'
import { nodeConnectionCopy } from './node-diagnostics.ts'
import { questionCardCopy } from './questions.ts'

function managerJob(value: unknown) {
  const page = parseHistoryPage({ conversation_id: 'chat', history_authority: 'owner', section: 'jobs',
    items: [value], next_cursor: null, complete: true }, 'chat', 'jobs')
  if (page.section !== 'jobs') throw new Error('wrong history section')
  return page.items[0]
}

const job = { trigger: 'message:input', scope: { kind: 'main' }, state: 'steered' }

test('owner jobs retain source order and duplicates while preferring the reachable owner', () => {
  const local = [{ trigger: 'same', label: 'local-first' }, { trigger: 'local', label: 'local-only-first' }, { trigger: 'same', label: 'local-last' }, { trigger: 'local', label: 'local-only-last' }]
  const remote = [{ trigger: 'remote', label: 'remote-only-first' }, { trigger: 'same', label: 'remote-first' }, { trigger: 'remote', label: 'remote-only-last' }, { trigger: 'same', label: 'remote-last' }]
  assert.deepEqual(mergeOwnerJobs(local, remote, true).map((item) => item.label), [
    'remote-only-first', 'remote-first', 'remote-only-last', 'remote-last', 'local-only-first', 'local-only-last',
  ])
  assert.deepEqual(mergeOwnerJobs(local, remote, false).map((item) => item.label), [
    'local-first', 'local-only-first', 'local-last', 'local-only-last', 'remote-only-first', 'remote-only-last',
  ])
  assert.deepEqual(mergeOwnerJobs([], remote, false), remote)
  assert.deepEqual(mergeOwnerJobs(local, [], true), local)
  assert.deepEqual(mergeOwnerJobs([], [], true), [])
  assert.deepEqual(local.map((item) => item.label), ['local-first', 'local-only-first', 'local-last', 'local-only-last'])
  assert.deepEqual(remote.map((item) => item.label), ['remote-only-first', 'remote-first', 'remote-only-last', 'remote-last'])
})

test('steered jobs accept only the protocol outcomes', () => {
  for (const outcome of ['answered', 'unfinished', 'unknown']) {
    assert.equal(managerJob({ ...job, outcome }).outcome, outcome)
  }
  for (const outcome of ['made_up_outcome', '', 1, false, {}, []]) {
    assert.throws(() => managerJob({ ...job, outcome }))
  }
  assert.equal(managerJob(job).outcome, undefined)
  assert.equal(managerJob({ ...job, outcome: null }).outcome, undefined)
})

test('manager and scoped jobs accept the declared observation states and reject unknown states', () => {
  const scoped = { conversation_id: 'chat', trigger: 'message:input', scope: { kind: 'workspace_task', task_id: 'task' },
    sequence: 1, kind: 'human', lane: 'task', source_node: 'node', owner: 'node', message_id: 'input', reply_message_id: 'reply' }
  const readScoped = (state: unknown) => {
    const page = parseHistoryPage({ conversation_id: 'chat', history_authority: 'owner', section: 'scope_jobs',
      items: [{ ...scoped, state }], next_cursor: null, complete: true }, 'chat', 'scope_jobs')
    if (page.section !== 'scope_jobs') throw new Error('wrong history section')
    return page.items[0]
  }
  for (const state of ['queued', 'pending_delivery', 'claimed', 'running', 'steering', 'cancelling', 'publishing',
    'reconciling', 'completed', 'interrupted', 'cancelled', 'steered', 'rejected', 'failed', 'unknown', 'unverified']) {
    assert.equal(managerJob({ ...job, state }).state, state)
    assert.equal(readScoped(state).state, state)
  }
  for (const state of ['made_up_state', '', 1, null, undefined, {}, []]) {
    assert.throws(() => managerJob({ ...job, state }))
    assert.throws(() => readScoped(state))
  }
})

test('job state groups name real states, and chat screens use the shared chat helpers instead of their own copies', () => {
  for (const [group, states] of Object.entries(jobGroups)) for (const state of states) assert.ok(isJobState(state), `${group} lists ${state}`)
  assert.equal(inJobGroup('replying', 'running'), true)
  assert.equal(inJobGroup('replying', 'queued'), false)
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const chatSources = ['apps/mobile/app/b/[botId].tsx', 'apps/mobile/src/data/live.tsx', 'apps/mobile/src/data/cached.ts', 'apps/mobile/src/features/chat', 'apps/app/src/features/chat', 'apps/app/src/features/workspace/question-card.tsx', 'apps/app/src/features/workspace/task-activity.tsx', 'apps/app/src/components/arc/conversation-thread.tsx']
  const files = (path: string): string[] => statSync(join(root, path)).isDirectory() ? readdirSync(join(root, path)).flatMap((name) => files(join(path, name))) : /\.tsx?$/.test(path) && !path.endsWith('.test.ts') ? [path] : []
  const canonical = [
    { rule: 'job state lists come from jobGroups', pattern: /\[[^\]]*['"][a-z_]+['"][^\]]*\]\s*\.includes\(\s*job\.state\s*\)|\b(busyStates|streamingStates)\b/ },
    { rule: 'streamed and stored replies are compared by sameReplyText', pattern: /\.trim\(\)\.startsWith\([^)]*\.trim\(\)/ },
    { rule: 'merged and held messages come from mergedOutcomes and heldMessages', pattern: /state === ['"]steered['"]/ },
    { rule: 'failure rows come from unrepliedFailures', pattern: /state [!=]== ['"]failed['"] [&|]{2} job\.state [!=]== ['"]rejected['"]/ },
    { rule: 'live streams give way through streamReplaced', pattern: /inJobGroup\(['"]streaming['"],\s*job\.state\)\s*\|\|\s*job\.reply_message_id\s*&&/ },
    { rule: 'presence connection comes from replyConnection', pattern: /!\w+\.connectionOnline \? ['"]offline['"] : [\s\S]{0,80}reachable === false \? ['"]unreachable['"]/ },
    { rule: 'pending sends on the way come from pendingOnTheWay', pattern: /awaitsDelivery\(/ },
    { rule: 'activity rows come from presenceOwnRow', pattern: /\.phase === ['"]sending['"] \|\| .*\.phase === ['"]delivered['"] \|\| .*\.phase === ['"]held['"]/ },
    { rule: 'quote speakers come from speakerName', pattern: /role === ['"]user['"] \? ['"]你['"] : role === ['"]bot['"]/ },
    { rule: 'bot speaker fallback comes from speakerName', pattern: /sender\?\.name \?\? ['"]另一个 Bot['"]/ },
    { rule: 'missing quote copy comes from quoteMissing', pattern: /原消息不在已加载的记录里/ },
    { rule: 'browser takeover copy comes from browserTakeoverHint', pattern: /请在运行设备的浏览器中完成操作/ },
    { rule: 'bulk ignore confirm delay comes from bulkIgnoreConfirmAfterMs', pattern: /CONFIRM_ARMS_AFTER_MS/ },
    { rule: 'pending check copy comes from confirmText', pattern: /`\$\{device\} 离线`/ },
    { rule: 'empty handoff summary comes from emptyHandoffs', pattern: /items:\s*\[\],\s*reassurance:\s*null,\s*needsClock:\s*false/ },
  ]
  const offenders = chatSources.flatMap(files).flatMap((path) => {
    const source = readFileSync(join(root, path), 'utf8')
    return canonical.filter(({ pattern }) => pattern.test(source)).map(({ rule }) => `${path}: ${rule}`)
  })
  assert.deepEqual(offenders, [], 'chat screens use the client chat helpers instead of their own copies')
})

test('jobStates and WorkspaceTaskRow stay file-local', () => {
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const types = readFileSync(join(root, 'packages/client/src/workspace/types.ts'), 'utf8')
  const workspace = readFileSync(join(root, 'apps/mobile/src/features/workspace/workspace.tsx'), 'utf8')
  const presentation = readFileSync(join(root, 'packages/client/src/workspace/presentation.ts'), 'utf8')
  assert.equal(/^export const jobStates\b/m.test(types), false)
  assert.match(types, /^const jobStates = \{/m)
  assert.equal(/^export type ChoiceRisk\b/m.test(types), false)
  assert.match(types, /^type ChoiceRisk = /m)
  assert.equal(/^export function WorkspaceTaskRow\b/m.test(workspace), false)
  assert.match(workspace, /^function WorkspaceTaskRow\(/m)
  assert.equal(/^export function channelCoordinatorLine\b/m.test(presentation), false)
  assert.match(presentation, /^function channelCoordinatorLine\(/m)
  assert.equal(/^export function channelMemberRoster\b/m.test(presentation), false)
  assert.match(presentation, /^function channelMemberRoster\(/m)
  assert.equal(/^export function providerDisplayName\b/m.test(presentation), false)
  assert.match(presentation, /^function providerDisplayName\(/m)
  const labels = readFileSync(join(root, 'packages/client/src/workspace/labels.ts'), 'utf8')
  assert.equal(/^export const memoryOrigins\b/m.test(labels), false)
  assert.match(labels, /^const memoryOrigins\b/m)
})

test('AI endpoint leftover copy stays on deviceCopy.ai', () => {
  assert.equal(deviceCopy.ai.needsConfig, '需要完成配置')
  assert.equal(deviceCopy.ai.savedKeyPlaceholder, '已保存，留空不改')
  assert.equal(deviceCopy.ai.emptyKeyPlaceholder, '可留空')
  assert.equal(deviceCopy.ai.modelsField, '可用模型（每行或逗号分隔）')
  assert.equal(deviceCopy.ai.backupModel(0), '备用模型 1')
  assert.notEqual(deviceCopy.ai.backupModel(0), deviceCopy.ai.backupTitle)
  assert.equal(deviceCopy.ai.backupAi(0), '备用 AI 1')
  assert.notEqual(deviceCopy.ai.backupAi(0), deviceCopy.ai.backupModel(0))
  assert.equal(deviceCopy.ai.deleteNamed('OPENAI_API_KEY'), '删除 OPENAI_API_KEY')
  assert.equal(deviceCopy.ai.namedValue('OPENAI_API_KEY'), 'OPENAI_API_KEY 的值')
  assert.equal(deviceCopy.ai.loginCommandTitle('Codex'), 'Codex 登录命令')
  assert.notEqual(deviceCopy.ai.loginCommandTitle('Codex'), deviceCopy.ai.loginCommand(false))
  assert.equal(addDeviceCopy.added('客厅电脑'), '已添加「客厅电脑」')
  assert.notEqual(addDeviceCopy.added('客厅电脑'), deviceCopy.addedManager('客厅电脑'))
  assert.equal(addDeviceCopy.scanWithPhone, '用手机 App 扫码')
  assert.equal(deviceCopy.connectedTo('家里的电脑'), '连在「家里的电脑」上')
  assert.equal(waitingCopy.urlLabel, '地址 · 外部聊天收消息的地址')
  assert.equal(waitingCopy.secretLabel, '密钥 · 自己设一串，外部聊天那边填同一串')
  assert.equal(waitingCopy.secretUnset, '至少 16 个字符')
  assert.notEqual(waitingCopy.secretUnset, passwordCopy.short)
  assert.equal(waitingCopy.secretSet, '已设置')
  assert.equal(waitingCopy.perFolder, '按文件夹另设')
  assert.equal(waitingCopy.showOnce, '只显示这一次')
  assert.equal(contactCopy.notifyBotNamed('项目 Bot'), '接收 项目 Bot 的提醒')
  assert.notEqual(contactCopy.notifyBotNamed('项目 Bot'), contactCopy.notifyBot)
  assert.equal(joinCopy.showCodeAction, '显示安全码')
  assert.notEqual(joinCopy.showCodeAction, joinCopy.showCode)
  assert.equal(joinCopy.allowWhenMatched, '一致，允许')
  assert.equal(joinCopy.working, '处理中')
  assert.equal(joinCopy.reject, '拒绝')
  assert.equal(joinCopy.rejoinTitle, '需要重新加入')
  assert.equal(deviceCopy.notFound, '找不到这个设备')
  assert.notEqual(deviceCopy.notFound, '找不到这个设备。刷新后重试。')
  assert.equal(waitingCopy.howToConnect, '怎么接')
  assert.equal(waitingCopy.clearSecret, '清除密钥')
  assert.equal(waitingCopy.triageStatus, '分诊状态')
  assert.equal(waitingCopy.defaultOutlet, '默认去向')
  assert.equal(waitingCopy.copyToken, '复制授权码')
  assert.equal(waitingCopy.copiedToken, '已复制授权码')
  assert.notEqual(waitingCopy.copiedToken, waitingCopy.copyToken)
  assert.equal(waitingCopy.tokenName, '授权码名称')
  assert.equal(waitingCopy.unnamedToken, '未命名')
  assert.equal(recoveryCopy.restoreTitle, '用恢复文件找回')
  assert.equal(addDeviceCopy.regenerateLink, '重新生成链接')
  assert.equal(joinCopy.rejected.includes('重新生成链接'), true)
  assert.notEqual(addDeviceCopy.regenerateLink, joinCopy.rejected)
  assert.equal(deviceCopy.unnamed(0), '设备 1')
  assert.equal(deviceCopy.ai.inheritLocal, '沿用本机')
  assert.equal(deviceCopy.ai.effortAuto, '思考深度：自动')
  assert.notEqual(deviceCopy.ai.effortAuto, deviceCopy.ai.effortLabel)
  assert.equal(deviceCopy.ai.noToolsHint, '未检测到 AI 工具，装好后点下方「检测」。')
  assert.equal(deviceCopy.ai.noToolsInstalled, '未检测到已安装的 AI 工具。')
  assert.notEqual(deviceCopy.ai.noToolsInstalled, deviceCopy.ai.noToolsHint)
  assert.equal(deviceCopy.ai.cursorCliLogin, 'Cursor 使用本机 CLI 订阅登录。')
  assert.equal(deviceCopy.ai.systemVarsInactive, '用已在运行的 Codex 时，这些变量不生效。')
  assert.equal(deviceCopy.ai.disableAi, '停用 AI')
  assert.notEqual(deviceCopy.ai.disableAi, deviceCopy.ai.disableLabel)
  assert.equal(deviceCopy.ai.conversationAi, '对话 AI')
  assert.notEqual(deviceCopy.ai.conversationAi, deviceCopy.ai.coordinatorTitle)
  assert.equal(deviceCopy.ai.currentPrimary, '当前主力')
  assert.notEqual(deviceCopy.ai.currentPrimary, deviceCopy.ai.simpleTitle)
  assert.equal(joinCopy.pasteInstead, '不扫了，粘贴链接')
  assert.notEqual(joinCopy.pasteInstead, joinCopy.paste)
  assert.notEqual(joinCopy.pasteInstead, joinCopy.pasteFirst)
  assert.equal(waitingCopy.createToken, '生成授权码')
  assert.notEqual(waitingCopy.createToken, waitingCopy.copyToken)
  assert.equal(recoveryCopy.removeAfterEffective, '生效后移出')
  assert.notEqual(recoveryCopy.removeAfterEffective, recoveryCopy.autoEnter)
  assert.equal(deviceCopy.switchToIt, '切换到它')
  assert.equal(transferCopy.confirmBatchBudget, '确认这两笔并同批分配预算')
  assert.notEqual(transferCopy.confirmBatchBudget, transferCopy.confirm('paid'))
  assert.equal(botCopy.viewOriginal, '查看原约定')
  assert.notEqual(botCopy.viewOriginal, botCopy.adjustInstructions)
  assert.equal(collaborationCopy.recentStatusNote, '显示最近状态，不代表实际执行顺序。其他设备可能只显示近期部分记录。')
  assert.equal(workCopy.askedHeading, '交代的事')
  assert.notEqual(workCopy.askedHeading, workCopy.originalPromptLabel)
  assert.equal(workCopy.stopTogetherHeading, '会一起停止')
  assert.notEqual(workCopy.stopTogetherHeading, workStopLabel(1))
  assert.equal(conversationCopy.backToMain, '改回主聊天')
  assert.equal(conversationCopy.failedReply, '没能回复')
  assert.equal(conversationCopy.recentChanges, '最近改动')
  assert.equal(conversationCopy.runtimeInfo, '运行信息')
  assert.equal(activityCopy.saveEdit, '保存输入修改')
  assert.equal(activityCopy.abandonEdit, '放弃编辑')
  assert.equal(activityCopy.handleNow, '现在处理')
  assert.equal(activityCopy.editInput, '编辑输入')
  assert.notEqual(activityCopy.editInput, activityCopy.editDeferred)
  assert.equal(activityCopy.cancelDeferred, '取消稍后输入')
  assert.equal(activityCopy.confirmStopped, '确认已停止')
  assert.equal(collaborationCopy.otherBotOmitted(3), '另有 3 条发往其他 Bot 的消息未列出：较早的，或不确定由当前主聊天发出。')
  assert.equal(transferCopy.acceptBoth, '同时接收这两份文件')
  assert.notEqual(transferCopy.acceptBoth, transferCopy.acceptFile)
  assert.equal(botCopy.sendToBot, '发送给 Bot')
  assert.equal(botCopy.savedScheduleTrigger, '按已保存的约定触发。')
  assert.equal(addDeviceCopy.linkExpired, '链接已过期')
  assert.notEqual(addDeviceCopy.linkExpired, nodeJoinCopy.expired)
  assert.equal(addDeviceCopy.copyLink, '复制链接')
  assert.notEqual(addDeviceCopy.copyLink, addDeviceCopy.copyCommand)
  assert.equal(addDeviceCopy.generateLink, '生成链接')
  assert.notEqual(addDeviceCopy.generateLink, addDeviceCopy.regenerateLink)
  assert.notEqual(addDeviceCopy.generateLink, waitingCopy.createToken)
  assert.equal(reportProblemCopy.attachErrorRef, '附带错误编号')
  assert.equal(reportProblemCopy.attachErrorRefLabel('ab12'), '附带错误编号 #ab12')
  assert.notEqual(reportProblemCopy.attachErrorRef, reportProblemCopy.attachSession)
  assert.equal(contextCopy.searchLoadedHistory, '搜索这个 Bot 已加载的历史')
  assert.equal(contextCopy.searchPlaceholder, '输入关键词')
  assert.equal(contextCopy.loadedMainMessages('项目 Bot', 4), '范围为 项目 Bot 当前已加载的 4 条主聊天消息。')
  assert.equal(contextCopy.roundHeading, '本轮上下文')
  assert.notEqual(contextCopy.roundHeading, contextCopy.roundDetails)
  assert.equal(contextCopy.waitingAnswer, '等待回答')
  assert.equal(contextCopy.statusUnknown, '当前状态未知')
  assert.notEqual(contextCopy.statusUnknown, workCopy.unknownRecent)
  assert.equal(memoryControlCopy.add, '新增记忆')
  assert.notEqual(memoryControlCopy.add, memoryControlCopy.edit)
  assert.equal(memoryControlCopy.delete, '删除记忆')
  assert.notEqual(memoryControlCopy.delete, memoryControlCopy.confirmDelete)
  assert.equal(memoryControlCopy.cancel, '取消编辑')
  assert.equal(memoryControlCopy.field, '记忆内容')
  assert.equal(memoryControlCopy.draftKept, '草稿已保留，重试会先查明原操作结果。')
  assert.notEqual(memoryControlCopy.draftKept, memoryPreferenceCopy.draftKept)
  assert.equal(setUpOnManager([]), '在管理设备上设置')
  assert.equal(setUpOnManager(['客厅电脑']), '在管理设备「客厅电脑」上设置')
  assert.equal(memoryVersionLine({ epoch: 1, control_revision: 2, revision: 'abc' }), '数据版本 1 · 维护版本 2 · abc')
  assert.equal(memorySourceEventLine('hash'), '来源事件 hash')
  assert.equal(unnamedBot, '另一个 Bot')
  assert.equal(speakerName('bot', undefined, 'Guide'), unnamedBot)
  assert.equal(inputIntentLabel('continue', false), '发送')
  assert.equal(inputIntentLabel('continue', true), '补充当前工作')
  assert.equal(contextGenerationInvalidated('provider_changed'), 'AI 产品已切换，本代次使用新的上下文。')
  assert.equal(contextBytesLine(12, 34), '稳定内容 12 字节 · 本轮内容 34 字节')
  assert.equal(contextStableFingerprintLine('abc'), '稳定指纹 abc')
  assert.equal(contextDynamicFingerprintLine('def'), '本轮指纹 def')
  assert.equal(cancelHistoryLabel('messages'), '取消读取聊天消息')
  assert.equal(loadMoreHistoryLabel('messages'), '读取更多聊天消息')
  assert.equal(joinCopy.restart, '重新开始')
  assert.equal(waitingCopy.revokeNamed('办公'), '撤销 办公')
  assert.equal(waitingCopy.revokeNamed(''), '撤销 授权码')
  assert.notEqual(waitingCopy.revokeNamed(''), waitingCopy.unnamedToken)
  assert.equal(deviceCopy.originalDevice, '原来的设备')
  assert.equal(deviceCopy.folderPath, '文件夹路径')
  assert.notEqual(deviceCopy.folderPath, deviceCopy.folders)
  assert.equal(deviceCopy.otherFolder, '其他文件夹')
  assert.equal(deviceCopy.ai.savedNamed('OPENAI_API_KEY'), '已保存「OPENAI_API_KEY」')
  assert.equal(deviceCopy.ai.deletedNamed('OPENAI_API_KEY'), '已删除「OPENAI_API_KEY」')
  assert.equal(deviceCopy.ai.backupOff, '未开启')
  assert.equal(deviceCopy.ai.pickModel, '选择模型')
  assert.notEqual(deviceCopy.ai.pickModel, deviceCopy.botModel.default)
  assert.equal(deviceCopy.ai.modelName, '模型名称')
  assert.equal(activityCopy.unfinished, '没做完')
  assert.notEqual(activityCopy.unfinished, '已记为没做完')
  assert.equal(activityCopy.finished, '做完了')
  assert.notEqual(activityCopy.finished, '已记为做完')
  assert.equal(activityCopy.theyFinishedAsk, '它们做完了吗？')
  assert.notEqual(activityCopy.theyFinishedAsk, activityCopy.itFinishedAsk)
  assert.equal(activityCopy.itFinishedAsk, '它做完了吗？')
  assert.equal(activityCopy.resultFallback, '任务结果')
  assert.equal(questionCardCopy.recommended, '推荐')
  assert.equal(questionCardCopy.highRisk, '高风险')
  assert.equal(questionCardCopy.mediumRisk, '中风险')
  assert.equal(avatarPickerCopy.restoreDefault, '恢复默认')
  assert.equal(avatarPickerCopy.changing, '正在换')
  assert.equal(avatarPickerCopy.outline, '轮廓')
  assert.equal(avatarPickerCopy.eyes, '眼睛')
  assert.equal(avatarPickerCopy.color, '颜色')
  assert.equal(nodeConnectionCopy.recheck, '重新检查')
  assert.equal(nodeConnectionCopy.viaRelay, '经中继')
  assert.notEqual(nodeConnectionCopy.viaRelay, connectionCapsuleLabels.relay)
  assert.equal(nodeConnectionCopy.direct, '直连')
  assert.notEqual(nodeConnectionCopy.direct, connectionCapsuleLabels.direct)
  assert.notEqual(nodeConnectionCopy.direct, connectionCapsuleLabels.lan)
  assert.equal(nodeConnectionCopy.returnPath, '回程路径')
  assert.equal(nodeConnectionCopy.hopsTitle, '连接路径')
  assert.equal(nodeConnectionCopy.hopRelay, '中继')
  assert.equal(nodeConnectionCopy.coreVersion, 'Core 版本')
  assert.equal(nodeConnectionCopy.lastCheck, '最近检查')
  assert.equal(nodeConnectionCopy.enabled, '已启用')
  assert.equal(nodeConnectionCopy.disabled, '未启用')
  assert.equal(nodeConnectionCopy.staleNote, '设备信息来自上次报告。')
  assert.equal(appearanceCopy.system, '跟随系统')
  assert.equal(appearanceCopy.light, '浅色')
  assert.equal(appearanceCopy.dark, '深色')
  assert.equal(appearanceCopy.title, '外观')
  assert.equal(appearanceCopy.theme, '主题')
  assert.notEqual(appearanceCopy.theme, deviceCopy.ai.modelName)
  assert.equal(deviceCopy.ai.missingInstalled(['Codex', 'Claude']), '未安装 · Codex、Claude')
  assert.notEqual(deviceCopy.ai.missingInstalled(['Codex']), '未安装')
  assert.equal(deviceCopy.ai.unset, '未选择')
  assert.equal(deviceCopy.ai.unfilled, '未填')
  assert.equal(deviceCopy.ai.replace, '替换')
  assert.notEqual(deviceCopy.ai.replace, recoveryCopy.replaced)
  assert.equal(deviceCopy.ai.fill, '填写')
  assert.equal(deviceCopy.ai.protocol, '协议')
  assert.equal(deviceCopy.ai.testPrefix, '测试：')
  assert.notEqual(deviceCopy.ai.testPrefix, deviceCopy.ai.detectLabel)
  assert.equal(recoveryCopy.oldPassword, '旧密码')
  assert.equal(recoveryCopy.newPassword, '新密码')
  assert.notEqual(recoveryCopy.oldPassword, passwordCopy.again)
  assert.equal(collaborationCopy.muted, '已静音')
  assert.equal(collaborationCopy.watching, '关注中')
  assert.notEqual(collaborationCopy.muted, botCopy.quietContact)
  assert.equal(channelCopy.manage, '管理频道')
  assert.equal(channelCopy.view, '查看频道')
  assert.equal(deviceCopy.ai.loginFold, '登录命令')
  assert.notEqual(deviceCopy.ai.loginFold, deviceCopy.ai.loginCommandTitle('Codex'))
  assert.equal(deviceCopy.ai.binPath, '程序路径')
  assert.equal(deviceCopy.ai.apiKey, 'API 密钥')
  assert.equal(deviceCopy.ai.envVars, '环境变量')
  assert.equal(deviceCopy.ai.envName, '变量名')
  assert.equal(deviceCopy.ai.envPlaceholder, '变量值')
  assert.equal(deviceCopy.ai.backupCount(3), '3 个')
  assert.equal(waitingCopy.delivered, '已送达')
  assert.notEqual(waitingCopy.delivered, '已送达，等待处理')
  assert.equal(waitingCopy.retrying, '待重试')
  assert.equal(waitingCopy.failed, '失败')
  assert.equal(botCopy.goAdd, '去添加')
  assert.equal(botCopy.goSetup, '去设置')
  assert.equal(changeCopy.reasoningEffort, '推理强度')
  assert.notEqual(changeCopy.reasoningEffort, 'Claude Code 推理强度')
  assert.equal(changeCopy.newSkill, '新 Skill')
  assert.equal(changeCopy.newNote, '新笔记')
  assert.equal(changeCopy.newSchedule, '新定时任务')
  assert.equal(changeCopy.restored, '已恢复')
  assert.equal(changeCopy.paused, '已暂停')
  assert.equal(changeCopy.updated, '已更新')
  assert.equal(changeCopy.deleted, '已删除')
  assert.notEqual(changeCopy.deleted, deviceCopy.ai.deletedNamed('OPENAI_API_KEY'))
  assert.equal(changeCopy.forgotten, '已忘记')
  assert.equal(changeCopy.deviceDefault, '设备默认')
  assert.equal(workCopy.claudeSubagents(2), 'Claude 子代理 · 2')
  assert.equal(workCopy.parentCall('parent-a', 'attempt-a'), '父调用 parent-a · 工作尝试 attempt-a')
  assert.equal(summaryStepLabels.done, '已完成')
  assert.equal(summaryStepLabels.current, '进行中')
  assert.equal(summaryStepLabels.pending, '待做')
  assert.notEqual(summaryStepLabels.done, activityCopy.finished)
  assert.equal(activityCopy.moveUp, '上移')
  assert.equal(activityCopy.moveDown, '下移')
  assert.equal(folderLabels.none, '不选')
  assert.notEqual(folderLabels.none, folderLabels.project)
  assert.equal(streamingFallbackLabel, '正在回复')
  assert.notEqual(streamingFallbackLabel, workCopy.reading)
  assert.equal(deliveryUnknownMark, '未确认')
  assert.notEqual(deliveryUnknownMark, waitingCopy.delivered)
})

test('workspace screens use shared DAG, question-focus, triage, schedule and feedback copy', () => {
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const canonical = [
    { files: ['apps/app/src/features/workspace/task-dag-panel.tsx', 'apps/mobile/src/features/workspace/task-dag.tsx'], rule: 'DAG progress comes from taskDagProgressSummary', pattern: /已完成 \$\{dag\.completed\}/ },
    { files: ['apps/app/src/features/workspace/task-dag-panel.tsx', 'apps/mobile/src/features/workspace/task-dag.tsx'], rule: 'DAG node subtitle comes from taskDagNodeSubtitle', pattern: /所属 Bot 未加载/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx', 'apps/app/src/features/workspace/workspace-chat.tsx'], rule: 'missing question copy comes from questionFocus helpers', pattern: /原问题已不在这个工作|最近记录尚未同步完，原问题状态待确认|原问题已不在当前/ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'triage status copy comes from labels', pattern: /分诊今日已用/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'next-run copy comes from scheduleNextRunCaption', pattern: /下次时刻待确认|下次 \$\{formatWhen/ },
    { files: ['apps/app/src/features/chat/elements/result-feedback.tsx', 'apps/mobile/src/features/chat/result-feedback.tsx'], rule: 'feedback status comes from feedbackSavedStatus', pattern: /反馈尚未保存，草稿已保留|反馈已保存在/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/app/src/features/workspace/channels.tsx'], rule: 'channel coordinator copy comes from presentation helpers', pattern: /默认协调 \$\{/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'unsaved-read copy comes from deviceCopy.ai', pattern: /上次修改结果未确认，重新读取后再试/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'login rail copy comes from deviceCopy.ai', pattern: /在节点终端运行命令登录 Cursor|完成后刷新状态/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'App Server socket copy comes from deviceCopy.ai', pattern: /填写节点电脑上的绝对路径|本地连接文件的绝对路径/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'probe catalog copy comes from deviceCopy.ai', pattern: /模型列表可能不完整，可手填|模型列表暂不可用，可手填模型名/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'endpoint copy comes from deviceCopy.ai', pattern: /需要完成配置|已保存，留空不改|可用模型（每行或逗号分隔）|备用模型 \$\{index/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'backup AI copy comes from deviceCopy.ai.backupAi', pattern: /备用 AI \$\{index/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'env-row copy comes from deviceCopy.ai', pattern: /删除 \$\{row\.name\}|row\.name\} 的值/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'login command title comes from deviceCopy.ai.loginCommandTitle', pattern: /\$\{name\} 登录命令/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/context.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'recent-records copy comes from recentRecordsNotice', pattern: /连接已断开，显示最近记录；当前状态未知|当前连接尚未完成首读，显示已知记录/ },
    { files: ['apps/mobile/src/data/live.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'queue-main-text copy comes from queueMainTextRefusal', pattern: /连上并同步后才能发送附件|连上并同步后才能创建新任务|连上并同步后才能发给这个目标/ },
    { files: ['apps/mobile/app/b/[botId].tsx'], rule: 'queue-main-text placeholders come from queueMainTextCopy', pattern: /离线可发消息，连上后送达|正在同步，可先发消息/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'deferred-input control comes from assertDeferredInputControllable', pattern: /这条输入可能已提交，只能查询当前结果/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'deferred-input lock stages come from inputReceiptLocksDeferredControl', pattern: /'submitting', 'provider_accepted', 'associated', 'unknown'/ },
    { files: ['apps/app/src/features/workspace/workspace-shell.tsx', 'apps/mobile/src/components/connection-pill.tsx'], rule: 'warm-reconnect banner comes from warmReconnectBanner', pattern: /恢复连接中，排队第 \$\{/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'session carryover copy comes from sessionConfigCarryoverCopy', pattern: /配置已更新，当前回合继续使用原配置/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory conflict revision copy comes from memoryConflictRevisionLine', pattern: /预期 \$\{.*expected_revision/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'steering supplement copy comes from steeringSupplementReceiptLine', pattern: /补充 \$\{.*message_id.*\} · 执行服务已接受输入/ },
    { files: ['apps/app/src/features/chat/elements/result-feedback.tsx', 'apps/mobile/src/features/chat/result-feedback.tsx'], rule: 'feedback composer copy comes from feedbackComposerCopy', pattern: /正在保存反馈…|发送反馈到主聊天|取消反馈/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'pending bot copy comes from pendingBotCopy', pattern: /上次没确认是否建好，内容保持不变|上次没建成，确认后可以修改|例如：项目 Bot|例如：帮我维护项目，回答问题并检查修改|这些是可编辑的职责与合作约定，不改变设备或目录权限|设备能运行 Bot 后就能选|还没有可用的文件夹|连上后就能创建/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'empty instructions copy comes from botCopy.noInstructions', pattern: /还没有约定，可在聊天中告诉它|请把这个 Bot 的职责与合作约定改为/ },
    { files: ['apps/app/src/features/workspace/bot-request.tsx', 'apps/mobile/src/features/chat/bot-request.tsx'], rule: 'bot request saved copy comes from botCopy.requestSaved', pattern: /修改请求已保存在主聊天，等待 Bot 确认/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/app/src/features/workspace/bot-request.tsx', 'apps/mobile/app/b/[botId]/about.tsx', 'apps/mobile/src/features/chat/bot-request.tsx'], rule: 'request draft copy comes from botCopy.requestDraft', pattern: /修改请求草稿/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'schedule control copy comes from botCopy pause/resume', pattern: /暂停后续执行|恢复后续执行/ },
    { files: ['apps/app/src/features/workspace/report-problem.tsx', 'apps/mobile/app/report.tsx'], rule: 'missing primary bot copy comes from botCopy.noPrimary', pattern: /还没有主 Bot。先在 Bot 信息里设一个/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'work copy comes from workCopy helpers', pattern: /尚未读到所属任务，请先查询任务|先让 Bot 查结果，再继续|这个工作当前不能接收补充|当前状态未知，显示最近记录|一起停止 \$\{sharing\.length \+ 1\} 个任务|补充给 \$\{work\.title/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'conversation copy comes from conversationCopy', pattern: /尚未读取到本轮的结果正文或问题|草稿正在保存，完成后再切换目标/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory missing copy comes from memoryMissingCopy', pattern: /当前记忆已删除或这台设备尚无记录/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'context stage fallback comes from contextStageMissing', pattern: /当前记录未提供编译或发送状态/ },
    { files: ['apps/app/src/features/workspace/report-problem.tsx', 'apps/mobile/app/report.tsx'], rule: 'report-problem copy comes from reportProblemCopy', pattern: /遇到了什么问题|附带当前会话|连上后就能发送/ },
    { files: ['apps/app/src/features/workspace/question-card.tsx', 'apps/mobile/src/features/chat/question-card.tsx'], rule: 'question-card copy comes from questionCardCopy', pattern: /没确认送达|或者自己写回答|打开所属任务/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/app/src/features/chat/elements/memory-preference.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx', 'apps/mobile/src/features/chat/memory-preference.tsx'], rule: 'continue-from-current copy comes from memoryContinueFromCurrent', pattern: /按当前版本继续编辑/ },
    { files: ['apps/app/src/features/chat/elements/memory-preference.tsx', 'apps/mobile/src/features/chat/message-actions.tsx'], rule: 'remember-preference copy comes from botCopy.rememberPreference', pattern: /记为这个 Bot 的偏好/ },
    { files: ['apps/app/src/features/chat/elements/memory-preference.tsx', 'apps/mobile/src/features/chat/memory-preference.tsx'], rule: 'preference save copy comes from memoryPreferenceCopy', pattern: /确认保存偏好|已删除或尚无记录|查看或更正偏好/ },
    { files: ['apps/app/src/features/identity/recovery-controls.tsx', 'apps/mobile/src/features/recovery/recovery.tsx'], rule: 'recovery pick-file copy comes from recoveryCopy.pickFile', pattern: /选一个恢复文件。/ },
    { files: ['apps/app/src/features/lab/transfers.tsx', 'apps/mobile/app/transfers.tsx', 'apps/mobile/src/lib/use-selection-owner.ts', 'apps/mobile/src/features/chat/use-chat-draft.ts'], rule: 'selection cleanup log comes from selectionCleanupFailureLog', pattern: /选择副本清理失败，副本保留待清除/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'reconciling activity copy comes from activityCopy', pattern: /这次回复的结果待确认/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'deferred-edit copy comes from activityCopy.editDeferred', pattern: /编辑稍后输入/ },
    { files: ['apps/app/src/features/devices/join.tsx', 'apps/mobile/src/features/devices/join-requests.tsx'], rule: 'join elsewhere copy comes from joinCopy.elsewhere', pattern: /正在另一台管理设备上处理/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx', 'apps/app/src/features/chat/elements/memory-preference.tsx', 'apps/mobile/src/features/chat/memory-preference.tsx'], rule: 'memory control copy comes from memoryControlCopy', pattern: /查看已保存记忆 · \$\{|查看记忆冲突 · \$\{|负责设备的记忆冲突 · \$\{|user_controlled \? ['"]由你维护，受保护['"]|正在查明结果/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'context copy comes from contextCopy and scheduleNextRunSuffix', pattern: /尚未安排下一次运行|['"]后台工作状态未提供['"]|['"]Bot 自身会话['"]|['"]本轮上下文详情['"]/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'collaboration copy comes from collaborationCopy', pattern: /['"]Bot 关注的外部会话['"]|['"]Bot 协作消息['"]|后台工作历史 · \$\{/ },
    { files: ['apps/app/src/features/workspace/question-card.tsx', 'apps/mobile/src/features/chat/question-card.tsx'], rule: 'answered-elsewhere copy comes from questionCardCopy.answeredElsewhere', pattern: /已由另一端回答：\$\{/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'offline work copy comes from workCopy', pattern: /工作状态未知，连接后再读取|最近步骤摘要 · \$\{/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'save-instructions copy comes from botCopy.saveInstructions', pattern: /请把下面内容保存为这个 Bot 的职责与合作约定/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'provider preference labels come from bot-settings helpers', pattern: /providerNames\[provider\]\} 模型偏好|providerNames\[provider\]\} 推理强度/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'follow-up action labels come from workFollowUpActionLabel', pattern: /继续所属任务|新任务继续|新任务重做/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'task failure fallback comes from taskFailureFallback', pattern: /这个任务没有成功。/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx', 'apps/mobile/app/b/[botId]/activity.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'missing bot copy comes from botCopy.notFound', pattern: /找不到这个 Bot/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'first-cooperation copy comes from firstCooperationCopy', pattern: /Bot 已创建 ·|先帮我做一件事|选择只填入可编辑草稿|跳过，直接聊天/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'bot reach copy comes from botReachCopy', pattern: /['"]Bot 正在启动['"]|['"]Bot 还不能回复['"]|['"]设置运行 Bot 的设备['"]/ },
    { files: ['apps/app/src/features/workspace/task-dag-panel.tsx', 'apps/mobile/src/features/workspace/task-dag.tsx'], rule: 'DAG default title comes from taskDagDefaultTitle', pattern: /['"]任务协作进度['"]/ },
    { files: ['apps/app/src/features/chat/history-controls.tsx', 'apps/mobile/src/features/chat/history-controls.tsx'], rule: 'unread history label comes from historyUnreadSectionsLabel', pattern: /尚未读取的记录/ },
    { files: ['apps/app/src/routes/_app/index.tsx', 'apps/mobile/app/index.tsx'], rule: 'home empty copy comes from homeEmptyCopy', pattern: /选一个 Bot 开始聊天/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/src/features/settings/notifications.tsx'], rule: 'bot notify copy comes from contactCopy.notifyBot', pattern: /接收这个 Bot 的提醒/ },
    { files: ['apps/app/src/features/chat/elements/result-feedback.tsx', 'apps/mobile/src/features/chat/result-feedback.tsx'], rule: 'feedback reference copy comes from feedbackComposerCopy.viewReference', pattern: /查看引用版本/ },
    { files: ['apps/app/src/features/chat/elements/result-feedback.tsx', 'apps/mobile/src/features/chat/result-feedback.tsx'], rule: 'feedback saved-link copy comes from feedbackComposerCopy', pattern: /查看反馈消息|打开主聊天|返回原任务|针对这个结果补充/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'activity trigger copy comes from activityTriggerLabel', pattern: /动态，\$\{/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'routine target copy comes from routineTargetLabel', pattern: /例行任务 · \$\{/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'owner-away copy comes from ownerAwayTitle', pattern: /离线，对话在等它/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'open background work copy comes from openBackgroundWorkLabel', pattern: /项后台工作未结束/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'sync conflict count copy comes from memorySyncConflictCountLabel', pattern: /查看同步冲突 · \$\{/ },
    { files: ['apps/app/src/features/chat/elements/quote.tsx', 'apps/mobile/src/features/chat/quote.tsx'], rule: 'quote bar copy comes from quoteBarLabel', pattern: /引用 \$\{who\} 的消息/ },
    { files: ['apps/app/src/components/arc/product-kit.tsx', 'apps/mobile/src/components/action.tsx'], rule: 'error-ref copy comes from copyErrorRefLabel', pattern: /复制错误编号 \$\{/ },
    { files: ['apps/app/src/features/chat/elements/quote.tsx', 'apps/mobile/src/features/chat/message-actions.tsx'], rule: 'copy-id copy comes from copyMessageId', pattern: /复制消息 ID/ },
    { files: ['apps/app/src/features/workspace/task-activity.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'supplement note copy comes from activityCopy.supplementNote', pattern: /补充说明（可选）/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx', 'apps/app/src/features/identity/onboarding.tsx'], rule: 'instructions heading comes from botCopy.instructionsTitle', pattern: /['"]职责与合作约定['"]|['"]调整合作约定['"]/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'follow-up request copy comes from followUpRequest', pattern: /原交代：\\n\$\{work\.prompt\}/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'reading-work copy comes from workCopy.reading', pattern: /['"]正在读取工作['"]/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'attachment-count copy comes from attachmentCountLabel', pattern: /个附件`/ },
    { files: ['apps/app/src/components/arc/conversation-composer.tsx', 'apps/mobile/src/features/chat/composer.tsx'], rule: 'composer attach copy comes from composerAttachLabel', pattern: /添加附件，已选 \$\{files\.length\} 个/ },
    { files: ['apps/app/src/components/arc/conversation-composer.tsx', 'apps/mobile/src/features/chat/composer.tsx'], rule: 'composer remove copy comes from composerCopy.remove', pattern: /移除 \$\{file\.name\}/ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'added-device copy comes from addDeviceCopy.added', pattern: /已添加「\$\{added\.name\}」/ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'scan-with-phone copy comes from addDeviceCopy.scanWithPhone', pattern: /用手机 App 扫码/ },
    { files: ['apps/app/src/features/devices/devices.tsx', 'apps/mobile/app/device/[deviceId].tsx'], rule: 'connected-to copy comes from deviceCopy.connectedTo', pattern: /连在「\$\{entryName\}」上/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/src/features/settings/notifications.tsx'], rule: 'named notify copy comes from contactCopy.notifyBotNamed', pattern: /接收 \$\{bot\.name\} 的提醒/ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'waiting field labels come from waitingCopy', pattern: /地址 · |密钥 · / },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'waiting leftover copy comes from waitingCopy', pattern: /至少 16 个字符|按文件夹另设|只显示这一次/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/app/src/features/workspace/conversation-list.tsx', 'apps/mobile/src/features/home/list.tsx'], rule: 'empty-bot copy comes from conversationCopy.noBots', pattern: /['"]还没有 Bot['"]/ },
    { files: ['apps/app/src/features/workspace/conversation-list.tsx', 'apps/mobile/src/features/home/list.tsx', 'apps/mobile/src/components/kit.tsx', 'apps/mobile/app/_layout.tsx'], rule: 'unread-count copy comes from unreadCountLabel', pattern: /\$\{(?:unread|count|unreadTotal)\} 条未读/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'bot identity heading comes from contextCopy.botIdentity', pattern: /['"]Bot 身份['"]/ },
    { files: ['apps/app/src/features/lab/transfers.tsx', 'apps/mobile/app/transfers.tsx'], rule: 'transfer field labels come from transferCopy', pattern: /['"]启用文件传输['"]|['"]当前接收密钥 ID['"]|['"]测试资产合约['"]|['"]固定收款钱包['"]|['"]本批目标赚取金额['"]|['"]原文件 SHA-256['"]/ },
    { files: ['apps/app/src/features/devices/join.tsx', 'apps/mobile/src/features/devices/join-requests.tsx'], rule: 'join approval actions come from joinCopy', pattern: /['"]显示安全码['"]|['"]一致，允许['"]/ },
    { files: ['apps/app/src/features/devices/devices.tsx', 'apps/mobile/app/device/[deviceId].tsx'], rule: 'missing-device copy comes from deviceCopy.notFound', pattern: /['"]找不到这个设备['"]/ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'waiting leftover copy comes from waitingCopy token fields', pattern: /['"]复制授权码['"]|['"]授权码名称['"]|['"]怎么接['"]|['"]清除密钥['"]|['"]分诊状态['"]|['"]默认去向['"]/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'make-primary copy comes from botCopy.makePrimary', pattern: /['"]设为主 Bot['"]/ },
    { files: ['apps/app/src/features/workspace/conversation-list.tsx', 'apps/mobile/src/features/home/list.tsx'], rule: 'empty preview copy comes from conversationCopy.noMessages', pattern: /['"]还没有消息['"]/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'responsibility label comes from pendingBotCopy.responsibilityLabel', pattern: /['"]它负责什么['"]/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'original prompt label comes from workCopy.originalPromptLabel', pattern: /['"]交代的原文['"]/ },
    { files: ['apps/app/src/features/chat/elements/result-feedback.tsx', 'apps/mobile/src/features/chat/result-feedback.tsx'], rule: 'feedback field copy comes from feedbackComposerCopy.field', pattern: /['"]成果反馈['"]/ },
    { files: ['apps/app/src/features/identity/connection-screen.tsx', 'apps/app/src/features/identity/recovery-controls.tsx', 'apps/mobile/app/join.tsx'], rule: 'restore title comes from recoveryCopy.restoreTitle', pattern: /['"]用恢复文件找回['"]/ },
    { files: ['apps/app/src/features/identity/connection-screen.tsx', 'apps/mobile/app/join.tsx'], rule: 'rejoin title comes from joinCopy.rejoinTitle', pattern: /['"]需要重新加入['"]/ },
    { files: ['apps/app/src/features/workspace/workspace-shell.tsx', 'apps/mobile/src/components/connection-pill.tsx'], rule: 'connection capsule labels come from connectionCapsuleLabels', pattern: /['"]恢复连接中['"]|['"]经转发['"]|['"]局域网直连['"]/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'work leftover copy comes from workCopy', pattern: /来源：共享历史中的工作记录|重新读取工作|执行设备尚未提供这个任务的协调回合观察|这里显示 Bot 的准备和排队情况/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'bot leftover copy comes from botCopy', pattern: /['"]主动联系['"]|['"]仅变化时联系['"]|当前显示上次保存的约定和时间/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'context leftover copy comes from contextCopy', pattern: /['"]本轮来源和补充归属['"]|已同步的消息和持久记忆，只有进入本轮来源记录|目标状态未知，显示最近的上下文记录|本轮编译与省略记录尚未提供/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory leftover copy comes from memoryControlCopy', pattern: /待提交和提交冲突来自负责设备最近的观察|最多 500 个字符。保存后由你维护|删除后 Bot 不会自动恢复这条记忆|当前入口未发现同步冲突|仅显示前 50 项同步冲突/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'routine leftover copy comes from conversationCopy', pattern: /['"]原例行记录['"]|['"]重新定位原记录['"]|['"]重新读取原记录['"]/ },
    { files: ['apps/app/src/features/chat/elements/quote.tsx', 'apps/mobile/src/features/chat/quote.tsx'], rule: 'quote cancel copy comes from quoteCancelLabel', pattern: /['"]取消引用['"]/ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'regenerate-link copy comes from addDeviceCopy.regenerateLink', pattern: /['"]重新生成链接['"]/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'AI leftover copy comes from deviceCopy.ai', pattern: /未检测到 AI 工具，装好后点下方|未检测到已安装的 AI 工具|Cursor 使用本机 CLI 订阅登录|用已在运行的 Codex 时，这些变量不生效|['"]思考深度：自动['"]|['"]沿用本机['"]/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'sent-only copy comes from collaborationCopy.sentOnly', pattern: /这里只记录了发出的消息，对方是否收到或回复尚不清楚/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'unnamed device copy comes from deviceCopy.unnamed', pattern: /设备 \$\{index \+ 1\}/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'AI picker leftover copy comes from deviceCopy.ai', pattern: /['"]对话 AI['"]|['"]当前主力['"]|['"]停用 AI['"]/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'recent-status copy comes from collaborationCopy.recentStatusNote', pattern: /显示最近状态，不代表实际执行顺序/ },
    { files: ['apps/app/src/features/lab/transfers.tsx', 'apps/mobile/app/transfers.tsx'], rule: 'batch-confirm copy comes from transferCopy.confirmBatchBudget', pattern: /确认这两笔并同批分配预算/ },
    { files: ['apps/app/src/features/identity/connection-screen.tsx', 'apps/mobile/src/features/devices/scanner.tsx'], rule: 'scanner paste copy comes from joinCopy.pasteInstead', pattern: /不扫了，粘贴链接/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'deferred-input actions come from activityCopy', pattern: /保存输入修改|放弃编辑|现在处理|['"]编辑输入['"]|>编辑输入<|>取消稍后输入<|取消稍后输入/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'asked/stop headings come from workCopy', pattern: /交代的事|会一起停止/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'back-to-main copy comes from conversationCopy.backToMain', pattern: /改回主聊天/ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'view-original copy comes from botCopy.viewOriginal', pattern: /查看原约定/ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'create-token copy comes from waitingCopy.createToken', pattern: /生成授权码/ },
    { files: ['apps/app/src/features/identity/recovery-controls.tsx', 'apps/mobile/src/features/recovery/recovery.tsx'], rule: 'remove-after-effective copy comes from recoveryCopy.removeAfterEffective', pattern: /生效后移出/ },
    { files: ['apps/app/src/features/devices/devices.tsx', 'apps/mobile/app/device/[deviceId].tsx'], rule: 'switch-device copy comes from deviceCopy.switchToIt', pattern: /切换到它/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId]/activity.tsx'], rule: 'activity headings come from conversationCopy', pattern: /最近改动|运行信息/ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'failed-reply copy comes from conversationCopy.failedReply', pattern: /没能回复/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'other-bot omitted copy comes from collaborationCopy.otherBotOmitted', pattern: /条发往其他 Bot 的消息未列出/ },
    { files: ['apps/app/src/features/lab/transfers.tsx', 'apps/mobile/app/transfers.tsx'], rule: 'accept-both copy comes from transferCopy.acceptBoth', pattern: /同时接收这两份文件/ },
    { files: ['apps/app/src/features/workspace/bot-request.tsx', 'apps/mobile/src/features/chat/bot-request.tsx'], rule: 'send-to-bot copy comes from botCopy.sendToBot', pattern: /['"]发送给 Bot['"]|>发送给 Bot</ },
    { files: ['apps/app/src/features/workspace/task-activity.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'confirm-stopped copy comes from activityCopy.confirmStopped', pattern: /确认已停止/ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'link-expired copy comes from addDeviceCopy.linkExpired', pattern: /['"]链接已过期['"]|>链接已过期</ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'copy-link copy comes from addDeviceCopy.copyLink', pattern: /['"]复制链接['"]|>复制链接</ },
    { files: ['apps/app/src/features/devices/add-device.tsx', 'apps/mobile/app/add-device.tsx'], rule: 'generate-link copy comes from addDeviceCopy.generateLink', pattern: /['"]生成链接['"]|>生成链接</ },
    { files: ['apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'saved-schedule copy comes from botCopy.savedScheduleTrigger', pattern: /按已保存的约定触发/ },
    { files: ['apps/app/src/features/workspace/report-problem.tsx', 'apps/mobile/app/report.tsx'], rule: 'error-ref copy comes from reportProblemCopy.attachErrorRef', pattern: /附带错误编号/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'loaded-history copy comes from contextCopy', pattern: /搜索这个 Bot 已加载的历史|当前已加载的 .* 条主聊天消息|['"]输入关键词['"]/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'round heading comes from contextCopy.roundHeading', pattern: /['"]本轮上下文['"]|>本轮上下文</ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'status-unknown copy comes from contextCopy.statusUnknown', pattern: /['"]当前状态未知['"]/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory add/delete copy comes from memoryControlCopy', pattern: /['"]新增记忆['"]|>新增记忆<|>删除记忆<|['"]删除记忆['"]/ },
    { files: ['apps/app/src/features/identity/connection-screen.tsx', 'apps/mobile/app/join.tsx'], rule: 'restart copy comes from joinCopy.restart', pattern: /['"]重新开始['"]|>重新开始</ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'revoke-token copy comes from waitingCopy.revokeNamed', pattern: /撤销 \$\{/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'original-device copy comes from deviceCopy.originalDevice', pattern: /原来的设备/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'waiting-answer copy comes from contextCopy.waitingAnswer', pattern: /['"]等待回答['"]/ },
    { files: ['apps/app/src/features/workspace/question-card.tsx', 'apps/mobile/src/features/chat/question-card.tsx'], rule: 'choice risk copy comes from questionCardCopy', pattern: /['"]高风险['"]|['"]中风险['"]|['"]推荐['"]|>高风险<|>中风险<|>推荐</ },
    { files: ['apps/app/src/features/workspace/task-activity.tsx', 'apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'work confirm buttons come from activityCopy', pattern: />没做完<|>做完了<|['"]没做完['"]|['"]做完了['"]/ },
    { files: ['apps/app/src/features/workspace/task-activity.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'finished-ask copy comes from activityCopy', pattern: /它们做完了吗|它做完了吗/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'env save toast comes from deviceCopy.ai.savedNamed', pattern: /已保存「\$\{/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'backup-off copy comes from deviceCopy.ai.backupOff', pattern: /['"]未开启['"]/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'pick-model copy comes from deviceCopy.ai.pickModel', pattern: /['"]选择模型['"]/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'model-name copy comes from deviceCopy.ai.modelName', pattern: /['"]模型名称['"]/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/src/features/devices/remote-settings.tsx'], rule: 'folder-path copy comes from deviceCopy.folderPath', pattern: /['"]文件夹路径['"]|['"]其他文件夹['"]/ },
    { files: ['apps/app/src/features/workspace/avatar-picker.tsx', 'apps/mobile/src/components/avatar-picker.tsx'], rule: 'avatar picker copy comes from avatarPickerCopy', pattern: /['"]恢复默认['"]|>恢复默认<|>正在换<|['"]正在换['"]|['"]轮廓['"]/ },
    { files: ['apps/app/src/features/devices/node-connection.tsx', 'apps/mobile/src/features/devices/node-connection.tsx'], rule: 'node connection leftover copy comes from nodeConnectionCopy', pattern: /['"]重新检查['"]|>重新检查<|>经中继<|>直连<|['"]回程路径['"]|['"]连接路径['"]|设备信息来自上次报告/ },
    { files: ['apps/app/src/routes/_app/settings.tsx', 'apps/mobile/app/settings.tsx'], rule: 'appearance leftover copy comes from appearanceCopy', pattern: /['"]跟随系统['"]|['"]浅色['"]|['"]深色['"]|title=["']外观["']|label=["']主题["']/ },
    { files: ['apps/app/src/features/workspace/task-dag-panel.tsx', 'apps/mobile/src/features/workspace/task-dag.tsx'], rule: 'DAG dependency line comes from taskDagDependencyLine', pattern: /依赖：\{/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'AI leftover field copy comes from deviceCopy.ai', pattern: /未安装 · \$\{folded|['"]未选择['"]|['"]未填['"]|['"]测试：['"]|label=["']协议["']|<Field label="协议">/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'AI env action copy comes from deviceCopy.ai', pattern: /row\.set \? ['"]替换['"] : ['"]填写['"]/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'session mute copy comes from collaborationCopy', pattern: /['"]已静音['"]|['"]关注中['"]/ },
    { files: ['apps/app/src/features/identity/recovery-controls.tsx', 'apps/mobile/src/features/recovery/recovery.tsx'], rule: 'password field copy comes from recoveryCopy', pattern: /label=["']旧密码["']|accessibilityLabel=["']旧密码["']|>旧密码<|>新密码</ },
    { files: ['apps/app/src/features/workspace/workspace-shell.tsx', 'apps/app/src/features/workspace/conversation-list.tsx', 'apps/mobile/src/features/home/list.tsx'], rule: 'channel nav copy comes from channelCopy', pattern: /['"]管理频道['"]|>管理频道<|>查看频道<|label=["']查看频道["']/ },
    { files: ['apps/app/src/features/devices/ai-settings.tsx', 'apps/mobile/app/ai.tsx'], rule: 'AI field leftover copy comes from deviceCopy.ai', pattern: /['"]登录命令['"]|label=["']程序路径["']|['"]API 密钥['"]|['"]环境变量['"]|['"]变量名['"]|['"]变量值['"]|candidates\.length\} 个/ },
    { files: ['apps/app/src/features/chat/change-card.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'change leftover copy comes from changeCopy', pattern: /['"]新 Skill['"]|['"]新笔记['"]|['"]推理强度['"]|['"]已恢复['"]|['"]设备默认['"]/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'setup leftover copy comes from botCopy', pattern: /['"]去添加['"]|>去添加</ },
    { files: ['apps/app/src/features/chat/conversation-screen.tsx', 'apps/mobile/app/b/[botId].tsx'], rule: 'go-setup copy comes from botCopy.goSetup', pattern: />去设置<|['"]去设置['"]/ },
    { files: ['apps/mobile/app/b/[botId].tsx'], rule: 'view-device copy comes from botReachCopy.viewDevice', pattern: /offline['"] \? ['"]查看设备['"]/ },
    { files: ['apps/app/src/features/devices/triage-settings.tsx', 'apps/mobile/app/external-chat.tsx'], rule: 'triage send-count copy comes from waitingCopy', pattern: /['"]待重试['"]|['"]已送达['"]/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'subagent heading comes from workCopy.claudeSubagents', pattern: /Claude 子代理 · \$\{/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'subagent parent line comes from workCopy.parentCall', pattern: /父调用 \{|父调用 \$\{/ },
    { files: ['apps/app/src/features/workspace/task-detail.tsx', 'apps/mobile/app/b/[botId]/work/[workId].tsx'], rule: 'summary step labels come from summaryStepLabels', pattern: /label: ['"]已完成['"]|label: ['"]进行中['"]|label: ['"]待做['"]/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx', 'apps/mobile/src/features/chat/work.tsx'], rule: 'deferred move copy comes from activityCopy', pattern: />上移<|>下移<|['"]上移['"]|['"]下移['"]/ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/app/src/features/workspace/bot-panel.tsx', 'apps/mobile/app/new-bot.tsx', 'apps/mobile/app/b/[botId]/about.tsx'], rule: 'empty project copy comes from folderLabels.none', pattern: /label: ['"]不选['"]|label: ["']不选["']|: ["']不选["']/ },
    { files: ['apps/app/src/features/chat/elements/message.tsx', 'apps/mobile/src/features/chat/message.tsx'], rule: 'streaming fallback comes from streamingFallbackLabel', pattern: /aria-label=["']正在回复["']|: ['"]正在回复['"]/ },
    { files: ['apps/app/src/features/chat/elements/message.tsx', 'apps/mobile/src/features/chat/message.tsx'], rule: 'unknown delivery mark comes from deliveryUnknownMark', pattern: />未确认</ },
    { files: ['apps/app/src/features/workspace/bot-form.tsx', 'apps/mobile/app/new-bot.tsx'], rule: 'setup-on-manager copy comes from setUpOnManager', pattern: /['"]在管理设备上设置['"]/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory cancel copy comes from memoryControlCopy.cancel', pattern: />取消编辑<|>记忆内容<|['"]记忆内容['"]|['"]取消编辑['"]/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory draft-kept copy comes from memoryControlCopy.draftKept', pattern: /草稿已保留，重试会先查明原操作结果/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/src/features/chat/memory-summary.tsx'], rule: 'memory version line comes from memoryVersionLine', pattern: /数据版本 \$\{entry\.metadata\.epoch\}|来源事件 \$\{entry\.metadata\.source_event_hash\}/ },
    { files: ['apps/app/src/features/identity/recovery-controls.tsx', 'apps/mobile/app/_layout.tsx'], rule: 'recovery rotate title comes from recoveryCopy.rotate', pattern: /['"]换恢复密码['"]/ },
    { files: ['apps/app/src/features/chat/elements/message.tsx', 'apps/mobile/src/features/chat/message.tsx'], rule: 'bot speaker fallback comes from speakerName', pattern: /sender\?\.name \?\? ['"]另一个 Bot['"]/ },
    { files: ['apps/app/src/features/workspace/collaboration-panel.tsx', 'apps/app/src/features/chat/conversation-screen.tsx', 'apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'unnamed bot copy comes from unnamedBot', pattern: /['"]另一个 Bot['"]/ },
    { files: ['apps/app/src/features/workspace/context-panel.tsx', 'apps/mobile/app/b/[botId]/context.tsx'], rule: 'context generation leftover comes from context helpers', pattern: /本代次使用新的上下文|稳定内容 \$\{.*\} 字节 · 本轮内容|稳定指纹 \$\{|本轮指纹 \$\{/ },
    { files: ['apps/app/src/features/chat/history-controls.tsx', 'apps/mobile/src/features/chat/history-controls.tsx'], rule: 'history control copy comes from cancelHistoryLabel / loadMoreHistoryLabel', pattern: /取消读取\{historyLabels|读取更多\{historyLabels/ },
    { files: ['apps/app/src/features/workspace/workspace-chat.tsx'], rule: 'continue send label comes from inputIntentLabel', pattern: /busy \? ['"]补充当前工作['"] : ['"]发送['"]/ },
  ]
  const offenders = canonical.flatMap(({ files, rule, pattern }) =>
    files.filter((path) => pattern.test(readFileSync(join(root, path), 'utf8'))).map((path) => `${path}: ${rule}`))
  assert.deepEqual(offenders, [], 'workspace screens import the shared copy instead of keeping their own')
})

test('UTF-8 cache sizing uses utf8ByteLength instead of a local loop', () => {
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const files = ['packages/client/src/workspace/conversation-cache.ts', 'apps/mobile/src/platform/workspace-history-cache.ts']
  const offenders = files.filter((path) => /code < 0x80/.test(readFileSync(join(root, path), 'utf8')))
  assert.deepEqual(offenders, [], 'conversation and workspace-history caches import utf8ByteLength')
})
