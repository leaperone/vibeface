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
import { useCallback, useState } from 'react'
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

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  async function onSend() {
    const content = draft.trim()
    if (!content || busy) return
    const next: ChatMessage[] = [...messages, { role: 'user', content }]
    setBusy(true)
    setError(null)
    try {
      const reply = await sendAssistantMessage(config, next, ready ? rpc : undefined)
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
              独立于共享 Bot：对话仅存当前页面内存，不同步到设备组，不持久化模型密钥。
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
            <Input
              placeholder="Base URL"
              value={config.apiBaseUrl}
              onChangeText={(apiBaseUrl) => setConfig((prev) => ({ ...prev, apiBaseUrl }))}
            />
            <Input
              placeholder="模型"
              value={config.apiModel}
              onChangeText={(apiModel) => setConfig((prev) => ({ ...prev, apiModel }))}
            />
            <Input
              placeholder="API Key（仅内存，不保存）"
              secureTextEntry
              autoCapitalize="none"
              autoCorrect={false}
              value={config.apiKey}
              onChangeText={(apiKey) => setConfig((prev) => ({ ...prev, apiKey }))}
            />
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
        <Button disabled={busy || !draft.trim()} onPress={() => void onSend()}>
          <Text>{busy ? '等待回复…' : '发送'}</Text>
        </Button>
      </ScrollView>
    </SafeAreaView>
  )
}
