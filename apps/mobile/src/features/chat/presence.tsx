import { View } from 'react-native'
import Animated from 'react-native-reanimated'
import { withUniwind } from 'uniwind'
import { presenceElapsed, presenceMood, type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { Text } from '@/components/arc/text'
import { BotFace, type FaceBot } from '@/components/bot-face'
import { fadeIn } from '@/lib/motion'

const Fade = withUniwind(Animated.View)

/** The time so far beside a presence label, once the wait is real; it ticks on its own so the list does not. */
export function PresenceClock({ presence }: { presence: ReplyPresence }) {
  const elapsed = presenceElapsed(presence, useNow(1000, presence.since != null))
  return elapsed ? <Text accessibilityElementsHidden importantForAccessibility="no" className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{elapsed}</Text> : null
}

/**
 * What the bot is doing about the newest message: its face, the recorded state and the time so far. Read as text and
 * announced when it changes; the clock stays out of that.
 */
export function PresenceRow({ presence, bot, offline }: { presence: ReplyPresence; bot: FaceBot; offline: boolean }) {
  return <Fade entering={fadeIn} accessible accessibilityRole="text" accessibilityLiveRegion="polite" accessibilityLabel={presence.label} className="min-h-7 flex-row items-center gap-2">
    <BotFace bot={bot} mood={offline ? 'asleep' : presenceMood(presence.phase)} size={24} />
    <View className="shrink flex-row items-center gap-2">
      <Text numberOfLines={1} className="shrink text-sm text-muted">{presence.label}</Text>
      <PresenceClock presence={presence} />
    </View>
  </Fade>
}
