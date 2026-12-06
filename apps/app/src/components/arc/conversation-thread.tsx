import { Message } from '@/features/chat/elements/message'
import type { QuotePreview } from '@/features/chat/elements/quote'
import type { ReplyPresence } from '@vibeface/client/chat/presence.ts'
import type { ChatMessage } from '@vibeface/client/chat/types.ts'
import { messageTimes } from '@vibeface/client/chat/timeline.ts'
import { quotePreview } from '@vibeface/client/chat/protocol.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { ArrowDown } from 'lucide-react'
import { useEffect,useLayoutEffect,useRef,useState,type ReactNode } from 'react'
import styles from './conversation.module.css'

export type ChatEntry =
  | { key: string; anchor?: boolean; message: ChatMessage; conversationId?: string; schedule?: string; retry?: () => Promise<void>; detail?: string; presence?: ReplyPresence; took?: string }
  | { key: string; anchor?: undefined; node: ReactNode }

/** Arc chat-thread with unread navigation, anchored history and live streamed content. */
/** `onQuote`: the composer below takes a quote; without it a message's menu only copies. */
export function Chat({ entries, empty, focus, remember = false, onQuote }: { entries: ChatEntry[]; empty: ReactNode; focus?: string; remember?: boolean; onQuote?: (message: ChatMessage) => void }) {
  const viewport = useRef<HTMLDivElement>(null)
  const content = useRef<HTMLDivElement>(null)
  const anchor = useRef<{ key: string; offset: number } | null>(null)
  const reading = useRef(false)
  const [away,setAway] = useState(false)
  const [now,setNow] = useState(0)
  const unreadShown = useRef(false)
  // The row a quote jumped to tints once, so the eye lands on it.
  const [flash,setFlash] = useState<string | null>(null)
  const focused = useRef<string | null>(null)
  const newestSend = entries.filter(entry => entry.anchor === true).at(-1)?.key
  const lastSend = useRef(newestSend)
  // Rows already there when the chat opens stay put; a send, the status under it and a starting reply rise in once. The class
  // stays until the rise ends, so a later render cannot cut it short and a row moved afterwards does not rise again; a reply
  // taking over from the status row does not rise at all.
  const seen = useRef<Set<string> | null>(null)
  const entered = useRef(new Set<string>())
  const currentKeys = new Set(entries.map(entry => entry.key))
  const reducedMotion = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
  if (seen.current === null) seen.current = currentKeys
  if (reducedMotion) {
    entered.current.clear()
  } else {
    for (const key of entered.current) {
      if (!currentKeys.has(key)) entered.current.delete(key)
    }
    for (const entry of entries) {
      if (seen.current.has(entry.key)) continue
      const streaming = 'message' in entry && entry.message.state === 'streaming'
      if (entry.key === 'activity' || entry.key === 'handoffs' || 'message' in entry && entry.message.state === 'sending' || streaming && !seen.current.has('activity')) {
        entered.current.delete(entry.key)
        entered.current.add(entry.key)
      }
    }
    while (entered.current.size > 64) {
      const oldest = entered.current.values().next().value
      if (oldest === undefined) break
      entered.current.delete(oldest)
    }
  }
  seen.current = currentKeys
  function latest() { const view = viewport.current; if (view) view.scrollTo({ top: view.scrollHeight, behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' }); reading.current = false; anchor.current = null; setAway(false) }
  function capture() {
    const view = viewport.current
    if (!view) return
    const next = view.scrollHeight - view.clientHeight - view.scrollTop > 96
    reading.current = next; setAway(next)
    if (!next) { anchor.current = null; return }
    const top = view.getBoundingClientRect().top
    const row = [...view.querySelectorAll<HTMLElement>('[data-history-key]')].find(item => item.dataset.historyKey !== 'history-controls' && item.getBoundingClientRect().bottom > top)
    if (row?.dataset.historyKey) anchor.current = { key: row.dataset.historyKey, offset: row.getBoundingClientRect().top - top }
  }
  function place() {
    const view = viewport.current
    if (!view) return
    if (!reading.current) { view.scrollTop = view.scrollHeight; return }
    const saved = anchor.current
    if (!saved) return
    const row = [...view.querySelectorAll<HTMLElement>('[data-history-key]')].find(item => item.dataset.historyKey === saved.key)
    if (row) view.scrollTop += row.getBoundingClientRect().top - view.getBoundingClientRect().top - saved.offset
  }
  useLayoutEffect(() => {
    if (!focus) focused.current = null
    if (!entries.length) return
    if (newestSend !== lastSend.current) { lastSend.current = newestSend; reading.current = false; anchor.current = null }
    place()
    if (focus && focused.current !== focus) {
      const key = entries.find((entry) => entry.key === focus || 'message' in entry && entry.message.message_id === focus)?.key
      const row = [...viewport.current?.querySelectorAll<HTMLElement>('[data-history-key]') ?? []].find((row) => row.dataset.historyKey === key)
      if (row) { row.scrollIntoView({ block: 'center' }); row.focus({ preventScroll: true }); focused.current = focus; capture(); return }
    }
    if (!focus && !unreadShown.current && entries.some(entry => entry.key === 'unread')) {
      unreadShown.current = true
      viewport.current?.querySelector('[data-history-key="unread"]')?.scrollIntoView({ block: 'nearest' })
      capture()
    }
  },[entries,newestSend,focus])
  useEffect(() => { setNow(Date.now()) },[])
  // The composer grows on focus and the status above it comes and goes; the newest message stays in view, or the one being read keeps its place.
  useEffect(() => { const node = content.current, view = viewport.current; if (!node || !view) return; const resize = new ResizeObserver(place); resize.observe(node); resize.observe(view); return () => resize.disconnect() },[entries.length === 0])
  const shown = new Map(entries.flatMap(entry => 'message' in entry ? [[entry.message.message_id, entry] as const] : []))
  function jump(key: string) {
    const row = [...viewport.current?.querySelectorAll<HTMLElement>('[data-history-key]') ?? []].find(item => item.dataset.historyKey === key)
    if (!row) return
    row.scrollIntoView({ block: 'center', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' })
    row.focus({ preventScroll: true })
    setFlash(null)
    requestAnimationFrame(() => setFlash(key))
  }
  const quoteOf = (message: ChatMessage): QuotePreview | undefined => {
    const preview = quotePreview(message, (id) => { const original = shown.get(id); return original && 'message' in original ? original.message : undefined })
    const original = message.quotes ? shown.get(message.quotes) : undefined
    return preview && original ? { ...preview, jump: () => jump(original.key) } : preview
  }
  const times = messageTimes(entries.flatMap(entry => 'message' in entry && entry.message.created_at_ms ? [entry.message] : []),now)
  if (!entries.length) return <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">{empty}</div>
  return <div className={styles.thread}><div ref={viewport} onScroll={capture} className={styles.viewport} role="log" aria-label="聊天记录" aria-live="polite" aria-relevant="additions"><div ref={content} className={styles.messages}>{entries.map(entry => <div key={entry.key} data-history-key={entry.key} tabIndex={-1} onAnimationEnd={(event) => { if (event.target !== event.currentTarget) return; entered.current.delete(entry.key); if (flash === entry.key) setFlash(null) }} data-flash={flash === entry.key || undefined} className={`${styles.entry} ${entered.current.has(entry.key) ? 'message-enter' : ''} focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-foreground`}>{'message' in entry ? <Message message={entry.message} conversationId={entry.conversationId} schedule={entry.schedule} time={times.get(entry.message.message_id)} retry={entry.retry} detail={entry.detail} remember={remember} presence={entry.presence} took={entry.took} quote={quoteOf(entry.message)} onQuote={onQuote} /> : entry.node}</div>)}</div></div>{away ? <Button type="button" variant="secondary" className={styles.latest} aria-label="回到最新消息" title="回到最新" onClick={latest}><ArrowDown aria-hidden="true" /></Button> : null}</div>
}
