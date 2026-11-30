import { useEffect } from 'react'
import { AccessibilityInfo, Platform, View } from 'react-native'
import Animated from 'react-native-reanimated'
import { withUniwind } from 'uniwind'
import { announced, presenceElapsed, presenceMood, type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { Text } from '@/components/arc/text'
import { BotFace, type FaceBot } from '@/components/bot-face'
import { fadeIn } from '@/lib/motion'

const Fade = withUniwind(Animated.View)

/** The time so far beside a presence label, once the wait is real; it ticks on its own so the list does not. */
export function PresenceClock({ presence }: { presence: ReplyPresence }) {
  const elapsed = presenceElapsed(presence, useNow(1000, presence.since != null))
  return elapsed ? <Text accessibilityElementsHidden importantForAccessibility="no" className="shrink-0 text-sm text-secondary" style={{ fontVariant: ['tabular-nums'] }}>{elapsed}</Text> : null
}

const said = { label: '', at: 0 }

/**
 * Says a change of state aloud. Android reads a live region; VoiceOver has none, so iOS is told directly. A tool that
 * starts and ends many times a turn is shown, not announced.
 */
export function usePresenceAnnouncement(presence: ReplyPresence | undefined) {
  const label = presence && announced(presence.phase) ? presence.label : null
  useEffect(() => {
    if (!label || Platform.OS !== 'ios') return
    // The same words moving between rows, or a row scrolled away and back, are not news.
    if (said.label === label && Date.now() - said.at < 30_000) return
    said.label = label; said.at = Date.now()
    AccessibilityInfo.announceForAccessibility(label)
  }, [label])
  return label ? 'polite' as const : 'none' as const
}

/** What the bot is doing about the newest message: its face, the recorded state and the time so far. */
export function PresenceRow({ presence, bot, offline }: { presence: ReplyPresence; bot: FaceBot; offline: boolean }) {
  const live = usePresenceAnnouncement(presence)
  return <Fade entering={fadeIn} accessible accessibilityRole="text" accessibilityLiveRegion={live} accessibilityLabel={presence.label} className="min-h-7 flex-row items-center gap-2">
    <BotFace bot={bot} mood={offline ? 'asleep' : presenceMood(presence)} size={24} />
    <View className="shrink flex-row items-center gap-2">
      <Text numberOfLines={2} className="shrink text-sm text-secondary">{presence.label}</Text>
      <PresenceClock presence={presence} />
    </View>
  </Fade>
}
