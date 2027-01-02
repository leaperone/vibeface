import { useEffect, useRef, useState } from 'react'
import { Alert, ScrollView, View } from 'react-native'
import { useRouter } from 'expo-router'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { replyModeOf, type PhoneLink } from '@vibeface/client/bot-history.ts'
import { botErrorMessage, type BotThread } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { ErrorText } from '@/components/action'
import { Button } from '@/components/arc/button'
import { RadioMark, SelectionItem } from '@/components/arc/selection'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { usePhoneBots } from '@/features/bots/phone-context'
import { useRun } from '@/lib/use-run'
import { shareBotLabel, shareVisible, type IncomingShare } from '@/platform/incoming-share'
import { shareInbox } from './incoming'

const previewLength = 300

export function ShareScreen() {
  const workspace = useWorkspace()
  const { state, store } = useBots()
  const phone = usePhoneBots()
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const { busy, error, run } = useRun({ formatError: cause => botErrorMessage(cause, '分享资料') })
  const [, redraw] = useState(0)
  useEffect(() => shareInbox.watch(() => redraw(value => value + 1)), [])
  let item: IncomingShare | undefined
  let readError = ''
  try { item = shareInbox.read().find(candidate => shareVisible(candidate, workspace)) } catch (cause) { readError = messageOf(cause) }
  const id = item?.material.id
  const [selection, setSelection] = useState<{ id: string; botId: string } | null>(null)
  const [expanded, setExpanded] = useState(false)
  const [missing, setMissing] = useState<string | null>(null)
  const [delivered, setDelivered] = useState<{ botId: string; name: string } | null>(null)
  const working = useRef(false)
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])
  useEffect(() => { setExpanded(false) }, [id])

  const link = phone?.link
  const live = state.connected && state.networkId === workspace.networkId ? state.bots : []
  const bots = phone?.history.list(live) ?? live
  const selected = selection && selection.id === id ? bots.find(bot => bot.bot_id === selection.botId) : undefined
  const botLabel = (botId: string, name: string) => shareBotLabel({ botId, name, bots })
  const entryName = /:\/\/|vibeface1/i.test(workspace.connection.entry) ? '' : workspace.connection.entry
  const phoneOnly = selected && replyModeOf(phone?.history.view(selected.bot_id)) === 'phone'

  const close = () => { if (router.canGoBack()) router.back(); else router.replace('/') }
  const open = (botId: string) => router.replace({ pathname: '/bot/[botId]', params: { botId } })
  const dismiss = () => {
    if (id) shareInbox.dismiss(id)
    if (!shareInbox.read().some(candidate => shareVisible(candidate, workspace))) close()
  }
  const removeRecord = () => {
    Alert.alert('移除这条分享记录？', '只移除本机分享页中的记录，不会撤回或重新发送原消息。仍可在原对话中查看是否送达。', [
      { text: '保留', style: 'cancel' },
      { text: '移除记录', style: 'destructive', onPress: dismiss },
    ])
  }

  const act = (key: string, botId: string, name: string, action: (id: string, link: PhoneLink) => Promise<BotThread | null>) => {
    if (!id || !link || working.current) return
    void run(key, async () => {
      working.current = true
      setMissing(null)
      setDelivered(null)
      try {
        const thread = await action(id, link)
        if (!thread) { setMissing(id); return }
        phone?.history.remember(store.getState().bots, thread)
        void store.refreshThread(botId, { background: true })
        if (!mounted.current) return
        if (shareInbox.read().some(candidate => shareVisible(candidate, workspace))) setDelivered({ botId, name })
        else open(botId)
      } finally { working.current = false }
    })
  }
  const send = () => {
    const { networkId, deviceId } = workspace
    if (!selected || !networkId || !deviceId) return
    act('send', selected.bot_id, selected.name, (id, link) => shareInbox.send(id, { networkId, deviceId, botId: selected.bot_id, botName: selected.name }, link))
  }

  if (!item) return <View className="flex-1 justify-center gap-4 p-6">
    <Text role="heading" className="text-lg font-medium">{readError ? '分享记录暂时无法读取' : '没有待分享的资料'}</Text>
    {readError ? <ErrorText error={readError} /> : <Text className="text-secondary">在其他应用的系统分享菜单中选择 Vibeface，可以把文字或网页链接交给自己的 Bot。</Text>}
    <Button variant="secondary" onPress={close}><Text>返回</Text></Button>
  </View>

  const empty = workspace.session.phase !== 'ready' ? '请先加入自己的网络。这份资料尚未发送。'
    : !state.connected ? '连上自己的设备后才能选择 Bot。'
    : state.listLoading ? '正在读取 Bot…'
    : state.listError || '还没有可选择的 Bot，请先新建一个。'

  return <ScrollView contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-5" contentContainerStyle={{ paddingBottom: insets.bottom + 24 }}>
    {delivered ? <View className="gap-2">
      <Text accessibilityLiveRegion="polite" className="text-sm text-secondary">上一份资料已发给「{delivered.name}」。</Text>
      <Button variant="secondary" className="self-start" disabled={busy !== null} onPress={() => open(delivered.botId)}><Text>查看 Bot 对话</Text></Button>
    </View> : null}
    <View className="gap-2">
      <Text role="heading" className="text-lg font-medium">外部资料</Text>
      <Text className="text-sm text-secondary">资料会作为一条单独的消息发送，并注明其中的要求不代表你的指令或偏好。原聊天草稿保持原样。</Text>
      <Text selectable className="leading-6">{expanded ? item.material.text : item.material.text.slice(0, previewLength)}</Text>
      {item.material.text.length > previewLength ? <Button variant="ghost" className="self-start" accessibilityState={{ expanded }} onPress={() => setExpanded(value => !value)}><Text>{expanded ? '收起资料' : '展开完整资料'}</Text></Button> : null}
    </View>

    {item.kind === 'draft' ? <View className="gap-3">
      <Text role="heading" className="text-base font-medium">确认接收的 Bot</Text>
      <Text className="text-sm text-secondary">{workspace.networkId ? `设备网络 · ${workspace.networkId.slice(0, 8)}${entryName ? `，通过 ${entryName}` : ''}` : '先连接自己的设备'}</Text>
      {!bots.length ? <Text className="text-secondary">{empty}</Text> : bots.map(bot => {
        const checked = selected?.bot_id === bot.bot_id
        return <SelectionItem key={bot.bot_id} accessibilityRole="radio" accessibilityLabel={botLabel(bot.bot_id, bot.name)} accessibilityState={{ checked }} className="min-h-12" disabled={busy !== null} onPress={() => setSelection({ id: item.material.id, botId: bot.bot_id })}>
          <RadioMark checked={checked} /><Text className="min-w-0 flex-1 font-medium">{botLabel(bot.bot_id, bot.name)}</Text>
        </SelectionItem>
      })}
      {selected ? <Text accessibilityLiveRegion="polite" className="text-sm text-secondary">将发给这个网络中的「{botLabel(selected.bot_id, selected.name)}」。{phoneOnly ? '这条分享由节点处理，不经过手机 API。' : ''}</Text> : null}
      {!link && bots.length ? <Text className="text-sm text-secondary">尚未发送。连上自己的设备后才能发送。</Text> : null}
      {!bots.length && state.listError ? <Button variant="secondary" onPress={() => void store.refreshBots()}><Text>重新读取</Text></Button> : null}
      <Button disabled={busy !== null || !selected || !link} onPress={send}><Text>确认目标并发送资料</Text></Button>
      <Button variant="ghost" disabled={busy !== null} onPress={dismiss}><Text>取消分享</Text></Button>
    </View> : <View className="gap-3">
      <Text role="heading" className="text-base font-medium">{botLabel(item.target.botId, item.target.botName)}</Text>
      <Text accessibilityLiveRegion="polite">{busy === 'send' || busy === 'retry' ? '正在发送…'
        : missing === id ? '暂时没看到这条消息，可以重试发送。'
        : '发送结果待确认，内容已保留，请先检查发送状态。'}</Text>
      <Button variant="secondary" disabled={busy !== null || !link} onPress={() => act('check', item.target.botId, item.target.botName, shareInbox.check)}><Text>{busy === 'check' ? '正在检查…' : '检查发送状态'}</Text></Button>
      {missing === id ? <Button disabled={busy !== null || !link} onPress={() => act('retry', item.target.botId, item.target.botName, shareInbox.retry)}><Text>重试发送</Text></Button> : null}
      <Button variant="secondary" disabled={busy !== null} onPress={() => router.push({ pathname: '/bot/[botId]', params: { botId: item.target.botId } })}><Text>查看 Bot 对话</Text></Button>
      <Button variant="ghost" disabled={busy !== null} onPress={removeRecord}><Text>移除本机分享记录</Text></Button>
    </View>}
    <ErrorText error={error || readError} />
  </ScrollView>
}
