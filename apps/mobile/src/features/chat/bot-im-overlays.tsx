import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { PopoverPanel } from '@/components/arc/popover'
import { Text } from '@/components/arc/text'
import {
  previewText,
  resolvePinnedMessage,
  type PinnedMessageRecord,
} from '@/features/chat/bot-im-pins'
import { listTime } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { BotMessage, BotMessageRole } from '@vibeface/client/bots.ts'
import {
  Copy,
  FileText,
  List,
  LoaderCircle,
  Pin,
  PinOff,
  Quote,
  Share2,
  X,
  type LucideIcon,
} from 'lucide-react-native'
import { Modal, Pressable, ScrollView, View } from 'react-native'
import { useReducedMotion } from 'react-native-reanimated'
import { useSafeAreaInsets } from 'react-native-safe-area-context'

function roleLabel(role: BotMessageRole, botName: string): string {
  if (role === 'user') return '你'
  if (role === 'error') return '回复异常'
  return botName || 'Bot'
}

function ActionRow({
  icon,
  label,
  detail,
  disabled,
  onPress,
}: {
  icon: LucideIcon
  label: string
  detail?: string
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={detail ? `${label}，${detail}` : label}
      accessibilityState={{ disabled: Boolean(disabled) }}
      disabled={disabled}
      onPress={onPress}
      className={cn(
        'min-h-12 flex-row items-center gap-3 rounded-control px-3 py-2.5',
        disabled ? 'opacity-50' : 'active:bg-surface-muted',
      )}
    >
      <Icon as={icon} className="size-5 text-foreground" />
      <View className="min-w-0 flex-1 gap-0.5">
        <Text className="text-base font-medium text-foreground">{label}</Text>
        {detail ? <Text className="text-xs text-secondary">{detail}</Text> : null}
      </View>
    </Pressable>
  )
}

export function PinnedStrip({
  pins,
  activeIndex,
  messages,
  locatingKey,
  now,
  onPressActive,
  onOpenList,
}: {
  pins: readonly PinnedMessageRecord[]
  activeIndex: number
  messages: readonly BotMessage[]
  locatingKey: string | null
  now: number
  onPressActive: (pin: PinnedMessageRecord) => void
  onOpenList: () => void
}) {
  if (pins.length === 0) return null
  const pending = pins.findIndex(pin => pin.key === locatingKey)
  const safeIndex = pending >= 0 ? pending : activeIndex % pins.length
  const activePin = pins[safeIndex]
  const resolved = resolvePinnedMessage(activePin, messages)
  const locating = locatingKey === activePin.key
  const preview = locating
    ? '正在查找，点此取消'
    : resolved
      ? previewText(resolved.content, 120)
      : `历史消息（${listTime(activePin.createdAtMs, now)}）· 点击定位`
  const countLabel = pins.length > 1 ? `置顶 ${safeIndex + 1}/${pins.length}` : '置顶消息'

  return (
    <View className="border-b border-border-subtle bg-surface px-3 py-1">
      <View className="w-full max-w-3xl flex-row items-center gap-1 self-center">
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`${countLabel}：${preview}`}
          accessibilityHint={locating ? '取消查找' : pins.length > 1 ? '点击跳转到这条置顶消息并切换下一条' : '点击跳转到这条置顶消息'}
          onPress={() => onPressActive(activePin)}
          className="min-h-12 min-w-0 flex-1 flex-row items-center gap-2 rounded-control px-2 py-1.5 active:bg-surface-muted"
        >
          <Icon as={locating ? LoaderCircle : Pin} className="size-4 shrink-0 text-secondary" />
          <View className="min-w-0 flex-1">
            <View className="flex-row items-center gap-1.5">
              <Text className="text-xs font-medium text-secondary" style={{ fontVariant: ['tabular-nums'] }}>
                {countLabel}
              </Text>
              <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-foreground">
                {preview}
              </Text>
            </View>
          </View>
        </Pressable>
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          accessibilityLabel={`查看全部 ${pins.length} 条置顶消息`}
          onPress={onOpenList}
        >
          <Icon as={List} className="size-4" />
        </Button>
      </View>
    </View>
  )
}

export function PinnedMessagesModal({
  visible,
  pins,
  messages,
  botName,
  locatingKey,
  now,
  onSelect,
  onUnpin,
  onClose,
}: {
  visible: boolean
  pins: readonly PinnedMessageRecord[]
  messages: readonly BotMessage[]
  botName: string
  locatingKey: string | null
  now: number
  onSelect: (pin: PinnedMessageRecord) => void
  onUnpin: (pinKey: string) => void
  onClose: () => void
}) {
  const insets = useSafeAreaInsets()
  const reduced = useReducedMotion()

  return (
    <Modal
      transparent
      visible={visible}
      animationType={reduced ? 'none' : 'fade'}
      onRequestClose={onClose}
    >
      <View className="flex-1 justify-end bg-foreground/20 px-3" style={{ paddingBottom: insets.bottom + 8, paddingTop: insets.top + 8 }}>
        <Pressable
          className="absolute inset-0"
          accessibilityRole="button"
          accessibilityLabel="关闭置顶消息列表"
          onPress={onClose}
        />
        <PopoverPanel className="max-h-[75%] w-full max-w-3xl self-center gap-1">
          <View className="flex-row items-center justify-between ps-3">
            <Text role="heading" className="font-medium" style={{ fontVariant: ['tabular-nums'] }}>
              置顶消息（{pins.length}）
            </Text>
            <Button iconOnly variant="ghost" accessibilityLabel="关闭置顶消息列表" onPress={onClose}>
              <Icon as={X} />
            </Button>
          </View>
          {pins.length === 0 ? (
            <View className="px-3 py-6">
              <Text className="text-center text-sm text-secondary">暂无置顶消息</Text>
            </View>
          ) : (
            <ScrollView bounces={false}>
              {pins.map((pin) => {
                const resolved = resolvePinnedMessage(pin, messages)
                const locating = locatingKey === pin.key
                const sender = roleLabel(pin.role, botName)
                const timeText = listTime(pin.createdAtMs, now)
                const body = locating
                  ? '正在查找历史消息…'
                  : resolved
                    ? previewText(resolved.content, 160)
                    : '未加载的历史消息 · 点击定位'
                return (
                  <View
                    key={pin.key}
                    className="flex-row items-center gap-1 border-t border-border-subtle py-1"
                  >
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`${sender}，${timeText}，${body}`}
                      accessibilityHint="点击定位到这条消息"
                      onPress={() => onSelect(pin)}
                      className="min-h-14 min-w-0 flex-1 justify-center gap-0.5 rounded-control px-3 py-2 active:bg-surface-muted"
                    >
                      <View className="flex-row items-center gap-2">
                        <Text numberOfLines={1} className="shrink text-xs font-medium text-secondary">{sender}</Text>
                        <Text className="text-xs text-muted" style={{ fontVariant: ['tabular-nums'] }}>
                          {timeText}
                        </Text>
                      </View>
                      <Text numberOfLines={2} className="text-sm leading-5 text-foreground">
                        {body}
                      </Text>
                    </Pressable>
                    <Button
                      variant="ghost"
                      size="sm"
                      iconOnly
                      accessibilityLabel={`取消置顶${sender}的消息`}
                      onPress={() => onUnpin(pin.key)}
                    >
                      <Icon as={PinOff} className="size-4 text-secondary" />
                    </Button>
                  </View>
                )
              })}
            </ScrollView>
          )}
        </PopoverPanel>
      </View>
    </Modal>
  )
}

export function MessageActionSheet({
  message, selecting,
  botName,
  pinned,
  canPin,
  canQuote,
  quoteDisabledReason,
  timeLabel,
  onClose,
  onCopy,
  onSelectText,
  onQuote,
  onTogglePin,
  onShare,
}: {
  selecting: boolean
  message: BotMessage | null
  botName: string
  pinned: boolean
  canPin: boolean
  canQuote: boolean
  quoteDisabledReason?: string
  timeLabel?: string
  onClose: () => void
  onCopy: (message: BotMessage) => void
  onSelectText: (message: BotMessage) => void
  onQuote: (message: BotMessage) => void
  onTogglePin: (message: BotMessage) => void
  onShare: (message: BotMessage) => void
}) {
  const insets = useSafeAreaInsets()
  const reduced = useReducedMotion()
  if (!message) return null
  const sender = roleLabel(message.role, botName)
  const canShare = message.content.trim().length > 0

  return (
    <Modal
      transparent
      visible
      animationType={reduced ? 'none' : 'fade'}
      onRequestClose={onClose}
    >
      <View className="flex-1 justify-end bg-foreground/20 px-3" style={{ paddingBottom: insets.bottom + 8, paddingTop: insets.top + 8 }}>
        <Pressable
          className="absolute inset-0"
          accessibilityRole="button"
          accessibilityLabel="关闭消息操作"
          onPress={onClose}
        />
        <PopoverPanel className="max-h-[80%] w-full max-w-3xl self-center gap-1">
          <View className="flex-row items-center justify-between ps-3">
            <View className="min-w-0 flex-1 flex-row items-center gap-2">
              <Text role="heading" numberOfLines={1} className="shrink font-medium">
                {selecting ? '选择文本' : sender}
              </Text>
              {timeLabel ? (
                <Text className="text-xs text-muted" style={{ fontVariant: ['tabular-nums'] }}>
                  {timeLabel}
                </Text>
              ) : null}
            </View>
            <Button iconOnly variant="ghost" accessibilityLabel="关闭消息操作" onPress={onClose}>
              <Icon as={X} />
            </Button>
          </View>

          {selecting ? (
            <>
              <ScrollView className="px-3" contentContainerClassName="py-2">
                <Text selectable className="text-base leading-6">{message.content}</Text>
              </ScrollView>
              <View className="flex-row items-center gap-2 border-t border-border-subtle px-2 pt-2">
                <Text className="min-w-0 flex-1 text-xs text-secondary">长按文字可选择部分内容</Text>
                <Button variant="secondary" size="sm" onPress={() => onCopy(message)}>
                  <Icon as={Copy} /><Text>复制全部</Text>
                </Button>
              </View>
            </>
          ) : (
            <ScrollView bounces={false}>
              <View className="mx-2 mb-1 rounded-control bg-surface-muted px-3 py-2.5">
                <Text numberOfLines={3} className="text-sm leading-5 text-secondary">{message.content}</Text>
              </View>
              <ActionRow icon={Quote} label="引用到输入框" detail={quoteDisabledReason}
                disabled={!canQuote} onPress={() => onQuote(message)} />
              <ActionRow icon={Copy} label="复制" onPress={() => onCopy(message)} />
              <ActionRow icon={FileText} label="选择文本" onPress={() => onSelectText(message)} />
              <ActionRow icon={pinned ? PinOff : Pin} label={pinned ? '取消置顶' : '置顶消息'}
                detail={!canPin ? '这条消息暂不可置顶' : undefined}
                disabled={!canPin} onPress={() => onTogglePin(message)} />
              {canShare ? <ActionRow icon={Share2} label="分享" onPress={() => onShare(message)} /> : null}
            </ScrollView>
          )}
        </PopoverPanel>
      </View>
    </Modal>
  )
}
