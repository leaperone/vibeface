import { parseBotProfile, parseBotThread, type BotMessage, type BotProfile, type BotThread } from './bots.ts'
import type { ChatMessage } from './assistant-chat.ts'
import { utf8ByteLength } from './lib/byte-size.ts'
import type { KeyValue } from './lib/platform.ts'
import type { NodeInfo } from './nodes.ts'

export type PhoneModel = { apiBaseUrl: string; apiModel: string }
export type PhoneInfer = (model: PhoneModel, context: ChatMessage[], current: () => boolean) => Promise<string>
export type ReplyMode = 'auto' | 'node' | 'phone'
export type DraftTarget =
  | { kind: 'node' }
  | { kind: 'phone'; apiBaseUrl: string; apiModel: string }
type Pair = { call_ref: string; content: string; reply: string; at: number; issuer?: string }
type Recordings = {
  model?: PhoneModel
  mode?: 'auto' | 'phone'
  recent?: BotThread
  queue: Pair[]
  draft: string
  draftTarget?: DraftTarget
  ticketDraft?: string
}
export type PhoneLink = {
  node: string
  current: () => boolean
  rpc: (method: string, params: Record<string, unknown>) => Promise<unknown>
  refresh: (id: string) => Promise<void>
}
const initial = (): Recordings => ({ queue: [], draft: '' })
const validText = (value: string) => typeof value === 'string' && value.trim() && utf8ByteLength(value) <= 32768

function decodeDraftTarget(raw: unknown): DraftTarget | undefined {
  if (raw === undefined || raw === null) return undefined
  if (typeof raw !== 'object') throw Error('无效的草稿目标')
  const candidate = raw as Record<string, unknown>
  if (candidate.kind === 'node') return { kind: 'node' }
  if (candidate.kind === 'phone' && typeof candidate.apiBaseUrl === 'string' && typeof candidate.apiModel === 'string') {
    if (new URL(candidate.apiBaseUrl).protocol !== 'https:') throw Error('无效的服务地址')
    return { kind: 'phone', apiBaseUrl: candidate.apiBaseUrl, apiModel: candidate.apiModel }
  }
  throw Error('无效的草稿目标')
}

function decode(raw: string | null): Recordings {
  if (!raw) return initial()
  const data = JSON.parse(raw)
  if (!Array.isArray(data.queue) || typeof data.draft !== 'string' || data.queue.some((q: Pair) =>
    !q || !validText(q.content) || !validText(q.reply) || typeof q.call_ref !== 'string' ||
    !q.call_ref || !Number.isFinite(q.at) || (q.issuer !== undefined && !q.issuer))) throw Error('损坏的本机对话')
  const model = data.model
  if (model && (typeof model.apiBaseUrl !== 'string' || typeof model.apiModel !== 'string' ||
      !['auto', 'phone'].includes(data.mode) || new URL(model.apiBaseUrl).protocol !== 'https:')) throw Error('无效的模型设置')
  const draftTarget = decodeDraftTarget(data.draftTarget)
  return { queue: data.queue, draft: data.draft, draftTarget, ticketDraft: typeof data.ticketDraft === 'string' ? data.ticketDraft : '', model, mode: data.mode }
}

export function sameDraftTarget(a?: DraftTarget, b?: DraftTarget): boolean {
  if (!a || !b || a.kind !== b.kind) return false
  if (a.kind === 'node' && b.kind === 'node') return true
  if (a.kind === 'phone' && b.kind === 'phone') {
    return a.apiBaseUrl === b.apiBaseUrl && a.apiModel === b.apiModel
  }
  return false
}

function received(messages: BotMessage[], pair: Pair) {
  const index = messages.findIndex(m => m.role === 'user' && m.call_ref === pair.call_ref)
  return index >= 0 && messages[index + 1]?.role === 'assistant'
}

function fresherBot(prev: BotProfile, next: BotProfile): BotProfile {
  if (prev.revision_order > next.revision_order) return prev
  if (prev.revision_order === next.revision_order && prev.updated_at_ms > next.updated_at_ms) return prev
  return next
}

// A lagging replica can have an earlier page of the same conversation. Compare IDs, not device clocks.
function withSavedTail(saved: BotMessage[], incoming: BotMessage[]) {
  const tail = incoming.at(-1)
  if (!tail) return saved
  if (tail.message_id === saved.at(-1)?.message_id) return incoming
  const overlap = saved.findIndex(message => message.message_id === tail.message_id)
  if (overlap < 0) return incoming
  const ids = new Set(incoming.map(m => m.message_id))
  const missing = saved.slice(overlap + 1).filter(m => !ids.has(m.message_id))
  if (tail.role === 'error' && !missing.some(m => m.role === 'user')) return incoming
  return [...incoming, ...missing]
}

const CHAT_INSTRUCTION = '你是用户的长期对话助手。用用户的语言回答。当前仅可聊天，不能执行工具、访问文件或派发工单。'
const PLAN_INSTRUCTION = '你是用户的任务规划助手。用用户的语言输出一份简洁、自包含、便于人工编辑的纯文本工作简报，包含背景上下文、任务目标与验收标准。当前仅做离线规划，不能执行工具、访问文件、创建或派发工单，也不得声称已执行任何操作或检查。'

function sameModel(a?: PhoneModel, b?: PhoneModel): boolean {
  return Boolean(a && b && a.apiBaseUrl === b.apiBaseUrl && a.apiModel === b.apiModel)
}

function phoneContext(bot: BotProfile, messages: BotMessage[], content: string, instruction = CHAT_INSTRUCTION): ChatMessage[] {
  const history: ChatMessage[] = []
  let budget = 64000
  for (let index = messages.length - 1; index >= Math.max(0, messages.length - 24); index--) {
    const message = messages[index]
    if (message.role === 'user' && messages[index + 1]?.role === 'error') continue
    if (message.role === 'error' || message.message_id.startsWith('report-')) continue
    budget -= utf8ByteLength(message.content)
    if (budget < 0) break
    history.unshift({ role: message.role, content: message.content })
  }
  const profile = { name: bot.name, instructions: bot.instructions, memory: bot.memory, project: bot.project }
  return [
    { role: 'system', content: instruction + '\n' + JSON.stringify(profile) },
    ...history, { role: 'user', content },
  ]
}

// One instance per network and device. A completed pair is durable before its first import.
export class PhoneHistory {
  private records = new Map<string, Recordings>()
  private recentLoaded = new Set<string>()
  private listeners = new Set<() => void>()
  private sending = new Set<string>()
  private planning = new Set<string>()
  private syncing = new Set<string>()
  private unsaved = new Map<string, Pair>()
  private errors = new Map<string, string>()
  private syncErrors = new Map<string, string>()
  private corrupt = new Set<string>()
  private volatileDraft = new Set<string>()
  private revision = 0
  private erased = false
  private readonly prefix: string
  private readonly storage: KeyValue
  bots: BotProfile[] = []
  private activity = new Map<string, number>()

  constructor(storage: KeyValue, network: string, device: string) {
    this.storage = storage
    this.prefix = 'phone-bots:' + JSON.stringify([network, device]) + ':'
    try {
      this.bots = JSON.parse(storage.getItem(this.prefix + 'list') ?? '[]').map(parseBotProfile)
    } catch { this.bots = [] }
    for (const bot of this.bots) this.activity.set(bot.bot_id, bot.updated_at_ms)
  }

  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener) } }
  version = () => this.revision
  private notify() {
    this.revision++
    for (const listener of this.listeners) listener()
  }

  dispose() {
    this.erased = true
    this.records.clear()
    this.recentLoaded.clear()
    this.unsaved.clear()
    this.bots = []
    this.activity.clear()
    this.listeners.clear()
  }

  private read(id: string) {
    if (this.erased) return initial()
    let data = this.records.get(id)
    if (!data) {
      try {
        data = decode(this.storage.getItem(this.prefix + 'bot:' + id))
      } catch {
        this.corrupt.add(id)
        data = initial()
      }
      this.records.set(id, data)
    }
    return data
  }

  private readRecent(id: string): BotThread | undefined {
    if (this.erased) return undefined
    const data = this.read(id)
    if (!this.recentLoaded.has(id)) {
      this.recentLoaded.add(id)
      try {
        const raw = this.storage.getItem(this.prefix + 'recent:' + id)
        const recent = raw ? parseBotThread(JSON.parse(raw)) : undefined
        if (recent?.bot.bot_id === id) data.recent = recent
      } catch { /* A disposable snapshot must never block a pending import. */ }
    }
    return data.recent
  }

  private change(id: string, patch: Partial<Recordings>) {
    if (this.erased || this.corrupt.has(id)) return false
    const next = { ...this.read(id), ...patch }
    if (this.corrupt.has(id)) return false
    try {
      // Keep the 24-message cache out of each keystroke's synchronous storage write.
      if (patch.recent) {
        this.storage.setItem(this.prefix + 'recent:' + id, JSON.stringify(patch.recent))
        this.recentLoaded.add(id)
      } else {
        this.storage.setItem(this.prefix + 'bot:' + id, JSON.stringify({ ...next, recent: undefined }))
      }
      if (!patch.recent) this.volatileDraft.delete(id)
      this.records.set(id, next)
      this.notify()
      return true
    } catch {
      if (patch.recent) {
        this.recentLoaded.add(id)
        this.records.set(id, next)
        this.notify()
        return true
      }
      this.errors.set(id, '本机存储不可用，请检查剩余空间。')
      this.notify()
      return false
    }
  }

  list(live: BotProfile[]) {
    if (!live.length) return this.bots
    if (this.bots === live) return live
    const previous = new Map(this.bots.map(bot => [bot.bot_id, bot]))
    const merged = live.map(bot => {
      const saved = previous.get(bot.bot_id)
      previous.delete(bot.bot_id)
      return saved ? fresherBot(saved, bot) : bot
    })
    // The protocol has no delete operation. An incomplete replica is not a deletion.
    return [...merged, ...previous.values()]
  }

  remember(live: BotProfile[], thread?: BotThread | null) {
    if (this.erased) return
    const activity = thread?.messages.at(-1)?.created_at_ms ?? 0
    const bots = this.list(live).map(bot => bot.bot_id === thread?.bot.bot_id && activity > bot.updated_at_ms
      ? { ...bot, updated_at_ms: activity } : bot)
    if (bots.length && this.bots !== bots && JSON.stringify(this.bots) !== JSON.stringify(bots)) {
      try { this.storage.setItem(this.prefix + 'list', JSON.stringify(bots)) }
      catch { return }
      this.bots = bots
      for (const bot of bots) this.activity.set(bot.bot_id, bot.updated_at_ms)
      this.notify()
    }
    if (!thread) return
    const id = thread.bot.bot_id
    const prevRecent = this.readRecent(id)
    // Saved proposals are for reading only; decisions always use the live thread.
    const candidate: BotThread = { bot: thread.bot, messages: thread.messages.slice(-24) }
    const recent: BotThread = prevRecent
      ? {
          bot: fresherBot(prevRecent.bot, candidate.bot),
          messages: withSavedTail(prevRecent.messages, candidate.messages).slice(-24),
        }
      : candidate
    if (JSON.stringify(recent) !== JSON.stringify(prevRecent)) this.change(id, { recent })
  }

  clearModels(keep?: PhoneModel) {
    for (const id of new Set([...this.bots.map(bot => bot.bot_id), ...this.records.keys()])) {
      const model = this.read(id).model
      if (model && (model.apiBaseUrl !== keep?.apiBaseUrl || model.apiModel !== keep.apiModel)) {
        this.change(id, { model: undefined, mode: undefined })
      }
    }
  }

  saveTicketDraft(id: string, text: string) {
    return this.change(id, { ticketDraft: text })
  }

  modelFor(id: string) {
    return this.read(id).model
  }

  lastActivity(id: string) {
    const data = this.read(id)
    return Math.max(this.activity.get(id) ?? 0,
      data.queue.at(-1)?.at ?? 0, this.unsaved.get(id)?.at ?? 0)
  }

  private isBusy(id: string) {
    return this.sending.has(id) || this.planning.has(id)
  }

  view(id: string, live?: BotThread | null) {
    const data = this.read(id)
    const saved = this.readRecent(id)
    const base = live ?? saved
    const messages = [...(live && saved ? withSavedTail(saved.messages, live.messages) : base?.messages ?? [])]
    const unsaved = this.unsaved.get(id)
    for (const pair of unsaved ? [...data.queue, unsaved] : data.queue) {
      if (received(messages, pair)) continue
      messages.push(
        { message_id: pair.call_ref, call_ref: pair.call_ref, role: 'user', content: pair.content, created_at_ms: pair.at, proposals: [] },
        { message_id: 'reply-' + pair.call_ref, role: 'assistant', content: pair.reply, created_at_ms: pair.at, proposals: [] },
      )
    }
    if (this.sending.has(id) && !unsaved) messages.push({ message_id: 'sending-' + id, role: 'user', content: data.draft, created_at_ms: Date.now(), proposals: [] })
    return {
      model: data.model, mode: data.mode, ticketDraft: data.ticketDraft ?? '', draft: unsaved ? '' : data.draft, draftTarget: unsaved ? undefined : data.draftTarget,
      unsaved: Boolean(unsaved), messages, bot: base?.bot, pending: data.queue.length,
      busy: this.isBusy(id), syncing: this.syncing.has(id), syncError: this.syncErrors.get(id),
      error: this.corrupt.has(id) ? '本机对话读取失败，已停止写入。' : this.errors.get(id),
    }
  }

  choose(id: string, model?: PhoneModel, mode: 'auto' | 'phone' = 'phone') {
    if (this.isBusy(id) || this.unsaved.has(id)) return false
    this.errors.delete(id)
    return this.change(id, {
      mode: model ? mode : undefined,
      model: model && { apiBaseUrl: model.apiBaseUrl, apiModel: model.apiModel },
    })
  }

  draft(id: string, text: string, target?: DraftTarget) {
    if (this.sending.has(id) || this.unsaved.has(id)) return
    this.errors.delete(id)
    const existing = this.read(id)
    const draftTarget = !text.trim()
      ? undefined
      : existing.draft.trim() && existing.draftTarget
        ? existing.draftTarget
        : target ?? (existing.model ? { kind: 'phone', apiBaseUrl: existing.model.apiBaseUrl, apiModel: existing.model.apiModel } : { kind: 'node' })
    if (!this.change(id, { draft: text, draftTarget }) && !this.erased && !this.corrupt.has(id)) {
      if (!existing.draft && !this.volatileDraft.has(id)) {
        try {
          if (!decode(this.storage.getItem(this.prefix + 'bot:' + id)).draft) this.volatileDraft.add(id)
        } catch { /* An unreadable draft must not be sent twice. */ }
      }
      this.records.set(id, { ...existing, draft: text, draftTarget })
      this.errors.set(id, '草稿暂存于本次会话，关闭前请检查存储空间。')
      this.notify()
    }
  }

  confirmDraftTarget(id: string, target: DraftTarget) {
    if (this.sending.has(id) || this.unsaved.has(id)) return false
    const existing = this.read(id)
    if (!existing.draft.trim()) return true
    this.errors.delete(id)
    return this.change(id, { draftTarget: target })
  }

  clearDraft(id: string) {
    if (this.sending.has(id) || this.unsaved.has(id)) return false
    this.errors.delete(id)
    if (this.volatileDraft.has(id)) {
      // No durable draft exists, so an accepted Node send cannot resurrect one on restart.
      this.records.set(id, { ...this.read(id), draft: '', draftTarget: undefined })
      this.volatileDraft.delete(id)
      this.notify()
      return true
    }
    return this.change(id, { draft: '', draftTarget: undefined })
  }

  async send(bot: BotProfile, live: BotThread | null, infer: PhoneInfer) {
    const id = bot.bot_id
    const { model, draft, draftTarget } = this.read(id)
    const content = draft.trim()
    if (!model || this.unsaved.has(id) || this.isBusy(id) || !content || this.erased) return false
    const phoneTarget: DraftTarget = { kind: 'phone', apiBaseUrl: model.apiBaseUrl, apiModel: model.apiModel }
    if (draftTarget && !sameDraftTarget(draftTarget, phoneTarget)) return false
    if (!validText(content)) {
      this.errors.set(id, '消息过长，请分开发送。')
      this.notify()
      return false
    }
    const cached = this.bots.find(item => item.bot_id === id)
    const context = phoneContext(cached ? fresherBot(cached, bot) : bot, this.view(id, live).messages, content)
    const call_ref = 'phone-' + crypto.randomUUID()
    this.sending.add(id)
    this.errors.delete(id)
    this.notify()
    try {
      const reply = await infer(model, context, () => !this.erased)
      if (this.erased) return false
      if (!validText(reply)) throw Error()
      const pair = { call_ref, content, reply, at: Date.now() }
      this.unsaved.set(id, pair)
      return this.saveReply(id)
    } catch {
      this.errors.set(id, '未收到可用回复，草稿已保留。请检查网络和 API 设置。')
      return false
    } finally {
      this.sending.delete(id)
      this.notify()
    }
  }

  async plan(bot: BotProfile, live: BotThread | null, infer: PhoneInfer): Promise<boolean> {
    const id = bot.bot_id
    if (!id || this.erased) return false
    const record = this.read(id)
    if (this.corrupt.has(id)) return false
    const model = record.model
    const originalDraft = record.ticketDraft ?? ''
    const task = originalDraft.trim()
    if (!model || this.unsaved.has(id) || this.isBusy(id) || !task) return false
    if (!validText(task)) {
      this.errors.set(id, '任务内容过长，请精简后再规划。')
      this.notify()
      return false
    }
    const plannedModel: PhoneModel = { apiBaseUrl: model.apiBaseUrl, apiModel: model.apiModel }
    const matchingLive = live && live.bot.bot_id === id ? live : null
    const cached = this.bots.find(item => item.bot_id === id)
    let profileBot = cached ? fresherBot(cached, bot) : bot
    if (matchingLive) profileBot = fresherBot(profileBot, matchingLive.bot)
    const context = phoneContext(profileBot, this.view(id, matchingLive).messages, task, PLAN_INSTRUCTION)
    const isCurrent = () => {
      if (this.erased || this.corrupt.has(id)) return false
      const latest = this.read(id)
      return sameModel(latest.model, plannedModel) && (latest.ticketDraft ?? '') === originalDraft
    }
    this.planning.add(id)
    this.errors.delete(id)
    this.notify()
    try {
      const reply = await infer(plannedModel, context, isCurrent)
      if (this.erased || this.corrupt.has(id)) return false
      if (!isCurrent()) {
        this.errors.set(id, '草稿或模型已变更，已保留当前草稿。')
        return false
      }
      const brief = typeof reply === 'string' ? reply.trim() : ''
      if (!brief) {
        this.errors.set(id, '未收到可用规划，草稿已保留。请检查网络和 API 设置。')
        return false
      }
      if (!validText(brief)) {
        this.errors.set(id, '生成的规划过长，已保留原草稿。')
        return false
      }
      return this.change(id, { ticketDraft: brief })
    } catch {
      if (!this.erased) {
        this.errors.set(id, '未能生成规划，草稿已保留。请检查网络和 API 设置。')
      }
      return false
    } finally {
      this.planning.delete(id)
      this.notify()
    }
  }

  saveReply(id: string) {
    const pair = this.unsaved.get(id)
    if (!pair || this.erased) return false
    if (!this.change(id, { draft: '', draftTarget: undefined, queue: [...this.read(id).queue, pair] })) return false
    this.unsaved.delete(id)
    this.errors.delete(id)
    this.notify()
    return true
  }

  needsSync(id: string) {
    return this.read(id).queue.length > 0 && !this.syncing.has(id) && !this.syncErrors.has(id)
  }

  async sync(id: string, link: PhoneLink) {
    if (this.erased || this.syncing.has(id) || !this.read(id).queue.length || !link.current()) return
    this.syncing.add(id)
    this.syncErrors.delete(id)
    this.notify()
    try {
      while (!this.erased && link.current()) {
        const { queue } = this.read(id)
        const pair = queue[0]
        if (!pair) return
        const payload = { bot_id: id, call_ref: pair.call_ref, content: pair.content, reply: pair.reply }
        const request = async (method: string) => {
          const result = await link.rpc(method, payload) as { bot_id: string; call_ref: string; stored: boolean }
          if (result.bot_id !== id || result.call_ref !== pair.call_ref || typeof result.stored !== 'boolean') throw Error()
          return result.stored
        }
        // Always reconcile at the original issuer before repeating an interrupted write.
        if (!pair.issuer && !this.change(id, { queue: [{ ...pair, issuer: link.node }, ...queue.slice(1)] })) throw Error()
        const found = pair.issuer && await request('bot_import_status')
        if (this.erased || !link.current()) return
        if (!found && pair.issuer && pair.issuer !== link.node) {
          this.syncErrors.set(id, '等待原节点确认同步。')
          return
        }
        if (!found && !await request('bot_import_turn')) throw Error()
        if (this.erased || !link.current()) return
        // The acknowledged pair may already be outside the newest page.
        await link.refresh(id)
        if (this.erased || !link.current()) return
        const current = this.read(id).queue
        if (current[0]?.call_ref !== pair.call_ref || !this.change(id, { queue: current.slice(1) })) throw Error()
      }
    } catch {
      if (link.current()) this.syncErrors.set(id, '对话已存本机，尚未同步到节点。')
    } finally {
      this.syncing.delete(id)
      this.notify()
    }
  }
}

export type PhoneView = ReturnType<PhoneHistory['view']>

export function replyModeOf(view: PhoneView | undefined): ReplyMode {
  if (!view?.model) return 'node'
  return view.mode === 'phone' ? 'phone' : 'auto'
}

// Missing capability data is not a rejection. A known failure changes the next turn only.
export function nodeCanReply(connected: boolean, nodes: readonly NodeInfo[], agent?: string) {
  if (!connected) return false
  const available = nodes.filter(node => !node.revoked && (node.local || node.online))
  return !agent || !available.length || available.some(node => {
    const enabled = node.capabilities?.execution
    return !Array.isArray(enabled) || enabled.includes(agent)
  })
}

export function phoneReplies(view: PhoneView | undefined, connected: boolean) {
  const phoneDraft = Boolean(view?.draft.trim() && (!view.draftTarget || view.draftTarget.kind === 'phone'))
  const failed = view?.messages.at(-1)?.role === 'error'
  return Boolean(view?.model && (view.mode === 'phone' || !connected || failed || view.busy || phoneDraft || view.pending || view.unsaved))
}

export function activeDraftTarget(view: PhoneView | undefined, connected: boolean): DraftTarget {
  if (phoneReplies(view, connected) && view?.model) {
    return { kind: 'phone', apiBaseUrl: view.model.apiBaseUrl, apiModel: view.model.apiModel }
  }
  return { kind: 'node' }
}

export function draftNeedsConfirmation(view: PhoneView | undefined, connected: boolean): boolean {
  if (!view?.draft.trim() || !view.draftTarget) return false
  return !sameDraftTarget(view.draftTarget, activeDraftTarget(view, connected))
}
