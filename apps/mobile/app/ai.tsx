import { SelectionItem } from '@/components/arc/selection'
import { Segmented } from '@/components/arc/segmented'
import { Textarea } from '@/components/arc/textarea'
import {
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  Layers,
  List,
  ListChecks,
  LoaderCircle,
  Lock,
  Monitor,
  Pencil,
  Play,
  PlugZap,
  Plus,
  RotateCw,
  Sparkles,
  Trash2,
  X,
  type LucideIcon,
} from 'lucide-react-native'
import { useEffect, useRef, useState } from 'react'
import { Alert, Modal, Platform, View } from 'react-native'
import { KeyboardAwareScrollView, KeyboardProvider } from 'react-native-keyboard-controller'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy } from '@vibeface/client/identity/copy.ts'
import {
  appServerLinkLabels,
  authenticationSourceLabels,
  botOnChange,
  canSetProviderEnvironment,
  effortLabel,
  effortOptions,
  endpointProtocolLabels,
  folderSuggestions,
  localProviderIds,
  managerAfterModelPick,
  messageOf,
  modelTyped,
  parseAppServerLink,
  parseEndpointModelLines,
  probeIssueText,
  providerGroups,
  providerIds,
  providerKeyName,
  providerNames,
  providerNeedsLogin,
  providerObservationLabels,
  providerObservationStates,
  providerPrimaryIssue,
  providerRowAction,
  providerStatusSummary,
  usesMultiToolMode,
  type AppServer,
  type AppServerLink,
  type AppServerMode,
  type Availability,
  type BackupPolicy,
  type EndpointProtocol,
  type ManagerSettings,
  type ModelChoice,
  type NodeSettingsResponse,
  type ProviderChange,
  type ProviderEndpoint,
  type ProviderId,
  type ProviderStatus,
} from '@vibeface/client/lib/node.ts'
import { folderLabels } from '@vibeface/client/workspace/bot-settings.ts'
import { ErrorText } from '@/components/action'
import { CopyableId, Details, EmptyState, SettingsGroup, SettingsRow, Skeleton, Toaster, providerIcons, toast, toneText, type Tone } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Switch } from '@/components/arc/switch'
import { Text } from '@/components/arc/text'
import { useLive } from '@/data/live'
import { Field, PathList, Retry } from '@/features/devices/remote-settings'
import { nodeSettingsResource, useSettingsResource } from '@/features/devices/settings-resource'
import { cn } from '@/lib/utils'

const disablePrimaryValue = '\u0000disable'

/**
 * Node Bot & Execution settings on Mobile — mirrors Web's OpenBot + Orca + Arc layout:
 * - Top flat group: Primary AI selector + instant-save Model & Effort + optional Backup Models (multi-tool).
 * - Single authoritative AI tools list: every provider appears ONCE (status pill + state-driven action, or execution Switch in multi-tool mode).
 * - Tapping any tool opens one flat native sheet modal for login step rail, API keys, execution model, custom endpoint, and folded advanced settings.
 */
export default function AiScreen() {
  const { ready } = useDevice()
  if (!ready) return <EmptyState icon={Sparkles} title="连接到节点后查看设置" className="flex-1 justify-center" />
  if (!ready.principal.can_manage && ready.principal.source !== 'local_session') return <EmptyState icon={Sparkles} title="只有管理设备能修改" className="flex-1 justify-center" />
  return (
    <KeyboardAwareScrollView
      bottomOffset={24}
      keyboardShouldPersistTaps="handled"
      contentInsetAdjustmentBehavior="automatic"
      contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12"
    >
      <AiSettings nodeName={ready.info.name || '当前节点'} />
    </KeyboardAwareScrollView>
  )
}

const availabilityMeta: Record<Availability, { tone: Tone; icon: LucideIcon }> = {
  ready: { tone: 'success', icon: CircleCheck },
  unverified: { tone: 'neutral', icon: CircleDashed },
  needs_setup: { tone: 'warning', icon: CircleAlert },
  starting: { tone: 'neutral', icon: LoaderCircle },
  missing: { tone: 'neutral', icon: CircleDashed },
}

const appServerModes: readonly { value: AppServerMode; label: string; icon: LucideIcon }[] = [
  { value: 'system', label: deviceCopy.appServer.system, icon: Monitor },
  { value: 'spawn', label: deviceCopy.appServer.spawn, icon: Play },
]

const protocolOptions: readonly { value: EndpointProtocol; label: string }[] = (
  ['openai_compatible', 'anthropic', 'openai'] as const
).map((value) => ({ value, label: endpointProtocolLabels[value] }))

const linkMeta: Record<AppServerLink['state'], [string, LucideIcon, string]> = {
  connected: ['text-success', CircleCheck, appServerLinkLabels.connected],
  starting: ['text-muted', LoaderCircle, appServerLinkLabels.starting],
  off: ['text-muted', CircleDashed, appServerLinkLabels.off],
  not_found: ['text-warning', CircleAlert, appServerLinkLabels.not_found],
  handshake_failed: ['text-warning', CircleAlert, appServerLinkLabels.handshake_failed],
  launch_failed: ['text-warning', CircleAlert, appServerLinkLabels.launch_failed],
}

type Change = Omit<ProviderChange, 'provider'>

function ProviderStatusPill({ item }: { item: ProviderStatus }) {
  const summary = providerStatusSummary(item, 'node')
  const meta = availabilityMeta[summary.state]
  return (
    <View className="flex-row items-center gap-1 rounded-pill bg-surface-muted px-2 py-0.5">
      <Icon as={meta.icon} className={cn('size-3.5', toneText[meta.tone])} />
      <Text className={cn('text-xs font-medium', toneText[meta.tone])}>{summary.label}</Text>
    </View>
  )
}

function AiSettings({ nodeName }: { nodeName: string }) {
  const { ready } = useDevice()
  const { value: response, busy, error, call, load, setError } = useSettingsResource(nodeSettingsResource)
  const live = useLive()
  const [batchBusy, setBatchBusyState] = useState(false)
  const [detecting, setDetecting] = useState(false)
  const [needsRead, setNeedsReadState] = useState(false)
  const writeLockRef = useRef(false)
  const batchBusyRef = useRef(false)
  const batchTokenRef = useRef(0)
  const needsReadRef = useRef(false)
  const setBatchBusy = (next: boolean) => {
    batchBusyRef.current = next
    setBatchBusyState(next)
  }
  const setNeedsRead = (next: boolean) => {
    needsReadRef.current = next
    setNeedsReadState(next)
  }
  const [detectStatus, setDetectStatus] = useState('')
  const [forceMultiTool, setForceMultiTool] = useState(false)
  const [sheetState, setSheetState] = useState<{ provider: ProviderId; advanced?: boolean } | null>(null)
  const responseRef = useRef(response)
  responseRef.current = response

  useEffect(() => {
    batchTokenRef.current += 1
    writeLockRef.current = false
    setBatchBusy(false)
    setDetecting(false)
    setNeedsRead(false)
    setDetectStatus('')
    setForceMultiTool(false)
    setSheetState(null)
  }, [ready])

  const starting = response?.providers.some((item) => item.state === 'starting')
  useEffect(() => {
    if (!starting || busy || batchBusy || needsRead) return
    const timer = setTimeout(() => void load(), 2000)
    return () => clearTimeout(timer)
  }, [response, busy, batchBusy, needsRead])

  const botState = response?.providers.find((item) => item.roles.includes('agent'))?.state
  const folders = response?.settings.roots.join('\n')
  useEffect(() => {
    if (folders !== undefined) {
      live?.refresh().then(
        () => setError((shown) => (shown?.at === 'refresh' ? null : shown)),
        (cause) => {
          if (ready?.isCurrent()) setError({ at: 'refresh', text: messageOf(cause, '读取最新内容') })
        },
      )
    }
  }, [botState, folders])

  const reloadSettings = async () => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current) return false
    const loaded = await load()
    if (connection.isCurrent() && loaded) setNeedsRead(false)
    return Boolean(loaded)
  }

  if (!response) return error ? <Retry error={error.text} onRetry={() => void reloadSettings()} /> : <Skeleton className="h-28 rounded-panel" />

  const { roots, manager } = response.settings
  const { shown, folded } = providerGroups(response.providers)
  const agentOptions = shown.filter((item) => item.supports.includes('agent'))
  const multiToolActive = usesMultiToolMode(response)
  const showMultiTool = multiToolActive || forceMultiTool
  const selectedPrimary = manager ? response.providers.find((item) => item.provider === manager.provider) ?? null : null
  const activeSheetItem = sheetState ? response.providers.find((item) => item.provider === sheetState.provider) ?? null : null
  const anyBusy = busy !== '' || batchBusy
  const writeDisabled = anyBusy || needsRead

  const reconcileAfterFailure = async (connection: typeof ready, at: string) => {
    if (!connection?.isCurrent()) return false
    const loaded = await load()
    if (!connection.isCurrent()) return false
    if (loaded) {
      setNeedsRead(false)
      setError({ at, text: '上次修改未完成，已重新读取当前设置。' })
      return true
    }
    setNeedsRead(true)
    return false
  }

  const runSingleWrite = async (at: string, op: () => Promise<unknown>): Promise<boolean> => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return false
    const token = ++batchTokenRef.current
    writeLockRef.current = true
    try {
      const ok = await op()
      if (!connection.isCurrent() || batchTokenRef.current !== token) return false
      if (!ok) {
        await reconcileAfterFailure(connection, at)
        return false
      }
      return true
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) writeLockRef.current = false
    }
  }

  const providerChange = (provider: ProviderId, key: string, value: Change) =>
    runSingleWrite(provider, () => call(`${provider}:${key}`, 'configure_provider', { provider, ...value }, provider))

  const saveManager = (provider: ProviderId, next: ManagerSettings, silent = false) =>
    runSingleWrite(provider, () => call(`${provider}:assistant_details`, 'configure_node', { roots, manager: next }, provider)).then((ok) => {
      if (ok && !silent) toast('已保存', 'success')
      return ok
    })

  const probeProvider = async (provider: ProviderId) => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return
    const token = ++batchTokenRef.current
    writeLockRef.current = true
    try {
      await call(`${provider}:probe`, 'provider_probe', { provider }, provider)
      if (connection.isCurrent() && batchTokenRef.current === token && live?.isCurrent()) {
        await live.refresh().catch(() => {})
      }
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) writeLockRef.current = false
    }
  }

  const testCodex = async (): Promise<AppServerLink | null> => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return null
    try {
      const link = parseAppServerLink(await connection.request('test_codex_app_server'))
      if (connection.isCurrent() && !writeLockRef.current && !batchBusyRef.current) void load()
      return link
    } catch (cause) {
      if (connection.isCurrent()) setError({ at: 'codex', text: messageOf(cause) })
      return null
    }
  }

  const detectLocal = async () => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return
    const token = ++batchTokenRef.current
    setBatchBusy(true)
    setDetecting(true)
    setDetectStatus(deviceCopy.ai.detectRunning)
    setError(null)
    const failures: string[] = []
    let readFailed = false
    try {
      for (const provider of localProviderIds) {
        if (!connection.isCurrent() || batchTokenRef.current !== token) return
        const ok = await call(`connect:${provider}`, 'configure_provider', { provider, connect_local: true }, 'connect')
        if (!connection.isCurrent() || batchTokenRef.current !== token) return
        if (!ok) {
          failures.push(providerNames[provider])
          const loaded = await load()
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!loaded) readFailed = true
        }
      }
      if (!connection.isCurrent() || batchTokenRef.current !== token) return
      if (live?.isCurrent()) await live.refresh().catch(() => {})
      setNeedsRead(readFailed)
      setDetectStatus(failures.length ? deviceCopy.ai.detectPartial : deviceCopy.ai.detectDone)
      if (failures.length) {
        setError({ at: 'connect', text: `${failures.join('、')} 未完成，点对应工具重试。` })
      } else {
        toast('检测完成', 'success')
      }
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) {
        setBatchBusy(false)
        setDetecting(false)
      }
    }
  }

  const selectSimplePrimary = async (target: ProviderStatus) => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return
    const current = responseRef.current
    if (!current) return
    const previous = current.settings.manager?.provider
    const alreadySimple = previous === target.provider && (!target.supports.includes('execution') || target.roles.includes('execution'))
    if (alreadySimple) return
    const token = ++batchTokenRef.current
    setBatchBusy(true)
    try {
      const ok = await call(`${target.provider}:bot`, 'configure_provider', {
        provider: target.provider,
        bot: true,
        ...(target.supports.includes('execution') ? { execution: true } : {}),
      }, target.provider)
      if (!connection.isCurrent() || batchTokenRef.current !== token) return
      if (!ok) {
        await reconcileAfterFailure(connection, target.provider)
        return
      }
      if (previous && previous !== target.provider) {
        const prevItem = current.providers.find((item) => item.provider === previous)
        if (prevItem?.roles.includes('execution')) {
          const cleared = await call(`${previous}:execution`, 'configure_provider', { provider: previous, execution: false }, previous)
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!cleared) {
            await reconcileAfterFailure(connection, previous)
            return
          }
        }
      }
      toast(deviceCopy.ai.switchedTo(providerNames[target.provider]), 'success')
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) setBatchBusy(false)
    }
  }

  const selectCoordinator = (target: ProviderStatus) => {
    if (showMultiTool) {
      if (manager?.provider === target.provider) return
      void providerChange(target.provider, 'bot', botOnChange(response, target)).then((ok) => {
        if (ok) toast(deviceCopy.ai.coordinatorSwitched(providerNames[target.provider]), 'success')
      })
    } else {
      void selectSimplePrimary(target)
    }
  }

  const simplifyToPrimary = async () => {
    const connection = ready
    if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return
    const current = responseRef.current
    if (!current) return
    const curManager = current.settings.manager
    const activeExec = current.providers.filter((item) => item.roles.includes('execution'))
    const keep = curManager?.provider ?? activeExec[0]?.provider ?? null
    const token = ++batchTokenRef.current
    setBatchBusy(true)
    try {
      if (keep) {
        const keepItem = current.providers.find((item) => item.provider === keep)
        if (keepItem && (!keepItem.roles.includes('agent') || (keepItem.supports.includes('execution') && !keepItem.roles.includes('execution')))) {
          const ok = await call(`${keep}:bot`, 'configure_provider', {
            provider: keep,
            bot: true,
            ...(keepItem.supports.includes('execution') ? { execution: true } : {}),
          }, keep)
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!ok) {
            await reconcileAfterFailure(connection, keep)
            return
          }
        }
        for (const extra of activeExec) {
          if (extra.provider !== keep) {
            const ok = await call(`${extra.provider}:execution`, 'configure_provider', { provider: extra.provider, execution: false }, extra.provider)
            if (!connection.isCurrent() || batchTokenRef.current !== token) return
            if (!ok) {
              await reconcileAfterFailure(connection, extra.provider)
              return
            }
          }
        }
        if (curManager && curManager.backup.candidates.length > 0) {
          const ok = await call(`${keep}:assistant_details`, 'configure_node', {
            roots: current.settings.roots,
            manager: { ...curManager, provider: keep, backup: { automatic: false, candidates: [] } },
          }, keep)
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!ok) {
            await reconcileAfterFailure(connection, keep)
            return
          }
        }
      }
      setForceMultiTool(false)
      toast(deviceCopy.ai.backToSingle, 'success')
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) setBatchBusy(false)
    }
  }

  const confirmDisableAll = () => {
    Alert.alert('停用 AI？', '停用后，节点不再回复 Bot 消息或执行任务。', [
      { text: '取消', style: 'cancel' },
      {
        text: deviceCopy.ai.disableLabel,
        style: 'destructive',
        onPress: () => {
          void (async () => {
            const connection = ready
            if (!connection?.isCurrent() || writeLockRef.current || batchBusyRef.current || needsReadRef.current) return
            const latest = responseRef.current
            if (!latest) return
            const token = ++batchTokenRef.current
            setBatchBusy(true)
            try {
              if (latest.settings.manager) {
                const ok = await call(`${latest.settings.manager.provider}:bot`, 'configure_provider', { provider: latest.settings.manager.provider, bot: false }, latest.settings.manager.provider)
                if (!connection.isCurrent() || batchTokenRef.current !== token) return
                if (!ok) {
                  await reconcileAfterFailure(connection, latest.settings.manager.provider)
                  return
                }
              }
              for (const item of latest.providers) {
                if (item.roles.includes('execution')) {
                  const ok = await call(`${item.provider}:execution`, 'configure_provider', { provider: item.provider, execution: false }, item.provider)
                  if (!connection.isCurrent() || batchTokenRef.current !== token) return
                  if (!ok) {
                    await reconcileAfterFailure(connection, item.provider)
                    return
                  }
                }
              }
              toast(deviceCopy.ai.disabled, 'success')
            } finally {
              if (connection.isCurrent() && batchTokenRef.current === token) setBatchBusy(false)
            }
          })()
        },
      },
    ])
  }

  const openSheet = (provider: ProviderId, advanced = false) => setSheetState({ provider, advanced })

  const primarySummary = selectedPrimary ? providerStatusSummary(selectedPrimary, 'node') : null
  const primaryAction = selectedPrimary ? providerRowAction(selectedPrimary) : null
  const primaryError = selectedPrimary && error?.at === selectedPrimary.provider ? error.text : ''

  const primaryChoices: [string, string][] = [
    ...(!manager ? [['', deviceCopy.ai.unset] as [string, string]] : []),
    ...agentOptions.map((item): [string, string] => [item.provider, providerNames[item.provider]]),
    ...(manager ? [[disablePrimaryValue, deviceCopy.ai.disableAi] as [string, string]] : []),
  ]

  return (
    <View className="gap-6">
      {needsRead ? (
        <View className="flex-row flex-wrap items-center justify-between gap-2 rounded-panel border border-warning-border bg-warning-subtle/40 px-4 py-3">
          <Text className="min-w-0 flex-1 text-sm text-warning">{deviceCopy.ai.unsavedRead}</Text>
          <Button variant="secondary" disabled={anyBusy} onPress={() => void reloadSettings()}>
            <Text>重新读取</Text>
          </Button>
        </View>
      ) : null}

      {/* Section 1: Top Primary AI / Coordinator Group */}
      <View className="gap-2">
        <View className="gap-0.5 px-1">
          <View className="flex-row items-center gap-2">
            <Icon as={Bot} className="size-4 text-secondary" />
            <Text role="heading" className="text-base font-medium">
              {showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle}
            </Text>
          </View>
          <Text numberOfLines={1} className="text-sm text-muted">
            {nodeName} · {showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}
          </Text>
        </View>

        <View className="overflow-hidden rounded-panel border border-border bg-surface">
          {/* Row 1: Primary AI picker */}
          <View className="gap-2 p-4">
            {agentOptions.length ? (
              <>
                <View className="flex-row items-center justify-between gap-2">
                  <Text className="text-sm font-medium">{showMultiTool ? deviceCopy.ai.conversationAi : deviceCopy.ai.currentPrimary}</Text>
                  {selectedPrimary ? <ProviderStatusPill item={selectedPrimary} /> : null}
                </View>
                <OptionPicker
                  label={showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle}
                  options={primaryChoices}
                  value={manager?.provider ?? ''}
                  disabled={writeDisabled}
                  onChange={(next) => {
                    if (next === disablePrimaryValue) {
                      confirmDisableAll()
                      return
                    }
                    const target = agentOptions.find((item) => item.provider === next)
                    if (target) selectCoordinator(target)
                  }}
                />
              </>
            ) : (
              <Text className="text-sm text-muted">{deviceCopy.ai.noToolsHint}</Text>
            )}
          </View>

          {/* Row 2: Instant-save Model & Effort */}
          {selectedPrimary && manager ? (
            <View className="border-t border-border p-4">
              <InstantModelAndEffort
                key={manager.provider}
                manager={manager}
                models={selectedPrimary.probe.catalog.state === 'available' ? selectedPrimary.probe.catalog.models : null}
                working={writeDisabled}
                save={(next) => saveManager(selectedPrimary.provider, next)}
              />
            </View>
          ) : null}

          {/* Row 3: Compact single-line fix strip when selected AI needs setup or errored */}
          {selectedPrimary && (primarySummary?.state === 'needs_setup' || primaryError) ? (
            <View className="gap-2 border-t border-border px-4 py-3">
              {primarySummary?.state === 'needs_setup' && primaryAction ? (
                <View className="flex-row flex-wrap items-center justify-between gap-2">
                  <View className="min-w-0 flex-1 flex-row items-center gap-2">
                    <Icon as={CircleAlert} className="size-4 text-warning" />
                    <Text numberOfLines={2} className="min-w-0 flex-1 text-sm text-warning">
                      {primarySummary.detail ?? deviceCopy.ai.needsConfig}
                    </Text>
                  </View>
                  {primaryAction.kind === 'spawn' && selectedPrimary.app_server ? (
                    <Button
                      variant="secondary"
                      disabled={writeDisabled}
                      onPress={() => void providerChange(selectedPrimary.provider, 'app_server', { app_server: { mode: 'spawn', socket: selectedPrimary.app_server?.socket ?? null } })}
                    >
                      <Text>{primaryAction.label}</Text>
                    </Button>
                  ) : (
                    <Button variant="secondary" onPress={() => openSheet(selectedPrimary.provider, primaryAction.kind === 'config')}>
                      <Text>{primaryAction.label}</Text>
                    </Button>
                  )}
                </View>
              ) : null}
              {primaryError ? <ErrorText error={primaryError} /> : null}
            </View>
          ) : null}

          {/* Row 4 (Multi-Tool Mode only): Backup Models */}
          {showMultiTool && selectedPrimary && manager ? (
            <View className="border-t border-border px-3 py-1">
              <Details
                label={`${deviceCopy.ai.backupTitle} · ${manager.backup.candidates.length ? deviceCopy.ai.backupCount(manager.backup.candidates.length) : deviceCopy.ai.backupOff}`}
                open={manager.backup.candidates.length > 0}
              >
                <BackupPolicyForm
                  key={`${manager.provider}:${JSON.stringify(manager.backup)}`}
                  manager={manager}
                  working={writeDisabled}
                  save={(next) => saveManager(selectedPrimary.provider, next)}
                />
              </Details>
            </View>
          ) : null}
        </View>
      </View>

      {/* Section 2: Single Authoritative AI Tools List (EVERY provider appears ONCE!) */}
      <View className="gap-2">
        <View className="flex-row items-center justify-between gap-3 px-1">
          <View className="min-w-0 flex-1 gap-0.5">
            <View className="flex-row items-center gap-2">
              <Icon as={ListChecks} className="size-4 text-secondary" />
              <Text role="heading" className="text-base font-medium">{deviceCopy.ai.toolsTitle}</Text>
            </View>
            <Text className="text-sm text-muted">
              {showMultiTool ? deviceCopy.ai.toolsMultiDescription : deviceCopy.ai.toolsSimpleDescription}
            </Text>
          </View>
          <Button variant="secondary" disabled={writeDisabled} onPress={() => void detectLocal()}>
            <Icon as={detecting ? LoaderCircle : PlugZap} />
            <Text>{deviceCopy.ai.detectLabel}</Text>
          </Button>
        </View>
        {detectStatus ? <Text className="px-1 text-sm text-muted">{detectStatus}</Text> : null}
        {error && error.at === 'connect' ? <ErrorText error={error.text} /> : null}

        <View className="overflow-hidden rounded-panel border border-border bg-surface">
          {shown.length ? (
            shown.map((item, index) => {
              const isPrimary = manager?.provider === item.provider
              const execEnabled = item.roles.includes('execution')
              const summary = providerStatusSummary(item, 'node')
              const action = providerRowAction(item)
              const secondLine = showMultiTool && execEnabled && item.execution_model
                ? deviceCopy.ai.executionModelLine(item.execution_model)
                : summary.state === 'needs_setup' && summary.detail
                  ? summary.detail
                  : showMultiTool && !execEnabled && !manager
                    ? deviceCopy.ai.enableAsCoordinator
                    : null
              const rowError = !isPrimary && error?.at === item.provider ? error.text : ''

              return (
                <View key={item.provider} className={cn(index > 0 && 'border-t border-border')}>
                  <View className="min-h-14 flex-row items-center gap-2 px-4 py-2.5">
                    <SelectionItem
                      accessibilityRole="button"
                      accessibilityLabel={`${providerNames[item.provider]}，${summary.label}`}
                      onPress={() => openSheet(item.provider)}
                      className="min-h-11 min-w-0 flex-1 flex-row items-center gap-3 active:opacity-75"
                    >
                      <Icon as={providerIcons[item.provider]} className="size-5 text-secondary" />
                      <View className="min-w-0 flex-1 gap-0.5">
                        <View className="flex-row flex-wrap items-center gap-2">
                          <Text numberOfLines={1} className="shrink font-medium">{providerNames[item.provider]}</Text>
                          {isPrimary ? (
                            <View className="rounded-pill bg-surface-muted px-2 py-0.5">
                              <Text className="text-xs font-medium">{deviceCopy.ai.roleBadge(showMultiTool)}</Text>
                            </View>
                          ) : null}
                          <ProviderStatusPill item={item} />
                        </View>
                        {secondLine ? (
                          <Text numberOfLines={1} className={cn('text-sm', summary.state === 'needs_setup' ? 'text-warning' : 'text-muted')}>
                            {secondLine}
                          </Text>
                        ) : null}
                      </View>
                      {showMultiTool ? <Icon as={ChevronRight} className="size-4 text-muted" /> : null}
                    </SelectionItem>

                    {showMultiTool ? (
                      item.supports.includes('execution') ? (
                        <Switch
                          accessibilityLabel={`${providerNames[item.provider]} ${deviceCopy.roles.execution.label}`}
                          value={execEnabled}
                          disabled={writeDisabled}
                          onValueChange={() => void providerChange(item.provider, 'execution', { execution: !execEnabled })}
                        />
                      ) : null
                    ) : (
                      <Button
                        variant={action.kind === 'config' ? 'ghost' : 'secondary'}
                        disabled={action.kind === 'spawn' && writeDisabled}
                        onPress={() => {
                          if (action.kind === 'spawn' && item.app_server) {
                            void providerChange(item.provider, 'app_server', { app_server: { mode: 'spawn', socket: item.app_server.socket } })
                          } else {
                            openSheet(item.provider, false)
                          }
                        }}
                      >
                        <Text>{action.label}</Text>
                        {action.kind === 'config' ? <Icon as={ChevronRight} className="size-4 text-muted" /> : null}
                      </Button>
                    )}
                  </View>
                  {rowError ? <View className="px-4 pb-3"><ErrorText error={rowError} /></View> : null}
                </View>
              )
            })
          ) : (
            <View className="p-4">
              <Text className="text-sm text-muted">{deviceCopy.ai.noToolsInstalled}</Text>
            </View>
          )}

          {folded.length ? (
            <View className="border-t border-border px-2 py-1">
              <Details label={deviceCopy.ai.missingInstalled(folded.map((item) => providerNames[item.provider]))} open={!shown.length}>
                <View className="gap-1 pb-2">
                  {folded.map((item) => (
                    <View key={item.provider} className="min-h-12 flex-row items-center gap-3 px-2">
                      <Icon as={providerIcons[item.provider]} className="size-4 text-muted" />
                      <Text className="min-w-0 flex-1 text-sm text-muted">{providerNames[item.provider]}</Text>
                      <Button variant="ghost" onPress={() => openSheet(item.provider)}>
                        <Text>{deviceCopy.ai.configureLabel}</Text>
                      </Button>
                    </View>
                  ))}
                </View>
              </Details>
            </View>
          ) : null}
        </View>
      </View>

      {/* Section 3: Allowed Project Folders */}
      <PathList
        label="可用文件夹"
        description={deviceCopy.folders}
        items={roots}
        shown={response.display_paths}
        suggested={folderSuggestions(response)}
        busy={writeDisabled}
        onChange={(next) => void runSingleWrite('roots', () => call('roots', 'configure_node', { roots: next, manager }, 'roots'))}
      />
      {error && ['roots', 'refresh', ''].includes(error.at) ? <ErrorText error={error.text} /> : null}

      {/* Section 4: Progressive toggle for Multi-Tool Collaboration */}
      <SettingsGroup>
        <SettingsRow icon={Layers} label={deviceCopy.ai.multiToolTitle} description={deviceCopy.ai.multiToolDescription}>
          <Switch
            accessibilityLabel={deviceCopy.ai.multiToolTitle}
            value={showMultiTool}
            disabled={writeDisabled}
            onValueChange={(next) => {
              if (next) {
                setForceMultiTool(true)
              } else if (multiToolActive) {
                Alert.alert('切回单 AI？', '保留当前主力，关闭其余执行与备用模型。', [
                  { text: '取消', style: 'cancel' },
                  { text: '确认', onPress: () => void simplifyToPrimary() },
                ])
              } else {
                setForceMultiTool(false)
              }
            }}
          />
        </SettingsRow>
      </SettingsGroup>

      {/* Flat native configuration sheet for any provider */}
      <ProviderConfigModal
        item={activeSheetItem}
        showMultiTool={showMultiTool}
        openAdvanced={sheetState?.advanced}
        response={response}
        busy={busy}
        working={writeDisabled}
        error={activeSheetItem && error?.at === activeSheetItem.provider ? error.text : ''}
        onClose={() => setSheetState(null)}
        onProbe={() => activeSheetItem ? probeProvider(activeSheetItem.provider) : Promise.resolve()}
        onTest={testCodex}
        onMakePrimary={() => { if (activeSheetItem) selectCoordinator(activeSheetItem) }}
        onChange={(key, value) => activeSheetItem ? providerChange(activeSheetItem.provider, key, value) : Promise.resolve(false)}
        onSaveManager={(next) => activeSheetItem ? saveManager(activeSheetItem.provider, next) : Promise.resolve(false)}
      />
    </View>
  )
}

/** Instant-save Model & Effort pickers (only custom model text shows `保存`). */
function InstantModelAndEffort({
  manager,
  models,
  working,
  save,
}: {
  manager: ManagerSettings
  models: ModelChoice[] | null
  working: boolean
  save(manager: ManagerSettings): Promise<boolean>
}) {
  const [customModel, setCustomModel] = useState(manager.model)
  const [chosenTyping, setTyping] = useState<boolean | null>(null)
  useEffect(() => {
    setCustomModel(manager.model)
    setTyping(null)
  }, [manager.model])
  const copy = deviceCopy.botModel
  const typing = chosenTyping ?? modelTyped(manager.model, models)
  const cursor = manager.provider === 'cursor'
  const activeModelId = typing ? customModel.trim() : manager.model.trim()
  const selected = models?.find((model) => (activeModelId ? model.id === activeModelId : model.default))
  const reasoningEffort = selected?.effort.state === 'provider_controlled' ? null : manager.reasoning_effort
  const efforts = selected?.effort.state === 'provider_controlled'
    ? []
    : selected?.effort.state === 'selectable'
      ? selected.effort.options
      : effortOptions(manager.provider)
  const customDirty = customModel.trim() !== manager.model
  const customInvalid = cursor && !customModel.trim()

  const effortChoices: [string, string][] = [
    ['', effortLabel(null)],
    ...(reasoningEffort && !efforts.includes(reasoningEffort) ? [[reasoningEffort, effortLabel(reasoningEffort)] as [string, string]] : []),
    ...efforts.map((effort): [string, string] => [effort, effortLabel(effort)]),
  ]

  const commitModel = (nextModel: string) => {
    const next = managerAfterModelPick(manager, models, nextModel)
    if (next) void save(next)
  }

  return (
    <View className="gap-3">
      <Field label={copy.label}>
        {models && !typing ? (
          <ModelPicker
            models={models}
            value={manager.model}
            required={cursor}
            working={working}
            copy={copy}
            pick={commitModel}
            other={() => { setTyping(true); setCustomModel(manager.model) }}
          />
        ) : (
          <View className="flex-row items-center gap-2">
            <Input
              accessibilityLabel={copy.label}
              className="min-w-0 flex-1"
              autoCapitalize="none"
              autoCorrect={false}
              placeholder={cursor ? 'auto' : copy.default}
              value={customModel}
              editable={!working}
              onChangeText={(next) => {
                setTyping(true)
                setCustomModel(next)
              }}
            />
            {customDirty ? (
              <Button variant="secondary" disabled={working || customInvalid} onPress={() => commitModel(customModel.trim())}>
                <Text>保存</Text>
              </Button>
            ) : null}
            {models ? (
              <Button
                variant="ghost"
                iconOnly
                accessibilityLabel={copy.pick}
                disabled={working}
                onPress={() => {
                  setTyping(false)
                  setCustomModel(manager.model)
                }}
              >
                <Icon as={List} />
              </Button>
            ) : null}
          </View>
        )}
      </Field>

      <Field label={deviceCopy.ai.effortLabel}>
        {efforts.length ? (
          <OptionPicker
            label={deviceCopy.ai.effortLabel}
            options={effortChoices}
            value={reasoningEffort ?? ''}
            disabled={working || (cursor && !manager.model.trim())}
            onChange={(val) => {
              if (working || (cursor && !manager.model.trim())) return
              const nextEffort = val || null
              if (nextEffort !== manager.reasoning_effort) {
                void save({ ...manager, reasoning_effort: nextEffort })
              }
            }}
          />
        ) : (
          <Text className="text-sm text-muted">自动</Text>
        )}
      </Field>
    </View>
  )
}

function BackupPolicyForm({
  manager,
  working,
  save,
}: {
  manager: ManagerSettings
  working: boolean
  save(manager: ManagerSettings): Promise<boolean>
}) {
  const [policy, setPolicy] = useState(manager.backup)
  const dirty = JSON.stringify(policy) !== JSON.stringify(manager.backup)
  const invalid = policy.candidates.some((candidate) => !candidate.model.trim())

  return (
    <View className="gap-3 pb-2">
      <BackupPolicyEditor policy={policy} disabled={working} change={setPolicy} />
      {dirty ? (
        <Button
          variant="secondary"
          className="self-start"
          disabled={working || invalid}
          onPress={() =>
            void save({
              ...manager,
              backup: {
                ...policy,
                candidates: policy.candidates.map((candidate) => ({ ...candidate, model: candidate.model.trim() })),
              },
            })
          }
        >
          <Text>保存</Text>
        </Button>
      ) : null}
    </View>
  )
}

/** Flat native sheet modal: Status → Step Rail Login → Keys → Execution Model → Custom Endpoint → Folded Advanced. */
function ProviderConfigModal({
  item,
  showMultiTool = false,
  openAdvanced = false,
  response,
  busy,
  working,
  error,
  onClose,
  onProbe,
  onTest,
  onMakePrimary,
  onChange,
  onSaveManager,
}: {
  item: ProviderStatus | null
  showMultiTool?: boolean
  openAdvanced?: boolean
  response: NodeSettingsResponse
  busy: string
  working: boolean
  error: string
  onClose(): void
  onProbe(): Promise<unknown>
  onTest(): Promise<AppServerLink | null>
  onMakePrimary(): void
  onChange(key: string, value: Change): Promise<boolean>
  onSaveManager(manager: ManagerSettings): Promise<boolean>
}) {
  const insets = useSafeAreaInsets()
  const [bin, setBin] = useState(item?.bin ?? '')
  const manager = item && item.roles.includes('agent') ? response.settings.manager : null
  const [workspaceDraft, setWorkspaceDraft] = useState(manager?.workspace ?? '')

  useEffect(() => {
    if (item) setBin(item.bin)
  }, [item?.provider, item?.bin])
  useEffect(() => {
    setWorkspaceDraft(manager?.workspace ?? '')
  }, [manager?.provider, manager?.workspace])

  if (!item) return null

  const name = providerNames[item.provider]
  const bot = item.roles.includes('agent')
  const execution = item.roles.includes('execution')
  const models = item.probe.catalog.state === 'available' ? item.probe.catalog.models : null
  const issue = providerPrimaryIssue(item)
  const needsLogin = providerNeedsLogin(item)
  const display = response.display_paths
  const hasRequiredKeys = item.app_server?.mode !== 'system' && item.env.some((row) => row.required && canSetProviderEnvironment(item.provider, row.name))
  const canPromote = !bot && item.supports.includes('agent') && (item.installed || item.app_server?.mode === 'system')
  const advancedIssue = Boolean(issue && issue.code !== 'env_missing')

  return (
    <Modal visible animationType="slide" presentationStyle="pageSheet" onRequestClose={onClose}>
      <KeyboardProvider>
        <View key={item.provider} className="flex-1 bg-background" style={{ paddingTop: Platform.OS === 'android' ? insets.top : 0 }}>
          <View className="flex-row items-center gap-3 border-b border-border px-4 py-3">
            <Icon as={providerIcons[item.provider]} className="size-5 text-secondary" />
            <View className="min-w-0 flex-1">
              <Text role="heading" numberOfLines={1} className="text-base font-medium">{name}</Text>
              <Text numberOfLines={1} className="text-xs text-muted">{authenticationSourceLabels[item.authentication_source]}</Text>
            </View>
            <Button variant="ghost" iconOnly accessibilityLabel="关闭" onPress={onClose}>
              <Icon as={X} className="size-5" />
            </Button>
          </View>

          <KeyboardAwareScrollView
            bottomOffset={24}
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{ paddingBottom: Math.max(32, insets.bottom + 24) }}
            contentContainerClassName="w-full max-w-3xl self-center gap-6 p-5"
          >
            {/* Status & top actions */}
            <View className="gap-3">
              <View className="flex-row flex-wrap items-center justify-between gap-2">
                <View className="flex-row items-center gap-2">
                  <ProviderStatusPill item={item} />
                  {item.probe.checked_at_ms ? (
                    <Text className="text-xs text-muted">{new Date(item.probe.checked_at_ms).toLocaleTimeString()}</Text>
                  ) : null}
                </View>
                <View className="flex-row flex-wrap items-center gap-2">
                  {canPromote ? (
                    <Button variant="secondary" disabled={working} onPress={onMakePrimary}>
                      <Text>{deviceCopy.ai.setAsRole(showMultiTool)}</Text>
                    </Button>
                  ) : null}
                  <Button variant="secondary" disabled={working} onPress={() => void onProbe()}>
                    <Icon as={busy === `${item.provider}:probe` ? LoaderCircle : RotateCw} />
                    <Text>检查</Text>
                  </Button>
                </View>
              </View>
              {!item.installed && item.app_server?.mode !== 'system' ? (
                <View className="rounded-control border border-border bg-surface-muted/40 p-3">
                  <Text className="text-sm text-muted">节点未检测到 {name}，装好后重测或在下方「高级设置」填路径。</Text>
                </View>
              ) : null}
              {error ? <ErrorText error={error} /> : null}
            </View>

            {/* Compact 2-step login rail */}
            {item.setup ? (
              needsLogin ? (
                <View className="gap-3 border-t border-border pt-4">
                  <Text className="font-medium">登录 {name}</Text>
                  <View className="flex-row gap-3">
                    <View className="size-6 items-center justify-center rounded-pill bg-surface-muted">
                      <Text className="text-xs font-medium">1</Text>
                    </View>
                    <View className="min-w-0 flex-1 gap-2">
                      <Text className="text-sm text-muted">{deviceCopy.ai.loginCommand(item.provider === 'cursor')}</Text>
                      {item.setup.directory ? <Text selectable className="font-mono text-sm text-muted">{display[item.setup.directory] ?? item.setup.directory}</Text> : null}
                      <CopyableId value={item.setup.command} label={deviceCopy.ai.loginCommandTitle(name)} />
                    </View>
                  </View>
                  <View className="flex-row items-center gap-3">
                    <View className="size-6 items-center justify-center rounded-pill bg-surface-muted">
                      <Text className="text-xs font-medium">2</Text>
                    </View>
                    <Text className="min-w-0 flex-1 text-sm text-muted">{deviceCopy.ai.loginRefresh}</Text>
                    <Button variant="secondary" disabled={working} onPress={() => void onProbe()}>
                      <Icon as={busy === `${item.provider}:probe` ? LoaderCircle : RotateCw} />
                      <Text>检查</Text>
                    </Button>
                  </View>
                </View>
              ) : (
                <Details label={deviceCopy.ai.loginFold}>
                  <Text className="text-sm text-muted">{deviceCopy.ai.loginSwitch}</Text>
                  {item.setup.directory ? <Text selectable className="font-mono text-sm text-muted">{display[item.setup.directory] ?? item.setup.directory}</Text> : null}
                  <CopyableId value={item.setup.command} label={deviceCopy.ai.loginCommandTitle(name)} />
                </Details>
              )
            ) : null}

            {/* Required API keys */}
            {hasRequiredKeys ? (
              <View className="gap-2 border-t border-border pt-4">
                <Text className="text-base font-medium">密钥</Text>
                <Variables key={`${item.provider}:req`} item={item} required working={working} change={onChange} />
              </View>
            ) : null}

            {/* Execution default model (instant-save dropdown) */}
            {execution ? (
              <View className="gap-2 border-t border-border pt-4">
                <ExecutionDetails
                  key={`${item.execution_model}:${item.provider}`}
                  model={item.execution_model}
                  models={models}
                  working={working}
                  save={(model) =>
                    onChange('execution_model', { execution_model: model }).then((ok) => {
                      if (ok) toast('已保存', 'success')
                      return ok
                    })
                  }
                />
                {'issue' in item.execution_readiness ? (
                  <Text className="text-sm text-muted">{probeIssueText(item.provider, item.execution_readiness.issue)}</Text>
                ) : null}
              </View>
            ) : null}

            {/* opencode custom model service */}
            {item.provider === 'opencode' ? (
              <View className="gap-3 border-t border-border pt-4">
                <Text className="text-base font-medium">{deviceCopy.ai.endpointTitle}</Text>
                <EndpointDetails key={JSON.stringify(item.endpoint)} endpoint={item.endpoint} working={working} save={onChange} />
              </View>
            ) : null}

            {/* Single flat Advanced disclosure */}
            <View className="border-t border-border pt-4">
              <Details label={deviceCopy.ai.diagnosticsTitle} open={openAdvanced || advancedIssue}>
                <View className="gap-5 pt-2">
                  {item.app_server ? (
                    <AppServerSettings
                      key={item.roles.join()}
                      server={item.app_server}
                      home={item.home}
                      sessions={item.sessions}
                      display={display}
                      working={working}
                      blocked={issue?.code === 'bin_missing'}
                      save={onChange}
                      test={onTest}
                    />
                  ) : null}

                  <Field label={deviceCopy.ai.binPath}>
                    <SaveRow
                      label={deviceCopy.ai.binPath}
                      value={bin}
                      saved={item.bin}
                      placeholder={item.bin.split(/[\\/]/).pop() ?? ''}
                      mono
                      working={working}
                      onChange={setBin}
                      onSave={() => void onChange('bin', { bin: bin.trim() }).then((ok) => { if (ok) toast('已保存', 'success') })}
                    />
                  </Field>

                  {manager ? (
                    <Field label={folderLabels.botRun}>
                      <SaveRow
                        label={folderLabels.botRun}
                        value={workspaceDraft}
                        saved={manager.workspace}
                        placeholder={manager.workspace}
                        mono
                        working={working}
                        onChange={setWorkspaceDraft}
                        onSave={() => void onSaveManager({ ...manager, workspace: workspaceDraft.trim() })}
                      />
                    </Field>
                  ) : null}

                  <Variables key={`${item.provider}:env`} item={item} required={false} working={working} change={onChange} />

                  <View className="gap-1.5 border-t border-border pt-4">
                    <Text className="text-sm font-medium">{deviceCopy.ai.checkRecord}</Text>
                    <Text className="text-sm text-muted">{deviceCopy.ai.checkedAt(item.probe.checked_at_ms)}</Text>
                    {item.observed
                      ? Object.entries(item.observed).map(([key, observation]) => (
                          <Text key={key} className="text-sm text-muted">
                            {providerObservationLabels[key]} · {providerObservationStates[observation.status]}
                          </Text>
                        ))
                      : null}
                    {item.probe.catalog.state === 'available' && item.probe.catalog.coverage === 'partial' ? (
                      <Text className="text-sm text-muted">{deviceCopy.ai.partialCatalog}</Text>
                    ) : null}
                    {item.probe.catalog.state === 'unavailable' ? (
                      <Text className="text-sm text-muted">{deviceCopy.ai.unavailableCatalog}</Text>
                    ) : null}
                    {issue?.code === 'launch_failed' ? (
                      <View className="gap-1 pt-1">
                        <Text className="text-sm font-medium text-warning">{deviceCopy.ai.launchFailedReason}</Text>
                        <Text selectable className="font-mono text-xs text-muted">{issue.detail}</Text>
                      </View>
                    ) : null}
                  </View>
                </View>
              </Details>
            </View>
          </KeyboardAwareScrollView>
          <Toaster bottom={Math.max(20, insets.bottom + 12)} />
        </View>
      </KeyboardProvider>
    </Modal>
  )
}

function AppServerSettings({
  server,
  home,
  sessions,
  display,
  working,
  blocked = false,
  save,
  test,
}: {
  server: AppServer
  home: string | null
  sessions: string | null
  display: Record<string, string>
  working: boolean
  blocked?: boolean
  save(key: string, change: Change): Promise<boolean>
  test(): Promise<AppServerLink | null>
}) {
  const [draft, setDraft] = useState({ mode: server.mode, socket: server.socket ?? '' })
  const [invalid, setInvalid] = useState(false)
  const [tested, setTested] = useState<AppServerLink | null>(null)
  const [testing, setTesting] = useState(false)
  useEffect(() => {
    setDraft({ mode: server.mode, socket: server.socket ?? '' })
    setInvalid(false)
  }, [server.mode, server.socket])
  useEffect(() => setTested(null), [server.mode, server.socket])
  const socketDirty = draft.socket.trim() !== (server.socket ?? '')
  const dirty = draft.mode !== server.mode || socketDirty
  const testDirty = draft.mode !== server.mode || (draft.mode === 'system' && socketDirty)
  const saveConnection = () => {
    const socket = draft.socket.trim()
    if (draft.mode === 'system' && !socket.startsWith('/')) {
      setInvalid(true)
      return
    }
    setInvalid(false)
    void save('app_server', { app_server: { mode: draft.mode, socket: socket || null } })
  }
  const shown = tested ?? server.link
  const [tone, icon, label] = linkMeta[shown.state]

  return (
    <View className="gap-3">
      <Field label={deviceCopy.ai.codexMode}>
        <Segmented
          options={appServerModes}
          value={draft.mode}
          disabled={working}
          onChange={(mode) => {
            setDraft({ ...draft, mode })
            setInvalid(false)
          }}
        />
        <Input
          accessibilityLabel={draft.mode === 'system' ? deviceCopy.ai.socketSystem : deviceCopy.ai.socketLocal}
          placeholder={deviceCopy.ai.socketPath}
          autoCapitalize="none"
          autoCorrect={false}
          className="font-mono"
          value={draft.socket}
          editable={!working}
          onChangeText={(socket) => {
            setDraft({ ...draft, socket })
            setInvalid(false)
          }}
        />
        <Text className="text-sm text-muted">
          {deviceCopy.ai.socketHint(draft.mode === 'system')}
        </Text>
        {invalid ? <Text role="alert" className="text-sm text-warning">{deviceCopy.ai.socketHint(true)}</Text> : null}
        <View className="flex-row flex-wrap items-center gap-2">
          {dirty ? <Button variant="secondary" disabled={working} onPress={saveConnection}><Text>保存</Text></Button> : null}
          <Button
            variant="ghost"
            disabled={working || testing || testDirty || blocked || server.link.state === 'off'}
            onPress={async () => {
              setTesting(true)
              try {
                setTested(await test())
              } finally {
                setTesting(false)
              }
            }}
          >
            <Icon as={testing ? LoaderCircle : PlugZap} />
            <Text>测试</Text>
          </Button>
        </View>
        {testDirty ? (
          <Text className="text-sm text-muted">{deviceCopy.ai.saveBeforeTest}</Text>
        ) : blocked ? null : (
          <View className="flex-row items-center gap-2">
            <Icon as={icon} className={cn('size-4', tone)} />
            <Text className={cn('shrink text-sm', tone)}>{tested ? deviceCopy.ai.testPrefix : ''}{label}</Text>
          </View>
        )}
        {!testDirty && !blocked && (shown.state === 'handshake_failed' || shown.state === 'launch_failed') ? (
          <Text selectable className="font-mono text-xs text-warning">{shown.reason}</Text>
        ) : null}
      </Field>
      {draft.mode === 'spawn' ? (
        <View className="gap-0.5">
          <Text className="text-sm font-medium">{deviceCopy.ai.codexHome}</Text>
          <Text selectable className="font-mono text-xs text-muted">{home ? (display[home] ?? home) : deviceCopy.ai.codexHomeAuto}</Text>
        </View>
      ) : null}
      {sessions ? (
        <View className="gap-0.5">
          <Text className="text-sm font-medium">{deviceCopy.ai.sessionsDir}</Text>
          <Text selectable className="font-mono text-xs text-muted">{display[sessions] ?? sessions}</Text>
        </View>
      ) : null}
    </View>
  )
}

function EndpointDetails({
  endpoint,
  working,
  save,
}: {
  endpoint: ProviderEndpoint | null
  working: boolean
  save(key: string, value: Change): Promise<boolean>
}) {
  const [protocol, setProtocol] = useState<EndpointProtocol>(endpoint?.protocol ?? 'openai_compatible')
  const [baseUrl, setBaseUrl] = useState(endpoint?.base_url ?? '')
  const [modelText, setModelText] = useState(endpoint?.models.join('\n') ?? '')
  const [token, setToken] = useState('')
  const models = parseEndpointModelLines(modelText)
  const dirty = Boolean(token.trim())
    || protocol !== (endpoint?.protocol ?? 'openai_compatible')
    || baseUrl.trim() !== (endpoint?.base_url ?? '')
    || models.join('\n') !== (endpoint?.models.join('\n') ?? '')

  return (
    <View className="gap-3">
      <Field label={deviceCopy.ai.protocol}>
        <Segmented options={protocolOptions} value={protocol} disabled={working} onChange={setProtocol} />
      </Field>
      <Field label="Base URL">
        <Input
          accessibilityLabel="Base URL"
          placeholder="https://api.example.com/v1"
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          value={baseUrl}
          editable={!working}
          onChangeText={setBaseUrl}
        />
      </Field>
      <Field label={deviceCopy.ai.apiKey}>
        <Input
          secureTextEntry
          accessibilityLabel={deviceCopy.ai.apiKey}
          placeholder={endpoint?.has_api_key ? deviceCopy.ai.savedKeyPlaceholder : deviceCopy.ai.emptyKeyPlaceholder}
          autoCapitalize="none"
          autoCorrect={false}
          value={token}
          editable={!working}
          onChangeText={setToken}
        />
      </Field>
      <Field label={deviceCopy.ai.modelsField}>
        <Textarea
          accessibilityLabel="可用模型"
          placeholder="gpt-5"
          autoCapitalize="none"
          autoCorrect={false}
          value={modelText}
          editable={!working}
          onChangeText={setModelText}
        />
        <Text className="text-sm text-muted">模型名填 custom/{models[0] ?? '<模型名>'}</Text>
      </Field>
      {dirty || endpoint ? (
        <View className="flex-row flex-wrap gap-2">
          {dirty ? (
            <Button
              variant="secondary"
              disabled={working || !baseUrl.trim() || !models.length}
              onPress={() =>
                void save('endpoint', {
                  opencode_endpoint: { protocol, base_url: baseUrl.trim(), models, ...(token.trim() ? { api_key: token.trim() } : {}) },
                }).then((saved) => {
                  if (saved) {
                    setToken('')
                    toast('已保存', 'success')
                  }
                })
              }
            >
              <Text>保存</Text>
            </Button>
          ) : null}
          {endpoint ? (
            <Button
              variant="ghost"
              disabled={working}
              onPress={() => {
                Alert.alert('删除自定义服务？', '删除后不再使用此接口和密钥。', [
                  { text: '取消', style: 'cancel' },
                  {
                    text: '删除',
                    style: 'destructive',
                    onPress: () => void save('endpoint_delete', { opencode_endpoint: null }).then((ok) => {
                      if (ok) toast('已删除', 'success')
                    }),
                  },
                ])
              }}
            >
              <Icon as={Trash2} className="size-4" />
              <Text>删除</Text>
            </Button>
          ) : null}
        </View>
      ) : null}
    </View>
  )
}

/** Instant-save execution model picker (only custom text shows `保存`). */
function ExecutionDetails({
  model,
  models,
  working,
  save,
}: {
  model: string
  models: ModelChoice[] | null
  working: boolean
  save(model: string): Promise<boolean>
}) {
  const [draft, setDraft] = useState(model)
  const [chosen, setTyping] = useState<boolean | null>(null)
  useEffect(() => {
    setDraft(model)
    setTyping(null)
  }, [model])
  const typing = chosen ?? modelTyped(model, models)
  const dirty = draft.trim() !== model
  return (
    <Field label={deviceCopy.executionModel.label}>
      {models && !typing ? (
        <ModelPicker
          models={models}
          value={model}
          working={working}
          copy={deviceCopy.executionModel}
          pick={(next) => { if (next !== model) void save(next) }}
          other={() => { setTyping(true); setDraft(model) }}
        />
      ) : (
        <View className="flex-row items-center gap-2">
          <Input
            accessibilityLabel={deviceCopy.executionModel.label}
            className="min-w-0 flex-1"
            autoCapitalize="none"
            autoCorrect={false}
            placeholder={deviceCopy.executionModel.default}
            value={draft}
            editable={!working}
            onChangeText={(next) => {
              setTyping(true)
              setDraft(next)
            }}
          />
          {dirty ? (
            <Button variant="secondary" disabled={working} onPress={() => void save(draft.trim())}>
              <Text>保存</Text>
            </Button>
          ) : null}
          {models ? (
            <Button
              variant="ghost"
              iconOnly
              accessibilityLabel={deviceCopy.executionModel.pick}
              disabled={working}
              onPress={() => {
                setTyping(false)
                setDraft(model)
              }}
            >
              <Icon as={List} />
            </Button>
          ) : null}
        </View>
      )}
    </Field>
  )
}

function ModelPicker({
  models,
  value,
  required = false,
  working,
  copy = deviceCopy.botModel,
  pick,
  other,
}: {
  models: ModelChoice[]
  value: string
  required?: boolean
  working: boolean
  copy?: typeof deviceCopy.botModel
  pick(model: string): void
  other(): void
}) {
  const [open, setOpen] = useState(false)
  const options: [string, string][] = [
    ...(!required ? [['', copy.default] as [string, string]] : []),
    ...models.map((model): [string, string] => [model.id, model.name]),
  ]
  const shown = options.find(([id]) => id === value)?.[1] ?? (value || deviceCopy.ai.pickModel)
  const choose = (next: () => void) => {
    setOpen(false)
    next()
  }
  return (
    <View className="overflow-hidden rounded-control border border-border bg-surface">
      <Button
        variant="ghost"
        accessibilityRole="button"
        accessibilityLabel={`${copy.label}，${shown}`}
        accessibilityState={{ expanded: open, disabled: working }}
        disabled={working}
        className="min-h-11 flex-row items-center gap-2 px-3 active:bg-surface-muted"
        onPress={() => setOpen(!open)}
      >
        <Text numberOfLines={1} className="min-w-0 flex-1">{shown}</Text>
        <Icon as={open ? ChevronDown : ChevronRight} className="size-4 text-muted" />
      </Button>
      {open ? (
        <View accessibilityRole="radiogroup">
          {options.map(([id, name]) => (
            <SelectionItem
              key={id || 'default'}
              accessibilityRole="radio"
              accessibilityState={{ checked: id === value, disabled: working }}
              disabled={working}
              className="min-h-11 flex-row items-center gap-3 border-t border-border px-3 active:bg-surface-muted"
              onPress={() => choose(() => pick(id))}
            >
              <Text numberOfLines={1} className="min-w-0 flex-1">{name}</Text>
              {id === value ? <Icon as={Check} className="size-4" /> : null}
            </SelectionItem>
          ))}
          <Button
            variant="ghost"
            accessibilityRole="button"
            accessibilityState={{ disabled: working }}
            disabled={working}
            className="min-h-11 flex-row items-center border-t border-border px-3 active:bg-surface-muted"
            onPress={() => choose(other)}
          >
            <Text className="min-w-0 flex-1">{copy.other}</Text>
          </Button>
        </View>
      ) : null}
    </View>
  )
}

function OptionPicker({
  label,
  options,
  value,
  disabled,
  onChange,
}: {
  label: string
  options: readonly [string, string][]
  value: string
  disabled: boolean
  onChange(next: string): void
}) {
  const [open, setOpen] = useState(false)
  const shown = options.find(([id]) => id === value)?.[1] ?? value
  return (
    <View className="overflow-hidden rounded-control border border-border bg-surface">
      <Button
        variant="ghost"
        accessibilityRole="button"
        accessibilityLabel={`${label}，${shown}`}
        accessibilityState={{ expanded: open, disabled }}
        disabled={disabled}
        className="min-h-11 flex-row items-center gap-2 px-3 active:bg-surface-muted"
        onPress={() => setOpen(!open)}
      >
        <Text numberOfLines={1} className="min-w-0 flex-1">{shown}</Text>
        <Icon as={open ? ChevronDown : ChevronRight} className="size-4 text-muted" />
      </Button>
      {open ? (
        <View accessibilityRole="radiogroup">
          {options.map(([id, text]) => (
            <SelectionItem
              key={id || 'default'}
              accessibilityRole="radio"
              accessibilityState={{ checked: id === value, disabled }}
              disabled={disabled}
              className="min-h-11 flex-row items-center gap-3 border-t border-border px-3 active:bg-surface-muted"
              onPress={() => {
                setOpen(false)
                onChange(id)
              }}
            >
              <Text numberOfLines={1} className="min-w-0 flex-1">{text}</Text>
              {id === value ? <Icon as={Check} className="size-4" /> : null}
            </SelectionItem>
          ))}
        </View>
      ) : null}
    </View>
  )
}

function Variables({
  item,
  required,
  working,
  change,
}: {
  item: ProviderStatus
  required: boolean
  working: boolean
  change(key: string, value: Change): Promise<boolean>
}) {
  const [editing, setEditing] = useState<string | null>(null)
  const [value, setValue] = useState('')
  const [newName, setNewName] = useState('')
  const [newValue, setNewValue] = useState('')
  const addName = newName.trim().toUpperCase()
  const set = (name: string, next: string | null) =>
    !canSetProviderEnvironment(item.provider, name)
      ? Promise.resolve(false)
      : change(`env:${name}`, { env: { [name]: next } }).then((ok) => {
          if (ok) toast(next === null ? deviceCopy.ai.deletedNamed(name) : deviceCopy.ai.savedNamed(name), 'success')
          return ok
        })
  const rows = item.env.filter((row) => row.name !== 'CODEX_HOME' && row.required === required && canSetProviderEnvironment(item.provider, row.name))

  const confirmDelete = (rowName: string) => {
    const display = required ? providerKeyName(rowName) : rowName
    Alert.alert(`删除「${display}」？`, '删除后节点无法继续使用它。', [
      { text: '取消', style: 'cancel' },
      { text: '删除', style: 'destructive', onPress: () => void set(rowName, null) },
    ])
  }

  const list = rows.map((row) => {
    const missing = item.state === 'needs_setup' && !row.set && !row.inherited && row.required
    return (
      <View key={row.name} className="gap-2 rounded-control bg-surface-muted/60 py-1 ps-3 pe-1">
        <View className="min-h-11 flex-row items-center gap-2">
          <Text numberOfLines={1} className={cn('min-w-0 flex-1 text-sm', !required && 'font-mono')}>
            {required ? providerKeyName(row.name) : row.name}
          </Text>
          <Text className={cn('text-sm', missing ? 'text-warning' : 'text-muted')}>
            {row.set ? '已保存' : row.inherited ? deviceCopy.ai.inheritLocal : deviceCopy.ai.unfilled}
          </Text>
          <Button variant="ghost" iconOnly accessibilityLabel={`${row.set ? deviceCopy.ai.replace : deviceCopy.ai.fill} ${row.name}`} disabled={working} onPress={() => { setEditing(row.name); setValue('') }}>
            <Icon as={Pencil} className="size-4" />
          </Button>
          {row.set ? (
            <Button variant="ghost" iconOnly accessibilityLabel={deviceCopy.ai.deleteNamed(row.name)} disabled={working} onPress={() => confirmDelete(row.name)}>
              <Icon as={Trash2} className="size-4" />
            </Button>
          ) : null}
        </View>
        {editing === row.name ? (
          <View className="flex-row gap-2 pe-2 pb-1">
            <Input secureTextEntry autoFocus accessibilityLabel={deviceCopy.ai.namedValue(row.name)} className="min-w-0 flex-1" maxLength={4096} value={value} onChangeText={setValue} />
            <Button variant="secondary" disabled={working || !value} onPress={() => void set(row.name, value).then((ok) => { if (ok) { setEditing(null); setValue('') } })}>
              <Text>保存</Text>
            </Button>
            <Button variant="ghost" iconOnly accessibilityLabel="取消" onPress={() => { setEditing(null); setValue('') }}>
              <Icon as={X} />
            </Button>
          </View>
        ) : null}
      </View>
    )
  })

  if (required) {
    return (
      <View className="gap-2">
        {list}
        <View className="flex-row items-center gap-1.5">
          <Icon as={Lock} className="size-3.5 text-muted" />
          <Text className="text-sm text-muted">只存在这个节点，保存后不回显</Text>
        </View>
      </View>
    )
  }

  return (
    <Field label={deviceCopy.ai.envVars}>
      {list}
      <Input accessibilityLabel={deviceCopy.ai.envName} placeholder="HTTPS_PROXY" className="font-mono" autoCapitalize="characters" autoCorrect={false} maxLength={256} value={newName} editable={!working} onChangeText={setNewName} />
      <View className="flex-row gap-2">
        <Input secureTextEntry accessibilityLabel="值" placeholder={deviceCopy.ai.envPlaceholder} className="min-w-0 flex-1" maxLength={4096} value={newValue} editable={!working} onChangeText={setNewValue} />
        <Button
          variant="secondary"
          disabled={working || !addName || !newValue || !canSetProviderEnvironment(item.provider, addName)}
          onPress={() => void set(addName, newValue).then((ok) => { if (ok) { setNewName(''); setNewValue('') } })}
        >
          <Icon as={Plus} /><Text>添加</Text>
        </Button>
      </View>
      <Text className="text-sm text-muted">只存在这个节点，保存后不回显。</Text>
      {item.provider === 'cursor' ? <Text className="text-sm text-muted">{deviceCopy.ai.cursorCliLogin}</Text> : null}
      {item.app_server?.mode === 'system' ? <Text className="text-sm text-muted">{deviceCopy.ai.systemVarsInactive}</Text> : null}
    </Field>
  )
}

function SaveRow({
  label,
  value,
  saved,
  placeholder,
  mono,
  working,
  onChange,
  onSave,
}: {
  label: string
  value: string
  saved: string
  placeholder: string
  mono?: boolean
  working: boolean
  onChange(value: string): void
  onSave(): void
}) {
  return (
    <View className="flex-row gap-2">
      <Input
        accessibilityLabel={label}
        placeholder={placeholder}
        autoCapitalize="none"
        autoCorrect={false}
        className={cn('min-w-0 flex-1', mono && 'font-mono')}
        value={value}
        editable={!working}
        onChangeText={onChange}
      />
      {value.trim() !== saved ? <Button variant="secondary" disabled={working} onPress={onSave}><Text>保存</Text></Button> : null}
    </View>
  )
}

function BackupPolicyEditor({
  policy,
  disabled,
  change,
}: {
  policy: BackupPolicy
  disabled: boolean
  change(policy: BackupPolicy): void
}) {
  const nextId = useRef(policy.candidates.length)
  const [ids, setIds] = useState(() => policy.candidates.map((_, i) => i))
  useEffect(() => {
    if (ids.length !== policy.candidates.length) {
      setIds(policy.candidates.map((_, i) => nextId.current + i))
      nextId.current += policy.candidates.length
    }
  }, [policy.candidates.length])

  const update = (index: number, value: BackupPolicy['candidates'][number]) =>
    change({ ...policy, candidates: policy.candidates.map((candidate, at) => (at === index ? value : candidate)) })

  const providerOptions: [string, string][] = providerIds.map((provider) => [provider, providerNames[provider]])

  return (
    <View className="gap-3 pt-1">
      <View className="min-h-11 flex-row items-center gap-2">
        <Text className="min-w-0 flex-1 text-sm">{deviceCopy.ai.backupToggle}</Text>
        <Switch
          accessibilityLabel={deviceCopy.ai.backupToggle}
          disabled={disabled || !policy.candidates.length}
          value={policy.automatic}
          onValueChange={(automatic) => change({ ...policy, automatic })}
        />
      </View>
      <Text className="text-sm text-muted">{deviceCopy.ai.backupDescription}</Text>
      {policy.candidates.map((candidate, index) => {
        const efforts = effortOptions(candidate.provider)
        const effortChoices: [string, string][] = [['', effortLabel(null)], ...efforts.map((effort): [string, string] => [effort, effortLabel(effort)])]
        return (
          <View key={ids[index] ?? index} className="gap-2.5 border-t border-border pt-3">
            <View className="flex-row items-center justify-between">
              <Text className="text-sm font-medium">{deviceCopy.ai.backupModel(index)}</Text>
              <Button
                variant="ghost"
                disabled={disabled}
                onPress={() => {
                  const candidates = policy.candidates.filter((_, at) => at !== index)
                  setIds((prev) => prev.filter((_, at) => at !== index))
                  change({ automatic: policy.automatic && candidates.length > 0, candidates })
                }}
              >
                <Icon as={Trash2} className="size-4" />
                <Text>移除</Text>
              </Button>
            </View>
            <OptionPicker
              label={deviceCopy.ai.backupAi(index)}
              options={providerOptions}
              value={candidate.provider}
              disabled={disabled}
              onChange={(val) => {
                const provider = providerIds.find((item) => item === val)
                if (provider) update(index, { provider, model: '', reasoning_effort: null })
              }}
            />
            <Input
              accessibilityLabel={deviceCopy.ai.backupModel(index)}
              placeholder={deviceCopy.ai.modelName}
              autoCapitalize="none"
              autoCorrect={false}
              value={candidate.model}
              editable={!disabled}
              onChangeText={(model) => update(index, { ...candidate, model })}
            />
            {efforts.length ? (
              <OptionPicker
                label={deviceCopy.ai.effortLabel}
                options={effortChoices}
                value={candidate.reasoning_effort ?? ''}
                disabled={disabled}
                onChange={(val) => update(index, { ...candidate, reasoning_effort: val || null })}
              />
            ) : (
              <Text className="text-sm text-muted">{deviceCopy.ai.effortAuto}</Text>
            )}
          </View>
        )
      })}
      <Button
        variant="secondary"
        className="self-start"
        disabled={disabled || policy.candidates.length >= 5}
        onPress={() => {
          const id = ++nextId.current
          setIds((prev) => [...prev, id])
          change({ ...policy, candidates: [...policy.candidates, { provider: 'codex', model: '', reasoning_effort: null }] })
        }}
      >
        <Icon as={Plus} /><Text>添加</Text>
      </Button>
    </View>
  )
}
