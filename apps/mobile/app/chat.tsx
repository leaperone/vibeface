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
  { value: 'node_agent', label: '节点 Agent' },
  { value: 'local_api_key', label: '本地 API Key' },
]

export default function AssistantChatScreen() {
  const { ready } = useDevice()
  const [config, setConfig] = useState<AssistantConfig>(DEFAULT_ASSISTANT_CONFIG)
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
    if (!content) return
    const next: ChatMessage[] = [...messages, { role: 'user', content }]
    setMessages(next)
    setDraft('')
    setBusy(true)
    setError(null)
    try {
      const reply = await sendAssistantMessage(config, next, ready ? rpc : undefined)
      setMessages([...next, { role: 'assistant', content: reply }])
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <SafeAreaView className="flex-1 bg-background">
      <ScrollView className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        <View className="flex-row items-center justify-between">
          <Text role="heading" className="text-lg font-medium">
            助手对话
          </Text>
          <Button variant="ghost" size="sm" onPress={() => setMessages([])}>
            <Text>清空</Text>
          </Button>
        </View>
        <Text className="text-xs text-muted">对话历史仅存本机，不同步到 node.sqlite3。</Text>

        <Segmented
          options={MODE_OPTIONS}
          value={config.mode}
          onChange={(mode) => setConfig((prev) => ({ ...prev, mode: mode as AssistantProviderMode }))}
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
              placeholder="API Key（仅存本机）"
              secureTextEntry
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
              placeholder="代理 (codex / antigravity / claude)"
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
            <Text className="text-xs text-muted">{msg.role === 'user' ? '你' : '助手'}</Text>
            <Text className="text-sm">{msg.content}</Text>
          </Card>
        ))}

        <Textarea placeholder="输入消息…" value={draft} onChangeText={setDraft} />
        <Button disabled={busy} onPress={() => void onSend()}>
          <Text>{busy ? '等待回复…' : '发送'}</Text>
        </Button>
      </ScrollView>
    </SafeAreaView>
  )
}
