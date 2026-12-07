import { isRecord, isSafeInteger, isText } from './node.ts'

type ProgressUpdate =
  | { type: 'text_snapshot' | 'text_delta'; item_id?: string; text: string }
  | { type: 'status' | 'tool'; item_id?: string; text?: string; status?: string; name?: string }

type ProgressFields = { conversation_id: string; sequence: number; progress: ProgressUpdate }
type ManagerProgressEvent = ProgressFields & { type: 'manager_progress'; trigger: string; source_node: string; invocation_id?: string }
type NativeProgressEvent = ProgressFields & { type: 'native_progress'; work_id: string; target_node: string }
/**
 * `records`: what one change touched in a conversation, merged in place; `value` is parsed by the workspace.
 * `invalidate`: reload; with a conversation, only what that conversation shows.
 */
export type ChangedEvent =
  | { type: 'resync' }
  | { type: 'invalidate'; conversation_id?: string }
  | { type: 'records'; conversation_id: string; value: Record<string, unknown> }
  | { type: 'session_digest'; conversation_id?: string; digest: Record<string, unknown> }
  | ManagerProgressEvent | NativeProgressEvent
type LiveProgressFields = {
  key: string; conversation_id: string
  sequence: number; text: string; status?: string; items: { item_id: string; text: string }[]; needsRefresh: boolean
  /** The tools running right now, oldest first, each as the Node names it. */
  tools: { item_id: string; name: string }[]
  /** When this device last heard anything for it, by this device's clock. */
  at: number
}
export type LiveProgress = LiveProgressFields & (
  | { kind: 'manager'; trigger: string; source_node: string; invocation_id?: string }
  | { kind: 'native'; work_id: string; target_node: string }
)

function requiredText(value: unknown): string {
  if (!isText(value) || !value) throw new Error('无效的实时进度编号。')
  return value
}
function optionalText(value: unknown): string | undefined {
  return value === undefined || value === null ? undefined : requiredText(value)
}
function parseProgress(value: unknown): ProgressUpdate {
  if (!isRecord(value)) throw new Error('无效的实时进度。')
  const item_id = optionalText(value.item_id)
  if (value.type === 'text_snapshot' || value.type === 'text_delta') {
    if (!isText(value.text)) throw new Error('无效的实时文本。')
    return { type: value.type, item_id, text: value.text }
  }
  if (value.type === 'status' || value.type === 'tool') {
    const text = optionalText(value.text), status = optionalText(value.status), name = optionalText(value.name)
    if (!text && !status && !name) throw new Error('实时进度缺少描述。')
    return { type: value.type, item_id, text, status, name }
  }
  throw new Error('不支持的实时进度。')
}

export function parseChanged(value: unknown): ChangedEvent {
  try {
    if (!isRecord(value)) return { type: 'invalidate' }
    if (value.type === 'resync') return { type: 'resync' }
    if (value.type === 'records') return { type: 'records', conversation_id: requiredText(value.conversation_id), value }
    if (value.type === 'session_digest' && isRecord(value.digest)) {
      return { type: 'session_digest', ...(typeof value.conversation_id === 'string' ? { conversation_id: value.conversation_id } : {}), digest: value.digest }
    }
    if (value.type === 'changed' && typeof value.conversation_id === 'string') return { type: 'invalidate', conversation_id: value.conversation_id }
    if (value.type !== 'manager_progress' && value.type !== 'native_progress') return { type: 'invalidate' }
    const conversation_id = requiredText(value.conversation_id), progress = parseProgress(value.progress)
    const sequence = value.sequence
    if (!isSafeInteger(sequence) || sequence < 1) return { type: 'invalidate' }
    if (value.type === 'manager_progress') return { type: value.type, conversation_id, progress, sequence, trigger: requiredText(value.trigger), source_node: requiredText(value.source_node), invocation_id: optionalText(value.invocation_id) }
    return { type: value.type, conversation_id, progress, sequence, work_id: requiredText(value.work_id), target_node: requiredText(value.target_node) }
  } catch { return { type: 'invalidate' } }
}

export function mergeProgress(previous: LiveProgress[], event: ChangedEvent, now = Date.now()): LiveProgress[] {
  if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records' || event.type === 'session_digest') return previous
  const key = event.type === 'manager_progress'
    ? JSON.stringify(['manager', event.conversation_id, event.source_node, event.trigger])
    : JSON.stringify(['native', event.conversation_id, event.target_node, event.work_id])
  const current = previous.find(item => item.key === key)
  const existing = event.type === 'manager_progress' && current?.kind === 'manager' && current.invocation_id !== event.invocation_id ? undefined : current
  if (existing && event.sequence <= existing.sequence) return previous
  const fields: LiveProgressFields = {
    key, conversation_id: event.conversation_id,
    sequence: event.sequence, text: existing?.text ?? '', items: existing?.items ?? [],
    // A missed event may have been a tool's ending, so a gap forgets the tools known before it; those reported after it count again.
    status: existing?.status, tools: event.sequence > (existing?.sequence ?? 0) + 1 ? [] : existing?.tools ?? [], at: now,
    needsRefresh: Boolean(existing?.needsRefresh || event.sequence > (existing?.sequence ?? 0) + 1),
  }
  const next: LiveProgress = event.type === 'manager_progress'
    ? { ...fields, kind: 'manager', trigger: event.trigger, source_node: event.source_node, invocation_id: event.invocation_id }
    : { ...fields, kind: 'native', work_id: event.work_id, target_node: event.target_node }
  const progress = event.progress
  if (progress.type === 'text_snapshot' || progress.type === 'text_delta') {
    const item_id = progress.item_id ?? 'message'
    const item = next.items.find(item => item.item_id === item_id)
    const replacement = { item_id, text: progress.type === 'text_snapshot' ? progress.text : (item?.text ?? '') + progress.text }
    next.items = item ? next.items.map(item => item.item_id === item_id ? replacement : item) : [...next.items, replacement]
    next.text = next.items.map(item => item.text).join('\n\n')
  } else if (progress.type === 'status' || progress.type === 'tool') {
    next.status = progress.text ?? progress.status ?? progress.name
    if (progress.type === 'tool') {
      // Providers word a running tool differently (running, in_progress, pending); only an ending is said the same way.
      const item_id = progress.item_id ?? progress.name ?? 'tool', ended = ['completed', 'failed', 'cancelled', 'declined'].includes(progress.status ?? '')
      next.tools = [...next.tools.filter(tool => tool.item_id !== item_id), ...(ended ? [] : [{ item_id, name: progress.name ?? 'tool' }])]
    }
  }
  return current ? previous.map(item => item.key === key ? next : item) : [...previous, next]
}

/** Keep every delta available to terminal records; only the display waits for a burst. */
export function progressDisplay(publish: (items: LiveProgress[]) => void) {
  let snapshot: LiveProgress[] = []
  let dirty = false
  type BufferedItem = {
    entry: LiveProgress
    itemChunks: Map<string, string[]>
    itemOrder: string[]
    textDirty: boolean
  }
  const byKey = new Map<string, BufferedItem>()
  const keyOrder: string[] = []
  let timer: ReturnType<typeof setTimeout> | null = null
  const cancel = () => { if (timer !== null) clearTimeout(timer); timer = null }
  const materialize = (): LiveProgress[] => {
    if (!dirty) return snapshot
    const out: LiveProgress[] = new Array(keyOrder.length)
    for (let i = 0; i < keyOrder.length; i += 1) {
      const buf = byKey.get(keyOrder[i])!
      if (buf.textDirty) {
        const items: { item_id: string; text: string }[] = new Array(buf.itemOrder.length)
        const parts: string[] = new Array(buf.itemOrder.length)
        for (let j = 0; j < buf.itemOrder.length; j += 1) {
          const item_id = buf.itemOrder[j]
          const chunks = buf.itemChunks.get(item_id)!
          const text = chunks.length === 1 ? chunks[0] : chunks.join('')
          if (chunks.length > 1) buf.itemChunks.set(item_id, [text])
          items[j] = { item_id, text }
          parts[j] = text
        }
        buf.entry = { ...buf.entry, items, text: parts.join('\n\n') }
        buf.textDirty = false
      }
      out[i] = buf.entry
    }
    snapshot = out
    dirty = false
    return out
  }
  const syncFrom = (next: LiveProgress[]) => {
    byKey.clear()
    keyOrder.length = 0
    for (const item of next) {
      const itemChunks = new Map<string, string[]>()
      const itemOrder: string[] = []
      for (const part of item.items) {
        itemChunks.set(part.item_id, [part.text])
        itemOrder.push(part.item_id)
      }
      byKey.set(item.key, { entry: item, itemChunks, itemOrder, textDirty: false })
      keyOrder.push(item.key)
    }
    snapshot = next
    dirty = false
  }
  return {
    read: () => materialize(),
    cancel,
    replace(next: LiveProgress[]) { cancel(); syncFrom(next); publish(next) },
    push(event: ChangedEvent) {
      if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records' || event.type === 'session_digest') return false
      const key = event.type === 'manager_progress'
        ? JSON.stringify(['manager', event.conversation_id, event.source_node, event.trigger])
        : JSON.stringify(['native', event.conversation_id, event.target_node, event.work_id])
      const current = byKey.get(key)
      const prevEntry = current?.entry
      const existing = event.type === 'manager_progress' && prevEntry?.kind === 'manager' && prevEntry.invocation_id !== event.invocation_id ? undefined : prevEntry
      if (existing && event.sequence <= existing.sequence) return false
      const hadRefresh = Boolean(prevEntry?.needsRefresh)
      const gapped = event.sequence > (existing?.sequence ?? 0) + 1
      const needsRefresh = Boolean(existing?.needsRefresh || gapped)
      const now = Date.now()
      const fields: LiveProgressFields = {
        key, conversation_id: event.conversation_id,
        sequence: event.sequence, text: existing?.text ?? '', items: existing?.items ?? [],
        status: existing?.status, tools: gapped ? [] : existing?.tools ?? [], at: now,
        needsRefresh,
      }
      const next: LiveProgress = event.type === 'manager_progress'
        ? { ...fields, kind: 'manager', trigger: event.trigger, source_node: event.source_node, invocation_id: event.invocation_id }
        : { ...fields, kind: 'native', work_id: event.work_id, target_node: event.target_node }
      let buf: BufferedItem
      if (current && existing) {
        buf = current
        buf.entry = next
      } else {
        buf = { entry: next, itemChunks: new Map(), itemOrder: [], textDirty: false }
        if (!current) keyOrder.push(key)
        byKey.set(key, buf)
      }
      const progress = event.progress
      if (progress.type === 'text_snapshot' || progress.type === 'text_delta') {
        const item_id = progress.item_id ?? 'message'
        const chunks = buf.itemChunks.get(item_id)
        if (progress.type === 'text_snapshot') {
          if (!chunks) buf.itemOrder.push(item_id)
          buf.itemChunks.set(item_id, [progress.text])
        } else if (chunks) {
          chunks.push(progress.text)
        } else {
          buf.itemOrder.push(item_id)
          buf.itemChunks.set(item_id, [progress.text])
        }
        buf.textDirty = true
      } else if (progress.type === 'status' || progress.type === 'tool') {
        next.status = progress.text ?? progress.status ?? progress.name
        if (progress.type === 'tool') {
          const item_id = progress.item_id ?? progress.name ?? 'tool', ended = ['completed', 'failed', 'cancelled', 'declined'].includes(progress.status ?? '')
          next.tools = [...next.tools.filter(tool => tool.item_id !== item_id), ...(ended ? [] : [{ item_id, name: progress.name ?? 'tool' }])]
        }
      }
      dirty = true
      timer ??= setTimeout(() => { timer = null; publish(materialize()) }, 50)
      return needsRefresh && !hadRefresh
    },
  }
}
