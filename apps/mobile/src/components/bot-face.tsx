import { useFocusEffect } from 'expo-router'
import { createContext, memo, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { AccessibilityInfo, AppState, View } from 'react-native'
import Animated, { useAnimatedProps, useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
import Svg, { Circle, Path } from 'react-native-svg'
import { useUniwind } from 'uniwind'
import { colors, faceOf, HALO, pose, thinkingDots, type Mood } from '@vibeface/client/avatar/face.ts'
import { ASLEEP, faceMotion, type Frame } from '@vibeface/client/avatar/motion.ts'
import { moodOf } from '@vibeface/client/avatar/mood.ts'
import { questionOpen } from '@vibeface/client/workspace/questions.ts'
import type { BotRecord } from '@vibeface/client/workspace/types.ts'
import type { useLive } from '@/data/live'
import type { Workspace } from '@/data/types'

const AnimatedPath = Animated.createAnimatedComponent(Path)
const AnimatedCircle = Animated.createAnimatedComponent(Circle)

/**
 * One JS-thread clock for every face on screen. face.ts is plain TypeScript shared with the web, not worklets, so each
 * frame is computed here and handed to the UI thread as a single shared value per face. It stops while the app is in
 * the background or the system asks for reduced motion.
 */
const ticks = new Set<(now: number) => void>()
let raf = 0
let active = AppState.currentState === 'active'
let reduced = false
const reducedListeners = new Set<(reduced: boolean) => void>()
function loop(now: number) {
  for (const tick of ticks) tick(now)
  raf = ticks.size && active && !reduced ? requestAnimationFrame(loop) : 0
}
function kick() {
  if (!raf && ticks.size && active && !reduced) raf = requestAnimationFrame(loop)
}
AppState.addEventListener('change', (state) => { active = state === 'active'; kick() })
const setReduced = (next: boolean) => { reduced = next; for (const listener of reducedListeners) listener(next); kick() }
void AccessibilityInfo.isReduceMotionEnabled().then(setReduced)
AccessibilityInfo.addEventListener('reduceMotionChanged', setReduced)

function useReduced() {
  const [value, setValue] = useState(reduced)
  useEffect(() => { reducedListeners.add(setValue); setValue(reduced); return () => { reducedListeners.delete(setValue) } }, [])
  return value
}

/** Faces inside a screen another screen covers stop drawing, as the web does for faces scrolled out of view. */
const Covered = createContext(false)
export function ScreenFaces({ children }: { children: ReactNode }) {
  const [covered, setCovered] = useState(false)
  useFocusEffect(useCallback(() => { setCovered(false); return () => setCovered(true) }, []))
  return <Covered.Provider value={covered}>{children}</Covered.Provider>
}

/** Who a face belongs to: its id gives what `avatar` leaves out. */
export type FaceBot = Pick<BotRecord, 'bot_id' | 'avatar'>

const THOUGHT_DOTS = thinkingDots(pose(faceOf(''), 'thinking', 0), 0)

type Palette = { awake: ReturnType<typeof colors>; asleep: ReturnType<typeof colors> }

function StaticBotFace({ botId, avatar, mood, size, palette }: { botId: string; avatar: FaceBot['avatar']; mood: Mood; size: number; palette: Palette }) {
  const look = avatar ? `${avatar.outline}:${avatar.eyes}:${avatar.hue}` : ''
  const f = useMemo(() => faceMotion(botId, mood, avatar).frame(null), [botId, look, mood])
  const ink = mood === 'asleep' ? palette.asleep.ink : palette.awake.ink
  const hasDots = f.dots[0] > 0 || f.dots[1] > 0 || f.dots[2] > 0
  return <View importantForAccessibility="no-hide-descendants" accessibilityElementsHidden style={{ width: size, height: size }}>
    <View style={{ position: 'absolute', inset: 0, transform: [{ translateX: f.dx * size / 100 }, { translateY: f.dy * size / 100 }, { rotate: `${f.rotate}deg` }, { scale: f.scale }] }}>
      <Svg viewBox="0 0 100 100" width={size} height={size}>
        {f.ringOpacity > 0 ? <Path d={f.ring} opacity={f.ringOpacity} fill="none" stroke={palette.awake.ring} strokeWidth={HALO.width} /> : null}
        <Path d={f.body} fill={f.grey >= 1 ? palette.asleep.base : palette.awake.base} />
        {f.grey > 0 && f.grey < 1 ? <Path d={f.body} opacity={f.grey} fill={palette.asleep.base} /> : null}
        <Path d={f.left} fill={ink} />
        <Path d={f.right} fill={ink} />
      </Svg>
    </View>
    {hasDots ? <Svg viewBox="0 0 100 100" width={size} height={size} style={{ position: 'absolute' }}>
      {THOUGHT_DOTS.map((dot, i) => <Circle key={i} opacity={f.dots[i]} cx={dot.x} cy={dot.y} r={dot.r} fill={palette.awake.thought} />)}
    </Svg> : null}
  </View>
}

function AnimatedBotFace({ botId, avatar, mood, size, palette }: { botId: string; avatar: FaceBot['avatar']; mood: Mood; size: number; palette: Palette }) {
  const look = avatar ? `${avatar.outline}:${avatar.eyes}:${avatar.hue}` : ''
  const motion = useMemo(() => faceMotion(botId, mood, avatar), [botId, look])
  const frame = useSharedValue<Frame>(useState(() => motion.frame(null))[0])

  useEffect(() => {
    const draw = (now: number | null) => { frame.value = motion.frame(now) }
    draw(performance.now())
    ticks.add(draw)
    kick()
    return () => { ticks.delete(draw) }
  }, [motion, frame])
  useEffect(() => {
    motion.follow(mood)
    if (!active) frame.value = motion.frame(null)
  }, [motion, mood, frame])

  const bodyStyle = useAnimatedStyle(() => {
    const f = frame.value
    return { transform: [{ translateX: f.dx * size / 100 }, { translateY: f.dy * size / 100 }, { rotate: `${f.rotate}deg` }, { scale: f.scale }] }
  })
  const bodyProps = useAnimatedProps(() => ({ d: frame.value.body }))
  const greyProps = useAnimatedProps(() => ({ d: frame.value.body, opacity: frame.value.grey }))
  const ringProps = useAnimatedProps(() => ({ d: frame.value.ring, opacity: frame.value.ringOpacity }))
  const leftProps = useAnimatedProps(() => ({ d: frame.value.left }))
  const rightProps = useAnimatedProps(() => ({ d: frame.value.right }))
  const dot0 = useAnimatedProps(() => ({ opacity: frame.value.dots[0] }))
  const dot1 = useAnimatedProps(() => ({ opacity: frame.value.dots[1] }))
  const dot2 = useAnimatedProps(() => ({ opacity: frame.value.dots[2] }))
  const ink = mood === 'asleep' ? palette.asleep.ink : palette.awake.ink

  return <View importantForAccessibility="no-hide-descendants" accessibilityElementsHidden style={{ width: size, height: size }}>
    <Animated.View style={[{ position: 'absolute', inset: 0 }, bodyStyle]}>
      <Svg viewBox="0 0 100 100" width={size} height={size}>
        <AnimatedPath animatedProps={ringProps} fill="none" stroke={palette.awake.ring} strokeWidth={HALO.width} />
        <AnimatedPath animatedProps={bodyProps} fill={palette.awake.base} />
        <AnimatedPath animatedProps={greyProps} fill={palette.asleep.base} />
        <AnimatedPath animatedProps={leftProps} fill={ink} />
        <AnimatedPath animatedProps={rightProps} fill={ink} />
      </Svg>
    </Animated.View>
    <Svg viewBox="0 0 100 100" width={size} height={size} style={{ position: 'absolute' }}>
      {[dot0, dot1, dot2].map((props, i) => <AnimatedCircle key={i} animatedProps={props} cx={THOUGHT_DOTS[i].x} cy={THOUGHT_DOTS[i].y} r={THOUGHT_DOTS[i].r} fill={palette.awake.thought} />)}
    </Svg>
  </View>
}

/** A bot's face, picked by its id and avatar and moving with its mood. Hidden from screen readers: the row says the mood. */
export const BotFace = memo(function BotFace({ bot, mood, size, still }: { bot: FaceBot; mood: Mood; size: number; still?: boolean }) {
  const { theme } = useUniwind()
  const dark = theme === 'dark'
  const { bot_id: botId, avatar } = bot
  const look = avatar ? `${avatar.outline}:${avatar.eyes}:${avatar.hue}` : ''
  const face = useMemo(() => faceOf(botId, avatar), [botId, look])
  const palette = useMemo(() => ({ awake: colors(face, dark, 1), asleep: colors(face, dark, ASLEEP) }), [face, dark])
  const reducedMotion = useReduced()
  const motionOff = useContext(Covered) || reducedMotion || still === true
  if (motionOff) return <StaticBotFace botId={botId} avatar={avatar} mood={mood} size={size} palette={palette} />
  return <AnimatedBotFace botId={botId} avatar={avatar} mood={mood} size={size} palette={palette} />
}, (prev, next) => prev.mood === next.mood
  && prev.size === next.size
  && prev.still === next.still
  && prev.bot.bot_id === next.bot.bot_id
  && prev.bot.avatar?.outline === next.bot.avatar?.outline
  && prev.bot.avatar?.eyes === next.bot.avatar?.eyes
  && prev.bot.avatar?.hue === next.bot.avatar?.hue)

/**
 * What a bot's face shows: the open chat knows whether a reply is streaming and whether its device is offline; any
 * other bot has only the list's busy state, read from the device serving the list.
 */
export function botMood(bot: BotRecord, workspace: Workspace, live: ReturnType<typeof useLive>): Mood {
  const chat = live?.conversationId === bot.conversation_id ? workspace.conversations[bot.conversation_id] : undefined
  const busy = !chat ? bot.busy : !chat.replying ? null : chat.messages.some((message) => message.state === 'streaming') ? 'replying' : 'thinking'
  const owner = live?.conversationId === bot.conversation_id ? live.data?.conversation?.owner : undefined
  return moodOf({
    busy,
    waiting: workspace.questions.some((question) => question.conversation_id === bot.conversation_id && questionOpen(question) && !(question.question_id in (live?.answered ?? {}))),
    offline: Boolean(owner) && live?.nodes.find((node) => node.device_id === owner)?.online === false,
  })
}
