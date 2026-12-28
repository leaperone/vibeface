import { Link, createFileRoute } from '@tanstack/react-router'
import {
  DEFAULT_ASSISTANT_CONFIG,
  sendAssistantMessage,
  type AssistantConfig,
  type AssistantProviderMode,
  type ChatMessage,
} from '@vibeface/client/assistant-chat.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { EmptyState } from '@vibeface/uiarc/empty-state/empty-state.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ArrowLeft, KeyRound, Send, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/chat')({ component: LocalAssistantChatPage })

const STORAGE_KEY = 'vibeface.assistant.local.v1'
const LEGACY_API_KEY_SESSION_KEY = 'vibeface.assistant.apikey.v1'
const MODE_OPTIONS = [
  { value: 'local_api_key', label: '本地直连 API Key' },
  { value: 'node_agent', label: '节点临时代理（无状态）' },
]

function LocalAssistantChatPage() {
  const { ready } = useDevice()
  const [config, setConfig] = useState<AssistantConfig>({
    ...DEFAULT_ASSISTANT_CONFIG,
    mode: 'local_api_key',
  })
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const [draft, setDraft] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    try {
      // Never persist or reload model API keys from storage.
      sessionStorage.removeItem(LEGACY_API_KEY_SESSION_KEY)
      const raw = localStorage.getItem(STORAGE_KEY)
      if (!raw) return
      const parsed = JSON.parse(raw) as { config?: Omit<AssistantConfig, 'apiKey'>; messages?: ChatMessage[] }
      if (parsed.config) {
        setConfig({ ...DEFAULT_ASSISTANT_CONFIG, ...parsed.config, apiKey: '' })
      }
      if (Array.isArray(parsed.messages)) setMessages(parsed.messages)
    } catch {
      // Ignore corrupt local-only state.
    }
  }, [])

  const persistNonSecret = useCallback((nextConfig: AssistantConfig, nextMessages: ChatMessage[]) => {
    try {
      const { apiKey: _unused, ...nonSecretConfig } = nextConfig
      localStorage.setItem(STORAGE_KEY, JSON.stringify({ config: nonSecretConfig, messages: nextMessages }))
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
    if (!content || busy) return
    const nextMessages: ChatMessage[] = [...messages, { role: 'user', content }]
    setBusy(true)
    setError(null)
    try {
      const reply = await sendAssistantMessage(config, nextMessages, ready ? rpc : undefined)
      const finalMessages: ChatMessage[] = [...nextMessages, { role: 'assistant', content: reply }]
      setMessages(finalMessages)
      setDraft('')
      persistNonSecret(config, finalMessages)
    } catch (err) {
      // Retain draft on failure.
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-xl font-medium text-foreground">本地助手</h1>
            <Badge tone="neutral" size="sm">
              仅本浏览器 · 不同步
            </Badge>
          </div>
          <p className="mt-1 text-sm text-secondary">
            独立于共享 Bot：历史仅保留在本浏览器，绝不导入或同步到设备组；模型 API Key 仅存当前页面内存，刷新后即清除。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Link to="/">
            <Button variant="ghost" size="sm">
              <ArrowLeft className="h-4 w-4" />
              返回共享 Bot
            </Button>
          </Link>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              setMessages([])
              persistNonSecret(config, [])
            }}
          >
            <Trash2 className="h-4 w-4" />
            清空本地历史
          </Button>
        </div>
      </header>

      <Card title="本地推理配置" description="API Key 仅用于本浏览器直连，不会写入本地存储或发送给 Bot。">
        <div className="flex flex-col gap-3">
          <SegmentedControl
            label="推理模式"
            options={MODE_OPTIONS}
            value={config.mode}
            onValueChange={(value) => {
              const next = { ...config, mode: value as AssistantProviderMode }
              setConfig(next)
              persistNonSecret(next, messages)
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
                  persistNonSecret(next, messages)
                }}
              />
              <Input
                label="模型"
                value={config.apiModel}
                onChange={(e) => {
                  const next = { ...config, apiModel: e.target.value }
                  setConfig(next)
                  persistNonSecret(next, messages)
                }}
              />
              <Input
                label="API Key（仅内存，不保存）"
                type="password"
                autoComplete="off"
                value={config.apiKey}
                onChange={(e) => {
                  setConfig((prev) => ({ ...prev, apiKey: e.target.value }))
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
                  persistNonSecret(next, messages)
                }}
              />
              <Input
                label="代理（codex / claude / antigravity）"
                value={config.nodeAgent ?? ''}
                onChange={(e) => {
                  const next = { ...config, nodeAgent: e.target.value || undefined }
                  setConfig(next)
                  persistNonSecret(next, messages)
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

      {messages.length === 0 ? (
        <EmptyState
          icon={<KeyRound className="h-5 w-5" />}
          title="尚未开始本地对话"
          description="这里用于临时本机问答。需要多设备同步或派发工单，请使用首页的长期 Bot。"
        />
      ) : (
        <div className="flex flex-col gap-2">
          {messages.map((msg, index) => (
            <Card key={index} title={msg.role === 'user' ? '你' : '本地助手'}>
              <pre className="whitespace-pre-wrap break-words font-sans text-sm text-foreground">{msg.content}</pre>
            </Card>
          ))}
        </div>
      )}

      <form className="flex flex-col gap-2" onSubmit={(e) => void onSend(e)}>
        <Textarea
          label="输入本地消息"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          rows={3}
          placeholder="仅在当前浏览器中提问…"
          disabled={busy}
        />
        <div className="flex justify-end">
          <Button type="submit" disabled={busy || !draft.trim()}>
            <Send className="h-4 w-4" />
            {busy ? '等待回复…' : '发送'}
          </Button>
        </div>
      </form>
    </div>
  )
}
