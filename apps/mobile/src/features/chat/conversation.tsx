import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { PopoverPanel } from '@/components/arc/popover'
import { Segmented } from '@/components/arc/segmented'
import { Text } from '@/components/arc/text'
import { BotFace } from '@/components/bot-face'
import { cn } from '@/lib/utils'
import type { Mood } from '@vibeface/client/avatar/face.ts'
import { replyModeStatusText } from '@/features/bots/bot-settings-state'
import { nodeCanReply, phoneReplies, replyModeOf, type PhoneModel, type ReplyMode } from '@vibeface/client/bot-history.ts'
import { usePhoneBots } from '@/features/bots/phone-context'
import { loadAssistantKey } from '@/platform/assistant-key'
import { BOT_AGENT_LABELS, isBotAgent } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { useRouter } from 'expo-router'
import { KeyRound, ArrowUp, Check, ChevronDown, CircleX, LoaderCircle, Pin, X } from 'lucide-react-native'
import { useState, type ReactNode, type Ref, type ComponentRef } from 'react'
import { Alert, Keyboard, Modal, Pressable, ScrollView, View, type AccessibilityActionEvent, type AccessibilityActionInfo, type TextInput } from 'react-native'
import { KeyboardAvoidingView } from 'react-native-keyboard-controller'
import { useReducedMotion } from 'react-native-reanimated'
import { useSafeAreaInsets } from 'react-native-safe-area-context'

const REPLY_MODE_OPTIONS: readonly { value: ReplyMode; label: string }[] = [
  { value: 'auto', label: '自动' },
  { value: 'node', label: '仅节点' },
  { value: 'phone', label: '仅手机 API' },
]

export async function requestPhoneModeConsent(options: {
  botName: string
  mode: 'auto' | 'phone'
  onConfigure: (mode: 'auto' | 'phone') => void
  onConfirm: (model: PhoneModel) => void
}) {
  const saved = await loadAssistantKey().catch(() => null)
  if (!saved) {
    Alert.alert('先设置手机 API', '填写服务地址、模型和 API Key，保存后即可继续。', [
      { text: '取消', style: 'cancel' },
      { text: '去设置', onPress: () => options.onConfigure(options.mode) },
    ])
    return
  }
  const { apiBaseUrl, apiModel } = saved
  Alert.alert(
    options.mode === 'auto' ? '节点无法回复时用手机？' : '让手机直接回复？',
    options.botName + ' 的名称、指令、记忆、项目背景和最近对话将发给 ' + new URL(apiBaseUrl).host + '（' + apiModel + '）。问答会同步到你的其他设备，密钥只留在本机。',
    [
      { text: '取消', style: 'cancel' },
      { text: options.mode === 'auto' ? '允许自动切换' : '使用手机 API', onPress: () => options.onConfirm({ apiBaseUrl, apiModel }) },
    ],
  )
}

// KeyboardProvider turns off Android's own window resize, so both platforms need the padding.
// It covers only the overlap with the keyboard, which already excludes the safe area below this view.
export function ChatLayout({ children }: { children: ReactNode }) {
  return (
    <KeyboardAvoidingView style={{ flex: 1 }} automaticOffset behavior="padding">
      {children}
    </KeyboardAvoidingView>
  )
}

export function ConversationTitle({ name, botId, mood = 'idle' }: { name: string; botId: string; mood?: Mood }) {
  const router = useRouter()
  const { state } = useBots()
  const phone = usePhoneBots()
  const bots = phone?.history.list(state.bots) ?? state.bots
  const bot = bots.find(item => item.bot_id === botId)
  const local = phone?.history.view(botId, state.threads[botId]?.thread)
  const composer = state.composers[botId]
  const locked = Boolean(local?.unsaved || local?.busy || composer?.uncertain || composer?.sending || composer?.reconciling || composer?.intent === 'ticket')
  const agent = bot && isBotAgent(bot.agent) ? BOT_AGENT_LABELS[bot.agent] : bot?.agent
  const mode = replyModeOf(local)
  const usingPhone = !composer?.uncertain && !composer?.sending && !composer?.reconciling &&
    composer?.intent !== 'ticket' && phoneReplies(local, nodeCanReply(state.connected, state.nodes, bot?.agent))
  const driver = usingPhone && local?.model ? '手机 · ' + local.model.apiModel : '节点 · ' + (agent ?? '节点服务')
  const statusText = replyModeStatusText({
    mode,
    usingPhone,
    connected: state.connected,
    locked,
    unsaved: Boolean(local?.unsaved),
    busy: Boolean(local?.busy),
    sending: Boolean(composer?.sending),
    reconciling: Boolean(composer?.reconciling),
    uncertain: Boolean(composer?.uncertain),
    ticketMode: composer?.intent === 'ticket',
    pendingPhoneSync: Boolean(local?.pending),
  })
  const [open, setOpen] = useState(false)
  const insets = useSafeAreaInsets()
  const reduced = useReducedMotion()

  function choose(id: string) {
    setOpen(false)
    if (id !== botId) router.replace({ pathname: '/bot/[botId]', params: { botId: id } })
  }

  function setDriver(nextMode: ReplyMode, model = local?.model) {
    if (!phone || locked) return
    if (!phone.history.choose(botId, nextMode === 'node' ? undefined : model, nextMode === 'phone' ? 'phone' : 'auto')) {
      Alert.alert('切换失败', '无法保存回复方式，请检查手机存储。')
      return
    }
    setOpen(false)
  }

  function configure(nextMode?: 'auto' | 'phone') {
    setOpen(false)
    router.push({ pathname: '/phone-api', params: nextMode ? { botId, mode: nextMode } : {} })
  }

  async function choosePhone(nextMode: 'auto' | 'phone') {
    if (!phone || locked) return
    await requestPhoneModeConsent({
      botName: name,
      mode: nextMode,
      onConfigure: (m) => configure(m),
      onConfirm: (model) => setDriver(nextMode, model),
    })
  }

  function handleModeChange(nextMode: ReplyMode) {
    if (!phone || locked) return
    if (nextMode === 'node') {
      setDriver('node')
      return
    }
    void choosePhone(nextMode)
  }

  return (
    <>
      <Pressable accessibilityRole="button" accessibilityLabel={name + '，' + driver + '，切换回复方式或对话'}
        onPress={() => { Keyboard.dismiss(); setOpen(true) }}
        className="min-h-12 max-w-full flex-row items-center gap-1.5 rounded-pill px-1 active:bg-surface-muted">
        <BotFace bot={{ bot_id: botId, avatar: null }} mood={mood} size={28} />
        <View className="min-w-0 shrink items-center">
          <Text numberOfLines={1} className="font-medium">{name}</Text>
          {phone ? <Text numberOfLines={1} className="max-w-44 text-xs text-secondary">{driver}</Text> : null}
        </View>
        <Icon as={ChevronDown} className="size-4 text-secondary" />
      </Pressable>
      <Modal transparent visible={open} animationType={reduced ? 'none' : 'fade'} onRequestClose={() => setOpen(false)}>
        <View className="flex-1 justify-end bg-foreground/20 px-3" style={{ paddingBottom: insets.bottom + 8 }}>
          <Pressable className="absolute inset-0" accessibilityRole="button" accessibilityLabel="关闭" onPress={() => setOpen(false)} />
          <PopoverPanel className="max-h-[75%] w-full max-w-3xl self-center">
            <View className="flex-row items-center justify-between ps-3">
              <Text role="heading" numberOfLines={1} className="flex-1 font-medium">{phone ? name + ' 的回复方式' : '切换对话'}</Text>
              <Button iconOnly variant="ghost" accessibilityLabel="关闭列表" onPress={() => setOpen(false)}><Icon as={X} /></Button>
            </View>
            <ScrollView bounces={false}>
              {phone ? (
                <View className="mb-2 gap-3 border-b border-border-subtle px-3 pb-3 pt-1">
                  <View className="flex-row items-center justify-between gap-2">
                    <View className="min-w-0 flex-1 gap-0.5">
                      <Text className="text-xs text-secondary">当前回复</Text>
                      <Text numberOfLines={1} className="text-base font-medium text-foreground">{driver}</Text>
                    </View>
                    <Button variant="ghost" size="sm" accessibilityLabel="手机 API 设置" onPress={() => configure()}>
                      <Icon as={KeyRound} className="size-4" />
                      <Text>手机 API</Text>
                    </Button>
                  </View>
                  <Segmented options={REPLY_MODE_OPTIONS} value={mode} onChange={handleModeChange} disabled={locked} />
                  <Text role="status" className="text-sm text-secondary">{statusText}</Text>
                  {mode === 'node' && local?.pending ? (
                    <Button variant="secondary" size="sm" className="self-start" disabled={locked} onPress={() => void choosePhone('phone')}>
                      <Text>改用手机 API 继续</Text>
                    </Button>
                  ) : null}
                  <Text role="heading" className="pt-1 font-medium">切换对话</Text>
                </View>
              ) : null}
              {bots.map(bot => (
                <Pressable key={bot.bot_id} accessibilityRole="button" accessibilityState={{ selected: bot.bot_id === botId }}
                  className="min-h-14 flex-row items-center gap-3 rounded-control px-3 active:bg-surface-muted"
                  onPress={() => choose(bot.bot_id)}>
                  <BotFace bot={{ bot_id: bot.bot_id, avatar: null }} mood="idle" size={32} still />
                  <Text numberOfLines={1} className="flex-1">{bot.name}</Text>
                  {bot.bot_id === botId ? <Icon as={Check} /> : null}
                </Pressable>
              ))}
            </ScrollView>
          </PopoverPanel>
        </View>
      </Modal>
    </>
  )
}

export function ChatMessageRow({
  role,
  content,
  avatar,
  time,
  pinned = false,
  highlighted = false,
  onLongPress,
  accessibilityLabel,
  accessibilityActions,
  onAccessibilityAction,
}: {
  role: 'user' | 'assistant' | 'error'
  content: string
  avatar?: ReactNode
  time?: string
  pinned?: boolean
  highlighted?: boolean
  onLongPress: () => void
  accessibilityLabel?: string
  accessibilityActions?: readonly AccessibilityActionInfo[]
  onAccessibilityAction?: (event: AccessibilityActionEvent) => void
}) {
  const mine = role === 'user'
  const error = role === 'error'
  return (
    <View className={cn('flex-row items-start gap-2', mine && 'justify-end')}>
      {!mine ? avatar : null}
      <View className={cn('max-w-[85%] gap-1', mine ? 'items-end' : 'items-start')}>
        <Pressable
          onLongPress={onLongPress}
          delayLongPress={320}
          accessibilityRole="button"
          accessibilityLabel={accessibilityLabel ?? content}
          accessibilityHint="长按打开消息操作菜单"
          accessibilityActions={accessibilityActions}
          onAccessibilityAction={onAccessibilityAction}
          className={cn('min-h-12 min-w-12 justify-center gap-1 rounded-panel border border-transparent px-4 py-3 active:opacity-90',
            mine ? 'rounded-br-control bg-foreground' : 'rounded-bl-control bg-surface-muted',
            error && 'border-danger-border bg-danger-subtle',
            highlighted && 'border-accent bg-accent-subtle')}
        >
          {error ? <View className="flex-row items-center gap-1.5">
            <Icon as={CircleX} className="size-4 text-danger" /><Text className="text-sm font-medium text-danger">回复异常</Text>
          </View> : null}
          <Text className={cn('text-base leading-6', mine && !highlighted && 'text-background', error && 'text-danger')}>{content}</Text>
        </Pressable>
        {time || pinned ? (
          <View className="flex-row items-center gap-1.5 px-1">
            {pinned ? <Icon as={Pin} className="size-3 text-secondary" /> : null}
            {time ? (
              <Text className="text-xs text-muted" style={{ fontVariant: ['tabular-nums'] }}>
                {time}
              </Text>
            ) : null}
          </View>
        ) : null}
      </View>
    </View>
  )
}

export function ChatComposer({ value, onChangeText, placeholder, locked, canSend, sending, onSend, inputRef, inputLabel = '消息内容', sendLabel = '发送', leading, banner }: {
  value: string
  onChangeText: (value: string) => void
  placeholder: string
  locked: boolean
  canSend: boolean
  sending: boolean
  onSend: () => void
  inputRef?: Ref<ComponentRef<typeof TextInput>>
  inputLabel?: string
  sendLabel?: string
  leading?: ReactNode
  banner?: ReactNode
}) {
  const [focused, setFocused] = useState(false)
  return (
    <View className={cn('gap-1 rounded-panel border bg-surface p-1', focused ? 'border-strong' : 'border-border')}>
      {banner}
      <View className="flex-row items-end">
        {leading}
        <Input ref={inputRef} multiline maxFontSizeMultiplier={2} textAlignVertical="center" accessibilityLabel={inputLabel}
          placeholder={placeholder} value={value} onChangeText={onChangeText} editable={!locked}
          onFocus={() => setFocused(true)} onBlur={() => setFocused(false)}
          className={cn('max-h-36 min-h-11 flex-1 border-0 bg-transparent py-2.5 text-base leading-6', leading ? 'px-1' : 'px-3')} />
        <Button iconOnly size="sm" className="rounded-pill" accessibilityLabel={sending ? '发送中' : sendLabel}
          accessibilityState={{ busy: sending }} disabled={!canSend} onPress={onSend}>
          <Icon as={sending ? LoaderCircle : ArrowUp} className="size-5" />
        </Button>
      </View>
    </View>
  )
}
