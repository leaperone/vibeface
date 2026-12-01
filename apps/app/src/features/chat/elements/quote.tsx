import { toast } from '@/components/arc/product-kit'
import { useClipboard } from '@/lib/use-clipboard'
import { heldByNetwork,quoteLine,type QuotePreview as SharedPreview } from '@vibeface/client/chat/protocol.ts'
import type { ChatMessage, TranscriptMessage } from '@vibeface/client/chat/types.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { ContextMenu, type ContextMenuItem } from '@vibeface/uiarc/context-menu/context-menu.tsx'
import { Copy,Hash,TextQuote,X } from 'lucide-react'
import type { ReactNode } from 'react'

/** What a quote shows of the message it replies to; `jump` scrolls to the original while it is on screen. */
export type QuotePreview = SharedPreview & { jump?: () => void }

export const quoteMissing = '原消息不在已加载的记录里'
export function speakerName(role: string | undefined, sender: TranscriptMessage['sender'] | undefined, botName: string | undefined) {
  return role === 'user' ? '你' : role === 'bot' ? sender?.name ?? '另一个 Bot' : botName ?? 'Bot'
}

/** The quoted message above a reply's text; it scrolls to the original while that is on screen. */
export function QuotedLine({ quote, botName, className = '' }: { quote: QuotePreview; botName?: string; className?: string }) {
  const who = speakerName(quote.role, quote.sender, botName)
  const text = quote.text === undefined ? undefined : quoteLine(quote.text) || '附件'
  const body = <>
    <TextQuote aria-hidden="true" className="size-3.5 shrink-0" />
    {text === undefined ? <span className="min-w-0 truncate">{quoteMissing}</span> : <><span className="max-w-[40%] shrink-0 truncate font-medium">{who}</span><span className="min-w-0 truncate">{text}</span></>}
  </>
  const base = `flex min-w-0 max-w-full items-center gap-1.5 text-sm text-secondary ${className}`
  if (!quote.jump || text === undefined) return <p className={base}><span className="sr-only">引用：</span>{body}</p>
  return <button type="button" className={`${base} -mx-1 rounded-control px-1 text-start transition-colors hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground motion-reduce:transition-none`} aria-label={`查看引用的消息，${who}：${text}`} onClick={quote.jump}>{body}</button>
}

/** The quote waiting above the composer; Esc in the composer or ✕ drops it. */
export function QuoteBar({ message, botName, onCancel }: { message: ChatMessage; botName?: string; onCancel(): void }) {
  const who = speakerName(message.role, message.sender, botName)
  return <div className="flex w-full min-w-0 items-center gap-2 rounded-control bg-surface-muted ps-3 text-sm" role="group" aria-label={`引用 ${who} 的消息`}>
    <TextQuote aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    <span className="max-w-[40%] shrink-0 truncate font-medium">{who}</span>
    <span className="min-w-0 flex-1 truncate text-secondary">{quoteLine(message.text) || '附件'}</span>
    <Button type="button" variant="ghost" size="sm" aria-label="取消引用" title="取消引用（Esc）" onMouseDown={(event) => event.preventDefault()} onClick={onCancel}><X aria-hidden="true" className="size-4" /></Button>
  </div>
}

/**
 * Right-click, Shift+F10 or the menu key on a message: quote it, copy its text or its ID. A left click, a link or a text
 * selection keeps the browser's own behavior. Only a message the network holds can be quoted.
 */
export function MessageMenu({ message, onQuote, children }: { message: ChatMessage; onQuote?: (message: ChatMessage) => void; children: ReactNode }) {
  const clipboard = useClipboard(message.message_id, { onCopied: () => toast('已复制', { tone: 'success' }), onFailed: () => toast('复制失败，请重试。', { tone: 'warning' }) })
  const items: ContextMenuItem[] = [
    ...(onQuote ? [{ id: 'quote', label: '引用', icon: <TextQuote size={15} />, disabled: !heldByNetwork(message), onSelect: () => onQuote(message) }] : []),
    { id: 'copy-text', label: '复制文字', icon: <Copy size={15} />, disabled: !message.text, onSelect: () => void clipboard.copy(message.text, 'text') },
    { id: 'copy-id', label: '复制消息 ID', icon: <Hash size={15} />, disabled: !heldByNetwork(message), onSelect: () => void clipboard.copy(message.message_id, 'id') },
  ]
  // The target is the message itself to a screen reader, so its name is the message, not the menu.
  return <ContextMenu items={items} label={quoteLine(message.text).slice(0, 80) || '消息'}>
    <div
      onClick={(event) => event.stopPropagation()}
      onContextMenu={(event) => { if (window.getSelection()?.toString() || (event.target instanceof Element && event.target.closest('a'))) event.stopPropagation() }}
    >{children}</div>
  </ContextMenu>
}
