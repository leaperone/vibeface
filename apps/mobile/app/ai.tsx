import { RadioMark, SelectionItem } from '@/components/arc/selection'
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
  SlidersHorizontal,
  Sparkles,
  Trash2,
  X,
  type LucideIcon,
} from 'lucide-react-native'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Alert, Modal, View } from 'react-native'
import { KeyboardAwareScrollView, KeyboardProvider } from 'react-native-keyboard-controller'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy } from '@vibeface/client/identity/copy.ts'
import {
  authenticationSourceLabels,
  botOnChange,
  canSetProviderEnvironment,
  effortLabel,
  effortOptions,
  folderSuggestions,
  localProviderIds,
  messageOf,
  modelTyped,
  parseAppServerLink,
  probeIssueText,
  providerGroups,
  providerIds,
  providerIssueText,
  providerKeyName,
  providerNames,
  providerNeedsLogin,
  providerObservationLabels,
  providerObservationStates,
  providerPrimaryIssue,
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

/**
 * Node Bot & Execution settings on Mobile — mirrors Web's progressive mental model:
 * - Default Simple Mode: choose 1 primary AI for both Bot replies and task execution, tune model/effort inline, pick folders.
 * - Optional Multi-Tool & Backup Mode: split Bot coordinator (with backup models) from multiple execution tools.
 * - Flat native sheet modal for per-provider login, keys, opencode custom endpoints, and diagnostics/advanced settings.
 */
export default function AiScreen() {
  const { ready } = useDevice()
  if (!ready) return <EmptyState icon={Sparkles} title="连接到节点后可查看 Bot 与任务设置" className="flex-1 justify-center" />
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

const protocolOptions: readonly { value: EndpointProtocol; label: string }[] = [
  { value: 'openai_compatible', label: 'OpenAI 兼容' },
  { value: 'anthropic', label: 'Anthropic' },
  { value: 'openai', label: 'OpenAI' },
]

const linkMeta: Record<AppServerLink['state'], [string, LucideIcon, string]> = {
  connected: ['text-success', CircleCheck, '已连接'],
  starting: ['text-muted', LoaderCircle, '连接中'],
  off: ['text-muted', CircleDashed, '未用于执行任务'],
  not_found: ['text-warning', CircleAlert, '未找到'],
  handshake_failed: ['text-warning', CircleAlert, '连不上'],
  launch_failed: ['text-warning', CircleAlert, '没能启动'],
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
  const batchBusyRef = useRef(false)
  const setBatchBusy = (next: boolean) => {
    batchBusyRef.current = next
    setBatchBusyState(next)
  }
  const [detectStatus, setDetectStatus] = useState('')
  const [forceMultiTool, setForceMultiTool] = useState(false)
  const [sheetState, setSheetState] = useState<{ provider: ProviderId; advanced?: boolean } | null>(null)
  const responseRef = useRef(response)
  responseRef.current = response

  // Reset UI-local state cleanly whenever the connected node changes.
  useEffect(() => {
    setBatchBusy(false)
    setDetectStatus('')
    setForceMultiTool(false)
    setSheetState(null)
  }, [ready])

  const starting = response?.providers.some((item) => item.state === 'starting')
  useEffect(() => {
    if (!starting || busy || batchBusy) return
    const timer = setTimeout(() => void load(), 2000)
    return () => clearTimeout(timer)
  }, [response, busy, batchBusy])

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

  if (!response) return error ? <Retry error={error.text} onRetry={load} /> : <Skeleton className="h-28 rounded-panel" />

  const { roots, manager } = response.settings
  const { shown, folded } = providerGroups(response.providers)
  const multiToolActive = usesMultiToolMode(response)
  const showMultiTool = multiToolActive || forceMultiTool
  const selectedPrimary = manager ? response.providers.find((item) => item.provider === manager.provider) ?? null : null
  const activeSheetItem = sheetState ? response.providers.find((item) => item.provider === sheetState.provider) ?? null : null
  const anyBusy = busy !== '' || batchBusy

  const providerChange = (provider: ProviderId, key: string, value: Change) =>
    call(`${provider}:${key}`, 'configure_provider', { provider, ...value }, provider).then(Boolean)

  const saveManager = (provider: ProviderId, next: ManagerSettings, silent = false) =>
    call(`${provider}:assistant_details`, 'configure_node', { roots, manager: next }, provider).then((ok) => {
      if (ok && !silent) toast('已保存设置', 'success')
      return Boolean(ok)
    })

  const probeProvider = async (provider: ProviderId) => {
    if (batchBusyRef.current) return
    await call(`${provider}:probe`, 'provider_probe', { provider }, provider)
    if (live?.isCurrent()) {
      await live.refresh().catch(() => {})
    }
  }

  const testCodex = async (): Promise<AppServerLink | null> => {
    const connection = ready
    if (!connection?.isCurrent() || batchBusyRef.current || busy !== '') return null
    try {
      const link = parseAppServerLink(await connection.request('test_codex_app_server'))
      if (connection.isCurrent() && !batchBusyRef.current) void load()
      return link
    } catch (cause) {
      if (connection.isCurrent()) setError({ at: 'codex', text: messageOf(cause) })
      return null
    }
  }

  const detectLocal = async () => {
    const connection = ready
    if (!connection?.isCurrent() || batchBusyRef.current || busy !== '') return
    setBatchBusy(true)
    setDetectStatus(deviceCopy.ai.detectRunning)
    setError(null)
    const failures: string[] = []
    try {
      for (const provider of localProviderIds) {
        if (!connection.isCurrent()) return
        const ok = await call(`connect:${provider}`, 'configure_provider', { provider, connect_local: true }, 'connect')
        if (!ok) {
          failures.push(providerNames[provider])
          await load()
        }
      }
      if (!connection.isCurrent()) return
      if (live?.isCurrent()) await live.refresh().catch(() => {})
      setDetectStatus(failures.length ? deviceCopy.ai.detectPartial : deviceCopy.ai.detectDone)
      if (failures.length) {
        setError({ at: 'connect', text: `${failures.join('、')} 检测未完成，可打开对应配置重试。` })
      } else {
        toast('检测完成', 'success')
      }
    } finally {
      setBatchBusy(false)
    }
  }

  const selectSimplePrimary = async (target: ProviderStatus) => {
    if (batchBusyRef.current || busy !== '') return
    const current = responseRef.current
    if (!current) return
    const previous = current.settings.manager?.provider
    const alreadySimple = previous === target.provider && (!target.supports.includes('execution') || target.roles.includes('execution'))
    if (alreadySimple) return
    setBatchBusy(true)
    try {
      const ok = await providerChange(target.provider, 'bot', {
        bot: true,
        ...(target.supports.includes('execution') ? { execution: true } : {}),
      })
      if (!ok) return
      if (previous && previous !== target.provider) {
        const prevItem = current.providers.find((item) => item.provider === previous)
        if (prevItem?.roles.includes('execution')) {
          const cleared = await providerChange(previous, 'execution', { execution: false })
          if (!cleared) return
        }
      }
      toast(`已切换主力 AI 为 ${providerNames[target.provider]}`, 'success')
    } finally {
      setBatchBusy(false)
    }
  }

  const simplifyToPrimary = async () => {
    if (batchBusyRef.current || busy !== '') return
    const current = responseRef.current
    if (!current) return
    const curManager = current.settings.manager
    const activeExec = current.providers.filter((item) => item.roles.includes('execution'))
    const keep = curManager?.provider ?? activeExec[0]?.provider ?? null
    setBatchBusy(true)
    try {
      if (keep) {
        const keepItem = current.providers.find((item) => item.provider === keep)
        if (keepItem && (!keepItem.roles.includes('agent') || (keepItem.supports.includes('execution') && !keepItem.roles.includes('execution')))) {
          const ok = await providerChange(keep, 'bot', {
            bot: true,
            ...(keepItem.supports.includes('execution') ? { execution: true } : {}),
          })
          if (!ok) return
        }
        for (const extra of activeExec) {
          if (extra.provider !== keep) {
            const ok = await providerChange(extra.provider, 'execution', { execution: false })
            if (!ok) return
          }
        }
        if (curManager && curManager.backup.candidates.length > 0) {
          const ok = await saveManager(keep, { ...curManager, provider: keep, backup: { automatic: false, candidates: [] } }, true)
          if (!ok) return
        }
      }
      setForceMultiTool(false)
      toast('已切回极简模式', 'success')
    } finally {
      setBatchBusy(false)
    }
  }

  const confirmDisableAll = () => {
    Alert.alert('停用本节点 AI？', '停用后，这个节点将不再回复 Bot 消息或执行任务。', [
      { text: '取消', style: 'cancel' },
      {
        text: '确认停用',
        style: 'destructive',
        onPress: () => {
          void (async () => {
            if (batchBusyRef.current || busy !== '') return
            const latest = responseRef.current
            if (!latest) return
            setBatchBusy(true)
            try {
              if (latest.settings.manager) {
                const ok = await providerChange(latest.settings.manager.provider, 'bot', { bot: false })
                if (!ok) return
              }
              for (const item of latest.providers) {
                if (item.roles.includes('execution')) {
                  const ok = await providerChange(item.provider, 'execution', { execution: false })
                  if (!ok) return
                }
              }
              toast('已停用本节点 AI', 'success')
            } finally {
              setBatchBusy(false)
            }
          })()
        },
      },
    ])
  }

  const openSheet = (provider: ProviderId, advanced = false) => setSheetState({ provider, advanced })

  return (
    <View className="gap-6">
      {/* Header bar with node name + auto-detect */}
      <View className="gap-2">
        <View className="flex-row items-center justify-between gap-3">
          <View className="min-w-0 flex-1 gap-0.5">
            <View className="flex-row items-center gap-2">
              <Icon as={Bot} className="size-5 text-secondary" />
              <Text role="heading" numberOfLines={1} className="shrink text-lg font-medium">
                {showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle}
              </Text>
            </View>
            <Text className="text-sm text-muted">
              {nodeName} · {showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}
            </Text>
          </View>
          <Button variant="secondary" disabled={anyBusy} onPress={() => void detectLocal()}>
            <Icon as={batchBusy ? LoaderCircle : PlugZap} />
            <Text>{deviceCopy.ai.detectLabel}</Text>
          </Button>
        </View>
        {detectStatus ? <Text className="text-sm text-muted">{detectStatus}</Text> : null}
        {error && error.at === 'connect' ? <ErrorText error={error.text} /> : null}
      </View>

      {/* Section 1: Primary AI (Simple Mode) OR Bot Coordinator (Multi-Tool Mode) */}
      <View className="overflow-hidden rounded-panel border border-border bg-surface">
        {shown.length ? (
          <View accessibilityRole="radiogroup">
            {shown.filter((item) => item.supports.includes('agent')).map((item, index) => {
              const selected = manager?.provider === item.provider
              const summary = providerStatusSummary(item, 'node')
              const rowBusy = busy === `${item.provider}:bot`
              const rowError = !selected && error?.at === item.provider ? error.text : ''
              return (
                <View key={item.provider} className={cn(index > 0 && 'border-t border-border', selected && 'bg-surface-muted/35')}>
                  <View className="min-h-14 flex-row items-center gap-2 px-4 py-2.5">
                    <SelectionItem
                      accessibilityRole="radio"
                      accessibilityState={{ checked: selected, disabled: anyBusy }}
                      accessibilityLabel={`${providerNames[item.provider]}，${summary.label}`}
                      disabled={anyBusy}
                      onPress={() => {
                        if (showMultiTool) {
                          if (!selected) {
                            void providerChange(item.provider, 'bot', botOnChange(response, item)).then((ok) => {
                              if (ok) toast(`对话协调已切换为 ${providerNames[item.provider]}`, 'success')
                            })
                          }
                        } else {
                          void selectSimplePrimary(item)
                        }
                      }}
                      className="min-h-11 min-w-0 flex-1 flex-row items-center gap-3 active:opacity-75"
                    >
                      {rowBusy ? <Icon as={LoaderCircle} className="size-5 text-muted" /> : <RadioMark checked={selected} />}
                      <Icon as={providerIcons[item.provider]} className="size-5 text-secondary" />
                      <View className="min-w-0 flex-1 gap-0.5">
                        <View className="flex-row flex-wrap items-center gap-2">
                          <Text numberOfLines={1} className="shrink font-medium">{providerNames[item.provider]}</Text>
                          <ProviderStatusPill item={item} />
                        </View>
                        {summary.detail ? (
                          <Text numberOfLines={2} className={cn('text-sm', summary.state === 'needs_setup' ? 'text-warning' : 'text-muted')}>
                            {summary.detail}
                          </Text>
                        ) : null}
                      </View>
                    </SelectionItem>
                    <Button
                      variant="ghost"
                      iconOnly
                      accessibilityLabel={`配置 ${providerNames[item.provider]}`}
                      onPress={() => openSheet(item.provider)}
                    >
                      <Icon as={SlidersHorizontal} className="size-4 text-secondary" />
                    </Button>
                  </View>
                  {rowError ? <View className="px-4 pb-3"><ErrorText error={rowError} /></View> : null}
                </View>
              )
            })}
          </View>
        ) : (
          <View className="p-4">
            <Text className="text-sm text-muted">未检测到已安装的 AI 工具。请在该设备上安装后点右上角「自动检测」，或展开下方列表手动配置。</Text>
          </View>
        )}

        {/* Selected primary AI inline fix & quick settings */}
        {selectedPrimary && manager ? (
          <View className="gap-4 border-t border-border bg-surface-muted/20 p-4">
            <InlineFixBanner
              item={selectedPrimary}
              display={response.display_paths}
              busy={busy}
              working={anyBusy}
              error={error?.at === selectedPrimary.provider ? error.text : ''}
              onProbe={() => void probeProvider(selectedPrimary.provider)}
              onOpenSheet={(advanced) => openSheet(selectedPrimary.provider, advanced)}
              onChange={(key, value) => providerChange(selectedPrimary.provider, key, value)}
            />

            <BotQuickSettings
              key={`${manager.provider}:${JSON.stringify([manager.model, manager.reasoning_effort, manager.backup])}`}
              manager={manager}
              models={selectedPrimary.probe.catalog.state === 'available' ? selectedPrimary.probe.catalog.models : null}
              showBackup={showMultiTool}
              working={anyBusy}
              save={(next) => saveManager(selectedPrimary.provider, next)}
            />

            <View className="flex-row flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
              <Button variant="ghost" onPress={() => openSheet(selectedPrimary.provider)}>
                <Icon as={SlidersHorizontal} className="size-4" />
                <Text>详细配置与诊断</Text>
              </Button>
              <Button variant="ghost" disabled={anyBusy} onPress={confirmDisableAll}>
                <Text className="text-muted">{deviceCopy.ai.disableLabel}</Text>
              </Button>
            </View>
          </View>
        ) : null}

        {/* Uninstalled tools folded quietly */}
        {folded.length ? (
          <View className="border-t border-border px-2 py-1">
            <Details label={`未安装的 AI 工具 · ${folded.map((item) => providerNames[item.provider]).join('、')}`} open={!shown.length}>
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

      {/* Section 2 (Multi-Tool Mode only): Execution Layer Tools */}
      {showMultiTool ? (
        <View className="gap-2">
          <View className="gap-0.5 px-1">
            <View className="flex-row items-center justify-between">
              <View className="flex-row items-center gap-2">
                <Icon as={ListChecks} className="size-4 text-secondary" />
                <Text role="heading" className="text-base font-medium">{deviceCopy.ai.executionTitle}</Text>
              </View>
              <Text className="text-sm text-muted">{deviceCopy.roles.execution.note}</Text>
            </View>
            <Text className="text-sm text-muted">{deviceCopy.ai.executionDescription}</Text>
          </View>
          {shown.filter((item) => item.supports.includes('execution')).length ? (
            <View className="overflow-hidden rounded-panel border border-border bg-surface">
              {shown.filter((item) => item.supports.includes('execution')).map((item, index) => {
                const enabled = item.roles.includes('execution')
                const summary = providerStatusSummary(item, 'node')
                const execHint = enabled && item.execution_model ? `执行默认模型：${item.execution_model}` : !enabled && !manager ? '开启后将同步设为对话协调 AI' : null
                const detailLine = summary.state === 'needs_setup' ? summary.detail : execHint
                return (
                  <View key={item.provider} className={cn(index > 0 && 'border-t border-border', 'gap-2 px-4 py-3')}>
                    <View className="min-h-11 flex-row items-center gap-3">
                      <Icon as={providerIcons[item.provider]} className="size-5 text-secondary" />
                      <View className="min-w-0 flex-1 gap-0.5">
                        <View className="flex-row flex-wrap items-center gap-2">
                          <Text numberOfLines={1} className="shrink font-medium">{providerNames[item.provider]}</Text>
                          <ProviderStatusPill item={item} />
                        </View>
                        {detailLine ? (
                          <Text numberOfLines={2} className={cn('text-sm', summary.state === 'needs_setup' ? 'text-warning' : 'text-muted')}>
                            {detailLine}
                          </Text>
                        ) : null}
                      </View>
                      <Button variant="ghost" iconOnly accessibilityLabel={`配置 ${providerNames[item.provider]}`} onPress={() => openSheet(item.provider)}>
                        <Icon as={SlidersHorizontal} className="size-4 text-secondary" />
                      </Button>
                      <Switch
                        accessibilityLabel={`${providerNames[item.provider]} ${deviceCopy.roles.execution.label}`}
                        value={enabled}
                        disabled={anyBusy}
                        onValueChange={() => void providerChange(item.provider, 'execution', { execution: !enabled })}
                      />
                    </View>
                    {error?.at === item.provider ? <ErrorText error={error.text} /> : null}
                  </View>
                )
              })}
            </View>
          ) : (
            <View className="rounded-panel border border-border bg-surface p-4">
              <Text className="text-sm text-muted">暂无已安装的执行工具，安装后点击「自动检测」即可在此启用。</Text>
            </View>
          )}
        </View>
      ) : null}

      {/* Section 3: Allowed Project Folders */}
      <PathList
        label="可用文件夹"
        description={deviceCopy.folders}
        items={roots}
        shown={response.display_paths}
        suggested={folderSuggestions(response)}
        busy={anyBusy}
        onChange={(next) => void call('roots', 'configure_node', { roots: next, manager }, 'roots')}
      />
      {error && ['roots', 'refresh', ''].includes(error.at) ? <ErrorText error={error.text} /> : null}

      {/* Section 4: Progressive toggle for Multi-Tool Collaboration & Backup Models */}
      <SettingsGroup>
        <SettingsRow icon={Layers} label={deviceCopy.ai.multiToolTitle} description={deviceCopy.ai.multiToolDescription}>
          <Switch
            accessibilityLabel={deviceCopy.ai.multiToolTitle}
            value={showMultiTool}
            disabled={anyBusy}
            onValueChange={(next) => {
              if (next) {
                setForceMultiTool(true)
              } else if (multiToolActive) {
                Alert.alert('切回极简模式？', '会保留当前主力 AI，关闭其余执行工具并清空备用模型。', [
                  { text: '取消', style: 'cancel' },
                  { text: '切回极简模式', onPress: () => void simplifyToPrimary() },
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
        openAdvanced={sheetState?.advanced}
        response={response}
        busy={busy}
        working={anyBusy}
        error={activeSheetItem && error?.at === activeSheetItem.provider ? error.text : ''}
        onClose={() => setSheetState(null)}
        onProbe={() => activeSheetItem ? probeProvider(activeSheetItem.provider) : Promise.resolve()}
        onTest={testCodex}
        onChange={(key, value) => activeSheetItem ? providerChange(activeSheetItem.provider, key, value) : Promise.resolve(false)}
        onSaveManager={(next) => activeSheetItem ? saveManager(activeSheetItem.provider, next) : Promise.resolve(false)}
      />
    </View>
  )
}

/** Focused inline fix callout directly under the active AI; always preserves write errors alongside setup banners. */
function InlineFixBanner({
  item,
  display,
  busy,
  working,
  error,
  onProbe,
  onOpenSheet,
  onChange,
}: {
  item: ProviderStatus
  display: Record<string, string>
  busy: string
  working: boolean
  error: string
  onProbe(): void
  onOpenSheet(advanced?: boolean): void
  onChange(key: string, value: Change): Promise<boolean>
}) {
  const issue = providerPrimaryIssue(item)
  const needsLogin = providerNeedsLogin(item)

  let setupBanner: ReactNode = null
  if (issue?.code === 'env_missing') {
    setupBanner = (
      <View className="gap-2 rounded-control border border-warning-border bg-surface p-3">
        <InlineKeyField
          key={issue.name}
          name={issue.name}
          working={working}
          more={Math.max(0, item.issues.length - 1)}
          onSave={(val) =>
            onChange(`env:${issue.name}`, { env: { [issue.name]: val } }).then((ok) => {
              if (ok) toast(`${providerKeyName(issue.name)} 已保存`, 'success')
              return ok
            })
          }
        />
      </View>
    )
  } else if (needsLogin && item.setup) {
    setupBanner = (
      <View className="gap-2.5 rounded-control border border-warning-border bg-surface p-3">
        <View className="flex-row items-center gap-2">
          <Icon as={CircleAlert} className="size-4 text-warning" />
          <Text className="shrink font-medium text-warning">需要在这台设备上登录 {providerNames[item.provider]}</Text>
        </View>
        <Text className="text-sm text-muted">1. 在运行该节点的电脑终端执行以下命令：</Text>
        {item.setup.directory ? <Text selectable className="font-mono text-sm text-muted">{display[item.setup.directory] ?? item.setup.directory}</Text> : null}
        <CopyableId value={item.setup.command} label={`${providerNames[item.provider]} 登录命令`} />
        <View className="flex-row flex-wrap items-center justify-between gap-2">
          <Text className="text-sm text-muted">2. 完成后刷新状态：</Text>
          <Button variant="secondary" disabled={working} onPress={onProbe}>
            <Icon as={busy === `${item.provider}:probe` ? LoaderCircle : RotateCw} />
            <Text>重新检查</Text>
          </Button>
        </View>
      </View>
    )
  } else if (issue) {
    setupBanner = (
      <View className="gap-2 rounded-control border border-warning-border bg-surface p-3">
        <View className="flex-row items-center gap-2">
          <Icon as={CircleAlert} className="size-4 text-warning" />
          <Text className="min-w-0 flex-1 text-sm text-warning">
            {providerIssueText(item.provider, issue, 'node')}
            {item.issues.length > 1 ? `，还有 ${item.issues.length - 1} 项` : ''}
          </Text>
        </View>
        {issue.code === 'app_server_not_found' && item.app_server ? (
          <Button variant="secondary" className="self-start" disabled={working} onPress={() => void onChange('app_server', { app_server: { mode: 'spawn', socket: item.app_server?.socket ?? null } })}>
            <Text>{deviceCopy.appServer.useSpawn}</Text>
          </Button>
        ) : (
          <Button variant="secondary" className="self-start" onPress={() => onOpenSheet(true)}>
            <Text>去配置</Text>
          </Button>
        )}
      </View>
    )
  }

  if (!setupBanner && !error) return null
  return (
    <View className="gap-2">
      {setupBanner}
      {error ? <ErrorText error={error} /> : null}
    </View>
  )
}

function InlineKeyField({ name, working, more, onSave }: { name: string; working: boolean; more: number; onSave(value: string): Promise<boolean> }) {
  const [value, setValue] = useState('')
  const label = providerKeyName(name)
  return (
    <View className="gap-2">
      <Text className="text-sm font-medium text-warning">缺少 {label}{more > 0 ? `，还有 ${more} 项` : ''}</Text>
      <View className="flex-row gap-2">
        <Input
          secureTextEntry
          accessibilityLabel={`粘贴 ${label}`}
          placeholder={`粘贴 ${label}`}
          autoCapitalize="none"
          autoCorrect={false}
          className="min-w-0 flex-1"
          maxLength={4096}
          value={value}
          editable={!working}
          onChangeText={setValue}
        />
        <Button variant="secondary" disabled={working || !value} onPress={() => void onSave(value).then((ok) => { if (ok) setValue('') })}>
          <Text>保存</Text>
        </Button>
      </View>
      <View className="flex-row items-center gap-1.5">
        <Icon as={Lock} className="size-3.5 text-muted" />
        <Text className="text-sm text-muted">只保存在这个节点上，保存后看不到原值</Text>
      </View>
    </View>
  )
}

function BotQuickSettings({
  manager,
  models,
  showBackup,
  working,
  save,
}: {
  manager: ManagerSettings
  models: ModelChoice[] | null
  showBackup: boolean
  working: boolean
  save(manager: ManagerSettings): Promise<boolean>
}) {
  const [draft, setDraft] = useState(manager)
  const [chosenTyping, setTyping] = useState<boolean | null>(null)
  const copy = deviceCopy.botModel
  const typing = chosenTyping ?? modelTyped(manager.model, models)
  const cursor = manager.provider === 'cursor'
  const selected = models?.find((model) => (draft.model.trim() ? model.id === draft.model.trim() : model.default))
  const reasoningEffort = selected?.effort.state === 'provider_controlled' ? null : draft.reasoning_effort
  const efforts = selected?.effort.state === 'provider_controlled'
    ? []
    : selected?.effort.state === 'selectable'
      ? selected.effort.options
      : effortOptions(manager.provider)
  const dirty = draft.model.trim() !== manager.model
    || reasoningEffort !== manager.reasoning_effort
    || JSON.stringify(draft.backup) !== JSON.stringify(manager.backup)

  const effortChoices: [string, string][] = [
    ['', effortLabel(null)],
    ...(reasoningEffort && !efforts.includes(reasoningEffort) ? [[reasoningEffort, effortLabel(reasoningEffort)] as [string, string]] : []),
    ...efforts.map((effort): [string, string] => [effort, effortLabel(effort)]),
  ]

  return (
    <View className="gap-3">
      <Field label={copy.label}>
        {models && !typing ? (
          <ModelPicker
            models={models}
            value={draft.model}
            required={cursor}
            working={working}
            copy={copy}
            pick={(model) => setDraft({ ...draft, model })}
            other={() => { setTyping(true); setDraft({ ...draft, model: '' }) }}
          />
        ) : (
          <View className="flex-row items-center gap-2">
            <Input
              accessibilityLabel={copy.label}
              className="min-w-0 flex-1"
              autoCapitalize="none"
              autoCorrect={false}
              placeholder={cursor ? 'auto' : copy.default}
              value={draft.model}
              editable={!working}
              onChangeText={(model) => setDraft({ ...draft, model })}
            />
            {models ? (
              <Button
                variant="ghost"
                iconOnly
                accessibilityLabel={copy.pick}
                disabled={working}
                onPress={() => {
                  setTyping(false)
                  setDraft({ ...draft, model: models.some((model) => model.id === draft.model) ? draft.model : cursor ? (models[0]?.id ?? 'auto') : '' })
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
            disabled={working}
            onChange={(val) => setDraft({ ...draft, reasoning_effort: val || null })}
          />
        ) : (
          <Text className="text-sm text-muted">由 AI 服务自动决定</Text>
        )}
      </Field>

      {showBackup ? (
        <Details label={`${deviceCopy.ai.backupTitle}${draft.backup.candidates.length ? ` · ${draft.backup.candidates.length} 个` : ''}`} open={draft.backup.candidates.length > 0}>
          <BackupPolicyEditor policy={draft.backup} disabled={working} change={(backup) => setDraft({ ...draft, backup })} />
        </Details>
      ) : null}

      {dirty ? (
        <Button
          variant="primary"
          className="self-start"
          disabled={working || (cursor && !draft.model.trim()) || draft.backup.candidates.some((candidate) => !candidate.model.trim())}
          onPress={() =>
            void save({
              ...manager,
              model: draft.model.trim(),
              reasoning_effort: reasoningEffort,
              backup: {
                ...draft.backup,
                candidates: draft.backup.candidates.map((candidate) => ({ ...candidate, model: candidate.model.trim() })),
              },
            })
          }
        >
          <Text>保存设置</Text>
        </Button>
      ) : null}
    </View>
  )
}

/** Flat native configuration modal for a single AI provider (1:1 parity with Web's Arc Drawer). */
function ProviderConfigModal({
  item,
  openAdvanced = false,
  response,
  busy,
  working,
  error,
  onClose,
  onProbe,
  onTest,
  onChange,
  onSaveManager,
}: {
  item: ProviderStatus | null
  openAdvanced?: boolean
  response: NodeSettingsResponse
  busy: string
  working: boolean
  error: string
  onClose(): void
  onProbe(): Promise<unknown>
  onTest(): Promise<AppServerLink | null>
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
  const execution = item.roles.includes('execution')
  const models = item.probe.catalog.state === 'available' ? item.probe.catalog.models : null
  const issue = providerPrimaryIssue(item)
  const needsLogin = providerNeedsLogin(item)
  const display = response.display_paths
  const hasRequiredKeys = item.app_server?.mode !== 'system' && item.env.some((row) => row.required && canSetProviderEnvironment(item.provider, row.name))
  const advancedIssue = Boolean(issue && issue.code !== 'env_missing')

  return (
    <Modal visible animationType="slide" presentationStyle="pageSheet" onRequestClose={onClose}>
      <KeyboardProvider>
        <View key={item.provider} className="flex-1 bg-background">
          {/* Sheet Header */}
          <View className="flex-row items-center gap-3 border-b border-border px-4 py-3">
            <Icon as={providerIcons[item.provider]} className="size-5 text-secondary" />
            <View className="min-w-0 flex-1">
              <Text role="heading" numberOfLines={1} className="text-base font-medium">{name} 配置</Text>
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
            {/* Status & live probe */}
            <View className="gap-3">
              <View className="flex-row flex-wrap items-center justify-between gap-2">
                <View className="flex-row items-center gap-2">
                  <ProviderStatusPill item={item} />
                  {item.probe.checked_at_ms ? (
                    <Text className="text-sm text-muted">上次检查：{new Date(item.probe.checked_at_ms).toLocaleTimeString()}</Text>
                  ) : null}
                </View>
                <Button variant="secondary" disabled={working} onPress={() => void onProbe()}>
                  <Icon as={busy === `${item.provider}:probe` ? LoaderCircle : RotateCw} />
                  <Text>检查可用性</Text>
                </Button>
              </View>
              {!item.installed && item.app_server?.mode !== 'system' ? (
                <View className="rounded-control border border-border bg-surface-muted/40 p-3">
                  <Text className="text-sm text-muted">这个节点上尚未检测到 {name} 程序，请安装后重新检测或在下方「诊断与高级设置」中指定程序路径。</Text>
                </View>
              ) : null}
              {error ? <ErrorText error={error} /> : null}
            </View>

            {/* CLI login guide */}
            {item.setup ? (
              needsLogin ? (
                <View className="gap-2.5 rounded-control border border-warning-border bg-surface p-3">
                  <Text className="font-medium text-warning">登录 {name}</Text>
                  <Text className="text-sm text-muted">
                    {item.provider === 'cursor'
                      ? '1. 在运行该节点的电脑终端执行以下命令登录 Cursor 订阅账户：'
                      : '1. 在运行该节点的电脑终端执行以下命令完成登录：'}
                  </Text>
                  {item.setup.directory ? <Text selectable className="font-mono text-sm text-muted">{display[item.setup.directory] ?? item.setup.directory}</Text> : null}
                  <CopyableId value={item.setup.command} label={`${name} 登录命令`} />
                  <Text className="text-sm text-muted">2. 完成后点击上方「检查可用性」刷新状态。</Text>
                </View>
              ) : (
                <Details label="终端登录命令">
                  <Text className="text-sm text-muted">如需切换账户或重新登录，可在运行该节点的电脑终端执行以下命令：</Text>
                  {item.setup.directory ? <Text selectable className="font-mono text-sm text-muted">{display[item.setup.directory] ?? item.setup.directory}</Text> : null}
                  <CopyableId value={item.setup.command} label={`${name} 登录命令`} />
                </Details>
              )
            ) : null}

            {/* Execution default model */}
            {execution ? (
              <View className="gap-2 border-t border-border pt-4">
                <ExecutionDetails
                  key={`${item.execution_model}:${item.provider}`}
                  model={item.execution_model}
                  models={models}
                  working={working}
                  save={(model) =>
                    onChange('execution_model', { execution_model: model }).then((ok) => {
                      if (ok) toast('已保存执行默认模型', 'success')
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

            {/* Required API keys */}
            {hasRequiredKeys ? (
              <View className="gap-2 border-t border-border pt-4">
                <Text className="text-base font-medium">密钥</Text>
                <Variables key={`${item.provider}:req`} item={item} required working={working} change={onChange} />
              </View>
            ) : null}

            {/* Single flat Diagnostics & Advanced disclosure */}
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

                  <Field label="程序路径">
                    <SaveRow
                      label="程序路径"
                      value={bin}
                      saved={item.bin}
                      placeholder={item.bin.split(/[\\/]/).pop() ?? ''}
                      mono
                      working={working}
                      onChange={setBin}
                      onSave={() => void onChange('bin', { bin: bin.trim() }).then((ok) => { if (ok) toast('已保存程序路径', 'success') })}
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
                    <Text className="text-sm font-medium">检查记录</Text>
                    <Text className="text-sm text-muted">
                      {item.probe.checked_at_ms === null ? '尚未主动检查' : `检查于 ${new Date(item.probe.checked_at_ms).toLocaleString()}`}
                    </Text>
                    {item.observed
                      ? Object.entries(item.observed).map(([key, observation]) => (
                          <Text key={key} className="text-sm text-muted">
                            {providerObservationLabels[key]} · {providerObservationStates[observation.status]}
                          </Text>
                        ))
                      : null}
                    {item.probe.catalog.state === 'available' && item.probe.catalog.coverage === 'partial' ? (
                      <Text className="text-sm text-muted">模型列表可能不完整，可手填其他模型。</Text>
                    ) : null}
                    {item.probe.catalog.state === 'unavailable' ? (
                      <Text className="text-sm text-muted">模型列表暂不可用，可继续手填模型名。</Text>
                    ) : null}
                    {issue?.code === 'launch_failed' ? (
                      <View className="gap-1 pt-1">
                        <Text className="text-sm font-medium text-warning">启动失败原因</Text>
                        <Text selectable className="font-mono text-xs text-muted">{issue.detail}</Text>
                      </View>
                    ) : null}
                  </View>
                </View>
              </Details>
            </View>
            {error ? <ErrorText error={error} /> : null}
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
      <Field label="Codex 连接方式">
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
          accessibilityLabel={draft.mode === 'system' ? '外部服务连接路径' : '你的 Codex 连接路径（可选）'}
          placeholder="本地连接文件的绝对路径"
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
          {draft.mode === 'system'
            ? '填写运行该节点的电脑上的绝对路径，并共享该外部服务的会话。'
            : '可选：仅在需要把回复送入你本地正在运行的 Codex 会话时填写。'}
        </Text>
        {invalid ? <Text role="alert" className="text-sm text-warning">请填写运行该节点的电脑或服务器上的绝对路径。</Text> : null}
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
            <Text>测试连接</Text>
          </Button>
        </View>
        {testDirty ? (
          <Text className="text-sm text-muted">保存后可测试连接</Text>
        ) : blocked ? null : (
          <View className="flex-row items-center gap-2">
            <Icon as={icon} className={cn('size-4', tone)} />
            <Text className={cn('shrink text-sm', tone)}>{tested ? '测试：' : ''}{label}</Text>
          </View>
        )}
        {!testDirty && !blocked && (shown.state === 'handshake_failed' || shown.state === 'launch_failed') ? (
          <Text selectable className="font-mono text-xs text-warning">{shown.reason}</Text>
        ) : null}
      </Field>
      {draft.mode === 'spawn' ? (
        <View className="gap-0.5">
          <Text className="text-sm font-medium">节点独立的 Codex 目录</Text>
          <Text selectable className="font-mono text-xs text-muted">{home ? (display[home] ?? home) : '由节点自动创建'}</Text>
        </View>
      ) : null}
      {sessions ? (
        <View className="gap-0.5">
          <Text className="text-sm font-medium">会话目录</Text>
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
  const models = [...new Set(modelText.split(/[,，\n]/).map((model) => model.trim()).filter(Boolean))]
  const dirty = Boolean(token.trim())
    || protocol !== (endpoint?.protocol ?? 'openai_compatible')
    || baseUrl.trim() !== (endpoint?.base_url ?? '')
    || models.join('\n') !== (endpoint?.models.join('\n') ?? '')

  return (
    <View className="gap-3">
      <Field label="协议">
        <Segmented options={protocolOptions} value={protocol} disabled={working} onChange={setProtocol} />
      </Field>
      <Field label="服务地址（Base URL）">
        <Input
          accessibilityLabel="服务地址"
          placeholder="https://api.example.com/v1"
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          value={baseUrl}
          editable={!working}
          onChangeText={setBaseUrl}
        />
      </Field>
      <Field label="API 密钥">
        <Input
          secureTextEntry
          accessibilityLabel="API 密钥"
          placeholder={endpoint?.has_api_key ? '已保存，留空不修改' : '可留空'}
          autoCapitalize="none"
          autoCorrect={false}
          value={token}
          editable={!working}
          onChangeText={setToken}
        />
      </Field>
      <Field label="可用模型（每行或逗号分隔）">
        <Textarea
          accessibilityLabel="可用模型"
          placeholder="例如 gpt-5"
          autoCapitalize="none"
          autoCorrect={false}
          value={modelText}
          editable={!working}
          onChangeText={setModelText}
        />
        <Text className="text-sm text-muted">使用自定义服务时，模型名填 custom/{models[0] ?? '<模型名>'}</Text>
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
                    toast('已保存自定义模型服务', 'success')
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
                Alert.alert('删除自定义模型服务？', '删除后 opencode 将不再使用此接口和保存的密钥。', [
                  { text: '取消', style: 'cancel' },
                  {
                    text: '删除',
                    style: 'destructive',
                    onPress: () => void save('endpoint_delete', { opencode_endpoint: null }).then((ok) => {
                      if (ok) toast('已删除自定义模型服务', 'success')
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
    <View className="gap-2">
      <Field label={deviceCopy.executionModel.label}>
        {models && !typing ? (
          <ModelPicker models={models} value={draft} working={working} copy={deviceCopy.executionModel} pick={setDraft} other={() => { setTyping(true); setDraft('') }} />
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
              onChangeText={setDraft}
            />
            {models ? (
              <Button
                variant="ghost"
                iconOnly
                accessibilityLabel={deviceCopy.executionModel.pick}
                disabled={working}
                onPress={() => {
                  setTyping(false)
                  setDraft(models.some((choice) => choice.id === draft) ? draft : '')
                }}
              >
                <Icon as={List} />
              </Button>
            ) : null}
          </View>
        )}
      </Field>
      {dirty ? <Button variant="secondary" className="self-start" disabled={working} onPress={() => void save(draft.trim())}><Text>保存</Text></Button> : null}
    </View>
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
  const shown = options.find(([id]) => id === value)?.[1] ?? (value || '请选择模型')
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

/** Clean inline dropdown-style radio picker for effort levels and backup providers (replaces wrapped button rows). */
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
          if (ok) toast(next === null ? `已删除「${name}」` : `已保存「${name}」`, 'success')
          return ok
        })
  const rows = item.env.filter((row) => row.name !== 'CODEX_HOME' && row.required === required && canSetProviderEnvironment(item.provider, row.name))

  const confirmDelete = (rowName: string) => {
    const display = required ? providerKeyName(rowName) : rowName
    Alert.alert(`删除「${display}」？`, '删除后这个节点将无法继续使用它。', [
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
            {row.set ? '已保存' : row.inherited ? '沿用本机' : '未填写'}
          </Text>
          <Button variant="ghost" iconOnly accessibilityLabel={`${row.set ? '替换' : '填写'} ${row.name}`} disabled={working} onPress={() => { setEditing(row.name); setValue('') }}>
            <Icon as={Pencil} className="size-4" />
          </Button>
          {row.set ? (
            <Button variant="ghost" iconOnly accessibilityLabel={`删除 ${row.name}`} disabled={working} onPress={() => confirmDelete(row.name)}>
              <Icon as={Trash2} className="size-4" />
            </Button>
          ) : null}
        </View>
        {editing === row.name ? (
          <View className="flex-row gap-2 pe-2 pb-1">
            <Input secureTextEntry autoFocus accessibilityLabel={`${row.name} 的值`} className="min-w-0 flex-1" maxLength={4096} value={value} onChangeText={setValue} />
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
          <Text className="text-sm text-muted">只保存在这个节点上，保存后看不到原值</Text>
        </View>
      </View>
    )
  }

  return (
    <Field label="环境变量">
      {list}
      <Input accessibilityLabel="变量名" placeholder="例如 HTTPS_PROXY" className="font-mono" autoCapitalize="characters" autoCorrect={false} maxLength={256} value={newName} editable={!working} onChangeText={setNewName} />
      <View className="flex-row gap-2">
        <Input secureTextEntry accessibilityLabel="值" placeholder="输入变量值" className="min-w-0 flex-1" maxLength={4096} value={newValue} editable={!working} onChangeText={setNewValue} />
        <Button
          variant="secondary"
          disabled={working || !addName || !newValue || !canSetProviderEnvironment(item.provider, addName)}
          onPress={() => void set(addName, newValue).then((ok) => { if (ok) { setNewName(''); setNewValue('') } })}
        >
          <Icon as={Plus} /><Text>添加</Text>
        </Button>
      </View>
      <Text className="text-sm text-muted">只保存在这个节点上，保存后看不到原值。</Text>
      {item.provider === 'cursor' ? <Text className="text-sm text-muted">Cursor 使用本机 CLI 订阅登录，无需填写密钥或认证令牌。</Text> : null}
      {item.app_server?.mode === 'system' ? <Text className="text-sm text-muted">用已在运行的 Codex 时，这些变量不生效。</Text> : null}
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
          <View key={ids[index] ?? index} className="gap-2.5 rounded-control border border-border bg-surface p-3">
            <View className="flex-row items-center justify-between">
              <Text className="text-sm font-medium">备用模型 {index + 1}</Text>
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
              label={`备用 AI ${index + 1}`}
              options={providerOptions}
              value={candidate.provider}
              disabled={disabled}
              onChange={(val) => {
                const provider = providerIds.find((item) => item === val)
                if (provider) update(index, { provider, model: '', reasoning_effort: null })
              }}
            />
            <Input
              accessibilityLabel={`备用模型 ${index + 1}`}
              placeholder="输入模型名称"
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
              <Text className="text-sm text-muted">思考深度由 AI 服务决定</Text>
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
        <Icon as={Plus} /><Text>添加备用模型</Text>
      </Button>
    </View>
  )
}
