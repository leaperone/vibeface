import { useEffect } from 'react'
import { AccessibilityInfo, Platform, View } from 'react-native'
import Animated, { cancelAnimation, Easing, ReduceMotion, useAnimatedStyle, useReducedMotion, useSharedValue, withRepeat, withSequence, withTiming } from 'react-native-reanimated'
import { withUniwind } from 'uniwind'
import { announced, presenceElapsed, presenceMood, type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { Text } from '@/components/arc/text'
import { BotFace, type FaceBot } from '@/components/bot-face'
import { fadeIn } from '@/lib/motion'
import { cn } from '@/lib/utils'

const Fade = withUniwind(Animated.View)
const Pulse = withUniwind(Animated.View)

/** Subtle breathing opacity while a turn or handoff step is actively progressing; stays static under Reduced Motion. */
export function BreathingText({ active, children, className, containerClassName, numberOfLines = 2 }: { active: boolean; children: string; className?: string; containerClassName?: string; numberOfLines?: number }) {
  const reduced = useReducedMotion()
  const live = active && !reduced
  const opacity = useSharedValue(1)
  useEffect(() => {
    if (!live) {
      cancelAnimation(opacity)
      opacity.value = 1
      return
    }
    opacity.value = withRepeat(
      withSequence(
        // Keeps text-secondary above WCAG AA 4.5:1 in both light and dark themes at trough.
        withTiming(0.78, { duration: 1100, easing: Easing.inOut(Easing.ease), reduceMotion: ReduceMotion.System }),
        withTiming(1, { duration: 1100, easing: Easing.inOut(Easing.ease), reduceMotion: ReduceMotion.System }),
      ),
      -1,
      false,
    )
    return () => { cancelAnimation(opacity); opacity.value = 1 }
  }, [live, opacity])
  const style = useAnimatedStyle(() => ({ opacity: opacity.value }))
  return <Pulse style={style} className={cn('min-w-0 shrink', containerClassName)}>
    <Text numberOfLines={numberOfLines} className={className ?? 'text-sm text-secondary'}>{children}</Text>
  </Pulse>
}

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
  const label = !presence ? null
    : announced(presence.phase) ? (presence.hint ? `${presence.label}，${presence.hint}` : presence.label)
    : (presence.hint ?? null)
  useEffect(() => {
    if (!label || Platform.OS !== 'ios') return
    // The same words moving between rows, or a row scrolled away and back, are not news.
    if (said.label === label && Date.now() - said.at < 30_000) return
    said.label = label; said.at = Date.now()
    AccessibilityInfo.announceForAccessibility(label)
  }, [label])
  return label ? 'polite' as const : 'none' as const
}

/** What the bot is doing about the newest message: its face, the recorded state, the time so far and calm reassurance. */
export function PresenceRow({ presence, bot, offline }: { presence: ReplyPresence; bot: FaceBot; offline: boolean }) {
  const live = usePresenceAnnouncement(presence)
  return <Fade entering={fadeIn} accessible accessibilityRole="text" accessibilityLiveRegion={live} accessibilityLabel={presence.hint ? `${presence.label}，${presence.hint}` : presence.label} className="min-h-7 flex-row items-start gap-2">
    <View className="h-6 justify-center">
      <BotFace bot={bot} mood={offline ? 'asleep' : presenceMood(presence)} size={24} />
    </View>
    <View className="min-w-0 flex-1 gap-0.5 pt-0.5">
      <View className="flex-row items-center gap-2">
        <BreathingText active={presence.active && !offline}>{presence.label}</BreathingText>
        <PresenceClock presence={presence} />
      </View>
      {presence.hint ? <Text numberOfLines={2} className="text-xs text-secondary">{presence.hint}</Text> : null}
    </View>
  </Fade>
}
