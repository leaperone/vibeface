import { DEFAULT_ASSISTANT_CONFIG } from '@vibeface/client/assistant-chat.ts'
import type { PhoneModel } from '@vibeface/client/bot-history.ts'
import { BOT_AGENT_LABELS, isBotAgent, type BotProfile } from '@vibeface/client/bots.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Dialog, DialogContent } from '@vibeface/uiarc/dialog/dialog.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { KeyRound, Server, Trash2 } from 'lucide-react'
import { useEffect, useState } from 'react'
import { directApiHost, validateDirectApiInput, type DirectApiModel } from './direct-api'

export type BotReplyMode = 'node' | 'auto' | 'phone'

const MODE_OPTIONS = [
  { value: 'node', label: '仅节点' },
  { value: 'auto', label: '自动' },
  { value: 'phone', label: '仅本机 API' },
]

interface DirectApiDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  bot: BotProfile
  currentMode: BotReplyMode
  botModel?: PhoneModel
  sessionModel: DirectApiModel | null
  hasMatchingKey: boolean
  locked: boolean
  onApplyNode: () => boolean
  onApplyDirect: (
    mode: 'auto' | 'phone',
    credentials: { apiBaseUrl: string; apiModel: string; apiKey?: string },
  ) => { ok: boolean; error?: string }
  onClearSessionKey: () => void
}

export function DirectApiDialog({
  open,
  onOpenChange,
  bot,
  currentMode,
  botModel,
  sessionModel,
  hasMatchingKey,
  locked,
  onApplyNode,
  onApplyDirect,
  onClearSessionKey,
}: DirectApiDialogProps) {
  const [mode, setMode] = useState<BotReplyMode>(currentMode)
  const [apiBaseUrl, setApiBaseUrl] = useState(
    botModel?.apiBaseUrl ?? sessionModel?.apiBaseUrl ?? DEFAULT_ASSISTANT_CONFIG.apiBaseUrl,
  )
  const [apiModel, setApiModel] = useState(
    botModel?.apiModel ?? sessionModel?.apiModel ?? DEFAULT_ASSISTANT_CONFIG.apiModel,
  )
  const [apiKey, setApiKey] = useState('')
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!open) { setApiKey(''); return }
    setMode(currentMode)
    setApiBaseUrl(
      botModel?.apiBaseUrl ?? sessionModel?.apiBaseUrl ?? DEFAULT_ASSISTANT_CONFIG.apiBaseUrl,
    )
    setApiModel(
      botModel?.apiModel ?? sessionModel?.apiModel ?? DEFAULT_ASSISTANT_CONFIG.apiModel,
    )
    setApiKey('')
    setError(null)
  }, [open, currentMode, botModel?.apiBaseUrl, botModel?.apiModel, sessionModel?.apiBaseUrl, sessionModel?.apiModel])

  const agentLabel = isBotAgent(bot.agent) ? BOT_AGENT_LABELS[bot.agent] : bot.agent
  const normalizedInputUrl = apiBaseUrl.trim().replace(/\/+$/, '')
  const normalizedInputModel = apiModel.trim()
  const reuseExistingSessionKey =
    Boolean(sessionModel) &&
    !apiKey.trim() &&
    sessionModel!.apiBaseUrl === normalizedInputUrl &&
    sessionModel!.apiModel === normalizedInputModel

  const targetHost = directApiHost(apiBaseUrl.trim() || DEFAULT_ASSISTANT_CONFIG.apiBaseUrl)
  const needsConsentBanner = mode !== 'node'

  function handleSave(event: React.FormEvent) {
    event.preventDefault()
    if (locked) return
    setError(null)

    if (mode === 'node') {
      if (onApplyNode()) {
        onOpenChange(false)
      } else {
        setError('切换失败，请先结束当前发送或检查浏览器存储空间。')
      }
      return
    }

    if (!reuseExistingSessionKey) {
      try {
        validateDirectApiInput({ apiBaseUrl, apiModel, apiKey })
      } catch (err) {
        setError(err instanceof Error ? err.message : '请检查 HTTPS 地址、模型和 API Key。')
        return
      }
    }

    const result = onApplyDirect(mode, {
      apiBaseUrl: normalizedInputUrl,
      apiModel: normalizedInputModel,
      apiKey: reuseExistingSessionKey ? undefined : apiKey.trim(),
    })
    if (result.ok) {
      setApiKey('')
      onOpenChange(false)
    } else {
      setError(result.error ?? '保存失败，请检查设置后重试。')
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        title={`${bot.name} 的回复方式`}
        description="默认由节点回复。也可以为这个 Bot 配置兼容 OpenAI 的 HTTPS 服务。"
      >
        <form className="flex flex-col gap-4" onSubmit={handleSave}>
          {locked ? (
            <Alert tone="warning" title="暂时无法切换回复方式">
              请先完成发送、保存回复或退出工单草稿。
            </Alert>
          ) : null}

          <SegmentedControl
            label="回复方式"
            options={MODE_OPTIONS}
            value={mode}
            onValueChange={(value) => {
              if (!locked) {
                setMode(value as BotReplyMode)
                setError(null)
              }
            }}
          />

          {mode === 'node' ? (
            <div className="flex items-start gap-2.5 rounded-control border border-border bg-surface-muted p-3 text-sm text-secondary">
              <Server className="mt-0.5 h-4 w-4 shrink-0 text-foreground" />
              <div className="flex flex-col gap-1">
                <span className="font-medium text-foreground">节点 · {agentLabel}</span>
                <span>节点负责回复和生成工单草稿。工单经你确认后才会派发。</span>
              </div>
            </div>
          ) : (
            <div className="flex flex-col gap-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-sm font-medium text-foreground">
                  <KeyRound className="h-4 w-4" />
                  本页直连 API 设置
                </span>
                {sessionModel ? (
                  <Badge tone="success" size="sm">
                    本页已配置
                  </Badge>
                ) : (
                  <Badge tone="neutral" size="sm">
                    仅内存 · 刷新后清除
                  </Badge>
                )}
              </div>

              <Input
                label="HTTPS 服务地址"
                placeholder="https://api.openai.com/v1"
                value={apiBaseUrl}
                onChange={(e) => {
                  setApiBaseUrl(e.target.value)
                  setApiKey('')
                  setError(null)
                }}
                disabled={locked}
                required
              />

              <Input
                label="模型"
                placeholder="例如：gpt-4.1-mini"
                value={apiModel}
                onChange={(e) => {
                  setApiModel(e.target.value)
                  setError(null)
                }}
                disabled={locked}
                required
              />

              <Input
                label={
                  reuseExistingSessionKey
                    ? 'API Key（留空继续使用本页已载入密钥）'
                    : 'API Key（仅本页有效）'
                }
                type="password"
                autoComplete="off"
                placeholder={reuseExistingSessionKey ? '已载入，留空或输入新密钥替换' : '输入 HTTPS 服务密钥'}
                value={apiKey}
                onChange={(e) => {
                  setApiKey(e.target.value)
                  setError(null)
                }}
                disabled={locked}
                required={!reuseExistingSessionKey}
              />

              {needsConsentBanner ? (
                <Alert
                  tone="info"
                  title={mode === 'auto' ? '允许自动切换' : '直连 API 授权说明'}
                >
                  <div className="flex flex-col gap-1 text-xs leading-relaxed">
                    <span>
                      {mode === 'auto' ? '节点无法回复时，' : ''}
                      {bot.name} 会将名称、指令、记忆、项目背景与最近对话发往{' '}
                      <strong>{targetHost}</strong>
                      {normalizedInputModel ? `（${normalizedInputModel}）` : ''}。
                    </span>
                    <span>
                      直连模式仅用于聊天，不执行工具、不读取文件、不派发工单；已完成问答在重连节点后同步一次。
                    </span>
                    <span>API Key 仅保存在当前页面内存，刷新页面或退出网络后清除。</span>
                  </div>
                </Alert>
              ) : null}
            </div>
          )}

          {error ? (
            <Alert tone="danger" title="无法应用设置" onDismiss={() => setError(null)}>
              {error}
            </Alert>
          ) : null}

          <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
            {sessionModel ? (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                disabled={locked}
                onClick={() => {
                  onClearSessionKey()
                  setApiKey('')
                }}
              >
                <Trash2 className="h-4 w-4" />
                清除本页密钥
              </Button>
            ) : (
              <span className="text-xs text-secondary">
                {botModel && !hasMatchingKey ? '刷新后需重新输入 API Key' : ''}
              </span>
            )}

            <div className="flex items-center gap-2">
              <Button type="button" variant="secondary" onClick={() => onOpenChange(false)}>
                取消
              </Button>
              <Button type="submit" disabled={locked}>
                {mode === 'node'
                  ? '使用节点'
                  : mode === 'auto'
                    ? '允许自动切换'
                    : '授权并启用直连'}
              </Button>
            </div>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  )
}
