import { botReadiness, inputText } from '../workspace/model.ts'
import { newId } from '../workspace/storage.ts'
import type { MessageRequest, PendingMessage, TranscriptMessage } from './types.ts'
import { failureText, outcomeUnknown } from '../lib/errors.ts'
import { providerNames } from '../lib/node.ts'
import type { InputIntent, InputTarget, ManagerJob, ProviderStage, SteerOutcome, TurnRuntime, NodeInfo, WorkspaceCommand, WorkspaceInputBody } from '../workspace/types.ts'
import type { FailureKind } from '../lib/errors.ts'

/** Examples fill an editable draft; they never send or grant permission. */
export const starters = {
  project: ['只读排查这个项目的登录流程，给出问题和依据，先别改代码', '整理这个项目最近的改动，写成可复制的发布说明'],
  general: ['把我提供的活动说明写成给家长的通知，缺少的信息标待补，先别发送', '把我提供的会议记录整理成决定和待办'],
}
export function starterExamples(input: { project: boolean; attachments: boolean; canRun: boolean }): string[] {
  return [
    ...(input.attachments ? ['把附件整理成一份可复制的通知，缺少的信息标待补，先别发送'] : []),
    ...(input.project && input.canRun ? starters.project : starters.general),
  ]
}

export function inputTaskCommand(input: { task_id: string; owner_bot: string; text: string; channel_id?: string; source_events?: readonly string[] }): Extract<WorkspaceCommand, { kind: 'create_task' }> {
  const request = inputText(input.text.trim() || '附件输入', '任务交代', 65536)
  return { kind: 'create_task', task_id: input.task_id, ...(input.channel_id === undefined ? {} : { channel_id: input.channel_id }), owner_bot: input.owner_bot, title: input.text.trim().slice(0, 80) || '附件任务', request,
    expected_result: '按交代完成工作，并说明结果和未完成的部分。', source_events: [...(input.source_events ?? [])], dependencies: [], reply_only: false }
}

type SendGate = {
  hasConversation: boolean
  loaded: boolean
  busy: boolean
}
export function canSend(input: SendGate): boolean {
  return Boolean(input.hasConversation && input.loaded && !input.busy)
}
/** Whether any device can run the bot now: `starting` while one comes up, `offline` when the only ones that could are away, `none` when none is set up to. */
type BotReach = 'ready' | 'unverified' | 'starting' | 'needs_setup' | 'offline' | 'none'
/** A device that only needs setup is fixable now, so it comes before one that is offline. */
export function botReach(nodes: NodeInfo[]): BotReach {
  if (nodes.some((node) => botReadiness(node) === 'ready')) return 'ready'
  if (nodes.some((node) => botReadiness(node) === 'unverified')) return 'unverified'
  if (nodes.some((node) => botReadiness(node) === 'starting')) return 'starting'
  if (nodes.some((node) => botReadiness(node) === 'needs_setup')) return 'needs_setup'
  return nodes.some((node) => !node.revoked && !node.online && node.capabilities?.manager) ? 'offline' : 'none'
}
export const botCanSend = (reach: BotReach) => reach === 'ready' || reach === 'unverified'
/** Empty-chat reach copy, the same on web and mobile. `composerHint` uses `starting`. */
export const botReachCopy = {
  starting: 'Bot 正在启动',
  cannotReply: 'Bot 还不能回复',
  setup: '设置运行 Bot 的设备',
  viewDevice: '查看设备',
} as const

export const canRetryJob = (job: ManagerJob) => job.retryable === true && job.runtime?.execution === 'not_started' && !job.pending_check && job.state === 'failed'
/** A reply whose outcome is unknown or still being checked may have done its work: it is checked, never retried. */
export const replyUnsettled = (job: ManagerJob) => outcomeUnknown(job.failure?.kind, job.failure?.detail) || Boolean(job.pending_check) || job.state === 'reconciling'
export function runtimeLabel(runtime: TurnRuntime): string {
  const model = runtime.model ? `提交模型 ${runtime.model}` : 'AI 服务默认模型，实际模型未确认'
  const effort = runtime.reasoning_effort ? `提交推理强度 ${runtime.reasoning_effort}` : '推理强度由 AI 服务决定'
  const switched = runtime.switched_from ? `，由 ${providerNames[runtime.switched_from.provider]} 的 ${runtime.switched_from.model ?? '默认模型'} 切换` : ''
  const stages: Record<ProviderStage, string> = { validate: '检查设置', install: '检查程序', launch: '启动程序', authentication: '检查认证', model_list: '检查模型', session_start: '开始会话', turn_start: '提交回合', run: '执行回合', read_back: '查询结果', interrupt: '中断回合', compact: '整理上下文', handoff: '交接上下文', record: '记录结果' }
  const reason = runtime.switch_reason ? `，原因 ${failureText(runtime.switch_reason) || 'AI 服务未能启动'}` : ''
  return `${providerNames[runtime.provider]} · ${model} · ${effort} · ${stages[runtime.stage]}${switched}${reason}`
}
/** The device a person goes to while the bot cannot reply: the one to set up, else the one that is offline. */
export function reachDevice(nodes: NodeInfo[], reach: BotReach): string | undefined {
  if (reach === 'needs_setup') return nodes.find((node) => botReadiness(node) === 'needs_setup')?.device_id
  if (reach === 'offline') return nodes.find((node) => !node.revoked && !node.online && node.capabilities?.manager)?.device_id
  return undefined
}
/** A device that exists but is not ready yet may become ready on its own; with none, setting one up rereads it. */
export const awaitsDevice = (reach: BotReach) => reach === 'starting' || reach === 'offline' || reach === 'needs_setup'
export function composerHint(input: Omit<SendGate, 'busy'> & { bot: BotReach }): string {
  if (!input.hasConversation) return ''
  if (input.bot === 'starting') return botReachCopy.starting
  if (input.bot === 'offline') return '能运行 Bot 的设备离线了'
  if (input.bot === 'needs_setup') return '运行 Bot 的设备需设置'
  if (input.bot === 'none') return '还没设置运行 Bot 的设备'
  if (!input.loaded) return '稍等'
  return ''
}
/** The composer has no intent menu: a typed task prefix starts a new task, anything else continues the current work. */
export function promptIntent(text: string): InputIntent {
  return /^\s*(新任务(?:$|[\s：:，,])|new\s+task(?:$|[:：,，]))/i.test(text) ? 'new_task' : 'continue'
}
export const inputIntents = [
  { intent: 'continue', label: '补充当前工作' },
  { intent: 'defer', label: '稍后处理' },
  { intent: 'new_task', label: '另开一件' },
] satisfies { intent: InputIntent; label: string }[]
export function inputIntentLabel(intent: InputIntent, running: boolean): string {
  return intent === 'continue' && !running ? '发送' : inputIntents.find((item) => item.intent === intent)?.label ?? '发送'
}
export function prepareSend(input: {
  conversationId: string
  text: string
  target: InputTarget
  sequence: number
  pending?: PendingMessage | null
  intent?: InputIntent
  expected_revision?: number
  /** Defaults to true for a new draft, before its event is signed. */
  reportResults?: boolean
  /** It carries files, which are a message on their own. */
  files?: boolean
  /** The message_id this one replies to. */
  quotes?: string
}): { ok: true; pending: PendingMessage; body: MessageRequest } | { ok: false; error: string } {
  if (!Number.isSafeInteger(input.sequence) || input.sequence < 1) return { ok: false, error: '输入顺序必须为正整数。' }
  let text: string
  try { text = input.files && !input.text.trim() ? '' : inputText(input.text, '消息内容', 65536) }
  catch (caught) { return { ok: false, error: caught instanceof Error ? caught.message : '消息内容无效。' } }
  if (input.pending && (input.pending.text !== text || input.pending.conversation_id !== input.conversationId || inputTargetKey(input.pending.target) !== inputTargetKey(input.target))) {
    return { ok: false, error: '重试必须保留原消息内容和目标。' }
  }
  const pending: PendingMessage = input.pending ?? {
    message_id: newId(), conversation_id: input.conversationId, text,
    report_results: input.reportResults ?? true,
    target: input.target, intent: input.intent ?? 'continue', sequence: input.sequence,
    ...(input.expected_revision === undefined ? {} : { expected_revision: input.expected_revision }),
    ...(input.quotes ? { quotes: input.quotes } : {}),
    created_at_ms: Date.now(), delivery: 'saved',
  }
  return { ok: true, pending, body: {
    conversation_id: pending.conversation_id, message_id: pending.message_id, target: pending.target,
    intent: pending.intent, sequence: pending.sequence,
    ...(pending.expected_revision === undefined ? {} : { expected_revision: pending.expected_revision }),
    text: pending.text, ...(pending.attachments?.length ? { attachments: pending.attachments } : {}),
    report_results: pending.report_results, ...(pending.quotes ? { quotes: pending.quotes } : {}),
  } }
}
/** Whether two inputs wait in the same deferred lane: a task's lane is the same in its channel. */
export function sameTarget(left: InputTarget, right: InputTarget) {
  if ((left.kind === 'task' || left.kind === 'channel_task') && (right.kind === 'task' || right.kind === 'channel_task')) return left.task_id === right.task_id
  return JSON.stringify(left) === JSON.stringify(right)
}
export function inputTargetKey(target: InputTarget): string {
  switch (target.kind) {
    case 'bot_main': return JSON.stringify([target.kind, target.bot_id])
    case 'task': return JSON.stringify([target.kind, target.task_id])
    case 'work': return JSON.stringify([target.kind, target.work_id])
    case 'routine': return JSON.stringify([target.kind, target.bot_id, target.trigger])
    case 'channel_member': return JSON.stringify([target.kind, target.channel_id, target.bot_id])
    case 'channel_task': return JSON.stringify([target.kind, target.channel_id, target.task_id, target.bot_id])
  }
}
export function inputEventBody(body: MessageRequest): WorkspaceInputBody {
  return { type: 'input_posted', message_id: body.message_id, target: body.target, intent: body.intent, sequence: body.sequence,
    ...(body.expected_revision === undefined ? {} : { expected_revision: body.expected_revision }), text: body.text,
    ...(body.attachments?.length ? { attachments: body.attachments } : {}),
    report_results: body.report_results, ...(body.quotes ? { quotes: body.quotes } : {}),
  }
}
/** The Node admitted this exact message; a retry of the same message_id returns the same receipt. */
export function isQueuedReceipt(value: unknown, pending: PendingMessage): boolean {
  return value !== null && typeof value === 'object' && 'accepted' in value && value.accepted === true && 'message_id' in value && value.message_id === pending.message_id
}
// These end a reply before its AI service starts, so the reply did nothing.
const beforeStart = new Set<FailureKind>(['missing_key', 'missing_binary', 'execution_disabled', 'no_model', 'no_bot', 'writer_busy'])
/**
 * What 重试 sends for a reply that failed or was stopped. Only a reply that provably did nothing, by its failure and by leaving no
 * task or change behind, gets its message again as it was; any other may have written something, so the bot checks first.
 */
export function retryText(text: string, failure: FailureKind | undefined, traces: boolean): string {
  if (failure && beforeStart.has(failure) && !traces) return text
  return `上次没回完，可能已经做了一部分。先看看做过什么，做过的不要重做，再接着完成${text.trim() ? `：\n${text}` : '。'}`
}
const mergedLabels: Record<SteerOutcome, string> = { answered: '关联回合已完成', unfinished: '关联回合未完成', unknown: '补充结果未知' }
/** What a sent message's mark says; `unknown` when a supplement's outcome is not known. Null once it is plainly delivered. */
export function deliveryMark(state: string | undefined, merged?: SteerOutcome): { label: string; kind: 'wait' | 'merge' | 'unknown' } | null {
  if (state === 'sending') return { label: '正在确认送达', kind: 'wait' }
  if (state === 'queued') return { label: '已排队', kind: 'wait' }
  if (state === 'merging') return { label: '已登记为回合补充', kind: 'merge' }
  if (state === 'merged') return { label: mergedLabels[merged ?? 'unknown'], kind: (merged ?? 'unknown') === 'unknown' ? 'unknown' : 'merge' }
  return null
}
export function replyStatusLabel(status: string | undefined): string {
  if (status === 'stopped' || status === 'interrupted') return '已中断'
  if (status === 'failed') return '失败'
  return ''
}
export function messageKey(message: TranscriptMessage): string { return message.event_hash }
/** What a quoting message shows of the one it replies to: `role` and `text` when known, `loaded` while the original is on screen here. */
export type QuotePreview = { role?: string; sender?: TranscriptMessage['sender']; text?: string; loaded: boolean }
/** The original while it is loaded here, else the excerpt the Node sent along; neither leaves only the fact that it quotes one. */
export function quotePreview(message: Pick<TranscriptMessage, 'quotes' | 'quoted'>, loaded: (messageId: string) => Pick<TranscriptMessage, 'role' | 'text' | 'sender'> | undefined): QuotePreview | undefined {
  if (!message.quotes) return undefined
  const original = loaded(message.quotes)
  if (original) return { role: original.role, sender: original.sender, text: original.text, loaded: true }
  return message.quoted ? { role: message.quoted.role, text: message.quoted.text, loaded: false } : { loaded: false }
}
/** A row the network holds under its own ID: not one still sending, streaming or left interrupted on this screen. */
export const heldByNetwork = (message: { state?: string }) => message.state !== 'sending' && message.state !== 'streaming' && message.state !== 'interrupted'
/** The quoted text on one line, as the preview shows it. */
export const quoteLine = (text: string) => text.replace(/\s+/g, ' ').trim()
/** What a quote shows when the original is not among the loaded messages. */
export const quoteMissing = '原消息不在已加载的记录里'
/** Copy the network-held message id from the message menu. */
export const copyMessageId = '复制消息 ID'
/** Fallback name when another bot has no recorded name. Do not merge into `speakerName` for user rows that keep `sender?.name`. */
export const unnamedBot = '另一个 Bot'
/** Who a quote names: this person, another bot, or the conversation's bot. */
export function speakerName(role: string | undefined, sender: TranscriptMessage['sender'] | undefined, botName: string | undefined) {
  return role === 'user' ? '你' : role === 'bot' ? sender?.name ?? unnamedBot : botName ?? 'Bot'
}
/** Quote bar a11y: the message being quoted, the same on web and the phone. */
export function quoteBarLabel(who: string): string {
  return `引用 ${who} 的消息`
}
/** Quote bar cancel control. Do not merge into `quoteBarLabel`. */
export const quoteCancelLabel = '取消引用'

export function isSubmitKey(event: { key: string; shiftKey: boolean; isComposing: boolean; keyCode: number }): boolean {
  return event.key === 'Enter' && !event.shiftKey && !event.isComposing && event.keyCode !== 229
}
