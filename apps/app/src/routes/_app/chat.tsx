import { createFileRoute } from '@tanstack/react-router'
import {
  DEFAULT_ASSISTANT_CONFIG,
  sendAssistantMessage,
  type AssistantConfig,
  type AssistantProviderMode,
  type ChatMessage,
} from '@vibeface/client/assistant-chat.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { Send, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/chat')({ component: AssistantChatPage })

const STORAGE_KEY = 'vibeface.assistant.local.v1'
const API_KEY_SESSION_KEY = 'vibeface.assistant.apikey.v1'
const MODE_OPTIONS = [
  { value: 'node_agent', label: '节点 Agent（无状态）' },
  { value: 'local_api_key', label: '本地 API Key' },
]

function AssistantChatPage() {
  const { ready } = useDevice()
  const [config, setConfig] = useState<AssistantConfig>(DEFAULT_ASSISTANT_CONFIG)
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const [draft, setDraft] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    try {
      const raw = localStorage.getItem(STORAGE_KEY)
      const sessionKey = sessionStorage.getItem(API_KEY_SESSION_KEY) ?? ''
      if (!raw) {
        if (sessionKey) setConfig((prev) => ({ ...prev, apiKey: sessionKey }))
        return
      }
      const parsed = JSON.parse(raw) as { config?: Omit<AssistantConfig, 'apiKey'>; messages?: ChatMessage[] }
      if (parsed.config) {
        setConfig({ ...DEFAULT_ASSISTANT_CONFIG, ...parsed.config, apiKey: sessionKey })
      }
      if (Array.isArray(parsed.messages)) setMessages(parsed.messages)
    } catch {
      // Ignore corrupt local state.
    }
  }, [])

  const persist = useCallback((nextConfig: AssistantConfig, nextMessages: ChatMessage[]) => {
    try {
      const { apiKey, ...nonSecretConfig } = nextConfig
      localStorage.setItem(STORAGE_KEY, JSON.stringify({ config: nonSecretConfig, messages: nextMessages }))
      if (apiKey) {
        sessionStorage.setItem(API_KEY_SESSION_KEY, apiKey)
      } else {
        sessionStorage.removeItem(API_KEY_SESSION_KEY)
      }
    } catch {
      // Ignore storage quota errors.
    }
  }, [])

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  async function onSend(event: React.FormEvent) {
    event.preventDefault()
    const content = draft.trim()
    if (!content) return
    const nextMessages: ChatMessage[] = [...messages, { role: 'user', content }]
    setMessages(nextMessages)
    setDraft('')
    setBusy(true)
    setError(null)
    try {
      const reply = await sendAssistantMessage(config, nextMessages, ready ? rpc : undefined)
      const finalMessages: ChatMessage[] = [...nextMessages, { role: 'assistant', content: reply }]
      setMessages(finalMessages)
      persist(config, finalMessages)
    } catch (err) {
      persist(config, nextMessages)
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-medium">助手对话</h1>
          <p className="text-sm opacity-70">对话历史仅保存在本浏览器，不写入 node.sqlite3 或同步。</p>
        </div>
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            setMessages([])
            persist(config, [])
          }}
        >
          <Trash2 className="h-4 w-4" />
          清空历史
        </Button>
      </header>

      <Card title="推理提供方">
        <div className="flex flex-col gap-3">
          <SegmentedControl
            label="推理模式"
            options={MODE_OPTIONS}
            value={config.mode}
            onValueChange={(value) => {
              const next = { ...config, mode: value as AssistantProviderMode }
              setConfig(next)
              persist(next, messages)
            }}
          />
          {config.mode === 'local_api_key' ? (
            <div className="grid gap-3 md:grid-cols-3">
              <Input
                label="Base URL"
                value={config.apiBaseUrl}
                onChange={(e) => {
                  const next = { ...config, apiBaseUrl: e.target.value }
                  setConfig(next)
                  persist(next, messages)
                }}
              />
              <Input
                label="模型"
                value={config.apiModel}
                onChange={(e) => {
                  const next = { ...config, apiModel: e.target.value }
                  setConfig(next)
                  persist(next, messages)
                }}
              />
              <Input
                label="API Key（仅存当前会话）"
                type="password"
                value={config.apiKey}
                onChange={(e) => {
                  const next = { ...config, apiKey: e.target.value }
                  setConfig(next)
                  persist(next, messages)
                }}
              />
            </div>
          ) : (
            <div className="grid gap-3 md:grid-cols-2">
              <Input
                label="目标节点 ID（留空默认当前节点）"
                value={config.targetNode ?? ''}
                onChange={(e) => {
                  const next = { ...config, targetNode: e.target.value || undefined }
                  setConfig(next)
                  persist(next, messages)
                }}
              />
              <Input
                label="代理（codex / antigravity / claude）"
                value={config.nodeAgent ?? ''}
                onChange={(e) => {
                  const next = { ...config, nodeAgent: e.target.value || undefined }
                  setConfig(next)
                  persist(next, messages)
                }}
              />
            </div>
          )}
        </div>
      </Card>

      {error ? (
        <Alert tone="danger" title="发送失败" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      <div className="flex flex-col gap-2">
        {messages.map((msg, index) => (
          <Card key={index} title={msg.role === 'user' ? '你' : '助手'}>
            <pre className="whitespace-pre-wrap font-sans text-sm">{msg.content}</pre>
          </Card>
        ))}
      </div>

      <form className="flex flex-col gap-2" onSubmit={(e) => void onSend(e)}>
        <Textarea
          label="输入消息"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          rows={3}
          placeholder="问助手查看工单状态或草拟新任务…"
        />
        <div className="flex justify-end">
          <Button type="submit" disabled={busy}>
            <Send className="h-4 w-4" />
            {busy ? '等待回复…' : '发送'}
          </Button>
        </div>
      </form>
    </div>
  )
}
