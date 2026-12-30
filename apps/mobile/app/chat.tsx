import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Icon } from '@/components/arc/icon'
import { ChatComposer, ChatLayout, ChatMessageRow, ConversationTitle, LocalFace } from '@/features/chat/conversation'
import { useLocalSession } from '@/features/chat/local-session'
import { listTime } from '@/lib/time'
import { cn } from '@/lib/utils'
import { Stack } from 'expo-router'
import { Settings } from 'lucide-react-native'
import {
  DEFAULT_ASSISTANT_CONFIG,
  sendAssistantMessage,
  type AssistantConfig,
  type AssistantProviderMode,
} from '@vibeface/client/assistant-chat.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { assistantRequest, loadAssistantKey, removeAssistantKey, saveAssistantKey } from '@/platform/assistant-key'
import { useCallback, useEffect, useRef, useState, type ComponentRef } from 'react'
import { Alert, Keyboard, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const MODE_OPTIONS = [
  { value: 'local_api_key' as const, label: '直连模型' },
  { value: 'node_agent' as const, label: '节点临时代理' },
]

export default function LocalAssistantChatScreen() {
  const { ready } = useDevice()
  const [{ messages, draft, pending: sending, error, destination, draftTarget, node }, setSession] = useLocalSession()
  const [config, setConfig] = useState<AssistantConfig>({
    ...DEFAULT_ASSISTANT_CONFIG,
    mode: node ? 'node_agent' : 'local_api_key',
    ...node,
  })
  const busy = Boolean(sending)
  const [editing, setEditing] = useState(false)
  const [settingsError, setSettingsError] = useState<string | null>(null)
  const scroll = useRef<ComponentRef<typeof ScrollView>>(null)
  const nearBottom = useRef(true)
  const inFlight = useRef(false)

  const [saved, setSaved] = useState(false)
  const [pending, setPending] = useState(true)
  const [unreadable, setUnreadable] = useState(false)

  useEffect(() => {
    let active = true
    void loadAssistantKey().then(value => {
      if (!active || !value) return
      const { apiBaseUrl, apiModel } = value
      setConfig(prev => ({ ...prev, apiBaseUrl, apiModel }))
      setSaved(true)
    }).catch(() => {
      if (active) setUnreadable(true)
    }).finally(() => { if (active) setPending(false) })
    return () => { active = false }
  }, [])

  async function changeKey() {
    if (pending || busy) return
    setPending(true)
    setSettingsError(null)
    try {
      if (saved || unreadable) {
        await removeAssistantKey()
        setSaved(false)
        setUnreadable(false)
        setConfig(prev => ({ ...prev, apiKey: '' }))
      } else {
        const fields = await saveAssistantKey(config)
        setConfig(prev => ({ ...prev, ...fields, apiKey: '' }))
        setSaved(true)
        setEditing(false)
      }
    } catch {
      setSettingsError(saved || unreadable ? '移除失败，请稍后重试。' : '保存失败，请检查 HTTPS 地址、模型和密钥。')
    } finally {
      setPending(false)
    }
  }

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const direct = config.mode === 'local_api_key'
  const needsSetup = direct && !saved && !config.apiKey.trim()
  const full = !direct && messages.length >= 64 // MAX_CHAT_MESSAGES includes the outgoing turn.
  const target = direct
    ? JSON.stringify([config.mode, config.apiBaseUrl.trim().replace(/\/+$/, ''), config.apiModel.trim()])
    : JSON.stringify([config.mode, config.targetNode || ready?.entry?.device_id, config.nodeAgent])
  const changed = !pending && destination !== null && destination !== target

  const draftChanged = !pending && Boolean(draftTarget && draftTarget !== target)
  const canSend = !busy && !pending && !changed && !draftChanged && !full && !needsSetup && (direct || Boolean(ready)) && Boolean(draft.trim())

  function selectService(patch: Partial<Pick<AssistantConfig, 'mode' | 'targetNode' | 'nodeAgent'>>) {
    const next = { ...config, ...patch }
    setConfig(next)
    setSession(prev => ({ ...prev, node: next.mode === 'node_agent'
      ? { targetNode: next.targetNode, nodeAgent: next.nodeAgent } : undefined }))
  }

  function confirmRemove() {
    Alert.alert('移除本机配置？', '这会删除本机保存的密钥，服务商处的密钥仍然有效。', [
      { text: '取消', style: 'cancel' },
      { text: '移除', style: 'destructive', onPress: () => void changeKey() },
    ])
  }

  function clearMessages() {
    Alert.alert('清空本地对话？', '消息将从本机内存移除，未发送的草稿会保留。', [
      { text: '取消', style: 'cancel' },
      { text: '清空', style: 'destructive', onPress: () => {
        setSession(prev => prev.pending ? prev : { ...prev, messages: [], destination: null, error: null })
        setEditing(false)
      } },
    ])
  }

  async function onSend() {
    const content = draft.trim()
    if (!canSend || inFlight.current) return
    inFlight.current = true
    nearBottom.current = true
    const turn = { role: 'user' as const, content, at: Date.now() }
    const next = [...messages, turn]
    setSession(prev => ({ ...prev, pending: turn, draft: '', draftTarget: target, error: null }))
    try {
      const request = await assistantRequest(config, saved)
      const reply = await sendAssistantMessage(request, next.map(({ role, content }) => ({ role, content })), ready ? rpc : undefined)
      setSession(prev => ({ ...prev, destination: target, draftTarget: undefined, pending: null,
        messages: [...next, { role: 'assistant', content: reply, at: Date.now() }] }))
    } catch {
      setSession(prev => ({ ...prev, pending: null, draft, error: '未收到回复，草稿已保留。请检查网络或模型设置。' }))
    } finally {
      inFlight.current = false
    }
  }

  const empty = !messages.length && !sending
  const now = Date.now()
  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <Stack.Screen options={{
        headerTransparent: false,
        headerTitle: editing ? '助手设置' : () => <ConversationTitle name="本地助手" />,
        headerRight: () => editing ? (
          <Button variant="ghost" onPress={() => setEditing(false)} disabled={pending}><Text>完成</Text></Button>
        ) : (
          <Button variant="ghost" iconOnly accessibilityLabel="助手设置" disabled={busy || pending}
            onPress={() => { Keyboard.dismiss(); setEditing(true) }}><Icon as={Settings} className="size-5" /></Button>
        ),
      }} />
      <ChatLayout>
        {editing ? (
          <ScrollView keyboardShouldPersistTaps="handled" contentContainerClassName="w-full max-w-3xl self-center gap-4 p-4 pb-8">
            <Segmented
              disabled={pending}
              options={MODE_OPTIONS}
              value={config.mode}
              onChange={(mode: AssistantProviderMode) => selectService({ mode })}
            />

            {config.mode === 'local_api_key' ? (
              <Card>
                {pending ? <Text role="status" className="text-sm text-secondary">正在处理本机配置…</Text>
                  : saved || unreadable ? (
                    <>
                      {unreadable ? (
                        <Text role="alert" className="text-sm text-danger">读取失败，请重新打开本页，或移除本机配置后重新填写。</Text>
                      ) : (
                        <>
                          <Text className="font-medium">{config.apiModel}</Text>
                          <Text className="text-sm text-secondary">{config.apiBaseUrl}</Text>
                          <Text className="text-xs text-muted">密钥已安全保存在本机，不同步到其他设备。</Text>
                        </>
                      )}
                      <Button variant="secondary" size="sm" disabled={busy} onPress={confirmRemove}>
                        <Text>移除本机配置</Text>
                      </Button>
                    </>
                  ) : (
                    <>
                      <Input
                        accessibilityLabel="服务地址"
                        placeholder="HTTPS 服务地址"
                        value={config.apiBaseUrl}
                        autoCapitalize="none"
                        autoCorrect={false}
                        onChangeText={(apiBaseUrl) => setConfig(prev => ({ ...prev, apiBaseUrl, apiKey: '' }))}
                      />
                      <Input
                        accessibilityLabel="模型"
                        placeholder="模型"
                        autoCapitalize="none"
                        autoCorrect={false}
                        value={config.apiModel}
                        onChangeText={(apiModel) => setConfig(prev => ({ ...prev, apiModel }))}
                      />
                      <Input
                        accessibilityLabel="API Key"
                        placeholder="API Key"
                        secureTextEntry
                        autoCapitalize="none"
                        autoCorrect={false}
                        value={config.apiKey}
                        onChangeText={(apiKey) => setConfig(prev => ({ ...prev, apiKey }))}
                      />
                      <Button variant="secondary" size="sm" disabled={busy || !config.apiKey.trim()} onPress={changeKey}>
                        <Text>安全保存到本机</Text>
                      </Button>
                    </>
                  )}
              </Card>
            ) : (
              <Card>
                <Input
                  placeholder="目标节点 ID（留空默认本机）"
                  value={config.targetNode ?? ''}
                  onChangeText={(targetNode) =>
                    selectService({ targetNode: targetNode || undefined })
                  }
                />
                <Input
                  placeholder="代理 (codex / claude / antigravity)"
                  value={config.nodeAgent ?? ''}
                  onChangeText={(nodeAgent) =>
                    selectService({ nodeAgent: nodeAgent || undefined })
                  }
                />
              </Card>
            )}

            {settingsError ? <Text role="alert" className="text-sm text-danger">{settingsError}</Text> : null}
            <Text className="text-sm text-secondary">消息仅保留在本机内存中。发送时，所选服务会收到对话内容。</Text>
            {messages.length > 0 ? <Button variant="danger" onPress={clearMessages}><Text>清空对话</Text></Button> : null}
          </ScrollView>
        ) : (
          <>
            <ScrollView ref={scroll} className="flex-1" keyboardDismissMode="interactive" keyboardShouldPersistTaps="handled"
              contentContainerClassName={cn('w-full max-w-3xl self-center gap-4 px-4 pb-5 pt-4', empty && 'grow justify-center')}
              onScroll={({ nativeEvent: e }) => {
                nearBottom.current = e.contentSize.height - e.layoutMeasurement.height - e.contentOffset.y < 96
              }}
              scrollEventThrottle={16}
              onLayout={() => { if (nearBottom.current) scroll.current?.scrollToEnd({ animated: false }) }}
              onContentSizeChange={() => { if (nearBottom.current) scroll.current?.scrollToEnd({ animated: false }) }}>
              {empty ? (
                <View className="items-center gap-3 px-4">
                  <LocalFace large />
                  <Text role="heading" className="text-lg font-medium">本地助手</Text>
                  <Text className="text-center text-sm leading-5 text-secondary">对话只在本机临时保留。发送后，所选服务会收到对话内容。</Text>
                  {!pending && needsSetup ? (
                    <Button onPress={() => setEditing(true)}><Text>{unreadable ? '检查本机配置' : '选择模型服务'}</Text></Button>
                  ) : null}
                </View>
              ) : null}
              {messages.map((msg, idx) => (
                <ChatMessageRow key={idx} role={msg.role} content={msg.content} time={listTime(msg.at, now)} avatar={<LocalFace />} />
              ))}
              {sending ? <>
                <ChatMessageRow role="user" content={sending.content} />
                <Text role="status" accessibilityLiveRegion="polite" className="text-sm text-secondary">正在思考…</Text>
              </> : null}
            </ScrollView>
            <View className="w-full max-w-3xl self-center gap-2 px-4 pb-3 pt-2">
              {error ? <Text role="alert" className="text-sm text-danger">{error}</Text> : null}
              {changed || full ? (
                <AlertPanel>
                  <Text className="text-sm">{full ? '这段对话已到节点的消息上限。清空后可以继续，草稿会保留。' : '服务已更换。请切回原服务，或清空对话后继续。'}</Text>
                  <Button variant="secondary" onPress={clearMessages}><Text>清空对话</Text></Button>
                </AlertPanel>
              ) : null}
              {!changed && !full && draftChanged && !needsSetup ? (
                <AlertPanel>
                  <Text className="text-sm">这份草稿原本写给其他服务。请切回原服务，或确认更换。</Text>
                  <Button variant="secondary" onPress={() => setSession(prev => ({ ...prev, draftTarget: target }))}>
                    <Text>{direct ? '改用直连模型 ' + config.apiModel : '改用节点代理'}</Text>
                  </Button>
                </AlertPanel>
              ) : null}
              {!pending && !direct && !ready ? <Text role="status" className="text-sm text-secondary">连接节点后可发送</Text> : null}
              <ChatComposer value={draft} onChangeText={draft => setSession(prev => ({
                ...prev, draft, error: null, draftTarget: draft.trim() ? prev.draftTarget ?? target : undefined,
              }))}
                locked={busy || pending} sending={busy} placeholder={pending ? '正在读取配置…' : needsSetup ? '选择服务后可发送…' : direct ? '发给 ' + config.apiModel + '…' : '发给节点临时代理…'}
                canSend={canSend}
                onSend={() => void onSend()} />
            </View>
          </>
        )}
      </ChatLayout>
    </SafeAreaView>
  )
}
