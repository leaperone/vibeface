import { byRank } from "../chat/timeline.ts"
import { mainMessage, withDeliveries } from "./model.ts"
import { questionInboxKey, questionOpen } from "./questions.ts"
import type { ConversationPayload, ConversationRecords, Question, WorkRecord, WorkspaceCommandResult, WorkspaceDomainState } from "./types.ts"

const delivery = (item: WorkRecord) => item.state.startsWith("dispatch_")

export const workspaceStateLimits = {
  channels: 512,
  tasks: 512,
  assignments: 1024,
  inputs: 512,
} as const

export const knownWorksLimit = 64
export const answeredLimit = 128
export const conversationSectionLimit = 512

function upsert<T>(items: T[], changed: T[], key: (item: T) => string): T[] {
  const firstChanged = new Map<string, T>(), existing = new Set(items.map(key))
  for (const item of changed) {
    const id = key(item)
    if (!firstChanged.has(id)) firstChanged.set(id, item)
  }
  const next = items.map((item) => firstChanged.get(key(item)) ?? item)
  return [...next, ...changed.filter((item) => !existing.has(key(item)))]
}

function withoutStaleRevisions<T extends { revision: number }>(items: T[], changed: T[], key: (item: T) => string): T[] {
  const revisions = new Map<string, number>()
  for (const item of items) {
    const id = key(item)
    if (item.revision > (revisions.get(id) ?? -Infinity)) revisions.set(id, item.revision)
  }
  return changed.filter((item) => !((revisions.get(key(item)) ?? -Infinity) > item.revision))
}

function replaceByRevision<T extends { revision: number }>(items: T[], incoming: T[], key: (item: T) => string): T[] {
  const highest = new Map<string, T>()
  for (const item of items) {
    const id = key(item)
    const known = highest.get(id)
    if (!known || item.revision > known.revision) highest.set(id, item)
  }
  return incoming.map((item) => {
    const known = highest.get(key(item))
    return known && known.revision > item.revision ? known : item
  })
}

function boundList<T>(items: T[], incoming: T[], key: (item: T) => string, cap: number): T[] {
  const limit = Math.max(cap, incoming.length)
  if (items.length <= limit) return items
  const protectedIds = new Set(incoming.map(key))
  let toDrop = items.length - limit
  const kept: T[] = []
  for (const item of items) {
    if (toDrop > 0 && !protectedIds.has(key(item))) {
      toDrop -= 1
      continue
    }
    kept.push(item)
  }
  return kept.length > limit ? kept.slice(-limit) : kept
}

export function mergeWorkspaceState(shown: WorkspaceDomainState | null, changed: WorkspaceDomainState | WorkspaceCommandResult, scoped = false): WorkspaceDomainState {
  const current = shown ?? { channels: [], tasks: [], assignments: [], inputs: [], coverage: { limit: 0, truncated: true } }
  if ('coverage' in changed && !scoped) {
    if (!changed.coverage.truncated) {
      return {
        channels: replaceByRevision(current.channels, changed.channels, (item) => item.channel_id),
        tasks: replaceByRevision(current.tasks, changed.tasks, (item) => item.task_id),
        assignments: [...changed.assignments],
        inputs: [...changed.inputs],
        coverage: changed.coverage,
      }
    }
    const changedTaskIds = new Set(changed.tasks.map((item) => item.task_id))
    const channels = boundList(
      upsert(current.channels, withoutStaleRevisions(current.channels, changed.channels, (item) => item.channel_id), (item) => item.channel_id),
      changed.channels,
      (item) => item.channel_id,
      workspaceStateLimits.channels,
    )
    const tasks = boundList(
      upsert(current.tasks, withoutStaleRevisions(current.tasks, changed.tasks, (item) => item.task_id), (item) => item.task_id),
      changed.tasks,
      (item) => item.task_id,
      workspaceStateLimits.tasks,
    )
    const keptTaskIds = new Set(tasks.map((item) => item.task_id))
    const keptAssignments = current.assignments.filter((item) => keptTaskIds.has(item.task_id) && !changedTaskIds.has(item.task_id))
    const assignments = boundList(
      upsert(keptAssignments, changed.assignments, (item) => item.assignment_id),
      changed.assignments,
      (item) => item.assignment_id,
      workspaceStateLimits.assignments,
    )
    const keptInputs = current.inputs.filter((item) => {
      const target = item.input.target
      return 'task_id' in target && keptTaskIds.has(target.task_id) && !changedTaskIds.has(target.task_id)
    })
    const inputs = boundList(
      upsert(keptInputs, changed.inputs, (item) => item.input.message_id),
      changed.inputs,
      (item) => item.input.message_id,
      workspaceStateLimits.inputs,
    )
    return { channels, tasks, assignments, inputs, coverage: changed.coverage }
  }
  return {
    channels: boundList(upsert(current.channels, withoutStaleRevisions(current.channels, changed.channels, (item) => item.channel_id), (item) => item.channel_id), changed.channels, (item) => item.channel_id, workspaceStateLimits.channels),
    tasks: boundList(upsert(current.tasks, withoutStaleRevisions(current.tasks, changed.tasks, (item) => item.task_id), (item) => item.task_id), changed.tasks, (item) => item.task_id, workspaceStateLimits.tasks),
    assignments: boundList(upsert(current.assignments, changed.assignments, (item) => item.assignment_id), changed.assignments, (item) => item.assignment_id, workspaceStateLimits.assignments),
    inputs: boundList(upsert(current.inputs, changed.inputs, (item) => item.input.message_id), changed.inputs, (item) => item.input.message_id, workspaceStateLimits.inputs),
    coverage: current.coverage,
  }
}

/** Keeps at most `limit` most recently accessed entries in `cache` (LRU order). */
export function rememberBounded<T>(cache: Map<string, T>, key: string, value: T, limit: number): void {
  if (limit < 1) { cache.clear(); return }
  cache.delete(key)
  cache.set(key, value)
  while (cache.size > limit) {
    const oldest = cache.keys().next().value
    if (oldest === undefined) break
    cache.delete(oldest)
  }
}

export function recordAnswered(current: Readonly<Record<string, string>>, questionId: string, text: string, limit = answeredLimit): Readonly<Record<string, string>> {
  const entries = Object.entries(current).filter(([id]) => id !== questionId)
  entries.push([questionId, text])
  const kept = entries.length > limit ? entries.slice(-limit) : entries
  return Object.fromEntries(kept)
}

export function pruneAnswered(current: Readonly<Record<string, string>>, openQuestionIds: ReadonlySet<string>): Readonly<Record<string, string>> {
  const entries = Object.entries(current)
  if (!entries.length) return current
  const kept = entries.filter(([id]) => openQuestionIds.has(id))
  if (kept.length === entries.length) return current
  return Object.fromEntries(kept)
}

export function pruneSettledAnswered(current: Readonly<Record<string, string>>, questions: readonly Question[]): Readonly<Record<string, string>> {
  const entries = Object.entries(current)
  if (!entries.length) return current
  const settled = new Set<string>()
  for (const item of questions) if (!questionOpen(item)) settled.add(item.question_id)
  if (!settled.size) return current
  const kept = entries.filter(([id]) => !settled.has(id))
  if (kept.length === entries.length) return current
  return Object.fromEntries(kept)
}

export function pruneDismissedQuestions(current: ReadonlySet<string>, serverDismissed: ReadonlySet<string>, questions: readonly Question[]): ReadonlySet<string> {
  const openKeys = new Set<string>()
  for (const item of questions) {
    if (questionOpen(item)) openKeys.add(questionInboxKey(item.conversation_id, item.question_id))
  }
  const next = new Set<string>()
  for (const key of serverDismissed) if (openKeys.has(key)) next.add(key)
  for (const key of current) if (openKeys.has(key)) next.add(key)
  return next
}

export function capRows<T>(items: T[], incoming: T[], key: (item: T) => string, cap = conversationSectionLimit): T[] {
  const limit = Math.max(cap, incoming.length)
  if (items.length <= limit) return items
  const protectedIds = new Set(incoming.map(key))
  let toDrop = items.length - limit
  const kept: T[] = []
  for (const item of items) {
    if (toDrop > 0 && !protectedIds.has(key(item))) {
      toDrop -= 1
      continue
    }
    kept.push(item)
  }
  return kept.length > limit ? kept.slice(-limit) : kept
}

/** The open conversation with one pushed change merged in, in the shared message order. */
export function mergeConversation(shown: ConversationPayload, records: ConversationRecords): ConversationPayload {
  if (shown.history_authority !== records.history_authority) throw new Error("history changed; refresh the conversation")
  if (shown.conversation?.conversation_id !== records.conversation_id) throw new Error('推送记录属于别的对话。')
  const incomingMessages = records.messages.filter(mainMessage)
  const mergedMessages = byRank(upsert(shown.messages.filter(mainMessage), incomingMessages, (item) => item.message_id))
  const messages = capRows(mergedMessages, incomingMessages, (item) => item.message_id, conversationSectionLimit)
  const mergedWorks = upsert(shown.works.filter((item) => !delivery(item)), records.works, (item) => item.work_id)
  const works = capRows(mergedWorks, records.works, (item) => item.work_id, conversationSectionLimit)
  const messagesEvicted = messages.length < mergedMessages.length
  const worksEvicted = works.length < mergedWorks.length
  const history = messagesEvicted || worksEvicted
    ? {
        ...shown.history,
        ...(messagesEvicted ? { messages: { next_cursor: null, complete: false } } : {}),
        ...(worksEvicted ? { works: { next_cursor: null, complete: false } } : {}),
      }
    : shown.history
  return { ...shown, history, messages, works: withDeliveries(works, shown.deliveries) }
}
