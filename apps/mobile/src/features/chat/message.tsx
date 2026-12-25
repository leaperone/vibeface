import { Bot, CirclePause, CircleQuestionMark, CircleX, Clock, Merge, RotateCcw } from 'lucide-react-native'
import { deliveryMark, replyStatusLabel, speakerName } from '@vibeface/client/chat/protocol.ts'
import { deliveryUnknownMark, streamingFallbackLabel } from '@vibeface/client/workspace/labels.ts'
import { memo, useState, type ReactNode } from 'react'
import { Pressable, View } from 'react-native'
import Animated, { FadeInDown, ReduceMotion } from 'react-native-reanimated'
import { withUniwind } from 'uniwind'
import { failureText, replyFailure } from '@vibeface/client/lib/errors.ts'
import { ActionButton } from '@/components/action'
import { BotFace, type FaceBot } from '@/components/bot-face'
import { BreathingText, PresenceClock, usePresenceAnnouncement } from '@/features/chat/presence'
import type { ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { MessageBubble } from '@/components/arc/chat'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import type { ChatMessage } from '@/data/types'
import { easeOut, settle } from '@/lib/motion'
import { Markdown } from './markdown'
import { MessageAttachments, type ReadAttachment } from './attachments'
import { useMessageActions, type MessageActionsProps } from './message-actions'
import { MemoryPreference } from './memory-preference'
import { QuotedLine } from './quote'
import type { QuotePreview } from '@vibeface/client/chat/protocol.ts'

const Rise = withUniwind(Animated.View)
// As on the web: a new message rises 5px into place once.
const rise = FadeInDown.duration(settle).easing(easeOut).withInitialValues({ transform: [{ translateY: 5 }] }).reduceMotion(ReduceMotion.System)

/**
 * Long-pressing the text opens the copy, share and quote sheet. The press area is not an accessibility element, so links
 * and code copy buttons inside stay focusable; assistive tech reaches the sheet through `MessageActionsButton` instead.
 */
function Hold({ choose, children }: { choose: (() => void) | null; children: ReactNode }) {
  return <Pressable accessible={false} onLongPress={choose ?? undefined}>{children}</Pressable>
}

/** Beside the time while delivery is not plain, as on the web: waiting, taken into the running reply, or its outcome. */
function Delivery({ mark }: { mark: NonNullable<ReturnType<typeof deliveryMark>> }) {
  const unknown = mark.kind === 'unknown'
  return <View accessible accessibilityLabel={mark.label} className="flex-row items-center gap-1">
    <Icon as={unknown ? CircleQuestionMark : mark.kind === 'merge' ? Merge : Clock} className={unknown ? 'text-warning' : 'text-muted'} />
    {unknown ? <Text className="text-sm text-warning">{deliveryUnknownMark}</Text> : null}
  </View>
}

/** A screen-reader-only button after the message, since VoiceOver exposes actions only on elements it can focus. */
function MessageActionsButton({ choose }: { choose: (() => void) | null }) {
  return choose ? <Pressable accessibilityRole="button" accessibilityLabel="消息操作" accessibilityHint="复制、分享、引用或复制 ID" onPress={choose} className="absolute size-px overflow-hidden" /> : null
}

/**
 * The person's message in a bubble on the right; a bot's reply as plain text across the full width; another bot's in a
 * bubble under its name, as on the web. While a reply streams the bot's face moves under it, greyed while offline.
 * `retry`: 重试 after this reply failed or was stopped. `activity`: what a streaming reply's text does not show, such as a
 * running tool. `took`: how long the newest finished reply took. Memoised, and the chat passes callbacks that keep their identity:
 * while a reply streams, a row re-renders only when its own message object, time or retry changes.
 */
export const Message = memo(function Message({ message, bot, time: shown, took, activity, offline, retry, attachmentScope, readAttachment, onCopy, onShare, onQuote, remember = false, conversationId, quote, onJump }: { message: ChatMessage; bot: FaceBot & { name?: string }; time?: string; took?: string; activity?: ReplyPresence; offline: boolean; retry?: () => Promise<unknown>; attachmentScope?: string; readAttachment?: ReadAttachment; remember?: boolean; conversationId?: string
  /** The message this one quotes; `onJump` scrolls to it by ID while it is loaded. */
  quote?: QuotePreview; onJump?: (messageId: string) => void } & MessageActionsProps) {
  const user = message.role === 'user'
  const mark = user ? deliveryMark(message.state, message.merged) : null
  const stopped = replyStatusLabel(message.state === 'interrupted' ? 'interrupted' : message.status)
  const failed = message.status === 'failed'
  const cause = failed ? replyFailure(message.failure, message.detail) : failureText(message.failure)
  const entering = message.created_at_ms > Date.now() - 2000 ? rise : undefined
  const [preferenceOpen, setPreferenceOpen] = useState(false)
  const activityLive = usePresenceAnnouncement(activity)
  const { choose, feedback } = useMessageActions({ message, onCopy, onShare, onQuote, onRemember: remember && user ? () => setPreferenceOpen(true) : undefined })
  const quoted = quote ? <View className="mb-1.5"><QuotedLine quote={quote} botName={bot.name} onPress={onJump && message.quotes ? () => onJump(message.quotes!) : undefined} /></View> : null
  const time = shown ? <Text className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{shown}</Text> : null
  const attachments = message.attachments?.length ? <MessageAttachments files={message.attachments} scope={attachmentScope} read={readAttachment} conversationId={conversationId} /> : null
  if (user) return <Rise entering={entering} className="max-w-[85%] items-end gap-1 self-end">
    <MessageActionsButton choose={message.text ? choose : null} />
    <MessageBubble>
      {quoted}
      {message.text ? <Hold choose={choose}><Text className="text-foreground">{message.text}</Text></Hold> : null}
      {attachments}
    </MessageBubble>
    {feedback}
    {mark ? <View className="flex-row items-center gap-1.5"><Delivery mark={mark} />{time}</View> : time}
    {preferenceOpen ? <MemoryPreference key={message.event_hash} message={message} botId={bot.bot_id} onClose={() => setPreferenceOpen(false)} /> : null}
  </Rise>
  if (message.role === 'bot') return <Rise entering={entering} className="max-w-[85%] items-start gap-1">
    <MessageActionsButton choose={choose} />
    <View className="flex-row items-center gap-1.5">
      <Icon as={Bot} className="text-muted" />
      <Text numberOfLines={1} className="shrink text-sm text-muted">{speakerName('bot', message.sender, undefined)}</Text>
    </View>
    <MessageBubble>
      {quoted}
      <Hold choose={choose}><Markdown text={message.text} /></Hold>
      {attachments}
    </MessageBubble>
    {feedback}
    {time}
  </Rise>
  return <Rise entering={entering} className="gap-1">
    <MessageActionsButton choose={message.text && message.state !== 'streaming' ? choose : null} />
    {quoted}
    {/* Streaming chunks are progress and stay silent; the final answer is announced once. */}
    {message.text ? <Hold choose={message.state !== 'streaming' ? choose : null}><View accessibilityLiveRegion={message.state === 'streaming' ? 'none' : 'polite'}><Markdown text={message.text} streaming={message.state === 'streaming'} /></View></Hold> : null}
    {attachments}
    {feedback}
    {message.state === 'streaming' ? <View accessible accessibilityRole={activity ? 'text' : 'image'} accessibilityLiveRegion={activityLive} accessibilityLabel={activity ? (activity.hint ? `${activity.label}，${activity.hint}` : activity.label) : streamingFallbackLabel} className="min-h-7 flex-row items-start gap-2">
      <View className="h-6 justify-center">
        <BotFace bot={bot} mood={offline || activity?.phase === 'unreachable' ? 'asleep' : 'replying'} size={24} />
      </View>
      {activity ? <View className="min-w-0 flex-1 gap-0.5 pt-0.5">
        <View className="flex-row items-center gap-2">
          <BreathingText active={activity.active && !offline}>{activity.label}</BreathingText>
          <PresenceClock presence={activity} />
        </View>
        {activity.hint ? <Text numberOfLines={2} className="text-xs text-secondary">{activity.hint}</Text> : null}
      </View> : null}
    </View> : null}
    {stopped ? <View className="flex-row flex-wrap items-center gap-x-2 gap-y-1">
      <View className="flex-row items-center gap-1"><Icon as={failed ? CircleX : CirclePause} className={failed ? 'text-danger' : 'text-muted'} /><Text className={failed ? 'text-sm text-danger' : 'text-sm text-muted'}>{stopped}</Text></View>
      {cause ? <Text numberOfLines={1} className="shrink text-sm text-muted">{cause}</Text> : null}
      {retry ? <ActionButton variant="ghost" icon={RotateCcw} action={retry}>重试</ActionButton> : null}
    </View> : null}
    {time || took ? <View className="-mt-1.5 flex-row items-center gap-2">{time}{took ? <Text className="text-sm text-secondary" style={{ fontVariant: ['tabular-nums'] }}>用时 {took}</Text> : null}</View> : null}
  </Rise>
})
