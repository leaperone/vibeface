import { changeAgent, changeTarget } from '@vibeface/client/execution-target.ts'
import { ProjectPicker } from '@/features/bots/project-picker'
import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  diffBotFormAgainstProfile,
  isBotAgent,
  validateBotProfileInput,
  type BotAgent,
  type BotCreateInput,
  type BotProfile,
  type BotUpdateInput,
} from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import { ticketCopy } from '@vibeface/client/ticket-submission.ts'
import { useEffect, useImperativeHandle, useMemo, useRef, useState, type Ref } from 'react'
import { View } from 'react-native'
import { shouldAutoExpandAdvanced } from './bot-settings-state'
import { NodePicker } from './node-picker'

export interface MobileBotFormHandle {
  submit: () => void
}

export interface MobileBotFormStatus {
  dirty: boolean
  busy: boolean
  reconciling: boolean
  uncertain: boolean
  reconciled: boolean
  canSubmit: boolean
}

export interface MobileBotFormValues {
  name: string
  instructions: string
  memory: string
  project: string
  agent: string
  model: string
  target_node: string | null
  cwd: string
}

function fromProfile(bot?: BotProfile | BotCreateInput | null): MobileBotFormValues {
  return {
    name: bot?.name ?? '',
    instructions: bot?.instructions ?? '',
    memory: bot?.memory ?? '',
    project: bot?.project ?? '',
    agent: bot?.agent ?? 'codex',
    model: bot?.model ?? '',
    target_node: bot?.target_node ?? null,
    cwd: bot?.cwd ?? '',
  }
}

interface MobileBotFormProps {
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
  onSubmit: (values: MobileBotFormValues, revision?: string) => Promise<void>
  onCancel?: () => void
  onRefresh?: () => void
  onRefreshNodes?: () => void
  editDraft?: { values: MobileBotFormValues; revision: string }
  onEditDraft?: (draft: { values: MobileBotFormValues; revision: string } | null) => void
  hideActions?: boolean
  formRef?: Ref<MobileBotFormHandle>
  onStatusChange?: (status: MobileBotFormStatus) => void
}

export function MobileBotForm({
  mode,
  bot,
  pendingRequest,
  nodes,
  nodesLoading,
  nodesError,
  busy,
  error,
  uncertain,
  reconciled,
  reconciling,
  onSubmit,
  onCancel,
  onRefresh,
  onRefreshNodes,
  hideActions,
  editDraft,
  onEditDraft,
  formRef,
  onStatusChange,
}: MobileBotFormProps) {
  const { state: botsState, store: botsStore } = useBots()
  const [localValues, setValues] = useState<MobileBotFormValues>(() => editDraft?.values ?? fromProfile(pendingRequest ?? bot))
  const values = useMemo(() => pendingRequest ? fromProfile(pendingRequest) : localValues, [pendingRequest, localValues])
  const initialRevision = pendingRequest && 'revision' in pendingRequest ? pendingRequest.revision : editDraft?.revision ?? bot?.revision ?? ''
  const [baseRevision, setBaseRevision] = useState(initialRevision)
  const [dirty, setDirty] = useState(Boolean(editDraft))
  const [advanced, setAdvanced] = useState(false)
  const [showRemoteReview, setShowRemoteReview] = useState(true)
  const [capturedDraft, setCapturedDraft] = useState<MobileBotFormValues | null>(null)
  const [validationError, setValidationError] = useState<string | null>(null)
  const submitInFlightRef = useRef(false)

  const resolvedReconciled =
    reconciled ??
    (mode === 'create'
      ? botsState.createState.reconciled
      : Boolean(bot && botsState.updateStateByBot[bot.bot_id]?.reconciled))
  const resolvedReconciling =
    reconciling ??
    (mode === 'create'
      ? botsState.createState.reconciling
      : Boolean(bot && botsState.updateStateByBot[bot.bot_id]?.reconciling))
  const resolvedNodesLoading = nodesLoading ?? botsState.nodesLoading
  const resolvedNodesError = nodesError ?? botsState.nodesError
  const handleRefreshNodes = onRefreshNodes ?? (() => void botsStore.refreshNodes())
  const handleReconcile =
    onRefresh ??
    (mode === 'create'
      ? () => void botsStore.reconcileCreate()
      : bot
        ? () => void botsStore.reconcileUpdate(bot.bot_id)
        : undefined)

  // If create reconciliation confirmed the bot was created on the server, close create panel cleanly.
  useEffect(() => {
    if (mode === 'create' && botsState.createState.reconciledBot && onCancel) {
      onCancel()
    }
  }, [mode, botsState.createState.reconciledBot, onCancel])

  const remoteChanged = mode === 'edit' && Boolean(bot && baseRevision && bot.revision !== baseRevision)

  // Sync untouched form only when not dirty, busy, or locked in an uncertain write.
  useEffect(() => {
    if (mode === 'edit' && bot && !dirty && !uncertain && !busy && bot.revision !== baseRevision) {
      setValues(fromProfile(bot))
      setBaseRevision(bot.revision)
    }
  }, [mode, bot, dirty, uncertain, busy, baseRevision])

  const remoteDiffs = useMemo(() => {
    if (!remoteChanged || !bot) return []
    return diffBotFormAgainstProfile(values, bot)
  }, [remoteChanged, bot, values])

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )

  const formBlocker = useMemo(
    () =>
      validateBotProfileInput(
        {
          name: values.name,
          agent: values.agent,
          target_node: values.target_node,
          cwd: values.cwd,
        },
        nodes,
      ),
    [values.name, values.agent, values.target_node, values.cwd, nodes],
  )

  const fieldsLocked = busy || uncertain || resolvedReconciling
  const submitBlockedByUncertain = uncertain && !resolvedReconciled
  const canSubmit = !busy && !resolvedReconciling && !submitBlockedByUncertain && (uncertain || !formBlocker)
  const hasAdvancedBlocker = Boolean(values.name.trim()) && Boolean(formBlocker)
  const autoExpandAdvanced = shouldAutoExpandAdvanced({
    pendingRequest: Boolean(pendingRequest),
    remoteDiffFields: remoteDiffs.map((diff) => diff.field),
    hasAdvancedBlocker,
  })
  const showAdvanced = advanced || autoExpandAdvanced

  const submitRef = useRef<() => Promise<void>>(async () => {})

  useImperativeHandle(formRef, () => ({
    submit: () => {
      void submitRef.current()
    },
  }), [])

  useEffect(() => {
    onStatusChange?.({
      dirty,
      busy,
      reconciling: resolvedReconciling,
      uncertain,
      reconciled: resolvedReconciled,
      canSubmit,
    })
  }, [onStatusChange, dirty, busy, resolvedReconciling, uncertain, resolvedReconciled, canSubmit])

  function patch<K extends keyof MobileBotFormValues>(key: K, value: MobileBotFormValues[K]) {
    if (fieldsLocked) return
    setDirty(true)
    setValidationError(null)
    const next = key === 'target_node' ? changeTarget(values, value, nodes)
      : key === 'agent' && value !== null ? changeAgent(values, value)
      : { ...values, [key]: value }
    setValues(next)
    onEditDraft?.({ values: next, revision: baseRevision })
  }

  function handleLoadLatestWithCapture() {
    if (!bot || fieldsLocked) return
    onEditDraft?.(null)
    setCapturedDraft({ ...values })
    setValues(fromProfile(bot))
    setBaseRevision(bot.revision)
    setDirty(false)
    setValidationError(null)
  }

  async function handleSubmit() {
    if (submitInFlightRef.current || busy || resolvedReconciling) return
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
      // Always submit original baseRevision in edit mode — never the newer remote revision with stale form edits.
      await onSubmit(values, mode === 'edit' ? baseRevision : undefined)
    } finally {
      submitInFlightRef.current = false
    }
  }
  submitRef.current = handleSubmit

  return (
    <Card>
      {mode === 'edit' && !hideActions ? (
        <View className="flex-row items-center justify-between gap-2">
          <Text role="heading" className="min-w-0 flex-1 text-base font-medium">{bot?.name}</Text>
          {onCancel ? (
            <Button variant="ghost" size="sm" onPress={onCancel} disabled={busy || resolvedReconciling}>
              <Text>关闭</Text>
            </Button>
          ) : null}
        </View>
      ) : null}

      <Text className="text-xs text-secondary">
        设置会同步到你的设备。请勿填写模型密钥。
      </Text>

      {remoteChanged && (dirty || uncertain) ? (
        <AlertPanel>
          <Text className="text-sm font-medium text-warning">此 Bot 设置已在其他设备更新</Text>
          <Text className="text-xs text-secondary">
            当前表单基于旧版本编辑。直接保存将按原版本提交并被服务端拒绝，避免覆盖其他设备的最新设置。
          </Text>
          {remoteDiffs.length > 0 && showRemoteReview ? (
            <View className="gap-1.5 rounded-control border border-border bg-surface p-2.5">
              {remoteDiffs.map((diff) => (
                <View key={diff.field} className="gap-0.5">
                  <Text className="text-xs font-medium text-foreground">{diff.label}</Text>
                  <Text className="text-xs text-secondary">远端最新：{diff.remote}</Text>
                  <Text className="text-xs text-secondary">当前编辑：{diff.local}</Text>
                </View>
              ))}
            </View>
          ) : null}
          <View className="flex-row flex-wrap gap-2">
            {remoteDiffs.length > 0 ? (
              <Button variant="ghost" size="sm" onPress={() => setShowRemoteReview((v) => !v)}>
                <Text>{showRemoteReview ? '收起变更对比' : `查看远端变更（${remoteDiffs.length} 项）`}</Text>
              </Button>
            ) : null}
            <Button
              variant="secondary"
              size="sm"
              onPress={handleLoadLatestWithCapture}
              disabled={fieldsLocked}
            >
              <Text>加载最新设置（保留本地草稿对照）</Text>
            </Button>
          </View>
        </AlertPanel>
      ) : null}

      {capturedDraft ? (
        <AlertPanel>
          <View className="flex-row items-center justify-between gap-2">
            <Text className="text-xs font-medium text-info">已加载最新设置，并保留刚才的草稿供对照</Text>
            <Button variant="ghost" size="sm" onPress={() => setCapturedDraft(null)}>
              <Text>收起</Text>
            </Button>
          </View>
          <Text className="text-xs text-secondary">名称：{capturedDraft.name || '（空）'}</Text>
          {capturedDraft.project ? <Text className="text-xs text-secondary">项目：{capturedDraft.project}</Text> : null}
          {capturedDraft.instructions ? (
            <Text className="text-xs text-secondary">指令：{capturedDraft.instructions}</Text>
          ) : null}
          {capturedDraft.memory ? <Text className="text-xs text-secondary">记忆：{capturedDraft.memory}</Text> : null}
          <Text className="text-xs text-secondary">
            代理：{capturedDraft.agent} · 模型：{capturedDraft.model || '节点默认'} · 目录：
            {capturedDraft.cwd || '（空）'}
          </Text>
        </AlertPanel>
      ) : null}

      {validationError ? (
        <AlertPanel>
          <Text className="text-sm text-danger">{validationError}</Text>
        </AlertPanel>
      ) : null}

      {error ? (
        <AlertPanel>
          <Text className="text-sm text-danger">{error}</Text>
          {uncertain && handleReconcile ? (
            <Button
              variant="secondary"
              size="sm"
              onPress={handleReconcile}
              disabled={resolvedReconciling || busy}
            >
              <Text>{resolvedReconciling ? ticketCopy.checking : ticketCopy.refreshStatus}</Text>
            </Button>
          ) : null}
        </AlertPanel>
      ) : null}

      <View className="gap-2">
        <Text className="text-sm font-medium text-foreground">名称</Text>
        <Input
          placeholder="给 Bot 起个名字"
          value={values.name}
          onChangeText={(text) => patch('name', text)}
          editable={!fieldsLocked}
        />
      </View>

      <View className="gap-2">
        <Text className="text-sm font-medium text-foreground">职责与指令（可选）</Text>
        <Textarea
          placeholder="希望它怎么帮你？"
          value={values.instructions}
          onChangeText={(text) => patch('instructions', text)}
          editable={!fieldsLocked}
        />
      </View>

      {!autoExpandAdvanced ? (
        <Button variant="ghost" className="self-start px-0" accessibilityState={{ expanded: showAdvanced }} onPress={() => setAdvanced(!advanced)}>
          <Text>{showAdvanced ? '收起更多设置' : '更多设置：记忆、模型与设备'}</Text>
        </Button>
      ) : null}
      {showAdvanced ? (
        <>
          <View className="gap-2">
            <Text className="text-sm font-medium text-foreground">项目背景（可选）</Text>
            <Input
              placeholder="例如：vibeface 移动端"
              value={values.project}
              onChangeText={(text) => patch('project', text)}
              editable={!fieldsLocked}
            />
          </View>

          <View className="gap-2">
            <Text className="text-sm font-medium text-foreground">长期记忆（显式维护，可选）</Text>
            <Textarea
              placeholder="记录跨对话需要长期记住的仓库约定或常用命令…"
              value={values.memory}
              onChangeText={(text) => patch('memory', text)}
              editable={!fieldsLocked}
            />
          </View>

          <View className="gap-2">
            <Text className="text-sm font-medium text-foreground">默认执行代理</Text>
            <Segmented
              options={agentOptions}
              value={values.agent}
              onChange={(next) => patch('agent', next)}
              disabled={fieldsLocked}
            />
            {!isBotAgent(values.agent.trim()) ? (
              <Text className="text-xs text-danger">
                当前代理「{values.agent || '未设置'}」不受支持，请改选 Codex、Claude Code 或 Antigravity。
              </Text>
            ) : null}
          </View>

          <View className="gap-2">
            <Text className="text-sm font-medium text-foreground">默认模型（可选，留空用节点默认）</Text>
            <Input
              placeholder="例如：o3 / claude-sonnet-4"
              value={values.model}
              onChangeText={(text) => patch('model', text)}
              editable={!fieldsLocked}
            />
          </View>

          <NodePicker
            label="默认目标节点（可选）"
            nodes={nodes}
            value={values.target_node}
            onChange={(next) => patch('target_node', next)}
            allowUnset
            disabled={fieldsLocked}
            refreshing={resolvedNodesLoading}
            nodesError={resolvedNodesError}
            onRefreshNodes={handleRefreshNodes}
          />

          <View className="gap-2">
            <Text className="text-sm font-medium text-foreground">默认工作目录（可选，绝对路径）</Text>
            <Input
              placeholder="/Users/name/project 或 C:\\work\\project"
              value={values.cwd}
              onChangeText={(text) => patch('cwd', text)}
              editable={!fieldsLocked}
            />
            <ProjectPicker key={values.target_node} nodes={nodes} target={values.target_node} cwd={values.cwd}
              disabled={fieldsLocked} onSelect={path => patch('cwd', path)} />
          </View>

        </>
      ) : null}

      <Text className="text-xs text-secondary">
        {uncertain
          ? resolvedReconciled
            ? '暂时没看到这次更改，重试会沿用原来的内容。'
            : '内容已保留，请先刷新状态。'
          : formBlocker ?? ''}
      </Text>

      {!hideActions ? (
        <View className="flex-row flex-wrap justify-end gap-2">
          {onCancel ? (
            <Button variant="secondary" size="sm" onPress={onCancel} disabled={busy || resolvedReconciling}>
              <Text>取消</Text>
            </Button>
          ) : null}
          <Button
            size="sm"
            onPress={() => void handleSubmit()}
            disabled={!canSubmit}
          >
            <Text>
              {busy
                ? '保存中…'
                : mode === 'create'
                  ? uncertain
                    ? '重试创建'
                    : '创建 Bot'
                  : uncertain
                    ? '重试保存'
                    : '保存设置'}
            </Text>
          </Button>
        </View>
      ) : null}
    </Card>
  )
}
