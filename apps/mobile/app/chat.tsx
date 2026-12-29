import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import {
  DEFAULT_ASSISTANT_CONFIG,
  sendAssistantMessage,
  type AssistantConfig,
  type AssistantProviderMode,
  type ChatMessage,
} from '@vibeface/client/assistant-chat.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { loadAssistantKey, removeAssistantKey, saveAssistantKey } from '@/platform/assistant-key'
import { useCallback, useEffect, useState } from 'react'
import { ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const MODE_OPTIONS = [
  { value: 'local_api_key' as const, label: '本地直连 API Key' },
  { value: 'node_agent' as const, label: '节点临时代理' },
]

export default function LocalAssistantChatScreen() {
  const { ready } = useDevice()
  const [config, setConfig] = useState<AssistantConfig>({
    ...DEFAULT_ASSISTANT_CONFIG,
    mode: 'local_api_key',
  })
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const [draft, setDraft] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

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
    setError(null)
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
      }
    } catch {
      setError(saved || unreadable ? '移除失败，请稍后重试。' : '保存失败，请检查 HTTPS 地址、模型和密钥。')
    } finally {
      setPending(false)
    }
  }

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  async function onSend() {
    const content = draft.trim()
    if (!content || busy || pending) return
    const next: ChatMessage[] = [...messages, { role: 'user', content }]
    setBusy(true)
    setError(null)
    try {
      let request = config
      if (config.mode === 'local_api_key' && saved) {
        const value = await loadAssistantKey().catch(() => null)
        if (!value || value.apiBaseUrl !== config.apiBaseUrl || value.apiModel !== config.apiModel) {
          setError('本机配置已变化，请重新打开本地助手。')
          return
        }
        request = { ...config, apiKey: value.apiKey }
      }
      const reply = await sendAssistantMessage(request, next, ready ? rpc : undefined)
      setMessages([...next, { role: 'assistant', content: reply }])
      setDraft('')
    } catch (err) {
      // Retain draft on failure.
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        className="flex-1 px-4"
        contentContainerClassName="gap-4 pb-8 pt-3"
        keyboardShouldPersistTaps="handled"
      >
        <View className="flex-row items-center justify-between gap-2">
          <View className="min-w-0 flex-1">
            <Text role="heading" className="text-lg font-medium text-foreground">
              本地助手（仅本机）
            </Text>
            <Text className="text-xs text-muted">
              对话只保留在当前页面。发送时，所选服务会收到对话内容。
            </Text>
          </View>
          <Button variant="ghost" size="sm" onPress={() => setMessages([])}>
            <Text>清空</Text>
          </Button>
        </View>

        <Segmented
          options={MODE_OPTIONS}
          value={config.mode}
          onChange={(mode: AssistantProviderMode) => setConfig((prev) => ({ ...prev, mode }))}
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
                  <Button variant="secondary" size="sm" disabled={busy} onPress={changeKey}>
                    <Text>移除本机配置</Text>
                  </Button>
                </>
              ) : (
                <>
                  <Input
                    accessibilityLabel="服务地址"
                    placeholder="Base URL"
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
                setConfig((prev) => ({ ...prev, targetNode: targetNode || undefined }))
              }
            />
            <Input
              placeholder="代理 (codex / claude / antigravity)"
              value={config.nodeAgent ?? ''}
              onChangeText={(nodeAgent) =>
                setConfig((prev) => ({ ...prev, nodeAgent: nodeAgent || undefined }))
              }
            />
          </Card>
        )}

        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{error}</Text>
          </AlertPanel>
        ) : null}

        {messages.map((msg, idx) => (
          <Card key={idx}>
            <Text className="text-xs text-muted">{msg.role === 'user' ? '你' : '本地助手'}</Text>
            <Text className="text-sm text-foreground">{msg.content}</Text>
          </Card>
        ))}

        <Textarea placeholder="仅在本机提问…" value={draft} onChangeText={setDraft} editable={!busy} />
        <Button disabled={busy || pending || !draft.trim() || (config.mode === 'local_api_key' && !saved && !config.apiKey.trim())} onPress={() => void onSend()}>
          <Text>{busy ? '等待回复…' : '发送'}</Text>
        </Button>
      </ScrollView>
    </SafeAreaView>
  )
}
