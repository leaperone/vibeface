import { useClipboard } from "@/lib/use-clipboard"
import { BusyIcon, Details, FolderPath, InlineError, Segmented, SettingsGroup, SettingsRow, Skeleton, StatusPill, toast, type Tone } from "@/components/arc/product-kit"
import { ActionLink, RoutedAction } from "@/components/arc/routed-action"
import { terms } from "@/lib/glossary"
import { cn } from "@/lib/utils"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { deviceCopy } from "@vibeface/client/identity/copy.ts"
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
  nodeAiOverview,
  parseAppServerLink,
  parseNodeSettings,
  parseProvider,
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
  type NodeSettings,
  type NodeSettingsResponse,
  type ProviderChange,
  type ProviderEndpoint,
  type ProviderId,
  type ProviderStatus,
} from "@vibeface/client/lib/node.ts"
import { folderLabels } from "@vibeface/client/workspace/bot-settings.ts"
import { useWorkspace } from "@vibeface/client/workspace/context.tsx"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Checkbox } from "@vibeface/uiarc/checkbox/checkbox.tsx"
import { Drawer, DrawerContent, useDrawerItem } from "@vibeface/uiarc/drawer/drawer.tsx"
import { Input } from "@vibeface/uiarc/input/input.tsx"
import { RadioGroup } from "@vibeface/uiarc/radio-group/radio-group.tsx"
import { Select } from "@vibeface/uiarc/select/select.tsx"
import { Switch } from "@vibeface/uiarc/switch/switch.tsx"
import { Textarea } from "@vibeface/uiarc/textarea/textarea.tsx"
import {
  Asterisk,
  Braces,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  Copy,
  Download,
  FolderOpen,
  FolderPlus,
  Layers,
  List,
  LoaderCircle,
  Lock,
  Monitor,
  MousePointer2,
  Orbit,
  Pencil,
  Pi,
  Play,
  PlugZap,
  Plus,
  Power,
  RotateCw,
  SlidersHorizontal,
  SquareTerminal,
  Trash2,
  Unplug,
  X,
  type LucideIcon,
} from "lucide-react"
import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from "react"

const docs = "https://github.com/leaperone/vibeface/blob/main/packages/docs/"
export const providerIcons: Record<ProviderId, LucideIcon> = {
  codex: SquareTerminal,
  cursor: MousePointer2,
  claude: Asterisk,
  pi: Pi,
  opencode: Braces,
  antigravity: Orbit,
}

const availabilityMeta: Record<Availability, { tone: Tone; icon: LucideIcon }> = {
  ready: { tone: "success", icon: CircleCheck },
  unverified: { tone: "neutral", icon: CircleDashed },
  needs_setup: { tone: "warning", icon: CircleAlert },
  starting: { tone: "neutral", icon: LoaderCircle },
  missing: { tone: "neutral", icon: CircleDashed },
}

const installLinks: Record<ProviderId, string> = {
  codex: "https://github.com/openai/codex",
  cursor: docs + "node.md#使用-cursor-cli",
  claude: "https://docs.anthropic.com/en/docs/claude-code",
  pi: "https://www.npmjs.com/package/@earendil-works/pi-coding-agent",
  opencode: "https://opencode.ai",
  antigravity: "https://antigravity.google",
}

const appServerModes: { value: AppServerMode; label: string; icon: LucideIcon }[] = [
  { value: "system", label: deviceCopy.appServer.system, icon: Monitor },
  { value: "spawn", label: deviceCopy.appServer.spawn, icon: Play },
]

const protocolLabels: Record<EndpointProtocol, string> = {
  openai_compatible: "OpenAI 兼容",
  anthropic: "Anthropic",
  openai: "OpenAI",
}

type Display = Record<string, string>
type Subject = "computer" | "node"
type Change = ProviderChange
type Failure = { at: ProviderId | "roots" | null; cause: unknown; connect?: true }

const whereLabel = (subject: Subject) => (subject === "node" ? "这个节点" : "这台电脑")

function ProviderStatusBadge({ item, subject = "computer" }: { item: ProviderStatus; subject?: Subject }) {
  const summary = providerStatusSummary(item, subject)
  const meta = availabilityMeta[summary.state]
  return <StatusPill tone={meta.tone} icon={meta.icon} className={cn("shrink-0", summary.state === "starting" && "[&_svg]:animate-spin")}>{summary.label}</StatusPill>
}

function RadioIndicator({ checked }: { checked: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "grid size-5 shrink-0 place-items-center rounded-pill border transition-colors",
        checked ? "border-accent bg-accent" : "border-strong bg-surface",
      )}
    >
      {checked ? <span className="size-2 rounded-pill bg-accent-foreground" /> : null}
    </span>
  )
}

function LinkLine({ link, prefix = "" }: { link: AppServerLink; prefix?: string }) {
  const [tone, Icon, label] = {
    connected: ["text-success", CircleCheck, "已连接"],
    starting: ["text-secondary", LoaderCircle, "连接中"],
    off: ["text-secondary", Power, "未用于执行任务"],
    not_found: ["text-warning", CircleAlert, "未找到"],
    handshake_failed: ["text-warning", CircleAlert, "连不上"],
    launch_failed: ["text-warning", CircleAlert, "没能启动"],
  }[link.state] as [string, LucideIcon, string]
  return (
    <span role="status" className={cn("flex min-w-0 items-center gap-1.5 text-sm", tone)}>
      <Icon aria-hidden="true" className={cn("size-4 shrink-0", link.state === "starting" && "animate-spin")} />
      <span className="min-w-0 truncate" title={link.state === "connected" ? link.user_agent || undefined : undefined}>
        {prefix}{label}
      </span>
    </span>
  )
}

function PathInput({ saved, display, value, className, ...props }: ComponentProps<typeof Input> & { saved: string; display: Display; value: string }) {
  const [editing, setEditing] = useState(false)
  const short = !editing && value === saved ? display[saved] : undefined
  return (
    <Input
      {...props}
      className={cn("min-w-0 font-mono placeholder:font-sans", className)}
      spellCheck={false}
      title={short ? saved : undefined}
      value={short ?? value}
      onFocus={() => setEditing(true)}
      onBlur={() => setEditing(false)}
    />
  )
}

const placeholders = { socket: "本地连接文件的绝对路径" }

/**
 * Compact overview card for `/devices`: shows the connected node's active AI and folder count at a glance
 * and routes full configuration to `/devices/$deviceId` so there is only one authoritative settings surface.
 */
export function AiSummaryCard({
  deviceId,
  remote = false,
  onInitialRead,
}: {
  deviceId: string
  remote?: boolean
  onInitialRead?(): void
}) {
  const { ready } = useDevice()
  const [response, setResponse] = useState<NodeSettingsResponse | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const sequence = useRef(0)

  async function load() {
    if (!ready?.isCurrent()) return
    const connection = ready
    const owner = ++sequence.current
    setBusy(true)
    setError(null)
    try {
      const parsed = parseNodeSettings(await connection.request("node_settings"))
      if (owner === sequence.current && connection.isCurrent()) setResponse(parsed)
    } catch (cause) {
      if (owner === sequence.current && connection.isCurrent()) setError(cause)
    } finally {
      if (owner === sequence.current) setBusy(false)
    }
  }

  useEffect(() => {
    let active = true
    setResponse(null)
    void load().finally(() => {
      if (active && ready?.isCurrent()) onInitialRead?.()
    })
    return () => {
      active = false
      sequence.current += 1
    }
  }, [ready])

  if (!response) {
    return error
      ? <InlineError error={error} action={{ label: "重试", onClick: () => void load() }} />
      : <Skeleton className="h-24" />
  }

  const subject: Subject = remote ? "node" : "computer"
  const overview = nodeAiOverview(response, subject)
  const PrimaryIcon = overview.primary ? providerIcons[overview.primary.provider] : terms.ai.icon
  const execNames = overview.executionProviders.map((item) => providerNames[item.provider]).join("、")

  return (
    <div className="grid gap-3 rounded-panel border bg-surface p-4">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-3">
          <span className="grid size-10 shrink-0 place-items-center rounded-control bg-surface-muted text-secondary">
            <PrimaryIcon aria-hidden="true" className="size-5" />
          </span>
          <div className="grid min-w-0 gap-0.5">
            <div className="flex flex-wrap items-center gap-2">
              <span className="truncate font-medium">
                {overview.primary ? providerNames[overview.primary.provider] : "尚未选择主力 AI"}
              </span>
              {overview.primary ? <ProviderStatusBadge item={overview.primary} subject={subject} /> : null}
            </div>
            <p className="text-sm text-secondary">
              {overview.primary
                ? overview.multiTool
                  ? [
                      `对话协调：${providerNames[overview.primary.provider]}`,
                      execNames ? `执行工具：${execNames}` : "未开启执行工具",
                      overview.backupCount ? `${overview.backupCount} 个备用模型` : null,
                    ].filter(Boolean).join(" · ")
                  : `对话协调与任务执行 · ${overview.folderCount ? `已授权 ${overview.folderCount} 个文件夹` : "尚未添加项目文件夹"}`
                : overview.installedCount
                  ? `检测到 ${overview.installedCount} 个 AI 工具，选择 1 个即可开始使用`
                  : "未检测到已安装的 AI 工具，可前往配置或查看安装说明"}
            </p>
          </div>
        </div>
        <RoutedAction variant={overview.primary ? "secondary" : "primary"} to="/devices/$deviceId" params={{ deviceId }} disabled={busy}>
          {overview.primary ? "配置 AI 与文件夹" : "立即配置"}
          <ChevronRight aria-hidden="true" />
        </RoutedAction>
      </div>
      {overview.problem ? (
        <p className="flex min-w-0 items-center gap-2 text-sm text-warning">
          <CircleAlert aria-hidden="true" className="size-4 shrink-0" />
          <span className="min-w-0">{overview.problem}</span>
        </p>
      ) : null}
    </div>
  )
}

/**
 * Full Node Bot & Execution settings:
 * - Default Simple Mode: choose 1 primary AI for both Bot replies and task execution, tune model/effort inline, pick folders.
 * - Optional Multi-Tool & Backup Mode: split Bot coordinator (with backup models) from multiple execution tools.
 * - Flat Arc Drawer for per-provider auth, custom endpoints, API keys, and folded diagnostics/advanced settings.
 * - Onboarding Step 4 mode preserves all write-reconciliation and unasked-check safety invariants.
 */
export function AiSettings({
  onboarding = false,
  compact = false,
  targetName,
  onNext,
  onInitialRead,
}: {
  onboarding?: boolean
  compact?: boolean
  targetName?: string
  onNext?(): void
  onInitialRead?(): void
}) {
  const { ready } = useDevice()
  const workspace = useWorkspace()
  const [response, setResponse] = useState<NodeSettingsResponse | null>(null)
  const [busy, setBusyState] = useState("")
  const busyRef = useRef("")
  const batchLockRef = useRef(false)
  const setBusy = (next: string) => {
    busyRef.current = next
    setBusyState(next)
  }
  const [error, setError] = useState<Failure | null>(null)
  const sequence = useRef(0)
  const connecting = useRef<typeof ready>(null)
  const automaticallyConnected = useRef<typeof ready>(null)
  const pendingFocus = useRef<typeof ready>(null)
  const [localResult, setLocalResult] = useState("")
  const [needsRead, setNeedsRead] = useState(false)
  const [draft, setDraft] = useState<ProviderId | null>(null)
  const [reread, setReread] = useState<"running" | "done" | null>(null)
  const [queued, setQueued] = useState<ProviderId | null>(null)
  const [forceMultiTool, setForceMultiTool] = useState(false)
  const [confirmSimplify, setConfirmSimplify] = useState(false)
  const [confirmDisable, setConfirmDisable] = useState(false)
  const [drawerState, setDrawerState] = useState<{ provider: ProviderId; advanced: boolean } | null>(null)
  const openDrawer = (provider: ProviderId, advanced = false) => setDrawerState({ provider, advanced })
  const [askedCodexRole, setAskedCodexRole] = useState<"bot" | "execution" | null>(null)

  // Always run hooks unconditionally above any early return (Rules of Hooks).
  const activeDrawerItem = drawerState && response
    ? response.providers.find((item) => item.provider === drawerState.provider) ?? null
    : null
  const renderedDrawer = useDrawerItem(activeDrawerItem ? { item: activeDrawerItem, advanced: drawerState?.advanced ?? false } : null)

  const subject: Subject = targetName ? "node" : "computer"

  async function call(
    key: string,
    at: Failure["at"],
    method: string,
    params?: Change | NodeSettings,
    options: { keepLock?: boolean; reconcileOnError?: boolean } = {},
  ) {
    const { keepLock = false, reconcileOnError = false } = options
    if (!ready?.isCurrent()) return false
    if (method !== "node_settings" && needsRead) return false
    if (!keepLock && busyRef.current && method !== "node_settings") return false
    const connection = ready
    const owner = ++sequence.current
    setBusy(key)
    setError(null)
    try {
      const parsed = parseNodeSettings(await connection.request(method, params))
      if (owner !== sequence.current || !connection.isCurrent()) return false
      setResponse(parsed)
      setNeedsRead(false)
      return true
    } catch (cause) {
      if (owner === sequence.current && connection.isCurrent()) setError({ at, cause })
      if (reconcileOnError && connection.isCurrent()) {
        await reconcileAfterFailure()
      }
      return false
    } finally {
      if (owner === sequence.current && !keepLock && (!reconcileOnError || busyRef.current !== "reconcile")) setBusy("")
    }
  }

  const load = () => call("load", null, "node_settings")

  async function reconcile() {
    if (!ready?.isCurrent()) return false
    const connection = ready
    const owner = sequence.current
    try {
      const parsed = parseNodeSettings(await connection.request("node_settings"))
      if (owner !== sequence.current || !connection.isCurrent()) return false
      setResponse(parsed)
      setNeedsRead(false)
      return true
    } catch {
      /* keep the error shown */
    }
    return false
  }

  async function reconcileAfterFailure() {
    if (!ready?.isCurrent()) return false
    const owner = sequence.current
    setBusy("reconcile")
    const read = await reconcile()
    if (owner === sequence.current) {
      setBusy("")
      setNeedsRead(!read)
    }
    return read
  }

  useEffect(() => {
    let active = true
    pendingFocus.current = null
    batchLockRef.current = false
    setResponse(null)
    setLocalResult("")
    setNeedsRead(false)
    setReread(null)
    setQueued(null)
    setDraft(null)
    setForceMultiTool(false)
    setConfirmSimplify(false)
    setConfirmDisable(false)
    setDrawerState(null)
    void load().finally(() => {
      if (active && ready?.isCurrent()) onInitialRead?.()
    })
    return () => {
      active = false
      sequence.current += 1
    }
  }, [ready])

  useEffect(() => {
    if (!ready || busy || batchLockRef.current || needsRead || !response?.providers.some((item) => item.provider === "cursor") || automaticallyConnected.current === ready) return
    automaticallyConnected.current = ready
    void connectLocal(["cursor"])
  }, [ready, response, busy, needsRead])

  useEffect(() => {
    if (ready && pendingFocus.current === ready) void connectLocal(["cursor"])
    const back = () => {
      pendingFocus.current = ready
      void connectLocal(["cursor"])
    }
    window.addEventListener("focus", back)
    return () => window.removeEventListener("focus", back)
  }, [ready, busy, needsRead])

  async function testCodex(): Promise<AppServerLink | null> {
    const connection = ready
    if (!connection?.isCurrent() || busyRef.current || batchLockRef.current || needsRead) return null
    try {
      const link = parseAppServerLink(await connection.request("test_codex_app_server"))
      if (connection.isCurrent() && !busyRef.current && !batchLockRef.current) void load()
      return link
    } catch (cause) {
      if (connection.isCurrent()) setError({ at: "codex", cause })
      return null
    }
  }

  async function probe(provider: ProviderId) {
    if (!ready?.isCurrent() || busyRef.current || batchLockRef.current || needsRead) return
    const connection = ready
    const owner = ++sequence.current
    setBusy(`${provider}:probe`)
    setError(null)
    try {
      const status = parseProvider(await connection.request("provider_probe", { provider }))
      if (status.provider !== provider) throw new Error("检查结果来自另一个 AI 服务，请重新读取。")
      if (owner === sequence.current && connection.isCurrent()) {
        setResponse((previous) => previous ? { ...previous, providers: previous.providers.map((item) => item.provider === provider ? status : item) } : previous)
        if (workspace.isCurrent()) await workspace.refresh().catch(() => {})
      }
    } catch (cause) {
      if (owner === sequence.current && connection.isCurrent()) setError({ at: provider, cause })
    } finally {
      if (owner === sequence.current) setBusy("")
    }
  }

  async function connectLocal(providers: readonly ProviderId[] = localProviderIds) {
    if (!ready?.isCurrent() || busyRef.current || batchLockRef.current || connecting.current === ready || needsRead) return
    const connection = ready
    const owner = ++sequence.current
    if (pendingFocus.current === connection) pendingFocus.current = null
    connecting.current = connection
    setBusy("connect_local")
    setError(null)
    setLocalResult("")
    const failures: string[] = []
    let reconciled = true
    try {
      for (const provider of providers) {
        if (owner !== sequence.current || !connection.isCurrent()) return
        try {
          const parsed = parseNodeSettings(await connection.request("configure_provider", { provider, connect_local: true }))
          if (owner !== sequence.current || !connection.isCurrent()) return
          setResponse(parsed)
          reconciled = true
        } catch (cause) {
          if (owner !== sequence.current || !connection.isCurrent()) return
          failures.push(`${providerNames[provider]}：${messageOf(cause, "自动检测")}`)
          reconciled = await reconcile()
        }
      }
      if (owner !== sequence.current || !connection.isCurrent()) return
      setLocalResult(failures.length ? deviceCopy.ai.detectPartial : deviceCopy.ai.detectDone)
      setNeedsRead(!reconciled)
      if (failures.length) setError({ at: null, cause: new Error(failures.join("\n")), connect: true })
      if (workspace.isCurrent()) await workspace.refresh().catch(() => {})
    } catch (cause) {
      if (owner === sequence.current && connection.isCurrent()) setError({ at: null, cause, connect: true })
    } finally {
      if (connecting.current === connection) connecting.current = null
      if (owner === sequence.current) setBusy("")
    }
  }

  async function saveBot(item: ProviderStatus) {
    if (response && busyRef.current === "connect_local") {
      setQueued(item.provider)
      return
    }
    if (!response || needsRead || (busyRef.current && busyRef.current !== "load")) return
    if (!item.roles.includes("agent")) {
      if (!(await call(`${item.provider}:bot`, item.provider, "configure_provider", { provider: item.provider, ...botOnChange(response, item) }))) {
        await reconcileAfterFailure()
        return
      }
      if (workspace.isCurrent()) void workspace.refresh().catch(() => {})
    }
    onNext?.()
  }

  useEffect(() => {
    if (busy || !queued || connecting.current === ready) return
    setQueued(null)
    const item = response?.providers.find((option) => option.provider === queued)
    if (item) void saveBot(item)
  }, [busy, queued])

  const starting = response?.providers.some((item) => item.state === "starting")
  const botState = response?.providers.find((item) => item.roles.includes("agent"))?.state
  const folders = response?.settings.roots.join("\n")
  useEffect(() => {
    if (folders !== undefined && workspace.isCurrent()) void workspace.refresh().catch(() => {})
  }, [botState, folders])
  useEffect(() => {
    if (!starting || busy || batchLockRef.current) return
    const timer = setTimeout(() => void load(), 2000)
    return () => clearTimeout(timer)
  }, [response, busy])

  /** Simple mode: pick ONE primary AI for both Bot replies and task execution, holding batch lock across steps. */
  async function selectSimplePrimary(target: ProviderStatus) {
    if (!response || busyRef.current || batchLockRef.current || needsRead) return
    const previous = response.settings.manager?.provider
    const alreadySimple = previous === target.provider && (!target.supports.includes("execution") || target.roles.includes("execution"))
    if (alreadySimple) return
    setConfirmDisable(false)
    if (target.provider === "codex") setAskedCodexRole("bot")
    batchLockRef.current = true
    try {
      const ok = await call(
        `${target.provider}:bot`,
        target.provider,
        "configure_provider",
        {
          provider: target.provider,
          bot: true,
          ...(target.supports.includes("execution") ? { execution: true } : {}),
        },
        { keepLock: true },
      )
      if (!ok) {
        await reconcileAfterFailure()
        return
      }
      if (previous && previous !== target.provider) {
        const prevItem = response.providers.find((item) => item.provider === previous)
        if (prevItem?.roles.includes("execution")) {
          const cleared = await call(`${previous}:execution`, previous, "configure_provider", { provider: previous, execution: false }, { keepLock: true })
          if (!cleared) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      toast(`已切换主力 AI 为 ${providerNames[target.provider]}`, { tone: "success" })
    } finally {
      batchLockRef.current = false
      if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
    }
  }

  /** Collapse back from Multi-Tool mode to Simple Mode: keep current primary AI for both Bot and Execution, clear extras & backup. */
  async function simplifyToPrimary() {
    if (!response || busyRef.current || batchLockRef.current || needsRead) return
    const manager = response.settings.manager
    const activeExec = response.providers.filter((item) => item.roles.includes("execution"))
    const keep = manager?.provider ?? activeExec[0]?.provider ?? null
    setConfirmSimplify(false)
    batchLockRef.current = true
    try {
      if (keep) {
        const keepItem = response.providers.find((item) => item.provider === keep)
        if (keepItem && (!keepItem.roles.includes("agent") || (keepItem.supports.includes("execution") && !keepItem.roles.includes("execution")))) {
          const ok = await call(
            `${keep}:bot`,
            keep,
            "configure_provider",
            {
              provider: keep,
              bot: true,
              ...(keepItem.supports.includes("execution") ? { execution: true } : {}),
            },
            { keepLock: true },
          )
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
        for (const extra of activeExec) {
          if (extra.provider !== keep) {
            const ok = await call(`${extra.provider}:execution`, extra.provider, "configure_provider", { provider: extra.provider, execution: false }, { keepLock: true })
            if (!ok) {
              await reconcileAfterFailure()
              return
            }
          }
        }
        if (manager && manager.backup.candidates.length > 0) {
          const ok = await call(
            `${keep}:bot_details`,
            keep,
            "configure_node",
            {
              roots: response.settings.roots,
              manager: { ...manager, provider: keep, backup: { automatic: false, candidates: [] } },
            },
            { keepLock: true },
          )
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      setForceMultiTool(false)
      toast("已切回极简模式", { tone: "success" })
    } finally {
      batchLockRef.current = false
      if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
    }
  }

  /** Disable all active AI uses on this node cleanly under one batch lock. */
  async function disableAllAi() {
    if (!response || busyRef.current || batchLockRef.current || needsRead) return
    setConfirmDisable(false)
    const manager = response.settings.manager
    batchLockRef.current = true
    try {
      if (manager) {
        const ok = await call(`${manager.provider}:bot`, manager.provider, "configure_provider", { provider: manager.provider, bot: false }, { keepLock: true })
        if (!ok) {
          await reconcileAfterFailure()
          return
        }
      }
      for (const item of response.providers) {
        if (item.roles.includes("execution")) {
          const ok = await call(`${item.provider}:execution`, item.provider, "configure_provider", { provider: item.provider, execution: false }, { keepLock: true })
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      toast("已停用本节点 AI", { tone: "success" })
    } finally {
      batchLockRef.current = false
      if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
    }
  }

  if (onboarding) {
    const options = response ? providerGroups(response.providers).shown.filter((item) => item.supports.includes("agent")) : null
    const chosen = response?.providers.find((item) => item.roles.includes("agent"))
    const picked = options?.find((item) => item.provider === (draft ?? chosen?.provider))
    const saving = response?.providers.find((item) => busy === `${item.provider}:bot` || item.provider === queued)
    const writing = Boolean(saving) || busy === "reconcile"
    const rereading = reread === "running"
    const readAgain = () => {
      setReread("running")
      void load().finally(() => setReread("done"))
    }
    const shownError = needsRead ? error : error?.connect || (chosen && error?.at === chosen.provider) ? null : error
    const again = !response ? "重试" : needsRead ? "重新读取" : null
    const blocked = rereading
      ? "正在重新检测这台电脑的 AI 工具"
      : !response && error
        ? "重试后才能选择"
        : needsRead
          ? "重新读取后才能继续"
          : !response
            ? "正在检测这台电脑的 AI 工具"
            : saving
              ? `正在启用 ${providerNames[saving.provider]}`
              : busy === "reconcile"
                ? "正在确认刚才的设置"
                : picked
                  ? ""
                  : "先选 1 个主力 AI"
    const status = blocked || !response || !picked
      ? blocked
      : picked.roles.includes("agent")
        ? `${providerNames[picked.provider]} 已设为本节点主力 AI`
        : botOnChange(response, picked).execution
          ? "下一步会让所选 AI 同时负责回复 Bot 消息和执行任务"
          : "下一步会让所选 AI 负责回复 Bot 消息"

    return (
      <>
        {options?.length === 0 ? (
          <div className="grid gap-3">
            <p role="status" className="text-sm text-secondary">
              {rereading
                ? "正在重新检测这台电脑的 AI 工具"
                : `${reread === "done" && !shownError ? "检测完成，仍未找到已安装的 AI 工具。" : "这台电脑上还没找到已安装的 AI 工具。"}装好 Codex、Claude Code、Cursor 或 Antigravity 后，再检测一次。`}
            </p>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
              <Button type="button" variant="secondary" disabled={busy !== ""} aria-busy={busy !== "" || undefined} onClick={readAgain}>
                <BusyIcon busy={busy === "load" || busy === "connect_local"} icon={RotateCw} />再检测一次
              </Button>
              <a className="hit-area relative text-sm font-medium text-foreground underline underline-offset-4" href={docs + "node.md#配置管理-agent"} target="_blank" rel="noopener noreferrer">
                查看安装说明
              </a>
            </div>
            {shownError ? <InlineError error={shownError.cause} /> : null}
          </div>
        ) : (
          <>
            <p className="text-sm text-secondary">
              选 1 个主力 AI，负责在这台电脑上回复 Bot 消息并执行任务。之后随时可以在「设置 → 我的设备」切换或开启多工具协作。
            </p>
            <div className="grid gap-3">
              {options ? (
                <fieldset role="none" disabled={writing} className="min-w-0">
                  <RadioGroup
                    label="这台电脑上的 AI 工具"
                    value={picked?.provider ?? ""}
                    options={options.map((item) => ({
                      value: item.provider,
                      label: providerNames[item.provider],
                      description: choiceNote(item),
                    }))}
                    onValueChange={(value) => {
                      const item = options.find((option) => option.provider === value)
                      if (item && !writing) setDraft(item.provider)
                    }}
                  />
                </fieldset>
              ) : error || rereading ? null : (
                <div className="grid gap-2">
                  <Skeleton className="h-14" />
                  <Skeleton className="h-14" />
                </div>
              )}
              {shownError || rereading ? (
                <div className="grid min-w-0 gap-2">
                  {shownError ? <InlineError error={shownError.cause} /> : null}
                  {again ? <Button type="button" variant="secondary" className="justify-self-start" loading={rereading} onClick={readAgain}>{again}</Button> : null}
                </div>
              ) : null}
              <p id="bot-choice-status" role="status" className="min-h-5 text-sm text-secondary">{status}</p>
            </div>
          </>
        )}
        <div className="flex flex-wrap justify-end gap-2 border-t pt-4">
          <Button type="button" variant="ghost" disabled={writing} aria-describedby={writing ? "bot-choice-status" : undefined} onClick={onNext}>
            稍后设置
          </Button>
          {options?.length === 0 ? null : (
            <Button
              type="button"
              loading={writing}
              disabled={Boolean(blocked) && !writing}
              aria-describedby={status ? "bot-choice-status" : undefined}
              onClick={() => { if (picked) void saveBot(picked) }}
            >
              下一步
            </Button>
          )}
        </div>
      </>
    )
  }

  if (!response) {
    return error
      ? <InlineError error={error.cause} action={{ label: "重试", onClick: () => void load() }} />
      : <div className="grid gap-2"><Skeleton className="h-14" /><Skeleton className="h-24" /></div>
  }

  const { roots, manager } = response.settings
  const { shown, folded } = providerGroups(response.providers)
  const multiToolActive = usesMultiToolMode(response)
  const showMultiTool = multiToolActive || forceMultiTool
  const selectedPrimary = manager ? response.providers.find((item) => item.provider === manager.provider) ?? null : null
  const writeDisabled = busy !== "" || needsRead
  const providerChange = (provider: ProviderId, key: string, value: Omit<Change, "provider">) =>
    call(`${provider}:${key}`, provider, "configure_provider", { provider, ...value }, { reconcileOnError: true })
  const saveManager = (provider: ProviderId, next: ManagerSettings) =>
    call(`${provider}:bot_details`, provider, "configure_node", { roots, manager: next }, { reconcileOnError: true }).then((ok) => {
      if (ok) toast("已保存设置", { tone: "success" })
      return ok
    })

  return (
    <div className="grid gap-6">
      {/* Top detection bar */}
      <div className="grid min-w-0 gap-2 px-1">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
          <div className="grid min-w-0 flex-1 basis-48 gap-0.5">
            <h4 className="flex items-center gap-2 text-base font-medium">
              <terms.bot.icon aria-hidden="true" className="size-4 text-secondary" />
              {showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle}
            </h4>
            <p className="text-sm text-secondary [overflow-wrap:anywhere]">
              {targetName
                ? `正在配置「${targetName}」：${showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}`
                : showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}
            </p>
          </div>
          <Button
            type="button"
            variant={compact ? "primary" : "secondary"}
            size="sm"
            disabled={writeDisabled}
            aria-busy={busy === "connect_local" || undefined}
            onClick={() => void connectLocal()}
          >
            <BusyIcon busy={busy === "connect_local"} icon={PlugZap} />
            {deviceCopy.ai.detectLabel}
          </Button>
        </div>
        {busy === "connect_local" || localResult ? (
          <p role="status" aria-live="polite" aria-atomic="true" className="text-sm text-secondary">
            {busy === "connect_local" ? deviceCopy.ai.detectRunning : localResult}
          </p>
        ) : null}
        {error?.at === null ? (
          <InlineError error={error.cause} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} />
        ) : needsRead ? (
          <div className="flex flex-wrap items-center gap-2 text-sm text-warning">
            <span>上次修改结果未确认，请先重新读取状态。</span>
            <Button type="button" variant="secondary" size="sm" onClick={() => void load()}>重新读取</Button>
          </div>
        ) : null}
      </div>

      {/* Section 1: Primary AI (Simple Mode) OR Bot Coordinator (Multi-Tool Mode) */}
      <section className="grid gap-3">
        <div className="overflow-hidden rounded-panel border bg-surface">
          {shown.length ? (
            <div role="radiogroup" aria-label={showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle} className="divide-y">
              {shown.filter((item) => item.supports.includes("agent")).map((item) => {
                const Icon = providerIcons[item.provider]
                const selected = manager?.provider === item.provider
                const summary = providerStatusSummary(item, subject)
                const itemBusy = busy === `${item.provider}:bot`
                const rowError = !selected && error?.at === item.provider ? error.cause : null
                const rowCodexMissing = (rowError as { code?: unknown } | null)?.code === "codex_missing"
                return (
                  <div key={item.provider} className={cn("grid", selected && "bg-surface-muted/35")}>
                    <div className="flex min-h-14 items-center gap-3 px-4 py-3">
                      <button
                        type="button"
                        role="radio"
                        aria-checked={selected}
                        disabled={writeDisabled}
                        onClick={() => {
                          setConfirmDisable(false)
                          if (showMultiTool) {
                            if (!selected) {
                              if (item.provider === "codex") setAskedCodexRole("bot")
                              void providerChange(item.provider, "bot", botOnChange(response, item)).then((ok) => {
                                if (ok) toast(`对话协调已切换为 ${providerNames[item.provider]}`, { tone: "success" })
                              })
                            }
                          } else {
                            void selectSimplePrimary(item)
                          }
                        }}
                        className="flex min-w-0 flex-1 items-center gap-3 text-start disabled:opacity-60"
                      >
                        {itemBusy ? <LoaderCircle aria-hidden="true" className="size-5 shrink-0 animate-spin text-secondary" /> : <RadioIndicator checked={selected} />}
                        <Icon aria-hidden="true" className="size-5 shrink-0 text-secondary" />
                        <span className="grid min-w-0 flex-1 gap-0.5">
                          <span className="flex min-w-0 flex-wrap items-center gap-2">
                            <span className="truncate font-medium">{providerNames[item.provider]}</span>
                            <ProviderStatusBadge item={item} subject={subject} />
                          </span>
                          {summary.detail ? (
                            <span className={cn("truncate text-sm", summary.state === "needs_setup" ? "text-warning" : "text-secondary")}>
                              {summary.detail}
                            </span>
                          ) : null}
                        </span>
                      </button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        aria-label={`配置 ${providerNames[item.provider]}`}
                        onClick={() => openDrawer(item.provider)}
                      >
                        <SlidersHorizontal aria-hidden="true" />
                        {deviceCopy.ai.configureLabel}
                      </Button>
                    </div>
                    {rowCodexMissing ? (
                      <div className="grid gap-2 px-4 pb-3 text-sm sm:ps-12">
                        <span role="status" className="flex items-center gap-1.5 font-medium text-warning">
                          <Unplug aria-hidden="true" className="size-4 shrink-0" />没找到{whereLabel(subject)}上的 Codex
                        </span>
                        <div className="flex flex-wrap items-center gap-2">
                          <ActionLink variant="secondary" size="sm" href={installLinks.codex} target="_blank" rel="noopener noreferrer">
                            <Download aria-hidden="true" />安装指南
                          </ActionLink>
                          <Button type="button" variant="ghost" size="sm" disabled={writeDisabled} onClick={() => void (showMultiTool ? providerChange("codex", "bot", botOnChange(response, item)) : selectSimplePrimary(item))}>
                            <BusyIcon busy={busy === "codex:bot"} icon={RotateCw} />再找一次
                          </Button>
                          <Button type="button" variant="ghost" size="sm" onClick={() => openDrawer("codex", true)}>手动填写路径</Button>
                        </div>
                      </div>
                    ) : rowError ? (
                      <div className="px-4 pb-3 sm:ps-12">
                        <InlineError error={rowError} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} />
                      </div>
                    ) : null}
                  </div>
                )
              })}
            </div>
          ) : (
            <div className="grid gap-2 p-4 text-sm text-secondary">
              <p>未检测到已安装的 AI 工具。安装 Codex、Claude Code、Cursor 或 Antigravity 后点击右上角「自动检测」，或展开下方列表手动配置。</p>
            </div>
          )}

          {/* Selected primary AI inline fix & quick model/effort form */}
          {selectedPrimary && manager ? (
            <div className="grid gap-4 border-t bg-surface-muted/20 p-4">
              <InlineFixBanner
                item={selectedPrimary}
                subject={subject}
                display={response.display_paths}
                busy={busy}
                disabled={writeDisabled}
                needsRead={needsRead}
                error={error?.at === selectedPrimary.provider ? error.cause : null}
                asked={askedCodexRole}
                onProbe={() => void probe(selectedPrimary.provider)}
                onReload={() => void load()}
                onOpenDrawer={(advanced) => openDrawer(selectedPrimary.provider, advanced)}
                onChange={(key, value) => providerChange(selectedPrimary.provider, key, value)}
              />

              <BotQuickSettings
                key={`${manager.provider}:${JSON.stringify([manager.model, manager.reasoning_effort, manager.backup])}`}
                manager={manager}
                models={selectedPrimary.probe.catalog.state === "available" ? selectedPrimary.probe.catalog.models : null}
                showBackup={showMultiTool}
                working={writeDisabled}
                busy={busy === `${selectedPrimary.provider}:bot_details`}
                save={(next) => saveManager(selectedPrimary.provider, next)}
              />

              <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3">
                <Button type="button" variant="ghost" size="sm" onClick={() => openDrawer(selectedPrimary.provider)}>
                  <SlidersHorizontal aria-hidden="true" />
                  详细配置与诊断
                </Button>
                {confirmDisable ? (
                  <div className="flex flex-wrap items-center gap-2 text-sm">
                    <span className="text-secondary">停用后本节点不再回复 Bot 消息</span>
                    <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirmDisable(false)}>取消</Button>
                    <Button type="button" size="sm" variant="danger" disabled={writeDisabled} onClick={() => void disableAllAi()}>确认停用</Button>
                  </div>
                ) : (
                  <Button type="button" variant="ghost" size="sm" className="text-secondary" disabled={writeDisabled} onClick={() => setConfirmDisable(true)}>
                    {deviceCopy.ai.disableLabel}
                  </Button>
                )}
              </div>
            </div>
          ) : null}

          {/* Uninstalled providers folded quietly using Arc Details */}
          {folded.length ? (
            <div className="border-t px-4 py-1">
              <Details label={`未安装的 AI 工具 · ${folded.map((item) => providerNames[item.provider]).join("、")}`} open={!shown.length || undefined}>
                <ul className="divide-y pb-2">
                  {folded.map((item) => {
                    const Icon = providerIcons[item.provider]
                    return (
                      <li key={item.provider} className="flex min-h-11 items-center gap-3 py-1.5">
                        <Icon aria-hidden="true" className="size-4 shrink-0 text-secondary/70" />
                        <span className="min-w-0 flex-1 truncate text-sm text-secondary">{providerNames[item.provider]}</span>
                        <ActionLink variant="ghost" size="sm" href={installLinks[item.provider]} target="_blank" rel="noopener noreferrer">
                          <Download aria-hidden="true" />安装
                        </ActionLink>
                        <Button type="button" variant="ghost" size="sm" onClick={() => openDrawer(item.provider)}>
                          配置
                        </Button>
                      </li>
                    )
                  })}
                </ul>
              </Details>
            </div>
          ) : null}
        </div>
      </section>

      {/* Section 2 (Multi-Tool Mode only): Execution Layer Tools */}
      {showMultiTool ? (
        <section className="grid gap-2">
          <div className="flex flex-wrap items-baseline justify-between gap-2 px-1">
            <div className="grid gap-0.5">
              <h4 className="flex items-center gap-2 text-base font-medium">
                <terms.task.icon aria-hidden="true" className="size-4 text-secondary" />
                {deviceCopy.ai.executionTitle}
              </h4>
              <p className="text-sm text-secondary">{deviceCopy.ai.executionDescription}</p>
            </div>
            <span className="text-sm text-secondary">{deviceCopy.roles.execution.note}</span>
          </div>
          {shown.filter((item) => item.supports.includes("execution")).length ? (
            <ul className="divide-y overflow-hidden rounded-panel border bg-surface">
              {shown.filter((item) => item.supports.includes("execution")).map((item) => {
                const Icon = providerIcons[item.provider]
                const enabled = item.roles.includes("execution")
                const summary = providerStatusSummary(item, subject)
                const execModelHint = enabled && item.execution_model ? `执行默认模型：${item.execution_model}` : null
                const autoCoupleHint = !enabled && !manager ? "开启后将同步设为对话协调 AI" : null
                const detailLine = summary.state === "needs_setup" ? summary.detail : execModelHint ?? autoCoupleHint
                const itemError = error?.at === item.provider ? error.cause : null
                return (
                  <li key={item.provider} className="grid gap-2 px-4 py-3">
                    <div className="flex min-h-10 items-center gap-3">
                      <Icon aria-hidden="true" className="size-5 shrink-0 text-secondary" />
                      <div className="grid min-w-0 flex-1 gap-0.5">
                        <div className="flex min-w-0 flex-wrap items-center gap-2">
                          <span className="truncate font-medium">{providerNames[item.provider]}</span>
                          <ProviderStatusBadge item={item} subject={subject} />
                        </div>
                        {detailLine ? (
                          <span className={cn("truncate text-sm", summary.state === "needs_setup" ? "text-warning" : "text-secondary")}>
                            {detailLine}
                          </span>
                        ) : null}
                      </div>
                      <Button type="button" variant="ghost" size="sm" aria-label={`配置 ${providerNames[item.provider]}`} onClick={() => openDrawer(item.provider)}>
                        <SlidersHorizontal aria-hidden="true" />
                        {deviceCopy.ai.configureLabel}
                      </Button>
                      <Switch
                        aria-label={`${providerNames[item.provider]} ${deviceCopy.roles.execution.label}`}
                        checked={enabled}
                        disabled={writeDisabled}
                        onCheckedChange={() => {
                          if (!enabled && item.provider === "codex") setAskedCodexRole("execution")
                          void providerChange(item.provider, "execution", { execution: !enabled })
                        }}
                      />
                    </div>
                    {itemError ? <InlineError error={itemError} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} /> : null}
                  </li>
                )
              })}
            </ul>
          ) : (
            <p className="rounded-panel border bg-surface p-4 text-sm text-secondary">暂无已安装的执行工具，安装后点击「自动检测」即可在此启用。</p>
          )}
        </section>
      ) : null}

      {/* Section 3: Allowed Project Folders */}
      <Folders
        roots={roots}
        suggested={folderSuggestions(response)}
        display={response.display_paths}
        busy={writeDisabled}
        save={(next) => void call("roots", "roots", "configure_node", { roots: next, manager }, { reconcileOnError: true })}
      />
      {error?.at === "roots" ? <InlineError error={error.cause} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} /> : null}

      {/* Section 4: Progressive toggle for Multi-Tool Collaboration & Backup Models */}
      <SettingsGroup>
        <SettingsRow
          icon={Layers}
          label={deviceCopy.ai.multiToolTitle}
          description={confirmSimplify ? "切回极简模式会仅保留当前主力 AI，关闭其余执行工具并清空备用模型。" : deviceCopy.ai.multiToolDescription}
          stacked={confirmSimplify}
        >
          {confirmSimplify ? (
            <>
              <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirmSimplify(false)}>取消</Button>
              <Button type="button" size="sm" variant="secondary" disabled={writeDisabled} onClick={() => void simplifyToPrimary()}>切回极简模式</Button>
            </>
          ) : (
            <Switch
              aria-label={deviceCopy.ai.multiToolTitle}
              checked={showMultiTool}
              disabled={writeDisabled}
              onCheckedChange={(next) => {
                const enabled = next === true
                if (enabled) {
                  setConfirmSimplify(false)
                  setForceMultiTool(true)
                } else if (multiToolActive) {
                  setConfirmSimplify(true)
                } else {
                  setForceMultiTool(false)
                }
              }}
            />
          )}
        </SettingsRow>
      </SettingsGroup>

      {/* Flat Arc Drawer for per-provider configuration & diagnostics */}
      <Drawer open={drawerState !== null} onOpenChange={(open) => { if (!open) setDrawerState(null) }}>
        {renderedDrawer ? (
          <DrawerContent
            side="right"
            title={`${providerNames[renderedDrawer.item.provider]} 配置`}
            description={authenticationSourceLabels[renderedDrawer.item.authentication_source]}
          >
            <ProviderDrawerBody
              key={renderedDrawer.item.provider}
              item={renderedDrawer.item}
              subject={subject}
              response={response}
              openAdvanced={renderedDrawer.advanced}
              busy={busy}
              disabled={writeDisabled}
              needsRead={needsRead}
              error={error?.at === renderedDrawer.item.provider ? error.cause : null}
              probe={() => probe(renderedDrawer.item.provider)}
              reload={() => void load()}
              test={testCodex}
              change={(key, value) => providerChange(renderedDrawer.item.provider, key, value)}
              saveManager={(next) => saveManager(renderedDrawer.item.provider, next)}
            />
          </DrawerContent>
        ) : null}
      </Drawer>
    </div>
  )
}

/** Focused inline fix callout rendered right under the active AI; always preserves write errors alongside setup banners. */
function InlineFixBanner({
  item,
  subject,
  display,
  busy,
  disabled,
  needsRead,
  error,
  asked,
  onProbe,
  onReload,
  onOpenDrawer,
  onChange,
}: {
  item: ProviderStatus
  subject: Subject
  display: Display
  busy: string
  disabled: boolean
  needsRead: boolean
  error: unknown
  asked: "bot" | "execution" | null
  onProbe(): void
  onReload(): void
  onOpenDrawer(advanced?: boolean): void
  onChange(key: string, value: Omit<Change, "provider">): Promise<boolean>
}) {
  const clipboard = useClipboard(item.setup?.command, {
    duration: null,
    onCopied: () => toast("已复制登录命令", { tone: "success" }),
    onFailed: () => toast("请选中命令后复制", { tone: "warning" }),
  })
  const notFound = (error as { code?: unknown } | null)?.code === "codex_missing"
  const issue = providerPrimaryIssue(item)
  const needsLogin = providerNeedsLogin(item)
  const saveKey = (name: string, value: string) =>
    onChange(`env:${name}`, { env: { [name]: value } }).then((ok) => {
      if (ok) toast(`${providerKeyName(name)} 已保存`, { tone: "success" })
      return ok
    })

  let setupBanner: ReactNode = null
  if (notFound) {
    setupBanner = (
      <div className="grid gap-2 rounded-control border border-warning-border bg-warning-subtle/40 p-3 text-sm">
        <span role="status" className="flex items-center gap-1.5 font-medium text-warning">
          <Unplug aria-hidden="true" className="size-4 shrink-0" />没找到{whereLabel(subject)}上的 Codex
        </span>
        <div className="flex flex-wrap items-center gap-2">
          <ActionLink variant="secondary" size="sm" href={installLinks.codex} target="_blank" rel="noopener noreferrer">
            <Download aria-hidden="true" />安装指南
          </ActionLink>
          {asked ? (
            <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={() => void onChange(asked, asked === "bot" ? { bot: true, execution: true } : { execution: true })}>
              <BusyIcon busy={busy === `${item.provider}:${asked}`} icon={RotateCw} />再找一次
            </Button>
          ) : null}
          <Button type="button" variant="ghost" size="sm" onClick={() => onOpenDrawer(true)}>手动填写路径</Button>
        </div>
      </div>
    )
  } else if (issue?.code === "env_missing") {
    setupBanner = (
      <div className="grid gap-2 rounded-control border border-warning-border bg-warning-subtle/40 p-3">
        <KeyField
          key={issue.name}
          name={issue.name}
          subject={subject}
          working={disabled}
          busy={busy === `${item.provider}:env:${issue.name}`}
          more={Math.max(0, item.issues.length - 1)}
          save={saveKey}
        />
      </div>
    )
  } else if (needsLogin && item.setup) {
    setupBanner = (
      <div className="grid gap-2.5 rounded-control border border-warning-border bg-warning-subtle/40 p-3 text-sm">
        <p className="flex items-center gap-1.5 font-medium text-warning">
          <CircleAlert aria-hidden="true" className="size-4 shrink-0" />
          需要在{whereLabel(subject)}上登录 {providerNames[item.provider]}
        </p>
        <p className="text-secondary">1. 复制并在运行该节点的电脑终端中执行以下命令：</p>
        {item.setup.directory ? <FolderPath path={item.setup.directory} shown={display[item.setup.directory]} /> : null}
        <div className="flex min-w-0 items-end gap-2">
          <div className="min-w-0 flex-1">
            <Input
              label={`${providerNames[item.provider]} 登录命令`}
              aria-label={`${providerNames[item.provider]} 登录命令`}
              readOnly
              className="min-w-0 font-mono"
              value={item.setup.command}
              onFocus={(event) => event.target.select()}
            />
          </div>
          <Button type="button" variant="secondary" onClick={() => { if (item.setup) void clipboard.copy(item.setup.command) }}>
            <Copy aria-hidden="true" />复制命令
          </Button>
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-secondary">2. 终端登录完成后，点击重新检查：</span>
          <Button type="button" variant="secondary" size="sm" disabled={disabled} onClick={onProbe}>
            <BusyIcon busy={busy === `${item.provider}:probe`} icon={RotateCw} />重新检查
          </Button>
        </div>
      </div>
    )
  } else if (issue) {
    setupBanner = (
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 rounded-control border border-warning-border bg-warning-subtle/40 p-3 text-sm text-warning">
        <CircleAlert aria-hidden="true" className="size-4 shrink-0" />
        <span className="min-w-0 flex-1">
          {providerIssueText(item.provider, issue, subject)}
          {item.issues.length > 1 ? `，还有 ${item.issues.length - 1} 项` : ""}
        </span>
        {issue.code === "app_server_not_found" && item.app_server ? (
          <Button type="button" variant="secondary" size="sm" disabled={disabled} onClick={() => void onChange("app_server", { app_server: { mode: "spawn", socket: item.app_server?.socket ?? null } })}>
            {deviceCopy.appServer.useSpawn}
          </Button>
        ) : issue.code === "bin_missing" ? (
          <ActionLink variant="secondary" size="sm" href={installLinks[item.provider]} target="_blank" rel="noopener noreferrer">
            安装指南
          </ActionLink>
        ) : (
          <Button type="button" variant="secondary" size="sm" onClick={() => onOpenDrawer(true)}>去配置</Button>
        )}
      </div>
    )
  }

  if (!setupBanner && (!error || notFound)) return null
  return (
    <div className="grid gap-2">
      {setupBanner}
      {error && !notFound ? (
        <InlineError error={error} action={needsRead ? { label: "重新读取", onClick: onReload } : undefined} />
      ) : null}
    </div>
  )
}

const otherModel = "\u0000other"

/** Quick inline model, translated reasoning effort, and (in multi-tool mode) backup model settings for the active Bot AI. */
function BotQuickSettings({
  manager,
  models,
  showBackup,
  working,
  busy,
  save,
}: {
  manager: ManagerSettings
  models: ModelChoice[] | null
  showBackup: boolean
  working: boolean
  busy: boolean
  save(manager: ManagerSettings): Promise<boolean>
}) {
  const [draft, setDraft] = useState(manager)
  const [chosenTyping, setTyping] = useState<boolean | null>(null)
  const copy = deviceCopy.botModel
  const typing = chosenTyping ?? modelTyped(manager.model, models)
  const cursor = manager.provider === "cursor"
  const selected = models?.find((model) => (draft.model.trim() ? model.id === draft.model.trim() : model.default))
  const reasoningEffort = selected?.effort.state === "provider_controlled" ? null : draft.reasoning_effort
  const efforts = selected?.effort.state === "provider_controlled"
    ? []
    : selected?.effort.state === "selectable"
      ? selected.effort.options
      : effortOptions(manager.provider)
  const dirty = draft.model.trim() !== manager.model
    || reasoningEffort !== manager.reasoning_effort
    || JSON.stringify(draft.backup) !== JSON.stringify(manager.backup)
  const invalid = (cursor && !draft.model.trim()) || draft.backup.candidates.some((candidate) => !candidate.model.trim())

  const modelOptions = models
    ? [
        ...(!cursor || !draft.model.trim() ? [{ value: "arc:", label: cursor ? "请选择模型" : copy.default }] : []),
        ...models.map((model) => ({ value: "arc:" + model.id, label: model.name })),
        { value: "arc:" + otherModel, label: copy.other },
      ]
    : []

  return (
    <form
      className="grid gap-3"
      onSubmit={(event) => {
        event.preventDefault()
        if (invalid) return
        void save({
          ...manager,
          model: draft.model.trim(),
          reasoning_effort: reasoningEffort,
          backup: {
            ...draft.backup,
            candidates: draft.backup.candidates.map((candidate) => ({ ...candidate, model: candidate.model.trim() })),
          },
        })
      }}
    >
      <div className="grid gap-3 sm:grid-cols-2">
        {models && !typing ? (
          <div className="grid gap-1 text-sm">
            <Select
              label={copy.label}
              className="w-full"
              name="model"
              disabled={working}
              value={"arc:" + draft.model}
              onValueChange={(val) => {
                const model = val.slice(4)
                if (model === otherModel) {
                  setTyping(true)
                  setDraft({ ...draft, model: "" })
                } else {
                  setDraft({ ...draft, model })
                }
              }}
              options={modelOptions}
            />
          </div>
        ) : (
          <div className="flex min-w-0 items-end gap-2">
            <div className="min-w-0 flex-1">
              <Input
                label={copy.label}
                name="model"
                value={draft.model}
                disabled={working}
                placeholder={cursor ? "auto" : copy.default}
                required={cursor}
                maxLength={256}
                onChange={(event) => setDraft({ ...draft, model: event.target.value })}
              />
            </div>
            {models ? (
              <Button
                type="button"
                variant="ghost"
                size="md"
                aria-label={copy.pick}
                title={copy.pick}
                disabled={working}
                onClick={() => {
                  setTyping(false)
                  setDraft({ ...draft, model: models.some((model) => model.id === draft.model) ? draft.model : cursor ? (models[0]?.id ?? "auto") : "" })
                }}
              >
                <List aria-hidden="true" />
              </Button>
            ) : null}
          </div>
        )}

        {efforts.length ? (
          <div className="grid gap-1 text-sm">
            <Select
              label={deviceCopy.ai.effortLabel}
              className="w-full"
              disabled={working}
              value={"arc:" + (reasoningEffort ?? "")}
              onValueChange={(val) => setDraft({ ...draft, reasoning_effort: val.slice(4) || null })}
              options={[
                { value: "arc:", label: effortLabel(null) },
                ...(reasoningEffort && !efforts.includes(reasoningEffort) ? [{ value: "arc:" + reasoningEffort, label: effortLabel(reasoningEffort) }] : []),
                ...efforts.map((effort) => ({ value: "arc:" + effort, label: effortLabel(effort) })),
              ]}
            />
          </div>
        ) : (
          <div className="grid content-end gap-1 pb-2 text-sm text-secondary">
            <span className="font-medium text-foreground">{deviceCopy.ai.effortLabel}</span>
            <span>由 AI 服务自动决定</span>
          </div>
        )}
      </div>

      {showBackup ? (
        <Details label={`${deviceCopy.ai.backupTitle}${draft.backup.candidates.length ? ` · ${draft.backup.candidates.length} 个` : ""}`} open={draft.backup.candidates.length > 0 || undefined}>
          <BackupPolicyEditor policy={draft.backup} disabled={working} change={(backup) => setDraft({ ...draft, backup })} />
        </Details>
      ) : null}

      {dirty ? (
        <Button type="submit" variant="primary" size="sm" className="w-fit" disabled={working || invalid}>
          <BusyIcon busy={busy} />保存设置
        </Button>
      ) : null}
    </form>
  )
}

/** Flat, single-level Drawer content for configuring one AI provider's auth, model, keys, custom endpoint, and diagnostics. */
function ProviderDrawerBody({
  item,
  subject = "computer",
  response,
  openAdvanced = false,
  busy,
  disabled = false,
  needsRead = false,
  error,
  probe,
  reload,
  test,
  change,
  saveManager,
}: {
  item: ProviderStatus
  subject?: Subject
  response: NodeSettingsResponse
  openAdvanced?: boolean
  busy: string
  disabled?: boolean
  needsRead?: boolean
  error: unknown
  probe(): Promise<void>
  reload?(): void
  test(): Promise<AppServerLink | null>
  change(key: string, value: Omit<Change, "provider">): Promise<boolean>
  saveManager(manager: ManagerSettings): Promise<boolean>
}) {
  const clipboard = useClipboard(item.setup?.command, {
    duration: null,
    onCopied: () => toast("已复制登录命令", { tone: "success" }),
    onFailed: () => toast("请选中命令后复制", { tone: "warning" }),
  })
  const name = providerNames[item.provider]
  const display = response.display_paths
  const working = disabled || busy !== ""
  const bot = item.roles.includes("agent")
  const execution = item.roles.includes("execution")
  const manager = bot ? response.settings.manager : null
  const models = item.probe.catalog.state === "available" ? item.probe.catalog.models : null
  const issue = providerPrimaryIssue(item)
  const needsLogin = providerNeedsLogin(item)
  const [editing, setEditing] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)
  const [value, setValue] = useState("")
  const [newName, setNewName] = useState("")
  const [newValue, setNewValue] = useState("")
  const [bin, setBin] = useState(item.bin)
  const [workspaceDraft, setWorkspaceDraft] = useState(manager?.workspace ?? "")
  useEffect(() => setBin(item.bin), [item.bin])
  useEffect(() => setWorkspaceDraft(manager?.workspace ?? ""), [manager?.workspace])

  const env = item.env.filter((row) => row.name !== "CODEX_HOME" && canSetProviderEnvironment(item.provider, row.name))
  const keys = env.filter((row) => row.required)
  const others = env.filter((row) => !row.required)
  const addName = newName.trim().toUpperCase()
  const advancedIssue = Boolean(issue && issue.code !== "env_missing")

  const setVariable = (key: string, varName: string, next: string | null) =>
    !canSetProviderEnvironment(item.provider, varName)
      ? Promise.resolve(false)
      : change(key, { env: { [varName]: next } }).then((ok) => {
          if (ok) toast(next === null ? `已删除「${varName}」` : `已保存「${varName}」`, { tone: "success" })
          return ok
        })

  const envRow = (row: (typeof env)[number], friendly: boolean) => {
    const missing = item.state === "needs_setup" && !row.set && !row.inherited && row.required
    return (
      <li key={row.name} className="grid gap-2 rounded-control bg-surface-muted/60 py-1.5 ps-3 pe-1.5">
        <div className="flex min-h-8 min-w-0 flex-wrap items-center gap-x-2">
          {deleting === row.name && row.set ? <span className="order-first basis-full pt-1 text-sm text-foreground">删除后本节点将无法使用它</span> : null}
          {friendly ? (
            <span className="flex min-w-0 flex-1 items-center gap-1.5 truncate text-sm" title={row.name}>
              <terms.secret.icon aria-hidden="true" className="size-4 shrink-0 text-secondary" />
              {providerKeyName(row.name)}
            </span>
          ) : (
            <span className="min-w-0 flex-1 truncate font-mono text-sm" title={row.name}>{row.name}</span>
          )}
          <span className={cn("shrink-0 text-sm", missing ? "text-warning" : "text-secondary")}>
            {row.set ? "已保存" : row.inherited ? "沿用本机" : "未填写"}
          </span>
          {deleting === row.name && row.set ? null : (
            <Button type="button" variant="ghost" size="sm" aria-label={`${row.set ? "替换" : "填写"} ${row.name}`} disabled={working} onClick={() => { setEditing(row.name); setValue("") }}>
              <Pencil aria-hidden="true" />
            </Button>
          )}
          {!row.set ? null : deleting === row.name ? (
            <>
              <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setDeleting(null)}>取消</Button>
              <Button type="button" size="sm" variant="danger" disabled={working} onClick={() => { setDeleting(null); void setVariable(`env:${row.name}`, row.name, null) }}>删除</Button>
            </>
          ) : (
            <Button type="button" variant="ghost" size="sm" aria-label={`删除 ${row.name}`} disabled={working} onClick={() => setDeleting(row.name)}>
              <Trash2 aria-hidden="true" />
            </Button>
          )}
        </div>
        {editing === row.name ? (
          <form
            className="flex min-w-0 items-end gap-2 pe-1 pb-1"
            onSubmit={(event) => {
              event.preventDefault()
              void setVariable(`env:${row.name}`, row.name, value).then((ok) => {
                if (ok) {
                  setEditing(null)
                  setValue("")
                }
              })
            }}
          >
            <div className="min-w-0 flex-1">
              <Input label={`${row.name} 的值`} type="password" autoComplete="off" autoFocus aria-label={`${row.name} 的值`} className="min-w-0" maxLength={4096} value={value} onChange={(event) => setValue(event.target.value)} />
            </div>
            <Button type="submit" variant="secondary" disabled={working || !value}><BusyIcon busy={busy === `${item.provider}:env:${row.name}`} />保存</Button>
            <Button type="button" variant="ghost" size="md" aria-label="取消" onClick={() => { setEditing(null); setValue("") }}><X aria-hidden="true" /></Button>
          </form>
        ) : null}
      </li>
    )
  }

  return (
    <div className="grid gap-6 pb-4">
      {/* Status & live probe */}
      <section className="grid gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <ProviderStatusBadge item={item} subject={subject} />
            {item.probe.checked_at_ms ? (
              <span className="text-sm text-secondary">
                上次检查：{new Date(item.probe.checked_at_ms).toLocaleTimeString()}
              </span>
            ) : null}
          </div>
          <Button type="button" variant="secondary" size="sm" disabled={working} onClick={() => void probe()}>
            <BusyIcon busy={busy === `${item.provider}:probe`} icon={RotateCw} />检查可用性
          </Button>
        </div>
        {!item.installed && item.app_server?.mode !== "system" ? (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border bg-surface-muted/40 p-3 text-sm">
            <span className="text-secondary">{whereLabel(subject)}上尚未检测到 {name} 程序。</span>
            <ActionLink variant="secondary" size="sm" href={installLinks[item.provider]} target="_blank" rel="noopener noreferrer">
              <Download aria-hidden="true" />安装指南
            </ActionLink>
          </div>
        ) : null}
        {error ? <InlineError error={error} action={needsRead && reload ? { label: "重新读取", onClick: reload } : undefined} /> : null}
      </section>

      {/* Guided CLI login (shown prominently if sign-in required, folded otherwise) */}
      {item.setup ? (
        needsLogin ? (
          <section className="grid gap-2.5 rounded-control border border-warning-border bg-warning-subtle/40 p-3 text-sm">
            <h5 className="font-medium text-warning">登录 {name}</h5>
            <p className="text-secondary">
              {item.provider === "cursor"
                ? "1. 在运行该节点的电脑终端执行以下命令登录 Cursor 订阅账户："
                : "1. 在运行该节点的电脑终端执行以下命令完成登录："}
            </p>
            {item.setup.directory ? <FolderPath path={item.setup.directory} shown={display[item.setup.directory]} /> : null}
            <div className="flex min-w-0 items-end gap-2">
              <div className="min-w-0 flex-1">
                <Input label={`${name} 登录命令`} aria-label={`${name} 登录命令`} readOnly className="min-w-0 font-mono" value={item.setup.command} onFocus={(event) => event.target.select()} />
              </div>
              <Button type="button" variant="secondary" onClick={() => { if (item.setup) void clipboard.copy(item.setup.command) }}>
                <Copy aria-hidden="true" />复制
              </Button>
            </div>
            <p className="text-secondary">2. 登录完成后，点击上方「检查可用性」刷新状态。</p>
          </section>
        ) : (
          <Details label="终端登录命令">
            <p className="text-sm text-secondary">如需切换账户或重新登录，可在运行该节点的电脑终端执行以下命令：</p>
            {item.setup.directory ? <FolderPath path={item.setup.directory} shown={display[item.setup.directory]} /> : null}
            <div className="flex min-w-0 items-end gap-2">
              <div className="min-w-0 flex-1">
                <Input label={`${name} 登录命令`} aria-label={`${name} 登录命令`} readOnly className="min-w-0 font-mono" value={item.setup.command} onFocus={(event) => event.target.select()} />
              </div>
              <Button type="button" variant="secondary" onClick={() => { if (item.setup) void clipboard.copy(item.setup.command) }}>
                <Copy aria-hidden="true" />复制
              </Button>
            </div>
          </Details>
        )
      ) : null}

      {/* Execution model */}
      {execution ? (
        <section className="grid gap-2 border-t pt-4">
          <h5 className="text-sm font-medium">{deviceCopy.executionModel.label}</h5>
          <ExecutionDetails
            key={`${item.execution_model}:${item.provider}`}
            model={item.execution_model}
            models={models}
            working={working}
            busy={busy === `${item.provider}:execution_model`}
            save={(model) => change("execution_model", { execution_model: model }).then((ok) => {
              if (ok) toast("已保存执行默认模型", { tone: "success" })
              return ok
            })}
          />
          {"issue" in item.execution_readiness ? (
            <p className="text-sm text-secondary">{probeIssueText(item.provider, item.execution_readiness.issue)}</p>
          ) : null}
        </section>
      ) : null}

      {/* opencode custom model service */}
      {item.provider === "opencode" ? (
        <section className="grid gap-2 border-t pt-4">
          <h5 className="text-sm font-medium">{deviceCopy.ai.endpointTitle}</h5>
          <EndpointDetails key={JSON.stringify(item.endpoint)} endpoint={item.endpoint} working={working} busy={busy} save={change} />
        </section>
      ) : null}

      {/* Required API keys (skipped for external system App Server) */}
      {keys.length && item.app_server?.mode !== "system" ? (
        <section className="grid gap-2 border-t pt-4">
          <h5 className="text-sm font-medium">{terms.secret.label}</h5>
          <ul className="grid gap-1.5" aria-label={terms.secret.label}>
            {keys.map((row) => envRow(row, true))}
          </ul>
          <p className="flex items-center gap-1.5 text-sm text-secondary">
            <Lock aria-hidden="true" className="size-3.5 shrink-0" />密钥只保存在{whereLabel(subject)}上，保存后不会再次明文显示。
          </p>
        </section>
      ) : null}

      {/* Single flat Diagnostics & Advanced disclosure */}
      <div className="border-t pt-4">
        <Details label={deviceCopy.ai.diagnosticsTitle} open={openAdvanced || advancedIssue || undefined}>
          <div className="grid gap-5 pt-2 text-foreground">
            {item.app_server ? (
              <AppServerSettings
                key={item.roles.join()}
                server={item.app_server}
                home={item.home}
                sessions={item.sessions}
                display={display}
                working={working}
                blocked={issue?.code === "bin_missing"}
                busy={busy}
                save={change}
                test={test}
              />
            ) : null}

            {/* Program path */}
            <form className="grid gap-1" onSubmit={(event) => { event.preventDefault(); void change("bin", { bin: bin.trim() }).then((ok) => { if (ok) toast("已保存程序路径", { tone: "success" }) }) }}>
              <div className="flex min-w-0 items-end gap-2">
                <div className="min-w-0 flex-1">
                  <PathInput
                    label="程序路径"
                    id={`${item.provider}-bin`}
                    saved={item.bin}
                    display={display}
                    placeholder={item.bin.split(/[\\/]/).pop()}
                    value={bin}
                    disabled={working}
                    onChange={(event) => setBin(event.target.value)}
                  />
                </div>
                {bin.trim() !== item.bin ? <Button type="submit" variant="secondary" disabled={working}><BusyIcon busy={busy === `${item.provider}:bin`} />保存</Button> : null}
              </div>
            </form>

            {/* Bot run directory */}
            {manager ? (
              <form className="grid gap-1" onSubmit={(event) => { event.preventDefault(); void saveManager({ ...manager, workspace: workspaceDraft.trim() }) }}>
                <div className="flex min-w-0 items-end gap-2">
                  <div className="min-w-0 flex-1">
                    <PathInput
                      label={folderLabels.botRun}
                      saved={manager.workspace}
                      display={display}
                      value={workspaceDraft}
                      disabled={working}
                      onChange={(event) => setWorkspaceDraft(event.target.value)}
                    />
                  </div>
                  {workspaceDraft.trim() !== manager.workspace ? <Button type="submit" variant="secondary" disabled={working}><BusyIcon busy={busy === `${item.provider}:bot_details`} />保存</Button> : null}
                </div>
              </form>
            ) : null}

            {/* Other environment variables */}
            <div className="grid gap-2">
              <p className="text-sm font-medium text-secondary">环境变量</p>
              {others.length ? <ul className="grid gap-1.5">{others.map((row) => envRow(row, false))}</ul> : null}
              <form
                className="grid min-w-0 gap-2"
                onSubmit={(event) => {
                  event.preventDefault()
                  void setVariable("add", addName, newValue).then((ok) => {
                    if (ok) {
                      setNewName("")
                      setNewValue("")
                    }
                  })
                }}
              >
                <Input label="变量名" aria-label="变量名" className="min-w-0 font-mono" placeholder="例如 HTTPS_PROXY" autoCapitalize="characters" spellCheck={false} maxLength={256} value={newName} disabled={working} onChange={(event) => setNewName(event.target.value)} />
                <div className="flex min-w-0 items-end gap-2">
                  <div className="min-w-0 flex-1">
                    <Input label="值" type="password" autoComplete="off" aria-label="值" className="min-w-0" placeholder="输入变量值" maxLength={4096} value={newValue} disabled={working} onChange={(event) => setNewValue(event.target.value)} />
                  </div>
                  <Button type="submit" variant="secondary" disabled={working || !addName || !newValue || !canSetProviderEnvironment(item.provider, addName)}>
                    <BusyIcon busy={busy === `${item.provider}:add`} icon={Plus} />添加
                  </Button>
                </div>
              </form>
              <p className="text-sm text-secondary">只保存在{whereLabel(subject)}上，保存后看不到原值。</p>
              {item.provider === "cursor" ? <p className="text-sm text-secondary">Cursor 使用本机 CLI 订阅登录，无需填写密钥或认证令牌。</p> : null}
              {item.app_server?.mode === "system" ? <p className="text-sm text-secondary">用已在运行的 Codex 时，这些变量不生效。</p> : null}
            </div>

            {/* Probe & observation diagnostics */}
            <div className="grid gap-2 border-t pt-4 text-sm text-secondary">
              <p className="font-medium text-foreground">检查记录</p>
              <p>{item.probe.checked_at_ms === null ? "尚未主动检查" : `检查于 ${new Date(item.probe.checked_at_ms).toLocaleString()}`}</p>
              {item.observed ? (
                <ul className="grid gap-1">
                  {Object.entries(item.observed).map(([key, observation]) => (
                    <li key={key}>{providerObservationLabels[key]} · {providerObservationStates[observation.status]}</li>
                  ))}
                </ul>
              ) : null}
              {item.probe.catalog.state === "available" && item.probe.catalog.coverage === "partial" ? <p>模型列表可能不完整，可手填其他模型。</p> : null}
              {item.probe.catalog.state === "unavailable" ? <p>模型列表暂不可用，可继续手填模型名。</p> : null}
              {issue?.code === "launch_failed" ? (
                <div className="grid gap-1">
                  <span className="font-medium text-warning">启动失败原因</span>
                  <code className="break-all font-mono text-xs">{issue.detail}</code>
                </div>
              ) : null}
            </div>
          </div>
        </Details>
      </div>
      {error ? <InlineError error={error} action={needsRead && reload ? { label: "重新读取", onClick: reload } : undefined} /> : null}
    </div>
  )
}

function AppServerSettings({
  server,
  home,
  sessions,
  display,
  working,
  blocked,
  busy,
  save,
  test,
}: {
  server: AppServer
  home: string | null
  sessions: string | null
  display: Display
  working: boolean
  blocked: boolean
  busy: string
  save(key: string, change: Omit<Change, "provider">): Promise<boolean>
  test(): Promise<AppServerLink | null>
}) {
  const [draft, setDraft] = useState({ mode: server.mode, socket: server.socket ?? "" })
  const [tested, setTested] = useState<AppServerLink | null>(null)
  const [testing, setTesting] = useState(false)
  useEffect(() => setDraft({ mode: server.mode, socket: server.socket ?? "" }), [server.mode, server.socket])
  useEffect(() => setTested(null), [server.mode, server.socket])
  const socketDirty = draft.socket.trim() !== (server.socket ?? "")
  const dirty = draft.mode !== server.mode || socketDirty
  const testDirty = draft.mode !== server.mode || (draft.mode === "system" && socketDirty)
  const link = server.link
  const shown = tested ?? link
  const runTest = async () => {
    setTesting(true)
    try {
      setTested(await test())
    } finally {
      setTesting(false)
    }
  }

  return (
    <div className="grid gap-3">
      <form
        className="grid gap-2.5"
        onSubmit={(event) => {
          event.preventDefault()
          if (dirty) void save("app_server", { app_server: { mode: draft.mode, socket: draft.socket.trim() || null } })
        }}
      >
        <p className="text-sm font-medium text-secondary">Codex 连接方式</p>
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <Segmented label="Codex 连接方式" labels fill value={draft.mode} options={appServerModes} disabled={working} onChange={(mode) => setDraft({ ...draft, mode })} />
          {dirty ? <Button type="submit" variant="secondary" disabled={working}><BusyIcon busy={busy.endsWith(":app_server")} />保存</Button> : null}
          <Button type="button" variant="ghost" disabled={working || testing || testDirty || blocked || link.state === "off"} onClick={() => void runTest()}>
            <BusyIcon busy={testing} icon={PlugZap} />测试连接
          </Button>
        </div>
        <div className="grid gap-1">
          <Input
            label={draft.mode === "system" ? "外部服务连接路径" : "你的 Codex 连接路径（可选）"}
            id="codex-socket"
            name="socket"
            className="min-w-0 font-mono"
            placeholder={placeholders.socket}
            required={draft.mode === "system"}
            pattern="/.*"
            maxLength={1024}
            spellCheck={false}
            value={draft.socket}
            disabled={working}
            onChange={(event) => setDraft({ ...draft, socket: event.target.value })}
          />
          <p className="text-sm text-secondary">
            {draft.mode === "system"
              ? "填写运行该节点的电脑上的绝对路径，并共享该外部服务的会话。"
              : "仅在需要把回复送入你本地正在运行的 Codex 会话时填写。"}
          </p>
        </div>
        {testDirty ? <p role="status" className="text-sm text-secondary">保存后可测试连接</p> : blocked ? null : <LinkLine link={shown} prefix={tested ? "测试：" : ""} />}
        {!testDirty && (shown.state === "handshake_failed" || shown.state === "launch_failed") ? (
          <code className="break-all font-mono text-xs text-warning">{shown.reason}</code>
        ) : null}
      </form>
      {draft.mode === "spawn" || sessions ? (
        <div className="grid gap-2 text-sm text-secondary">
          {draft.mode === "spawn" ? (
            <p className="grid gap-0.5">
              <span className="font-medium text-foreground">节点独立的 Codex 目录</span>
              <FolderPath path={home ?? ""} shown={home ? display[home] : "由节点自动创建"} />
            </p>
          ) : null}
          {sessions ? (
            <p className="grid gap-0.5">
              <span className="font-medium text-foreground">会话目录</span>
              <FolderPath path={sessions} shown={display[sessions]} />
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

function KeyField({
  name,
  subject,
  working,
  busy,
  more,
  save,
}: {
  name: string
  subject: Subject
  working: boolean
  busy: boolean
  more: number
  save(name: string, value: string): Promise<boolean>
}) {
  const [value, setValue] = useState("")
  const label = providerKeyName(name)
  return (
    <form
      className="grid gap-2"
      onSubmit={(event) => {
        event.preventDefault()
        if (value) void save(name, value).then((ok) => { if (ok) setValue("") })
      }}
    >
      <div className="flex min-w-0 items-end gap-2">
        <div className="min-w-0 flex-1">
          <Input
            label={`缺少 ${label}${more > 0 ? `，还有 ${more} 项` : ""}`}
            id={`key-${name}`}
            type="password"
            autoComplete="new-password"
            data-1p-ignore=""
            spellCheck={false}
            className="min-w-0"
            placeholder={`粘贴 ${label}`}
            maxLength={4096}
            value={value}
            disabled={working}
            onChange={(event) => setValue(event.target.value)}
          />
        </div>
        <Button type="submit" variant="secondary" disabled={working || !value}><BusyIcon busy={busy} />保存</Button>
      </div>
      <p className="flex items-center gap-1.5 text-sm text-secondary">
        <Lock aria-hidden="true" className="size-4 shrink-0" />只保存在{whereLabel(subject)}上
      </p>
    </form>
  )
}

function choiceNote(item: ProviderStatus): string {
  const summary = providerStatusSummary(item)
  if (summary.state !== "needs_setup") return summary.label
  const later = "之后在「设置 → 我的设备」中处理"
  return `${summary.label} · ${summary.detail ? `${summary.detail}，${later}` : later}`
}

function ExecutionDetails({
  model,
  models,
  working,
  busy,
  save,
}: {
  model: string
  models: ModelChoice[] | null
  working: boolean
  busy: boolean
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
    <form className="grid gap-2" onSubmit={(event) => { event.preventDefault(); void save(draft.trim()) }}>
      {models && !typing ? (
        <div className="grid gap-1 text-sm">
          <Select
            label={deviceCopy.executionModel.label}
            className="w-full"
            name="execution_model"
            disabled={working}
            value={"arc:" + draft}
            onValueChange={(selected) => {
              const value = selected.slice(4)
              if (value === otherModel) {
                setTyping(true)
                setDraft("")
              } else {
                setDraft(value)
              }
            }}
            options={[
              { value: "arc:", label: deviceCopy.executionModel.default },
              ...models.map((choice) => ({ value: "arc:" + choice.id, label: choice.name })),
              { value: "arc:" + otherModel, label: deviceCopy.executionModel.other },
            ]}
          />
        </div>
      ) : (
        <div className="flex min-w-0 items-end gap-2">
          <div className="grid min-w-0 flex-1 gap-1 text-sm">
            <Input
              label={deviceCopy.executionModel.label}
              name="execution_model"
              value={draft}
              disabled={working}
              placeholder={deviceCopy.executionModel.default}
              onChange={(event) => setDraft(event.target.value)}
            />
          </div>
          {models ? (
            <Button
              type="button"
              variant="ghost"
              size="md"
              aria-label={deviceCopy.executionModel.pick}
              title={deviceCopy.executionModel.pick}
              disabled={working}
              onClick={() => {
                setTyping(false)
                setDraft(models.some((choice) => choice.id === draft) ? draft : "")
              }}
            >
              <List aria-hidden="true" />
            </Button>
          ) : null}
        </div>
      )}
      {dirty ? <Button type="submit" variant="secondary" size="sm" className="w-fit" disabled={working}><BusyIcon busy={busy} />保存</Button> : null}
    </form>
  )
}

function EndpointDetails({
  endpoint,
  working,
  busy,
  save,
}: {
  endpoint: ProviderEndpoint | null
  working: boolean
  busy: string
  save(key: string, value: Omit<Change, "provider">): Promise<boolean>
}) {
  const [protocol, setProtocol] = useState<EndpointProtocol>(endpoint?.protocol ?? "openai_compatible")
  const [baseUrl, setBaseUrl] = useState(endpoint?.base_url ?? "")
  const [modelText, setModelText] = useState(endpoint?.models.join("\n") ?? "")
  const [token, setToken] = useState("")
  const [deleting, setDeleting] = useState(false)
  const models = [...new Set(modelText.split(/[,，\n]/).map((model) => model.trim()).filter(Boolean))]
  const dirty = Boolean(token.trim())
    || protocol !== (endpoint?.protocol ?? "openai_compatible")
    || baseUrl.trim() !== (endpoint?.base_url ?? "")
    || models.join("\n") !== (endpoint?.models.join("\n") ?? "")

  return (
    <form
      className="grid gap-2.5"
      onSubmit={(event) => {
        event.preventDefault()
        void save("endpoint", {
          opencode_endpoint: { protocol, base_url: baseUrl.trim(), models, ...(token.trim() ? { api_key: token.trim() } : {}) },
        }).then((saved) => {
          if (saved) {
            setToken("")
            toast("已保存自定义模型服务", { tone: "success" })
          }
        })
      }}
    >
      <div className="grid gap-1 text-sm">
        <Select
          label="协议"
          className="w-full"
          disabled={working}
          value={"arc:" + protocol}
          onValueChange={(selected) => setProtocol(selected.slice(4) as EndpointProtocol)}
          options={Object.entries(protocolLabels).map(([value, label]) => ({ value: "arc:" + value, label }))}
        />
      </div>
      <Input label="服务地址（Base URL）" type="url" required spellCheck={false} maxLength={2048} value={baseUrl} disabled={working} onChange={(event) => setBaseUrl(event.target.value)} />
      <Input
        label="API 密钥"
        type="password"
        autoComplete="new-password"
        data-1p-ignore=""
        spellCheck={false}
        maxLength={4096}
        placeholder={endpoint?.has_api_key ? "已保存，留空不修改" : "可留空"}
        value={token}
        disabled={working}
        onChange={(event) => setToken(event.target.value)}
      />
      <Textarea label="可用模型（每行或逗号分隔）" required spellCheck={false} value={modelText} disabled={working} onChange={(event) => setModelText(event.target.value)} />
      <p className="text-sm text-secondary">使用自定义服务时，模型名填 custom/{models[0] ?? "<模型名>"}</p>
      {dirty || endpoint ? (
        <div className="flex flex-wrap gap-2">
          {dirty ? (
            <Button type="submit" variant="secondary" size="sm" disabled={working || !baseUrl.trim() || !models.length}>
              <BusyIcon busy={busy === "opencode:endpoint"} />保存
            </Button>
          ) : null}
          {!endpoint ? null : deleting ? (
            <>
              <Button type="button" variant="ghost" size="sm" autoFocus onClick={() => setDeleting(false)}>取消</Button>
              <Button type="button" variant="danger" size="sm" disabled={working} onClick={() => {
                setDeleting(false)
                void save("endpoint_delete", { opencode_endpoint: null }).then((ok) => {
                  if (ok) toast("已删除自定义模型服务", { tone: "success" })
                })
              }}>
                <BusyIcon busy={busy === "opencode:endpoint_delete"} />确认删除
              </Button>
            </>
          ) : (
            <Button type="button" variant="ghost" size="sm" disabled={working} onClick={() => setDeleting(true)}>
              <Trash2 aria-hidden="true" />删除
            </Button>
          )}
        </div>
      ) : null}
    </form>
  )
}

function Folders({
  roots,
  suggested,
  display,
  busy,
  save,
}: {
  roots: string[]
  suggested: { path: string; label: string }[]
  display: Display
  busy: boolean
  save(roots: string[]): void
}) {
  const [folder, setFolder] = useState("")
  const add = () => {
    const path = folder.trim()
    setFolder("")
    if (path && !roots.includes(path)) save([...roots, path])
  }
  return (
    <section className="grid gap-2">
      <div className="grid gap-0.5 px-1">
        <h4 className="flex items-center gap-2 text-base font-medium">
          <terms.folders.icon aria-hidden="true" className="size-4 text-secondary" />
          {terms.folders.label}
        </h4>
        <p className="text-sm text-secondary">{deviceCopy.folders}</p>
      </div>
      <div className="grid gap-2.5 rounded-panel border bg-surface p-3.5">
        {roots.length ? (
          <ul className="grid gap-1.5">
            {roots.map((root) => (
              <li key={root} className="flex min-h-10 min-w-0 items-center gap-2 rounded-control bg-surface-muted/60 ps-3 pe-1">
                <FolderOpen aria-hidden="true" className="size-4 shrink-0 text-secondary" />
                <FolderPath path={root} shown={display[root]} />
                <Button type="button" variant="ghost" size="sm" aria-label={`移除 ${root}`} title="移除" disabled={busy} onClick={() => save(roots.filter((item) => item !== root))}>
                  <X aria-hidden="true" />
                </Button>
              </li>
            ))}
          </ul>
        ) : null}
        {suggested.length && !roots.length ? (
          <div className="grid gap-1.5">
            {suggested.map(({ path, label }) => (
              <Button key={path} type="button" variant="secondary" className="h-auto justify-start" title={path} aria-label={`添加 ${label}`} disabled={busy} onClick={() => save([path])}>
                <FolderPlus aria-hidden="true" className="text-foreground" />
                <FolderPath path={path} shown={label} />
                <span className="text-sm font-medium text-foreground">添加</span>
              </Button>
            ))}
          </div>
        ) : suggested.length ? (
          <div className="flex flex-wrap gap-2">
            {suggested.map(({ path, label }) => (
              <Button key={path} type="button" variant="secondary" size="sm" className="font-mono" title={path} disabled={busy} onClick={() => save([...roots, path])}>
                <Plus aria-hidden="true" />{label}
              </Button>
            ))}
          </div>
        ) : null}
        <div className="flex min-w-0 items-end gap-2">
          <div className="min-w-0 flex-1">
            <Input
              label="文件夹路径"
              aria-label="文件夹路径"
              className="min-w-0 font-mono"
              placeholder={roots.length || suggested.length ? "输入其他文件夹路径" : "~/projects"}
              value={folder}
              disabled={busy}
              onChange={(event) => setFolder(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault()
                  add()
                }
              }}
            />
          </div>
          <Button type="button" variant="secondary" disabled={busy || !folder.trim()} onClick={add}>
            <Plus aria-hidden="true" />添加
          </Button>
        </div>
      </div>
    </section>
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

  const update = (index: number, value: BackupPolicy["candidates"][number]) =>
    change({ ...policy, candidates: policy.candidates.map((candidate, at) => (at === index ? value : candidate)) })

  return (
    <div className="grid gap-3 pt-1">
      <label className="flex min-h-10 items-center gap-2 text-sm text-foreground">
        <Checkbox
          aria-label={deviceCopy.ai.backupToggle}
          disabled={disabled || !policy.candidates.length}
          checked={policy.automatic}
          onCheckedChange={(next) => change({ ...policy, automatic: next === true })}
        />
        {deviceCopy.ai.backupToggle}
      </label>
      <p className="text-sm text-secondary">{deviceCopy.ai.backupDescription}</p>
      {policy.candidates.map((candidate, index) => (
        <div key={ids[index] ?? index} className="grid gap-2.5 rounded-control border bg-surface p-3">
          <div className="grid gap-2 sm:grid-cols-2">
            <Select
              label={`备用 AI ${index + 1}`}
              disabled={disabled}
              value={"arc:" + candidate.provider}
              onValueChange={(selected) => {
                const provider = providerIds.find((item) => item === selected.slice(4))
                if (provider) update(index, { provider, model: "", reasoning_effort: null })
              }}
              options={providerIds.map((provider) => ({ value: "arc:" + provider, label: providerNames[provider] }))}
            />
            <Input
              label="模型名称"
              aria-label={`备用模型 ${index + 1}`}
              placeholder="输入模型名称"
              required
              value={candidate.model}
              disabled={disabled}
              onChange={(event) => update(index, { ...candidate, model: event.target.value })}
            />
          </div>
          <div className="flex flex-wrap items-end justify-between gap-2">
            {effortOptions(candidate.provider).length ? (
              <div className="min-w-44 flex-1 text-sm">
                <Select
                  label={deviceCopy.ai.effortLabel}
                  disabled={disabled}
                  value={"arc:" + (candidate.reasoning_effort ?? "")}
                  onValueChange={(selected) => update(index, { ...candidate, reasoning_effort: selected.slice(4) || null })}
                  options={[
                    { value: "arc:", label: effortLabel(null) },
                    ...effortOptions(candidate.provider).map((effort) => ({ value: "arc:" + effort, label: effortLabel(effort) })),
                  ]}
                />
              </div>
            ) : (
              <span className="text-sm text-secondary">思考深度由 AI 服务决定</span>
            )}
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={disabled}
              onClick={() => {
                const candidates = policy.candidates.filter((_, at) => at !== index)
                setIds((prev) => prev.filter((_, at) => at !== index))
                change({ automatic: policy.automatic && candidates.length > 0, candidates })
              }}
            >
              <Trash2 aria-hidden="true" />移除
            </Button>
          </div>
        </div>
      ))}
      <Button
        type="button"
        variant="secondary"
        size="sm"
        className="w-fit"
        disabled={disabled || policy.candidates.length >= 5}
        onClick={() => {
          const id = ++nextId.current
          setIds((prev) => [...prev, id])
          change({ ...policy, candidates: [...policy.candidates, { provider: "codex", model: "", reasoning_effort: null }] })
        }}
      >
        <Plus aria-hidden="true" />添加备用模型
      </Button>
    </div>
  )
}
