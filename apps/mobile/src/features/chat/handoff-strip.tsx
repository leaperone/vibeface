import { Link } from 'expo-router'
import { ChevronRight, CircleQuestionMark, Hourglass, LoaderCircle, WifiOff } from 'lucide-react-native'
import { useEffect } from 'react'
import { Pressable, View } from 'react-native'
import Animated, { cancelAnimation, Easing, ReduceMotion, useAnimatedStyle, useReducedMotion, useSharedValue, withRepeat, withTiming } from 'react-native-reanimated'
import { withUniwind } from 'uniwind'
import { presenceElapsed, type HandoffItem, type HandoffSummary } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { BreathingText } from '@/features/chat/presence'
import { touchRow } from '@/lib/layout'
import { fadeIn } from '@/lib/motion'
import { cn } from '@/lib/utils'

const Fade = withUniwind(Animated.View)
const Spin = withUniwind(Animated.View)
const VISIBLE_LIMIT = 2

/** Ticks independently so only the elapsed text updates each second, never the chat list. */
function HandoffClock({ since, active }: { since: number | null; active: boolean }) {
  const now = useNow(1000, active && since != null)
  const elapsed = active ? presenceElapsed({ since }, now) : null
  return elapsed ? <Text accessibilityElementsHidden importantForAccessibility="no" className="shrink-0 text-xs text-secondary" style={{ fontVariant: ['tabular-nums'] }}>{elapsed}</Text> : null
}

function SpinningLoader({ active }: { active: boolean }) {
  const reduced = useReducedMotion()
  const spinning = active && !reduced
  const angle = useSharedValue(0)
  useEffect(() => {
    if (!spinning) {
      cancelAnimation(angle)
      angle.value = 0
      return
    }
    angle.value = withRepeat(withTiming(360, { duration: 1000, easing: Easing.linear, reduceMotion: ReduceMotion.System }), -1, false)
    return () => { cancelAnimation(angle); angle.value = 0 }
  }, [spinning, angle])
  const style = useAnimatedStyle(() => ({ transform: [{ rotate: `${angle.value}deg` }] }))
  return <Spin style={style} className="mt-0.5"><Icon as={LoaderCircle} className="size-4 text-info" /></Spin>
}

function HandoffIcon({ item }: { item: HandoffItem }) {
  if (item.stale) return <Icon as={CircleQuestionMark} className="mt-0.5 size-4 text-muted" />
  if (item.away) return <Icon as={WifiOff} className="mt-0.5 size-4 text-muted" />
  if (item.state === 'awaiting_children') return <Icon as={Hourglass} className="mt-0.5 size-4 text-muted" />
  return <SpinningLoader active={item.active} />
}

/**
 * Read-only inline status strip for background tasks the bot handed off.
 * Keeps the two-layer handoff visible in the main chat without introducing direct execution controls.
 */
export function HandoffStrip({ handoffs, botId, hideReassurance = false }: { handoffs: HandoffSummary; botId: string; hideReassurance?: boolean }) {
  if (!handoffs.items.length) return null
  const visible = handoffs.items.slice(0, VISIBLE_LIMIT)
  const hidden = handoffs.items.length - visible.length
  return (
    <Fade entering={fadeIn} className="overflow-hidden rounded-panel border border-border bg-surface px-3 py-1">
      {visible.map((item, index) => (
        <View key={item.work_id} className={index > 0 ? 'border-t border-border' : undefined}>
          <Link href={`/b/${botId}/work/${item.work_id}`} asChild>
            <Pressable
              accessibilityRole="link"
              accessibilityLabel={`${item.title}，${item.device}，${item.step}`}
              className={cn(touchRow, '-mx-1.5 flex-row items-start gap-2.5 rounded-control px-1.5 py-2.5 active:bg-surface-muted')}
            >
              <HandoffIcon item={item} />
              <View className="min-w-0 flex-1 gap-0.5">
                <View className="flex-row items-center justify-between gap-2">
                  <Text numberOfLines={1} className="min-w-0 flex-1 text-sm font-medium text-foreground">{item.title}</Text>
                  <HandoffClock since={item.since} active={item.active} />
                </View>
                <View className="flex-row items-center gap-1">
                  <Text numberOfLines={1} className="max-w-[40%] shrink text-sm text-secondary">{item.device}</Text>
                  <Text accessibilityElementsHidden importantForAccessibility="no" className="shrink-0 text-sm text-secondary">·</Text>
                  <BreathingText active={item.active} numberOfLines={1} containerClassName="flex-1" className="text-sm text-secondary">{item.step}</BreathingText>
                </View>
              </View>
              <Icon as={ChevronRight} className="mt-0.5 size-4 text-muted" />
            </Pressable>
          </Link>
        </View>
      ))}
      {hidden > 0 ? (
        <View className="border-t border-border">
          <Link href={`/b/${botId}/activity`} asChild>
            <Pressable
              accessibilityRole="link"
              accessibilityLabel={`还有 ${hidden} 项进行中，查看动态`}
              className={cn(touchRow, '-mx-1.5 flex-row items-center justify-between gap-2 rounded-control px-1.5 py-2 active:bg-surface-muted')}
            >
              <Text className="text-sm text-secondary">还有 {hidden} 项进行中</Text>
              <Icon as={ChevronRight} className="size-4 text-muted" />
            </Pressable>
          </Link>
        </View>
      ) : null}
      {!hideReassurance && handoffs.reassurance ? (
        <View className="border-t border-border py-2">
          <Text accessibilityLiveRegion="polite" className="text-xs text-secondary">{handoffs.reassurance}</Text>
        </View>
      ) : null}
    </Fade>
  )
}
