import { inputText } from '../workspace/model.ts'
import { newId } from '../workspace/storage.ts'
import type { MessageRequest, PendingMessage } from './types.ts'
import { outcomeUnknown } from '../lib/errors.ts'
import type { InputIntent, InputTarget, ManagerJob, WorkspaceCommand, WorkspaceInputBody } from '../workspace/types.ts'
import type { FailureKind } from '../lib/errors.ts'

export function inputTaskCommand(input: { task_id: string; owner_bot: string; text: string; channel_id?: string; source_events?: readonly string[] }): Extract<WorkspaceCommand, { kind: 'create_task' }> {
  const request = inputText(input.text.trim() || '附件输入', '任务交代', 65536)
  return { kind: 'create_task', task_id: input.task_id, ...(input.channel_id === undefined ? {} : { channel_id: input.channel_id }), owner_bot: input.owner_bot, title: input.text.trim().slice(0, 80) || '附件任务', request,
    expected_result: '按交代完成工作，并说明结果和未完成的部分。', source_events: [...(input.source_events ?? [])], dependencies: [], reply_only: false }
}

/** A reply whose outcome is unknown or still being checked may have done its work: it is checked, never retried. */
export const replyUnsettled = (job: ManagerJob) => outcomeUnknown(job.failure?.kind, job.failure?.detail) || Boolean(job.pending_check) || job.state === 'reconciling'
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
