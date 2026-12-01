import { quoteLine, type QuotePreview } from '@vibeface/client/chat/protocol.ts'
import { TextQuote, X } from 'lucide-react-native'
import { Pressable, View } from 'react-native'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import type { ChatMessage } from '@/data/types'

export const quoteMissing = '原消息不在已加载的记录里'
export function speakerName(role: string | undefined, sender: ChatMessage['sender'] | undefined, botName: string | undefined) {
  return role === 'user' ? '你' : role === 'bot' ? sender?.name ?? '另一个 Bot' : botName ?? 'Bot'
}

/** As on the web: the quoted message above a reply's text; a tap scrolls to the original while it is loaded. */
export function QuotedLine({ quote, botName, onPress }: { quote: QuotePreview; botName?: string; onPress?: () => void }) {
  const who = speakerName(quote.role, quote.sender, botName)
  const text = quote.text === undefined ? undefined : quoteLine(quote.text) || '附件'
  const body = <>
    <Icon as={TextQuote} className="size-3.5 text-muted" />
    {text === undefined ? <Text numberOfLines={1} className="shrink text-sm text-muted">{quoteMissing}</Text>
      : <><Text numberOfLines={1} className="max-w-[40%] text-sm font-medium text-muted">{who}</Text><Text numberOfLines={1} className="shrink text-sm text-muted">{text}</Text></>}
  </>
  const label = text === undefined ? `引用，${quoteMissing}` : `引用 ${who}：${text}`
  if (!onPress || text === undefined || !quote.loaded) return <View accessible accessibilityLabel={label} className="flex-row items-center gap-1.5">{body}</View>
  return <Pressable accessibilityRole="button" accessibilityLabel={label} accessibilityHint="查看原消息" onPress={onPress} hitSlop={8} className="min-h-7 flex-row items-center gap-1.5 rounded-control active:opacity-60">{body}</Pressable>
}

/** The message the next send quotes, right above the composer; ✕ drops it. */
export function QuoteBar({ message, botName, onCancel }: { message: ChatMessage; botName?: string; onCancel: () => void }) {
  const who = speakerName(message.role, message.sender, botName)
  return <View accessibilityLabel={`引用 ${who} 的消息`} className="flex-row items-center gap-2 rounded-control bg-surface-muted ps-3">
    <Icon as={TextQuote} className="text-secondary" />
    <Text numberOfLines={1} className="max-w-[40%] text-sm font-medium">{who}</Text>
    <Text numberOfLines={1} className="flex-1 text-sm text-muted">{quoteLine(message.text) || '附件'}</Text>
    <Button variant="ghost" iconOnly accessibilityLabel="取消引用" onPress={onCancel}><Icon as={X} /></Button>
  </View>
}
