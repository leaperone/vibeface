import { changeAgent, changeTarget } from '@vibeface/client/execution-target.ts'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  diffBotFormAgainstProfile,
  isBotAgent,
  validateBotProfileInput,
  validateTargetNode,
  type BotAgent,
  type BotCreateInput,
  type BotProfile,
  type BotUpdateInput,
} from '@vibeface/client/bots.ts'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import { ticketCopy } from '@vibeface/client/ticket-submission.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Select } from '@vibeface/uiarc/select/select.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { RefreshCw } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'

const UNSET_NODE = '__unset__'
const UNSET_AGENT = '__invalid_agent__'

export interface BotFormValues {
  name: string
  instructions: string
  memory: string
  project: string
  agent: string
  model: string
  target_node: string
  cwd: string
}

function fromProfile(bot?: BotProfile | BotCreateInput | null): BotFormValues {
  return {
    name: bot?.name ?? '',
    instructions: bot?.instructions ?? '',
    memory: bot?.memory ?? '',
    project: bot?.project ?? '',
    agent: bot?.agent ?? 'codex',
    model: bot?.model ?? '',
    target_node: bot?.target_node ?? '',
    cwd: bot?.cwd ?? '',
  }
}

interface BotFormProps {
  mode: 'create' | 'edit'
  bot?: BotProfile | null
  pendingRequest?: BotCreateInput | BotUpdateInput | null
  nodes: readonly NodeInfo[]
  nodesLoading?: boolean
  nodesError?: string | null
  busy: boolean
  error: string | null
  uncertain: boolean
  reconciled?: boolean
  reconciling?: boolean
  onSubmit: (values: BotFormValues, revision?: string) => Promise<void>
  onCancel?: () => void
  onRefresh?: () => void
  onRefreshNodes?: () => void
  onDismissError?: () => void
}

export function BotForm({
  mode,
  bot,
  pendingRequest,
  nodes,
  nodesLoading = false,
  nodesError = null,
  busy,
  error,
  uncertain,
  reconciled = false,
  reconciling = false,
  onSubmit,
  onCancel,
  onRefresh,
  onRefreshNodes,
  onDismissError,
}: BotFormProps) {
  const [localValues, setValues] = useState<BotFormValues>(() => fromProfile(pendingRequest ?? bot))
  const values = useMemo(() => pendingRequest ? fromProfile(pendingRequest) : localValues, [pendingRequest, localValues])
  const initialRevision = pendingRequest && 'revision' in pendingRequest ? pendingRequest.revision : bot?.revision ?? ''
  const [baseRevision, setBaseRevision] = useState<string>(initialRevision)
  const [dirty, setDirty] = useState(false)
  const [showRemoteReview, setShowRemoteReview] = useState(true)
  const [capturedDraft, setCapturedDraft] = useState<BotFormValues | null>(null)
  const [validationError, setValidationError] = useState<string | null>(null)
  const submitInFlightRef = useRef(false)

  const remoteChanged = mode === 'edit' && Boolean(bot && baseRevision && bot.revision !== baseRevision)

  // Only advance form state automatically when untouched and not locked in an uncertain write.
  useEffect(() => {
    if (mode === 'edit' && bot && !dirty && !uncertain && !busy && bot.revision !== baseRevision) {
      setValues(fromProfile(bot))
      setBaseRevision(bot.revision)
    }
  }, [mode, bot, dirty, uncertain, busy, baseRevision])

  const remoteDiffs = useMemo(() => {
    if (!remoteChanged || !bot) return []
    return diffBotFormAgainstProfile({ ...values, target_node: values.target_node || null }, bot)
  }, [remoteChanged, bot, values])

  const agentOptions = useMemo(() => {
    const base = BOT_AGENTS.map((id: BotAgent) => ({ value: id, label: BOT_AGENT_LABELS[id] }))
    if (!isBotAgent(values.agent.trim())) {
      return [
        {
          value: UNSET_AGENT,
          label: values.agent.trim() ? `当前值无效（${values.agent.trim()}），请重新选择` : '请选择执行代理',
        },
        ...base,
      ]
    }
    return base
  }, [values.agent])

  const targetCheck = useMemo(
    () => validateTargetNode(values.target_node || null, nodes, { allowUnset: true }),
    [values.target_node, nodes],
  )

  const nodeOptions = useMemo(() => {
    const activeNodes = nodes.filter((n) => !n.revoked)
    const items = [
      { value: UNSET_NODE, label: '暂不预设（派发工单时指定）' },
      ...activeNodes.map((n) => ({
        value: n.device_id,
        label: `${n.name || n.device_id.slice(0, 10)}（${n.online ? '在线' : '离线'}）`,
      })),
    ]
    if (values.target_node && !activeNodes.some((n) => n.device_id === values.target_node)) {
      const revokedMatch = nodes.find((n) => n.device_id === values.target_node && n.revoked)
      items.push({
        value: values.target_node,
        label: revokedMatch
          ? `${revokedMatch.name || values.target_node.slice(0, 12)}（已移除，请改选）`
          : `${values.target_node.slice(0, 12)}…（未在当前节点列表）`,
      })
    }
    return items
  }, [nodes, values.target_node])

  const formBlocker = useMemo(
    () =>
      validateBotProfileInput(
        {
          name: values.name,
          agent: values.agent,
          target_node: values.target_node || null,
          cwd: values.cwd,
        },
        nodes,
      ),
    [values.name, values.agent, values.target_node, values.cwd, nodes],
  )

  const fieldsLocked = busy || uncertain || reconciling
  const submitBlockedByUncertain = uncertain && !reconciled

  function updateField<K extends keyof BotFormValues>(key: K, value: BotFormValues[K]) {
    if (fieldsLocked) return
    setDirty(true)
    setValidationError(null)
    setValues((prev) => {
      if (key === 'target_node') {
        const updated = changeTarget(
          { target_node: prev.target_node || null, cwd: prev.cwd, agent: prev.agent, model: prev.model || null },
          (value as string) || null,
          nodes,
        )
        return { ...prev, target_node: updated.target_node ?? '', cwd: updated.cwd, agent: updated.agent, model: updated.model ?? '' }
      }
      if (key === 'agent') {
        const updated = changeAgent({ agent: prev.agent, cwd: prev.cwd, model: prev.model || null }, value as string)
        return { ...prev, agent: updated.agent, model: updated.model ?? '' }
      }
      return { ...prev, [key]: value }
    })
  }

  function handleLoadLatestWithCapture() {
    if (!bot || fieldsLocked) return
    setCapturedDraft({ ...values })
    setValues(fromProfile(bot))
    setBaseRevision(bot.revision)
    setDirty(false)
    setValidationError(null)
  }

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault()
    if (submitInFlightRef.current || busy || reconciling) return
    if (submitBlockedByUncertain) {
      setValidationError('请先刷新，查看上次提交是否成功。')
      return
    }
    if (!uncertain && formBlocker) {
      setValidationError(formBlocker)
      return
    }
    setValidationError(null)
    submitInFlightRef.current = true
    try {
      // Always submit the original baseRevision in edit mode — never the newer remote revision with stale form edits.
      await onSubmit(values, mode === 'edit' ? baseRevision : undefined)
    } finally {
      submitInFlightRef.current = false
    }
  }

  return (
    <form
      className="flex flex-col gap-4 rounded-panel border border-border bg-surface p-5"
      onSubmit={(e) => void handleSubmit(e)}
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <h2 className="text-base font-medium text-foreground">
            {mode === 'create' ? '新建长期 Bot' : `编辑 Bot：${bot?.name ?? ''}`}
          </h2>
          <p className="mt-1 text-sm text-secondary">
            保存配置会同步到设备组，不立即调用模型；请勿在此填写任何模型密钥。
          </p>
        </div>
        {onCancel ? (
          <Button type="button" variant="ghost" size="sm" onClick={onCancel} disabled={busy || reconciling}>
            关闭
          </Button>
        ) : null}
      </div>

      {remoteChanged && (dirty || uncertain) ? (
        <Alert tone="warning" title="此 Bot 设置已在其他设备更新">
          <div className="flex flex-col gap-2">
            <span>
              当前表单基于旧版本编辑。直接保存将按原版本提交并被服务端拒绝，避免覆盖其他设备的最新设置。
            </span>
            {remoteDiffs.length > 0 && showRemoteReview ? (
              <div className="flex flex-col gap-1.5 rounded-control border border-border bg-surface p-2.5 text-xs">
                {remoteDiffs.map((diff) => (
                  <div key={diff.field} className="flex flex-col gap-0.5">
                    <span className="font-medium text-foreground">{diff.label}</span>
                    <span className="break-words text-secondary">远端最新：{diff.remote}</span>
                    <span className="break-words text-secondary">当前编辑：{diff.local}</span>
                  </div>
                ))}
              </div>
            ) : null}
            <div className="flex flex-wrap gap-2">
              {remoteDiffs.length > 0 ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => setShowRemoteReview((v) => !v)}
                >
                  {showRemoteReview ? '收起变更对比' : `查看远端变更（${remoteDiffs.length} 项）`}
                </Button>
              ) : null}
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={handleLoadLatestWithCapture}
                disabled={fieldsLocked}
              >
                加载最新设置（保留本地草稿对照）
              </Button>
            </div>
          </div>
        </Alert>
      ) : null}

      {capturedDraft ? (
        <Alert
          tone="info"
          title="已加载最新设置，并保留你刚才的草稿供对照"
          onDismiss={() => setCapturedDraft(null)}
        >
          <div className="flex flex-col gap-1 text-xs">
            <span className="break-words">名称：{capturedDraft.name || '（空）'}</span>
            {capturedDraft.project ? <span className="break-words">项目：{capturedDraft.project}</span> : null}
            {capturedDraft.instructions ? (
              <span className="break-words whitespace-pre-wrap">指令：{capturedDraft.instructions}</span>
            ) : null}
            {capturedDraft.memory ? (
              <span className="break-words whitespace-pre-wrap">记忆：{capturedDraft.memory}</span>
            ) : null}
            <span className="break-words">
              代理：{capturedDraft.agent} · 模型：{capturedDraft.model || '节点默认'} · 目录：
              {capturedDraft.cwd || '（空）'}
            </span>
          </div>
        </Alert>
      ) : null}

      {nodesError ? (
        <Alert tone="warning" title="节点列表刷新失败">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span>{nodesError}</span>
            {onRefreshNodes ? (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={onRefreshNodes}
                disabled={nodesLoading}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                刷新节点列表
              </Button>
            ) : null}
          </div>
        </Alert>
      ) : null}

      {validationError ? (
        <Alert tone="danger" title={validationError} onDismiss={() => setValidationError(null)}>
          {targetCheck.needsNodeRefresh && onRefreshNodes ? (
            <div className="mt-2">
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={onRefreshNodes}
                disabled={nodesLoading}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                刷新节点列表
              </Button>
            </div>
          ) : null}
        </Alert>
      ) : null}

      {error ? (
        <Alert
          tone="danger"
          title={uncertain ? '提交结果尚未确认' : '操作未完成'}
          onDismiss={uncertain ? undefined : onDismissError}
        >
          <div className="flex flex-col gap-2">
            <span>{error}</span>
            {uncertain && onRefresh ? (
              <div className="flex flex-wrap gap-2">
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={onRefresh}
                  disabled={reconciling || busy}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${reconciling ? 'animate-spin' : ''}`} />
                  {reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}
                </Button>
              </div>
            ) : null}
          </div>
        </Alert>
      ) : null}

      <div className="grid gap-3 md:grid-cols-2">
        <Input
          label="名称"
          placeholder="例如：前端构建助手"
          value={values.name}
          onChange={(e) => updateField('name', e.target.value)}
          disabled={fieldsLocked}
          required
        />
        <Input
          label="项目背景（可选）"
          placeholder="例如：vibeface 移动端与网页端"
          value={values.project}
          onChange={(e) => updateField('project', e.target.value)}
          disabled={fieldsLocked}
        />
      </div>

      <Textarea
        label="职责与指令（可选）"
        placeholder="说明这个 Bot 长期负责的事情、回答风格或约定…"
        value={values.instructions}
        onChange={(e) => updateField('instructions', e.target.value)}
        rows={3}
        disabled={fieldsLocked}
      />

      <Textarea
        label="长期记忆（显式维护，可选）"
        placeholder="记录跨对话需要记住的仓库约定、常用命令或注意点…"
        value={values.memory}
        onChange={(e) => updateField('memory', e.target.value)}
        rows={3}
        disabled={fieldsLocked}
      />

      <div className="grid gap-3 md:grid-cols-2">
        <Select
          label="默认执行代理"
          options={agentOptions}
          value={isBotAgent(values.agent.trim()) ? values.agent.trim() : UNSET_AGENT}
          onValueChange={(next) => {
            if (next !== UNSET_AGENT) updateField('agent', next)
          }}
          disabled={fieldsLocked}
        />
        <Input
          label="默认模型（可选，留空用节点默认）"
          placeholder="例如：o3 / claude-sonnet-4"
          value={values.model}
          onChange={(e) => updateField('model', e.target.value)}
          disabled={fieldsLocked}
        />
      </div>

      <div className="grid gap-3 md:grid-cols-2">
        <div className="flex flex-col gap-1.5">
          <Select
            label="默认目标节点（可选）"
            options={nodeOptions}
            value={values.target_node || UNSET_NODE}
            onValueChange={(next) => updateField('target_node', next === UNSET_NODE ? '' : next)}
            disabled={fieldsLocked}
          />
          {targetCheck.needsNodeRefresh && onRefreshNodes ? (
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
              <span>{targetCheck.error}</span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={onRefreshNodes}
                disabled={nodesLoading || fieldsLocked}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                刷新节点
              </Button>
            </div>
          ) : null}
        </div>
        <Input
          label="默认工作目录（可选，绝对路径）"
          placeholder="/Users/name/project 或 C:\\work\\project"
          value={values.cwd}
          onChange={(e) => updateField('cwd', e.target.value)}
          disabled={fieldsLocked}
        />
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-secondary">
          {uncertain
            ? reconciled
              ? '暂时没看到这次更改，重试会沿用原来的内容。'
              : '内容已保留，请先刷新状态。'
            : formBlocker ?? ''}
        </span>
        <div className="flex flex-wrap gap-2">
          {onCancel ? (
            <Button type="button" variant="secondary" onClick={onCancel} disabled={busy || reconciling}>
              取消
            </Button>
          ) : null}
          <Button
            type="submit"
            disabled={busy || reconciling || submitBlockedByUncertain || (!uncertain && Boolean(formBlocker))}
          >
            {busy
              ? '保存中…'
              : mode === 'create'
                ? uncertain
                  ? '重试创建'
                  : '创建 Bot'
                : uncertain
                  ? '重试保存'
                  : '保存设置'}
          </Button>
        </div>
      </div>
    </form>
  )
}
