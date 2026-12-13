import { useEffect, useRef } from 'react'
import { MoreHorizontal } from 'lucide-react-native'
import { ActionSheetIOS, Alert, Platform, Share, View } from 'react-native'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import type { ChatMessage } from '@/data/types'
import { useClipboardAction } from '@/lib/use-clipboard'
import { copyMessageId, heldByNetwork } from '@vibeface/client/chat/protocol.ts'
import { botCopy } from '@vibeface/client/workspace/bot-settings.ts'

export type MessageActionsProps = {
  onCopy?: (message: ChatMessage) => void | Promise<unknown>
  onShare?: (message: ChatMessage) => void | Promise<unknown>
  onQuote?: (message: ChatMessage) => void | Promise<unknown>
  onRemember?: (message: ChatMessage) => void | Promise<unknown>
}

/** The copy, share, quote and copy-ID sheet for one message; `choose` opens it, null while there is nothing to act on. */
export function useMessageActions({ message, onCopy, onShare, onQuote, onRemember }: MessageActionsProps & { message: ChatMessage }) {
  const version = useRef(0), mounted = useRef(true)
  useEffect(() => { mounted.current = true; version.current++; return () => { mounted.current = false; version.current++ } }, [message])
  const copy = useClipboardAction(message)
  const text = [message.text, ...(message.attachments ?? []).map(file => `附件：${file.name}`)].filter(Boolean).join('\n')
  const run = async (action: () => void | Promise<unknown>) => {
    try { await action() } catch { Alert.alert('操作未完成', '请重试。') }
  }
  const choose = () => {
    const owner = version.current
    const current = () => mounted.current && owner === version.current
    const options = [
      { text: '复制整条消息', action: () => run(async () => { if (onCopy) await onCopy(message); else await copy.copy(text) }) },
      { text: '分享消息', action: () => run(async () => { if (onShare) await onShare(message); else await Share.share({ message: text }) }) },
      ...(onQuote && heldByNetwork(message) ? [{ text: '引用消息', action: () => run(() => onQuote(message)) }] : []),
      ...(heldByNetwork(message) ? [{ text: copyMessageId, action: () => run(() => copy.copy(message.message_id)) }] : []),
      ...(onRemember ? [{ text: botCopy.rememberPreference, action: () => run(() => onRemember(message)) }] : []),
    ]
    if (Platform.OS === 'ios') ActionSheetIOS.showActionSheetWithOptions({ options: [...options.map(item => item.text), '取消'], cancelButtonIndex: options.length }, index => { if (current()) void options[index]?.action() })
    else {
      const show = (items: typeof options) => Alert.alert('消息操作', undefined, items.map(item => ({ text: item.text, onPress: () => { if (current()) void item.action() } })), { cancelable: true })
      show(options.length > 3 ? [...options.slice(0, 2), { text: '更多操作', action: async () => show(options.slice(2)) }] : options)
    }
  }
  const feedback = copy.copied ? <Text accessibilityLiveRegion="polite" className="text-sm text-muted">已复制</Text>
    : copy.error ? <Text accessibilityLiveRegion="polite" className="shrink text-sm text-danger">{copy.error}</Text> : null
  return { choose: copy.busy || !text ? null : choose, feedback }
}

export function MessageActions(props: MessageActionsProps & { message: ChatMessage }) {
  const { choose, feedback } = useMessageActions(props)
  return <View className="flex-row items-center gap-1"><Button variant="ghost" iconOnly size="sm" accessibilityLabel="消息操作：复制、分享、引用或复制 ID" disabled={!choose} onPress={choose ?? undefined}><Icon as={MoreHorizontal} /></Button>
    {feedback}
  </View>
}
