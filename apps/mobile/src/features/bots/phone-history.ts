import { parseBotProfile, parseBotThread, type BotMessage, type BotProfile, type BotThread } from '@vibeface/client/bots.ts'
import type { ChatMessage } from '@vibeface/client/assistant-chat.ts'
import type { KeyValue } from '@vibeface/client/lib/platform.ts'

export type PhoneModel = { apiBaseUrl: string; apiModel: string }
type Pair = { call_ref: string; content: string; reply: string; at: number; issuer?: string }
type Recordings = {
  model?: PhoneModel
  mode?: 'auto' | 'phone'
  recent?: BotThread
  queue: Pair[]
  draft: string
}
export type PhoneLink = {
  node: string
  current: () => boolean
  rpc: (method: string, params: Record<string, unknown>) => Promise<unknown>
  refresh: (id: string, reference: string) => Promise<void>
}
const initial = (): Recordings => ({ queue: [], draft: '' })
const byteLength = (value: string) => new TextEncoder().encode(value).length
const validText = (value: string) => typeof value === 'string' && value.trim() && byteLength(value) <= 32768

function decode(raw: string | null): Recordings {
  if (!raw) return initial()
  const data = JSON.parse(raw)
  if (!Array.isArray(data.queue) || typeof data.draft !== 'string' || data.queue.some((q: Pair) =>
    !q || !validText(q.content) || !validText(q.reply) || typeof q.call_ref !== 'string' ||
    !q.call_ref || !Number.isFinite(q.at) || (q.issuer !== undefined && !q.issuer))) throw Error('损坏的本机对话')
  const model = data.model
  if (model && (typeof model.apiBaseUrl !== 'string' || typeof model.apiModel !== 'string')) throw Error('无效的模型设置')
  return { queue: data.queue, draft: data.draft, model, mode: data.mode, recent: data.recent ? parseBotThread(data.recent) : undefined }
}

function received(messages: BotMessage[], pair: Pair) {
  const index = messages.findIndex(m => m.role === 'user' && m.call_ref === pair.call_ref)
  return index >= 0 && messages[index + 1]?.role === 'assistant'
}

export function phoneContext(bot: BotProfile, messages: BotMessage[], content: string): ChatMessage[] {
  const history: ChatMessage[] = []
  let budget = 64000
  for (let index = messages.length - 1; index >= Math.max(0, messages.length - 24); index--) {
    const message = messages[index]
    if (message.role === 'user' && messages[index + 1]?.role === 'error') continue
    if (message.role === 'error' || message.message_id.startsWith('report-')) continue
    budget -= byteLength(message.content)
    if (budget < 0) break
    history.unshift({ role: message.role, content: message.content })
  }
  const profile = { name: bot.name, instructions: bot.instructions, memory: bot.memory, project: bot.project }
  return [
    { role: 'system', content: '你是用户的长期对话助手。用用户的语言回答。当前仅可聊天，不能执行工具、访问文件或派发工单。\n' + JSON.stringify(profile) },
    ...history, { role: 'user', content },
  ]
}

// One instance per network and device. A completed pair is durable before its first import.
export class PhoneHistory {
  private records = new Map<string, Recordings>()
  private listeners = new Set<() => void>()
  private sending = new Set<string>()
  private syncing = new Set<string>()
  private unsaved = new Map<string, Pair>()
  private errors = new Map<string, string>()
  private syncErrors = new Map<string, string>()
  private corrupt = new Set<string>()
  private revision = 0
  private erased = false
  private readonly prefix: string
  private readonly storage: KeyValue
  bots: BotProfile[] = []

  constructor(storage: KeyValue, network: string, device: string) {
    this.storage = storage
    this.prefix = 'phone-bots:' + JSON.stringify([network, device]) + ':'
    try {
      this.bots = JSON.parse(storage.getItem(this.prefix + 'list') ?? '[]').map(parseBotProfile)
    } catch { this.bots = [] }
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
    this.unsaved.clear()
    this.bots = []
    this.listeners.clear()
  }

  private read(id: string) {
    if (this.erased) return initial()
    let data = this.records.get(id)
    if (!data) {
      try {
        data = decode(this.storage.getItem(this.prefix + 'bot:' + id))
        if (data.recent && data.recent.bot.bot_id !== id) throw Error()
      } catch {
        this.corrupt.add(id)
        data = initial()
      }
      this.records.set(id, data)
    }
    return data
  }

  private change(id: string, patch: Partial<Recordings>) {
    if (this.erased || this.corrupt.has(id)) return false
    const next = { ...this.read(id), ...patch }
    if (this.corrupt.has(id)) return false
    try {
      this.storage.setItem(this.prefix + 'bot:' + id, JSON.stringify(next))
      this.records.set(id, next)
      this.notify()
      return true
    } catch {
      this.errors.set(id, '手机存储不可用，请检查剩余空间。')
      this.notify()
      return false
    }
  }

  list(live: BotProfile[]) {
    if (!live.length) return this.bots
    if (this.bots === live) return live
    const ids = new Set(live.map(bot => bot.bot_id))
    const retained = this.bots.filter(bot => {
      if (ids.has(bot.bot_id)) return false
      const saved = this.read(bot.bot_id)
      return saved.model || saved.draft || saved.queue.length || this.unsaved.has(bot.bot_id)
    })
    return retained.length ? [...live, ...retained] : live
  }

  remember(live: BotProfile[], thread?: BotThread | null) {
    const bots = this.list(live)
    if (this.erased) return
    if (bots.length && this.bots !== bots && JSON.stringify(this.bots) !== JSON.stringify(bots)) {
      try { this.storage.setItem(this.prefix + 'list', JSON.stringify(bots)) }
      catch { return }
      this.bots = bots
      this.notify()
    }
    if (!thread) return
    const id = thread.bot.bot_id
    const saved = this.read(id)
    const recent: BotThread = { bot: thread.bot, messages: thread.messages.slice(-24).map(m => ({ ...m, proposals: [] })) }
    if (JSON.stringify(recent) !== JSON.stringify(saved.recent)) this.change(id, { recent })
  }

  clearModels() {
    for (const id of new Set([...this.bots.map(bot => bot.bot_id), ...this.records.keys()])) {
      if (this.read(id).model) this.change(id, { model: undefined, mode: undefined })
    }
  }

  view(id: string, live?: BotThread | null) {
    const data = this.read(id)
    const base = live ?? data.recent
    const messages = [...(base?.messages ?? [])]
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
      model: data.model, mode: data.mode, draft: unsaved ? '' : data.draft, unsaved: Boolean(unsaved), messages, bot: base?.bot, pending: data.queue.length,
      busy: this.sending.has(id), syncing: this.syncing.has(id), syncError: this.syncErrors.get(id),
      error: this.corrupt.has(id) ? '本机对话读取失败，已停止写入。' : this.errors.get(id),
    }
  }

  choose(id: string, model?: PhoneModel, mode: 'auto' | 'phone' = 'phone') {
    if (this.sending.has(id) || this.unsaved.has(id)) return false
    this.errors.delete(id)
    return this.change(id, {
      mode: model ? mode : undefined,
      model: model && { apiBaseUrl: model.apiBaseUrl, apiModel: model.apiModel },
    })
  }

  draft(id: string, text: string) {
    if (this.sending.has(id) || this.unsaved.has(id)) return
    this.errors.delete(id)
    this.change(id, { draft: text })
  }

  async send(bot: BotProfile, live: BotThread | null, infer: (model: PhoneModel, context: ChatMessage[], current: () => boolean) => Promise<string>) {
    const id = bot.bot_id
    const { model, draft } = this.read(id)
    const content = draft.trim()
    if (!model || this.unsaved.has(id) || this.sending.has(id) || !content || this.erased) return false
    if (!validText(content)) {
      this.errors.set(id, '消息过长，请分开发送。')
      this.notify()
      return false
    }
    const context = phoneContext(bot, this.view(id, live).messages, content)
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
      this.errors.set(id, '未收到可用回复，草稿已保留。请检查手机网络和 API 设置。')
      return false
    } finally {
      this.sending.delete(id)
      this.notify()
    }
  }

  saveReply(id: string) {
    const pair = this.unsaved.get(id)
    if (!pair || this.erased) return false
    if (!this.change(id, { draft: '', queue: [...this.read(id).queue, pair] })) return false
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
        await link.refresh(id, pair.call_ref)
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

export function phoneReplies(view: ReturnType<PhoneHistory['view']> | undefined, connected: boolean) {
  return Boolean(view?.model && (view.mode === 'phone' || !connected || view.busy || view.draft || view.pending || view.unsaved))
}
