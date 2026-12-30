import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { PopoverPanel } from '@/components/arc/popover'
import { Text } from '@/components/arc/text'
import { BotFace } from '@/components/bot-face'
import { cn } from '@/lib/utils'
import type { Mood } from '@vibeface/client/avatar/face.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { useRouter } from 'expo-router'
import { ArrowUp, Check, ChevronDown, CircleX, LoaderCircle, Sparkles, X } from 'lucide-react-native'
import { useState, type ReactNode, type Ref, type ComponentRef } from 'react'
import { Keyboard, Modal, Platform, Pressable, ScrollView, View, type TextInput } from 'react-native'
import { KeyboardAvoidingView } from 'react-native-keyboard-controller'
import { useReducedMotion } from 'react-native-reanimated'
import { useSafeAreaInsets } from 'react-native-safe-area-context'

export function ChatLayout({ children }: { children: ReactNode }) {
  return (
    <KeyboardAvoidingView style={{ flex: 1 }} automaticOffset behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
      {children}
    </KeyboardAvoidingView>
  )
}

export function LocalFace({ large = false }: { large?: boolean }) {
  return (
    <View className={cn('items-center justify-center rounded-pill bg-surface-muted', large ? 'size-12' : 'size-7')}>
      <Icon as={Sparkles} className={large ? 'size-6' : 'size-4'} />
    </View>
  )
}

export function ConversationTitle({ name, botId, mood = 'idle' }: { name: string; botId?: string; mood?: Mood }) {
  const router = useRouter()
  const { state } = useBots()
  const [open, setOpen] = useState(false)
  const insets = useSafeAreaInsets()
  const reduced = useReducedMotion()

  function choose(id?: string) {
    setOpen(false)
    if (id === botId) return
    router.replace(id ? { pathname: '/bot/[botId]', params: { botId: id } } : '/chat')
  }

  return (
    <>
      <Pressable accessibilityRole="button" accessibilityLabel={name + '，切换对话'}
        onPress={() => { Keyboard.dismiss(); setOpen(true) }}
        className="min-h-12 max-w-full flex-row items-center gap-1.5 rounded-pill px-1 active:bg-surface-muted">
        {botId ? <BotFace bot={{ bot_id: botId, avatar: null }} mood={mood} size={28} /> : <LocalFace />}
        <Text numberOfLines={1} className="shrink font-medium">{name}</Text>
        <Icon as={ChevronDown} className="size-4 text-secondary" />
      </Pressable>
      <Modal transparent visible={open} animationType={reduced ? 'none' : 'fade'} onRequestClose={() => setOpen(false)}>
        <View className="flex-1 justify-end bg-foreground/20 px-3" style={{ paddingBottom: insets.bottom + 8 }}>
          <Pressable className="absolute inset-0" accessibilityRole="button" accessibilityLabel="关闭" onPress={() => setOpen(false)} />
          <PopoverPanel className="max-h-[75%] w-full max-w-3xl self-center">
            <View className="flex-row items-center justify-between ps-3">
              <Text role="heading" className="font-medium">切换对话</Text>
              <Button iconOnly variant="ghost" accessibilityLabel="关闭列表" onPress={() => setOpen(false)}><Icon as={X} /></Button>
            </View>
            <ScrollView bounces={false}>
              {state.bots.map(bot => (
                <Pressable key={bot.bot_id} accessibilityRole="button" accessibilityState={{ selected: bot.bot_id === botId }}
                  className="min-h-14 flex-row items-center gap-3 rounded-control px-3 active:bg-surface-muted"
                  onPress={() => choose(bot.bot_id)}>
                  <BotFace bot={{ bot_id: bot.bot_id, avatar: null }} mood="idle" size={32} still />
                  <Text numberOfLines={1} className="flex-1">{bot.name}</Text>
                  {bot.bot_id === botId ? <Icon as={Check} /> : null}
                </Pressable>
              ))}
            </ScrollView>
            <Pressable accessibilityRole="button" accessibilityState={{ selected: !botId }} onPress={() => choose()}
              className="min-h-14 flex-row items-center gap-3 border-t border-border-subtle px-3 active:bg-surface-muted">
              <LocalFace /><Text className="flex-1">本地助手</Text>{!botId ? <Icon as={Check} /> : null}
            </Pressable>
          </PopoverPanel>
        </View>
      </Modal>
    </>
  )
}

export function ChatMessageRow({ role, content, avatar, time }: {
  role: 'user' | 'assistant' | 'error'
  content: string
  avatar?: ReactNode
  time?: string
}) {
  const mine = role === 'user'
  const error = role === 'error'
  return (
    <View className={cn('flex-row items-start gap-2', mine && 'justify-end')}>
      {!mine ? avatar : null}
      <View className={cn('max-w-[85%] gap-1', mine ? 'items-end' : 'items-start')}>
        <View className={cn('gap-1 rounded-panel px-4 py-3', mine ? 'rounded-br-control bg-foreground' : 'rounded-bl-control bg-surface-muted',
          error && 'border border-danger-border bg-danger-subtle')}>
          {error ? <View className="flex-row items-center gap-1.5">
            <Icon as={CircleX} className="size-4 text-danger" /><Text className="text-sm font-medium text-danger">回复异常</Text>
          </View> : null}
          <Text selectable className={cn('text-base leading-6', mine && 'text-background', error && 'text-danger')}>{content}</Text>
        </View>
        {time ? <Text className="px-1 text-xs text-muted" style={{ fontVariant: ['tabular-nums'] }}>{time}</Text> : null}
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
