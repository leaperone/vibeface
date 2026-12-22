import { useClipboard } from "@/lib/use-clipboard"
import { BusyIcon, Details, FolderPath, InlineError, Segmented, SettingsGroup, SettingsRow, Skeleton, StatusPill, toast, type Tone } from "@/components/arc/product-kit"
import { ActionLink, RoutedAction } from "@/components/arc/routed-action"
import { terms } from "@/lib/glossary"
import { cn } from "@/lib/utils"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { deviceCopy } from "@vibeface/client/identity/copy.ts"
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
  nodeAiOverview,
  parseAppServerLink,
  parseEndpointModelLines,
  parseNodeSettings,
  parseProvider,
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
  SquareTerminal,
  Trash2,
  Unplug,
  X,
  type LucideIcon,
} from "lucide-react"
import { useEffect, useRef, useState, type ComponentProps } from "react"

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

type Display = Record<string, string>
type Subject = "computer" | "node"
type Change = ProviderChange
type Failure = { at: ProviderId | "roots" | null; cause: unknown; connect?: true }

const whereLabel = (subject: Subject) => (subject === "node" ? "这个节点" : "这台电脑")
const otherModel = "\u0000other"
const disablePrimaryValue = "\u0000disable"

function ProviderStatusBadge({ item, subject = "computer" }: { item: ProviderStatus; subject?: Subject }) {
  const summary = providerStatusSummary(item, subject)
  const meta = availabilityMeta[summary.state]
  return (
    <StatusPill tone={meta.tone} icon={meta.icon} className={cn("shrink-0", summary.state === "starting" && "[&_svg]:animate-spin")}>
      {summary.label}
    </StatusPill>
  )
}

function LinkLine({ link, prefix = "" }: { link: AppServerLink; prefix?: string }) {
  const [tone, Icon, label] = {
    connected: ["text-success", CircleCheck, appServerLinkLabels.connected],
    starting: ["text-secondary", LoaderCircle, appServerLinkLabels.starting],
    off: ["text-secondary", Power, appServerLinkLabels.off],
    not_found: ["text-warning", CircleAlert, appServerLinkLabels.not_found],
    handshake_failed: ["text-warning", CircleAlert, appServerLinkLabels.handshake_failed],
    launch_failed: ["text-warning", CircleAlert, appServerLinkLabels.launch_failed],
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

/**
 * Compact overview card for `/devices`: shows the connected node's primary AI & folders at a glance
 * and opens `/devices/$deviceId` as the single authoritative configuration page.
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
                {overview.primary ? providerNames[overview.primary.provider] : "未选主力 AI"}
              </span>
              {overview.primary ? <ProviderStatusBadge item={overview.primary} subject={subject} /> : null}
            </div>
            <p className="text-sm text-secondary">
              {overview.primary
                ? overview.multiTool
                  ? [
                      execNames ? `执行：${execNames}` : "未开执行",
                      overview.backupCount ? `${overview.backupCount} 个备用` : null,
                      `${overview.folderCount} 个目录`,
                    ].filter(Boolean).join(" · ")
                  : `已授权 ${overview.folderCount} 个项目目录`
                : overview.installedCount
                  ? `已检测到 ${overview.installedCount} 个 AI 工具`
                  : "未检测到 AI 工具"}
            </p>
          </div>
        </div>
        <RoutedAction variant="secondary" to="/devices/$deviceId" params={{ deviceId }} disabled={busy}>
          {overview.primary ? deviceCopy.ai.configureLabel : "设置"}
          <ChevronRight aria-hidden="true" />
        </RoutedAction>
      </div>
      {overview.problem ? (
        <p className="flex min-w-0 items-center gap-2 text-sm text-warning">
          <CircleAlert aria-hidden="true" className="size-4 shrink-0" />
          <span className="min-w-0 truncate">{overview.problem}</span>
        </p>
      ) : null}
    </div>
  )
}

/**
 * Node Bot & Execution settings following OpenBot + Orca + Arc patterns:
 * - Top compact group: Primary AI selector + instant-save Model & Effort + optional Backup Models (multi-tool).
 * - Single authoritative AI tools list: every provider appears ONCE (status pill + state-driven action, or execution Switch in multi-tool mode).
 * - Tapping any tool opens one flat Arc Drawer for login step rail, API keys, execution model, custom endpoint, and folded advanced settings.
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
  const batchTokenRef = useRef(0)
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

  // Always call hooks unconditionally above any early return (Rules of Hooks),
  // passing reference-stable values to useDrawerItem so it never loops on object identity.
  const activeDrawerItem = drawerState && response
    ? response.providers.find((item) => item.provider === drawerState.provider) ?? null
    : null
  const renderedDrawerItem = useDrawerItem(activeDrawerItem)
  const renderedDrawerState = useDrawerItem(drawerState)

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
      if (owner === sequence.current && reconcileOnError && connection.isCurrent()) {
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
      /* keep shown error */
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
    batchTokenRef.current += 1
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
      if (status.provider !== provider) throw new Error("检查结果不匹配，重新读取后再试。")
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
          failures.push(`${providerNames[provider]}：${messageOf(cause, "检测")}`)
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
      if (!(await call(`${item.provider}:bot`, item.provider, "configure_provider", { provider: item.provider, ...botOnChange(response, item) }, { reconcileOnError: true }))) {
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

  /** Simple mode: pick ONE primary AI for both Bot and Execution, clearing sole previous execution tool under one batch lock. */
  async function selectSimplePrimary(target: ProviderStatus) {
    const connection = ready
    if (!connection?.isCurrent() || !response || busyRef.current || batchLockRef.current || needsRead) return
    const previous = response.settings.manager?.provider
    const alreadySimple = previous === target.provider && (!target.supports.includes("execution") || target.roles.includes("execution"))
    if (alreadySimple) return
    setConfirmDisable(false)
    const token = ++batchTokenRef.current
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
      if (!connection.isCurrent() || batchTokenRef.current !== token) return
      if (!ok) {
        await reconcileAfterFailure()
        return
      }
      if (previous && previous !== target.provider) {
        const prevItem = response.providers.find((item) => item.provider === previous)
        if (prevItem?.roles.includes("execution")) {
          const cleared = await call(`${previous}:execution`, previous, "configure_provider", { provider: previous, execution: false }, { keepLock: true })
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!cleared) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      toast(deviceCopy.ai.switchedTo(providerNames[target.provider]), { tone: "success" })
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) {
        batchLockRef.current = false
        if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
      }
    }
  }

  /** Collapse Multi-Tool back to Simple Mode cleanly: keep primary for Bot+Execution, clear extra execution tools & backup models. */
  async function simplifyToPrimary() {
    const connection = ready
    if (!connection?.isCurrent() || !response || busyRef.current || batchLockRef.current || needsRead) return
    const manager = response.settings.manager
    const activeExec = response.providers.filter((item) => item.roles.includes("execution"))
    const keep = manager?.provider ?? activeExec[0]?.provider ?? null
    setConfirmSimplify(false)
    const token = ++batchTokenRef.current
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
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
        for (const extra of activeExec) {
          if (extra.provider !== keep) {
            const ok = await call(`${extra.provider}:execution`, extra.provider, "configure_provider", { provider: extra.provider, execution: false }, { keepLock: true })
            if (!connection.isCurrent() || batchTokenRef.current !== token) return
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
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      setForceMultiTool(false)
      toast(deviceCopy.ai.backToSingle, { tone: "success" })
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) {
        batchLockRef.current = false
        if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
      }
    }
  }

  /** Disable all active AI uses on this node cleanly under one batch lock. */
  async function disableAllAi() {
    const connection = ready
    if (!connection?.isCurrent() || !response || busyRef.current || batchLockRef.current || needsRead) return
    setConfirmDisable(false)
    const manager = response.settings.manager
    const token = ++batchTokenRef.current
    batchLockRef.current = true
    try {
      if (manager) {
        const ok = await call(`${manager.provider}:bot`, manager.provider, "configure_provider", { provider: manager.provider, bot: false }, { keepLock: true })
        if (!connection.isCurrent() || batchTokenRef.current !== token) return
        if (!ok) {
          await reconcileAfterFailure()
          return
        }
      }
      for (const item of response.providers) {
        if (item.roles.includes("execution")) {
          const ok = await call(`${item.provider}:execution`, item.provider, "configure_provider", { provider: item.provider, execution: false }, { keepLock: true })
          if (!connection.isCurrent() || batchTokenRef.current !== token) return
          if (!ok) {
            await reconcileAfterFailure()
            return
          }
        }
      }
      setBusy("")
      toast(deviceCopy.ai.disabled, { tone: "success" })
    } finally {
      if (connection.isCurrent() && batchTokenRef.current === token) {
        batchLockRef.current = false
        if (busyRef.current && busyRef.current !== "reconcile") setBusy("")
      }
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
      ? "正在检测本机 AI 工具"
      : !response && error
        ? "重试后才能选择"
        : needsRead
          ? "重新读取后才能继续"
          : !response
            ? "正在检测本机 AI 工具"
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
                ? "正在检测本机 AI 工具"
                : `${reread === "done" && !shownError ? "仍未找到 AI 工具。" : "未找到 AI 工具。"}装好 Codex、Claude Code、Cursor 或 Antigravity 后重试。`}
            </p>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
              <Button type="button" variant="secondary" disabled={busy !== ""} aria-busy={busy !== "" || undefined} onClick={readAgain}>
                <BusyIcon busy={busy === "load" || busy === "connect_local"} icon={RotateCw} />重测
              </Button>
              <a className="hit-area relative text-sm font-medium text-foreground underline underline-offset-4" href={docs + "node.md#配置管理-agent"} target="_blank" rel="noopener noreferrer">
                安装指南
              </a>
            </div>
            {shownError ? <InlineError error={shownError.cause} /> : null}
          </div>
        ) : (
          <>
            <p className="text-sm text-secondary">选 1 个主力 AI 负责回复与执行，之后可随时调整。</p>
            <div className="grid gap-3">
              {options ? (
                <fieldset role="none" disabled={writing} className="min-w-0">
                  <RadioGroup
                    label="本机 AI 工具"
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
      : <div className="grid gap-2"><Skeleton className="h-24" /><Skeleton className="h-32" /></div>
  }

  const { roots, manager } = response.settings
  const { shown, folded } = providerGroups(response.providers)
  const agentOptions = shown.filter((item) => item.supports.includes("agent"))
  const multiToolActive = usesMultiToolMode(response)
  const showMultiTool = multiToolActive || forceMultiTool
  const selectedPrimary = manager ? response.providers.find((item) => item.provider === manager.provider) ?? null : null
  const writeDisabled = busy !== "" || needsRead
  const providerChange = (provider: ProviderId, key: string, value: Omit<Change, "provider">) =>
    call(`${provider}:${key}`, provider, "configure_provider", { provider, ...value }, { reconcileOnError: true })
  const saveManager = (provider: ProviderId, next: ManagerSettings, message = "已保存") =>
    call(`${provider}:bot_details`, provider, "configure_node", { roots, manager: next }, { reconcileOnError: true }).then((ok) => {
      if (ok && message) toast(message, { tone: "success" })
      return ok
    })

  const selectCoordinator = (target: ProviderStatus) => {
    setConfirmDisable(false)
    if (showMultiTool) {
      if (manager?.provider === target.provider) return
      void providerChange(target.provider, "bot", botOnChange(response, target)).then((ok) => {
        if (ok) toast(deviceCopy.ai.coordinatorSwitched(providerNames[target.provider]), { tone: "success" })
      })
    } else {
      void selectSimplePrimary(target)
    }
  }

  const primarySummary = selectedPrimary ? providerStatusSummary(selectedPrimary, subject) : null
  const primaryAction = selectedPrimary ? providerRowAction(selectedPrimary) : null
  const primaryError = selectedPrimary && error?.at === selectedPrimary.provider ? error.cause : null
  const primaryCodexMissing = selectedPrimary?.provider === "codex" && (primaryError as { code?: unknown } | null)?.code === "codex_missing"

  return (
    <div className="grid gap-6">
      {/* Global readback / detection error */}
      {error?.at === null ? (
        <InlineError error={error.cause} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} />
      ) : needsRead ? (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-panel border border-warning-border bg-warning-subtle/40 px-4 py-3 text-sm text-warning">
          <span>{deviceCopy.ai.unsavedRead}</span>
          <Button type="button" variant="secondary" size="sm" onClick={() => void load()}>重新读取</Button>
        </div>
      ) : null}

      {/* Section 1: Top Primary AI / Coordinator Group (OpenBot DefaultProvider + Orca flat group) */}
      <section className="grid gap-2">
        <div className="grid gap-0.5 px-1">
          <h4 className="flex items-center gap-2 text-base font-medium">
            <terms.bot.icon aria-hidden="true" className="size-4 text-secondary" />
            {showMultiTool ? deviceCopy.ai.coordinatorTitle : deviceCopy.ai.simpleTitle}
          </h4>
          <p className="truncate text-sm text-secondary">
            {targetName
              ? `「${targetName}」· ${showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}`
              : showMultiTool ? deviceCopy.ai.coordinatorDescription : deviceCopy.ai.simpleDescription}
          </p>
        </div>

        <div className="divide-y overflow-hidden rounded-panel border bg-surface">
          {/* Row 1: Primary AI dropdown (instant switch) */}
          <div className="grid gap-2 px-4 py-3">
            {agentOptions.length ? (
              <div className="flex min-w-0 flex-wrap items-end justify-between gap-3">
                <div className="min-w-0 flex-1 sm:max-w-72">
                  <Select
                    label={showMultiTool ? deviceCopy.ai.conversationAi : deviceCopy.ai.currentPrimary}
                    className="w-full"
                    disabled={writeDisabled}
                    value={"arc:" + (manager?.provider ?? "")}
                    onValueChange={(val) => {
                      const next = val.slice(4)
                      if (next === disablePrimaryValue) {
                        setConfirmDisable(true)
                        return
                      }
                      const target = agentOptions.find((item) => item.provider === next)
                      if (target) selectCoordinator(target)
                    }}
                    options={[
                      ...(!manager ? [{ value: "arc:", label: deviceCopy.ai.unset }] : []),
                      ...agentOptions.map((item) => ({ value: "arc:" + item.provider, label: providerNames[item.provider] })),
                      ...(manager ? [{ value: "arc:" + disablePrimaryValue, label: deviceCopy.ai.disableAi }] : []),
                    ]}
                  />
                </div>
                {selectedPrimary ? (
                  <div className="flex shrink-0 items-center gap-2 pb-1">
                    <ProviderStatusBadge item={selectedPrimary} subject={subject} />
                    {busy === `${selectedPrimary.provider}:bot` ? (
                      <LoaderCircle aria-hidden="true" className="size-4 animate-spin text-secondary" />
                    ) : null}
                  </div>
                ) : null}
              </div>
            ) : (
              <p className="text-sm text-secondary">{deviceCopy.ai.noToolsHint}</p>
            )}

            {confirmDisable ? (
              <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-2.5 text-sm">
                <span className="text-secondary">停用后不再回复 Bot 或执行任务</span>
                <div className="flex items-center gap-2">
                  <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirmDisable(false)}>取消</Button>
                  <Button type="button" size="sm" variant="danger" disabled={writeDisabled} onClick={() => void disableAllAi()}>{deviceCopy.ai.disableLabel}</Button>
                </div>
              </div>
            ) : null}
          </div>

          {/* Row 2: Instant-save Model & Effort (OpenBot / Arc model-picker pattern) */}
          {selectedPrimary && manager ? (
            <div className="p-4">
              <InstantModelAndEffort
                key={manager.provider}
                manager={manager}
                models={selectedPrimary.probe.catalog.state === "available" ? selectedPrimary.probe.catalog.models : null}
                working={writeDisabled}
                busy={busy === `${selectedPrimary.provider}:bot_details`}
                save={(next) => saveManager(selectedPrimary.provider, next)}
              />
            </div>
          ) : null}

          {/* Row 3: Concise single-line fix strip when selected AI needs setup or has an error */}
          {selectedPrimary && (primarySummary?.state === "needs_setup" || primaryError) ? (
            <div className="grid gap-2 px-4 py-3">
              {primarySummary?.state === "needs_setup" && primaryAction ? (
                <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 text-sm">
                  <span className="flex min-w-0 items-center gap-1.5 text-warning">
                    <CircleAlert aria-hidden="true" className="size-4 shrink-0" />
                    <span className="truncate">{primarySummary.detail ?? deviceCopy.ai.needsConfig}</span>
                  </span>
                  {primaryAction.kind === "spawn" && selectedPrimary.app_server ? (
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      disabled={writeDisabled}
                      onClick={() => void providerChange(selectedPrimary.provider, "app_server", { app_server: { mode: "spawn", socket: selectedPrimary.app_server?.socket ?? null } })}
                    >
                      {primaryAction.label}
                    </Button>
                  ) : (
                    <Button type="button" variant="secondary" size="sm" onClick={() => openDrawer(selectedPrimary.provider, primaryAction.kind === "config")}>
                      {primaryAction.label}
                    </Button>
                  )}
                </div>
              ) : null}
              {primaryCodexMissing ? (
                <div className="flex flex-wrap items-center gap-2 text-sm">
                  <span className="flex items-center gap-1.5 text-warning">
                    <Unplug aria-hidden="true" className="size-4 shrink-0" />没找到 Codex
                  </span>
                  <ActionLink variant="secondary" size="sm" href={installLinks.codex} target="_blank" rel="noopener noreferrer">安装</ActionLink>
                  <Button type="button" variant="ghost" size="sm" onClick={() => openDrawer("codex", true)}>填路径</Button>
                </div>
              ) : primaryError ? (
                <InlineError error={primaryError} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} />
              ) : null}
            </div>
          ) : null}

          {/* Row 4 (Multi-Tool Mode only): Backup Models right under Coordinator */}
          {showMultiTool && selectedPrimary && manager ? (
            <div className="px-4 py-1.5">
              <Details
                label={`${deviceCopy.ai.backupTitle} · ${manager.backup.candidates.length ? deviceCopy.ai.backupCount(manager.backup.candidates.length) : deviceCopy.ai.backupOff}`}
                open={manager.backup.candidates.length > 0 || undefined}
              >
                <BackupPolicyForm
                  key={`${manager.provider}:${JSON.stringify(manager.backup)}`}
                  manager={manager}
                  working={writeDisabled}
                  busy={busy === `${selectedPrimary.provider}:bot_details`}
                  save={(next) => saveManager(selectedPrimary.provider, next)}
                />
              </Details>
            </div>
          ) : null}
        </div>
      </section>

      {/* Section 2: Single Authoritative AI Tools List (EVERY provider appears ONCE!) */}
      <section className="grid gap-2">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-3 px-1">
          <div className="grid min-w-0 flex-1 basis-44 gap-0.5">
            <h4 className="flex items-center gap-2 text-base font-medium">
              <terms.task.icon aria-hidden="true" className="size-4 text-secondary" />
              {deviceCopy.ai.toolsTitle}
            </h4>
            <p className="text-sm text-secondary">
              {showMultiTool ? deviceCopy.ai.toolsMultiDescription : deviceCopy.ai.toolsSimpleDescription}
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
          <p role="status" aria-live="polite" aria-atomic="true" className="px-1 text-sm text-secondary">
            {busy === "connect_local" ? deviceCopy.ai.detectRunning : localResult}
          </p>
        ) : null}

        <div className="divide-y overflow-hidden rounded-panel border bg-surface">
          {shown.length ? (
            <ul className="divide-y">
              {shown.map((item) => {
                const Icon = providerIcons[item.provider]
                const isPrimary = manager?.provider === item.provider
                const execEnabled = item.roles.includes("execution")
                const summary = providerStatusSummary(item, subject)
                const action = providerRowAction(item)
                const secondLine = showMultiTool && execEnabled && item.execution_model
                  ? deviceCopy.ai.executionModelLine(item.execution_model)
                  : summary.state === "needs_setup" && summary.detail
                    ? summary.detail
                    : showMultiTool && !execEnabled && !manager
                      ? deviceCopy.ai.enableAsCoordinator
                      : null
                const rowError = !isPrimary && error?.at === item.provider ? error.cause : null
                const rowCodexMissing = (rowError as { code?: unknown } | null)?.code === "codex_missing"

                return (
                  <li key={item.provider} className="grid">
                    <div className="flex min-h-14 items-center gap-3 px-4 py-2.5">
                      <button
                        type="button"
                        onClick={() => openDrawer(item.provider)}
                        className="flex min-w-0 flex-1 items-center gap-3 rounded-control text-start hover:opacity-85 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground"
                      >
                        <Icon aria-hidden="true" className="size-5 shrink-0 text-secondary" />
                        <span className="grid min-w-0 flex-1 gap-0.5">
                          <span className="flex min-w-0 flex-wrap items-center gap-2">
                            <span className="truncate font-medium">{providerNames[item.provider]}</span>
                            {isPrimary ? (
                              <span className="inline-flex shrink-0 items-center rounded-pill bg-surface-muted px-2 py-0.5 text-xs font-medium text-foreground">
                                {deviceCopy.ai.roleBadge(showMultiTool)}
                              </span>
                            ) : null}
                            <ProviderStatusBadge item={item} subject={subject} />
                          </span>
                          {secondLine ? (
                            <span className={cn("truncate text-sm", summary.state === "needs_setup" ? "text-warning" : "text-secondary")}>
                              {secondLine}
                            </span>
                          ) : null}
                        </span>
                        {showMultiTool ? <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" /> : null}
                      </button>

                      {showMultiTool ? (
                        item.supports.includes("execution") ? (
                          <div className="flex shrink-0 items-center">
                            <Switch
                              aria-label={`${providerNames[item.provider]} ${deviceCopy.roles.execution.label}`}
                              checked={execEnabled}
                              disabled={writeDisabled}
                              onCheckedChange={() => void providerChange(item.provider, "execution", { execution: !execEnabled })}
                            />
                          </div>
                        ) : null
                      ) : (
                        <Button
                          type="button"
                          variant={action.kind === "config" ? "ghost" : "secondary"}
                          size="sm"
                          disabled={action.kind === "spawn" && writeDisabled}
                          onClick={() => {
                            if (action.kind === "spawn" && item.app_server) {
                              void providerChange(item.provider, "app_server", { app_server: { mode: "spawn", socket: item.app_server.socket } })
                            } else {
                              openDrawer(item.provider, false)
                            }
                          }}
                        >
                          {action.label}
                          {action.kind === "config" ? <ChevronRight aria-hidden="true" className="size-4 text-secondary" /> : null}
                        </Button>
                      )}
                    </div>

                    {rowCodexMissing ? (
                      <div className="flex flex-wrap items-center gap-2 px-4 pb-3 text-sm sm:ps-12">
                        <span className="flex items-center gap-1.5 text-warning">
                          <Unplug aria-hidden="true" className="size-4 shrink-0" />没找到 Codex
                        </span>
                        <ActionLink variant="secondary" size="sm" href={installLinks.codex} target="_blank" rel="noopener noreferrer">安装</ActionLink>
                        <Button type="button" variant="ghost" size="sm" onClick={() => openDrawer("codex", true)}>填路径</Button>
                      </div>
                    ) : rowError ? (
                      <div className="px-4 pb-3 sm:ps-12">
                        <InlineError error={rowError} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} />
                      </div>
                    ) : null}
                  </li>
                )
              })}
            </ul>
          ) : (
            <p className="p-4 text-sm text-secondary">{deviceCopy.ai.noToolsInstalled}</p>
          )}

          {/* Uninstalled tools folded cleanly at bottom (Orca Available to install / OpenBot Other) */}
          {folded.length ? (
            <div className="px-4 py-1">
              <Details label={deviceCopy.ai.missingInstalled(folded.map((item) => providerNames[item.provider]))} open={!shown.length || undefined}>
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
                          {deviceCopy.ai.configureLabel}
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

      {/* Section 3: Allowed Project Folders */}
      <Folders
        roots={roots}
        suggested={folderSuggestions(response)}
        display={response.display_paths}
        busy={writeDisabled}
        save={(next) => void call("roots", "roots", "configure_node", { roots: next, manager }, { reconcileOnError: true })}
      />
      {error?.at === "roots" ? <InlineError error={error.cause} action={needsRead ? { label: "重新读取", onClick: () => void load() } : undefined} /> : null}

      {/* Section 4: Progressive toggle for Multi-Tool Collaboration */}
      <SettingsGroup>
        <SettingsRow
          icon={Layers}
          label={deviceCopy.ai.multiToolTitle}
          description={confirmSimplify ? "保留主力 AI，关闭其余执行与备用？" : deviceCopy.ai.multiToolDescription}
          stacked={confirmSimplify}
        >
          {confirmSimplify ? (
            <>
              <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirmSimplify(false)}>取消</Button>
              <Button type="button" size="sm" variant="secondary" disabled={writeDisabled} onClick={() => void simplifyToPrimary()}>确认</Button>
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

      {/* Single flat Arc Drawer for per-provider details (OpenBot Detail view + Arc Step Rail) */}
      <Drawer open={drawerState !== null} onOpenChange={(open) => { if (!open) setDrawerState(null) }}>
        {renderedDrawerItem ? (
          <DrawerContent
            side="right"
            title={providerNames[renderedDrawerItem.provider]}
            description={authenticationSourceLabels[renderedDrawerItem.authentication_source]}
          >
            <ProviderDrawerBody
              key={renderedDrawerItem.provider}
              item={renderedDrawerItem}
              subject={subject}
              response={response}
              showMultiTool={showMultiTool}
              openAdvanced={Boolean(renderedDrawerState?.provider === renderedDrawerItem.provider && renderedDrawerState.advanced)}
              busy={busy}
              disabled={writeDisabled}
              needsRead={needsRead}
              error={error?.at === renderedDrawerItem.provider ? error.cause : null}
              probe={() => probe(renderedDrawerItem.provider)}
              reload={() => void load()}
              test={testCodex}
              makePrimary={() => selectCoordinator(renderedDrawerItem)}
              change={(key, value) => providerChange(renderedDrawerItem.provider, key, value)}
              saveManager={(next) => saveManager(renderedDrawerItem.provider, next)}
            />
          </DrawerContent>
        ) : null}
      </Drawer>
    </div>
  )
}

/**
 * OpenBot / Arc model-picker pattern: picking a preset Model or Effort saves immediately.
 * Only typing a custom model name shows a 2-char `保存` button.
 */
function InstantModelAndEffort({
  manager,
  models,
  working,
  busy,
  save,
}: {
  manager: ManagerSettings
  models: ModelChoice[] | null
  working: boolean
  busy: boolean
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
  const cursor = manager.provider === "cursor"
  const activeModelId = typing ? customModel.trim() : manager.model.trim()
  const selected = models?.find((model) => (activeModelId ? model.id === activeModelId : model.default))
  const reasoningEffort = selected?.effort.state === "provider_controlled" ? null : manager.reasoning_effort
  const efforts = selected?.effort.state === "provider_controlled"
    ? []
    : selected?.effort.state === "selectable"
      ? selected.effort.options
      : effortOptions(manager.provider)
  const customDirty = customModel.trim() !== manager.model
  const customInvalid = cursor && !customModel.trim()

  const modelOptions = models
    ? [
        ...(!cursor || !manager.model.trim() ? [{ value: "arc:", label: cursor ? deviceCopy.ai.pickModel : copy.default }] : []),
        ...(modelTyped(manager.model, models) ? [{ value: "arc:" + manager.model, label: manager.model }] : []),
        ...models.map((model) => ({ value: "arc:" + model.id, label: model.name })),
        { value: "arc:" + otherModel, label: copy.other },
      ]
    : []

  const commitModel = (nextModel: string) => {
    const next = managerAfterModelPick(manager, models, nextModel)
    if (next) void save(next)
  }

  return (
    <div className="grid gap-3 sm:grid-cols-2">
      {models && !typing ? (
        <div className="grid gap-1 text-sm">
          <Select
            label={copy.label}
            className="w-full"
            name="model"
            disabled={working}
            value={"arc:" + manager.model}
            onValueChange={(val) => {
              const model = val.slice(4)
              if (model === otherModel) {
                setTyping(true)
                setCustomModel(manager.model)
              } else {
                commitModel(model)
              }
            }}
            options={modelOptions}
          />
        </div>
      ) : (
        <form
          className="flex min-w-0 items-end gap-2"
            onSubmit={(event) => {
              event.preventDefault()
              if (!working && !customInvalid && customDirty) commitModel(customModel.trim())
            }}
          >
            <div className="min-w-0 flex-1">
              <Input
                label={copy.label}
                name="model"
                value={customModel}
                disabled={working}
                placeholder={cursor ? "auto" : copy.default}
                required={cursor}
                maxLength={256}
                onChange={(event) => {
                  setTyping(true)
                  setCustomModel(event.target.value)
                }}
              />
          </div>
          {customDirty ? (
            <Button type="submit" variant="secondary" disabled={working || customInvalid}>
              <BusyIcon busy={busy} />保存
            </Button>
          ) : null}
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
                setCustomModel(manager.model)
              }}
            >
              <List aria-hidden="true" />
            </Button>
          ) : null}
        </form>
      )}

      {efforts.length ? (
        <div className="grid gap-1 text-sm">
          <Select
            label={deviceCopy.ai.effortLabel}
            className="w-full"
            disabled={working || (cursor && !manager.model.trim())}
            value={"arc:" + (reasoningEffort ?? "")}
            onValueChange={(val) => {
              if (working || (cursor && !manager.model.trim())) return
              const nextEffort = val.slice(4) || null
              if (nextEffort !== manager.reasoning_effort) {
                void save({ ...manager, reasoning_effort: nextEffort })
              }
            }}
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
          <span>自动</span>
        </div>
      )}
    </div>
  )
}

function BackupPolicyForm({
  manager,
  working,
  busy,
  save,
}: {
  manager: ManagerSettings
  working: boolean
  busy: boolean
  save(manager: ManagerSettings): Promise<boolean>
}) {
  const [policy, setPolicy] = useState(manager.backup)
  const dirty = JSON.stringify(policy) !== JSON.stringify(manager.backup)
  const invalid = policy.candidates.some((candidate) => !candidate.model.trim())

  return (
    <form
      className="grid gap-3 pb-2"
      onSubmit={(event) => {
        event.preventDefault()
        if (working || !dirty || invalid) return
        void save({
          ...manager,
          backup: {
            ...policy,
            candidates: policy.candidates.map((candidate) => ({ ...candidate, model: candidate.model.trim() })),
          },
        })
      }}
    >
      <BackupPolicyEditor policy={policy} disabled={working} change={setPolicy} />
      {dirty ? (
        <Button type="submit" variant="secondary" size="sm" className="w-fit" disabled={working || invalid}>
          <BusyIcon busy={busy} />保存
        </Button>
      ) : null}
    </form>
  )
}

/** Flat, single-level Drawer content: Status → Step Rail Login → Keys → Execution Model → Custom Endpoint → Folded Advanced. */
function ProviderDrawerBody({
  item,
  subject = "computer",
  response,
  showMultiTool = false,
  openAdvanced = false,
  busy,
  disabled = false,
  needsRead = false,
  error,
  probe,
  reload,
  test,
  makePrimary,
  change,
  saveManager,
}: {
  item: ProviderStatus
  subject?: Subject
  response: NodeSettingsResponse
  showMultiTool?: boolean
  openAdvanced?: boolean
  busy: string
  disabled?: boolean
  needsRead?: boolean
  error: unknown
  probe(): Promise<void>
  reload?(): void
  test(): Promise<AppServerLink | null>
  makePrimary?(): void
  change(key: string, value: Omit<Change, "provider">): Promise<boolean>
  saveManager(manager: ManagerSettings): Promise<boolean>
}) {
  const clipboard = useClipboard(item.setup?.command, {
    duration: null,
    onCopied: () => toast("已复制", { tone: "success" }),
    onFailed: () => toast("选中命令后复制", { tone: "warning" }),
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
  const canPromote = Boolean(makePrimary && !bot && item.supports.includes("agent") && (item.installed || item.app_server?.mode === "system"))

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
          if (ok) toast(next === null ? deviceCopy.ai.deletedNamed(varName) : deviceCopy.ai.savedNamed(varName), { tone: "success" })
          return ok
        })

  const envRow = (row: (typeof env)[number], friendly: boolean) => {
    const missing = item.state === "needs_setup" && !row.set && !row.inherited && row.required
    return (
      <li key={row.name} className="grid gap-2 rounded-control bg-surface-muted/60 py-1.5 ps-3 pe-1.5">
        <div className="flex min-h-8 min-w-0 flex-wrap items-center gap-x-2">
          {deleting === row.name && row.set ? <span className="order-first basis-full pt-1 text-sm text-foreground">删除后本节点无法使用它</span> : null}
          {friendly ? (
            <span className="flex min-w-0 flex-1 items-center gap-1.5 truncate text-sm" title={row.name}>
              <terms.secret.icon aria-hidden="true" className="size-4 shrink-0 text-secondary" />
              {providerKeyName(row.name)}
            </span>
          ) : (
            <span className="min-w-0 flex-1 truncate font-mono text-sm" title={row.name}>{row.name}</span>
          )}
          <span className={cn("shrink-0 text-sm", missing ? "text-warning" : "text-secondary")}>
            {row.set ? "已保存" : row.inherited ? deviceCopy.ai.inheritLocal : deviceCopy.ai.unfilled}
          </span>
          {deleting === row.name && row.set ? null : (
            <Button type="button" variant="ghost" size="sm" aria-label={`${row.set ? deviceCopy.ai.replace : deviceCopy.ai.fill} ${row.name}`} disabled={working} onClick={() => { setEditing(row.name); setValue("") }}>
              <Pencil aria-hidden="true" />
            </Button>
          )}
          {!row.set ? null : deleting === row.name ? (
            <>
              <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setDeleting(null)}>取消</Button>
              <Button type="button" size="sm" variant="danger" disabled={working} onClick={() => { setDeleting(null); void setVariable(`env:${row.name}`, row.name, null) }}>删除</Button>
            </>
          ) : (
            <Button type="button" variant="ghost" size="sm" aria-label={deviceCopy.ai.deleteNamed(row.name)} disabled={working} onClick={() => setDeleting(row.name)}>
              <Trash2 aria-hidden="true" />
            </Button>
          )}
        </div>
        {editing === row.name ? (
          <form
            className="flex min-w-0 items-end gap-2 pe-1 pb-1"
            onSubmit={(event) => {
              event.preventDefault()
              if (working || !value) return
              void setVariable(`env:${row.name}`, row.name, value).then((ok) => {
                if (ok) {
                  setEditing(null)
                  setValue("")
                }
              })
            }}
          >
            <div className="min-w-0 flex-1">
              <Input label={deviceCopy.ai.namedValue(row.name)} type="password" autoComplete="off" autoFocus aria-label={deviceCopy.ai.namedValue(row.name)} className="min-w-0" maxLength={4096} value={value} onChange={(event) => setValue(event.target.value)} />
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
      {/* Status & top actions */}
      <section className="grid gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <ProviderStatusBadge item={item} subject={subject} />
            {item.probe.checked_at_ms ? (
              <span className="text-xs text-secondary tabular-nums">
                {new Date(item.probe.checked_at_ms).toLocaleTimeString()}
              </span>
            ) : null}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {canPromote ? (
              <Button type="button" variant="secondary" size="sm" disabled={working} onClick={makePrimary}>
                {deviceCopy.ai.setAsRole(showMultiTool)}
              </Button>
            ) : null}
            <Button type="button" variant="secondary" size="sm" disabled={working} onClick={() => void probe()}>
              <BusyIcon busy={busy === `${item.provider}:probe`} icon={RotateCw} />检查
            </Button>
          </div>
        </div>
        {!item.installed && item.app_server?.mode !== "system" ? (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border bg-surface-muted/40 p-3 text-sm">
            <span className="text-secondary">{whereLabel(subject)}未检测到 {name}</span>
            <ActionLink variant="secondary" size="sm" href={installLinks[item.provider]} target="_blank" rel="noopener noreferrer">
              <Download aria-hidden="true" />安装
            </ActionLink>
          </div>
        ) : null}
        {error ? <InlineError error={error} action={needsRead && reload ? { label: "重新读取", onClick: reload } : undefined} /> : null}
      </section>

      {/* Arc-style compact 2-step login rail */}
      {item.setup ? (
        needsLogin ? (
          <section className="grid gap-3 border-t pt-4 text-sm">
            <h5 className="font-medium">登录 {name}</h5>
            <ol className="grid gap-3">
              <li className="flex gap-3">
                <span className="grid size-6 shrink-0 place-items-center rounded-pill bg-surface-muted text-xs font-medium tabular-nums">1</span>
                <div className="grid min-w-0 flex-1 gap-2">
                  <span className="text-secondary">{deviceCopy.ai.loginCommand(item.provider === "cursor")}</span>
                  {item.setup.directory ? <FolderPath path={item.setup.directory} shown={display[item.setup.directory]} /> : null}
                  <div className="flex min-w-0 items-end gap-2">
                    <div className="min-w-0 flex-1">
                      <Input label={deviceCopy.ai.loginCommandTitle(name)} aria-label={deviceCopy.ai.loginCommandTitle(name)} readOnly className="min-w-0 font-mono" value={item.setup.command} onFocus={(event) => event.target.select()} />
                    </div>
                    <Button type="button" variant="secondary" onClick={() => { if (item.setup) void clipboard.copy(item.setup.command) }}>
                      <Copy aria-hidden="true" />复制
                    </Button>
                  </div>
                </div>
              </li>
              <li className="flex items-center gap-3">
                <span className="grid size-6 shrink-0 place-items-center rounded-pill bg-surface-muted text-xs font-medium tabular-nums">2</span>
                <span className="min-w-0 flex-1 text-secondary">{deviceCopy.ai.loginRefresh}</span>
                <Button type="button" variant="secondary" size="sm" disabled={working} onClick={() => void probe()}>
                  <BusyIcon busy={busy === `${item.provider}:probe`} icon={RotateCw} />检查
                </Button>
              </li>
            </ol>
          </section>
        ) : (
          <Details label={deviceCopy.ai.loginFold}>
            <p className="text-sm text-secondary">{deviceCopy.ai.loginSwitch}</p>
            {item.setup.directory ? <FolderPath path={item.setup.directory} shown={display[item.setup.directory]} /> : null}
            <div className="flex min-w-0 items-end gap-2">
              <div className="min-w-0 flex-1">
                <Input label={deviceCopy.ai.loginCommandTitle(name)} aria-label={deviceCopy.ai.loginCommandTitle(name)} readOnly className="min-w-0 font-mono" value={item.setup.command} onFocus={(event) => event.target.select()} />
              </div>
              <Button type="button" variant="secondary" onClick={() => { if (item.setup) void clipboard.copy(item.setup.command) }}>
                <Copy aria-hidden="true" />复制
              </Button>
            </div>
          </Details>
        )
      ) : null}

      {/* Required API keys (skipped for external system App Server) */}
      {keys.length && item.app_server?.mode !== "system" ? (
        <section className="grid gap-2 border-t pt-4">
          <h5 className="text-sm font-medium">{terms.secret.label}</h5>
          <ul className="grid gap-1.5" aria-label={terms.secret.label}>
            {keys.map((row) => envRow(row, true))}
          </ul>
          <p className="flex items-center gap-1.5 text-sm text-secondary">
            <Lock aria-hidden="true" className="size-3.5 shrink-0" />只存在{whereLabel(subject)}，保存后不回显
          </p>
        </section>
      ) : null}

      {/* Execution default model (instant-save dropdown) */}
      {execution ? (
        <section className="grid gap-2 border-t pt-4">
          <ExecutionDetails
            key={`${item.execution_model}:${item.provider}`}
            model={item.execution_model}
            models={models}
            working={working}
            busy={busy === `${item.provider}:execution_model`}
            save={(model) => change("execution_model", { execution_model: model }).then((ok) => {
              if (ok) toast("已保存", { tone: "success" })
              return ok
            })}
          />
          {"issue" in item.execution_readiness ? (
            <p className="text-sm text-secondary">{probeIssueText(item.provider, item.execution_readiness.issue)}</p>
          ) : null}
        </section>
      ) : null}

      {/* opencode custom model service */}
      {item.provider === "opencode" || item.provider === "pi" ? (
        <section className="grid gap-2 border-t pt-4">
          <h5 className="text-sm font-medium">{item.provider === "pi" ? "内置 Pi 模型服务" : deviceCopy.ai.endpointTitle}</h5>
          <EndpointDetails key={JSON.stringify(item.endpoint)} endpoint={item.endpoint} working={working} busy={busy} save={change} provider={item.provider} />
        </section>
      ) : null}

      {/* Single flat Advanced disclosure */}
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

            <form className="grid gap-1" onSubmit={(event) => { event.preventDefault(); if (working || bin.trim() === item.bin) return; void change("bin", { bin: bin.trim() }).then((ok) => { if (ok) toast("已保存", { tone: "success" }) }) }}>
              <div className="flex min-w-0 items-end gap-2">
                <div className="min-w-0 flex-1">
                  <PathInput
                    label={deviceCopy.ai.binPath}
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

            {manager ? (
              <form className="grid gap-1" onSubmit={(event) => { event.preventDefault(); if (working || workspaceDraft.trim() === manager.workspace) return; void saveManager({ ...manager, workspace: workspaceDraft.trim() }) }}>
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

            <div className="grid gap-2">
              <p className="text-sm font-medium text-secondary">{deviceCopy.ai.envVars}</p>
              {others.length ? <ul className="grid gap-1.5">{others.map((row) => envRow(row, false))}</ul> : null}
              <form
                className="grid min-w-0 gap-2"
                onSubmit={(event) => {
                  event.preventDefault()
                  if (working || !addName || !newValue || !canSetProviderEnvironment(item.provider, addName)) return
                  void setVariable("add", addName, newValue).then((ok) => {
                    if (ok) {
                      setNewName("")
                      setNewValue("")
                    }
                  })
                }}
              >
                <Input label={deviceCopy.ai.envName} aria-label={deviceCopy.ai.envName} className="min-w-0 font-mono" placeholder="HTTPS_PROXY" autoCapitalize="characters" spellCheck={false} maxLength={256} value={newName} disabled={working} onChange={(event) => setNewName(event.target.value)} />
                <div className="flex min-w-0 items-end gap-2">
                  <div className="min-w-0 flex-1">
                    <Input label="值" type="password" autoComplete="off" aria-label="值" className="min-w-0" placeholder={deviceCopy.ai.envPlaceholder} maxLength={4096} value={newValue} disabled={working} onChange={(event) => setNewValue(event.target.value)} />
                  </div>
                  <Button type="submit" variant="secondary" disabled={working || !addName || !newValue || !canSetProviderEnvironment(item.provider, addName)}>
                    <BusyIcon busy={busy === `${item.provider}:add`} icon={Plus} />添加
                  </Button>
                </div>
              </form>
              <p className="text-sm text-secondary">只存在{whereLabel(subject)}，保存后不回显。</p>
              {item.provider === "cursor" ? <p className="text-sm text-secondary">{deviceCopy.ai.cursorCliLogin}</p> : null}
              {item.app_server?.mode === "system" ? <p className="text-sm text-secondary">{deviceCopy.ai.systemVarsInactive}</p> : null}
            </div>

            <div className="grid gap-2 border-t pt-4 text-sm text-secondary">
              <p className="font-medium text-foreground">{deviceCopy.ai.checkRecord}</p>
              <p>{deviceCopy.ai.checkedAt(item.probe.checked_at_ms)}</p>
              {item.observed ? (
                <ul className="grid gap-1">
                  {Object.entries(item.observed).map(([key, observation]) => (
                    <li key={key}>{providerObservationLabels[key]} · {providerObservationStates[observation.status]}</li>
                  ))}
                </ul>
              ) : null}
              {item.probe.catalog.state === "available" && item.probe.catalog.coverage === "partial" ? <p>{deviceCopy.ai.partialCatalog}</p> : null}
              {item.probe.catalog.state === "unavailable" ? <p>{deviceCopy.ai.unavailableCatalog}</p> : null}
              {issue?.code === "launch_failed" ? (
                <div className="grid gap-1">
                  <span className="font-medium text-warning">{deviceCopy.ai.launchFailedReason}</span>
                  <code className="break-all font-mono text-xs">{issue.detail}</code>
                </div>
              ) : null}
            </div>
          </div>
        </Details>
      </div>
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
        <p className="text-sm font-medium text-secondary">{deviceCopy.ai.codexMode}</p>
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <Segmented label={deviceCopy.ai.codexMode} labels fill value={draft.mode} options={appServerModes} disabled={working} onChange={(mode) => setDraft({ ...draft, mode })} />
          {dirty ? <Button type="submit" variant="secondary" disabled={working}><BusyIcon busy={busy.endsWith(":app_server")} />保存</Button> : null}
          <Button type="button" variant="ghost" disabled={working || testing || testDirty || blocked || link.state === "off"} onClick={() => void runTest()}>
            <BusyIcon busy={testing} icon={PlugZap} />测试
          </Button>
        </div>
        <div className="grid gap-1">
          <Input
            label={draft.mode === "system" ? deviceCopy.ai.socketSystem : deviceCopy.ai.socketLocal}
            id="codex-socket"
            name="socket"
            className="min-w-0 font-mono"
            placeholder={deviceCopy.ai.socketPath}
            required={draft.mode === "system"}
            pattern="/.*"
            maxLength={1024}
            spellCheck={false}
            value={draft.socket}
            disabled={working}
            onChange={(event) => setDraft({ ...draft, socket: event.target.value })}
          />
          <p className="text-sm text-secondary">
            {deviceCopy.ai.socketHint(draft.mode === "system")}
          </p>
        </div>
        {testDirty ? <p role="status" className="text-sm text-secondary">{deviceCopy.ai.saveBeforeTest}</p> : blocked ? null : <LinkLine link={shown} prefix={tested ? deviceCopy.ai.testPrefix : ""} />}
        {!testDirty && (shown.state === "handshake_failed" || shown.state === "launch_failed") ? (
          <code className="break-all font-mono text-xs text-warning">{shown.reason}</code>
        ) : null}
      </form>
      {draft.mode === "spawn" || sessions ? (
        <div className="grid gap-2 text-sm text-secondary">
          {draft.mode === "spawn" ? (
            <p className="grid gap-0.5">
              <span className="font-medium text-foreground">{deviceCopy.ai.codexHome}</span>
              <FolderPath path={home ?? ""} shown={home ? display[home] : deviceCopy.ai.codexHomeAuto} />
            </p>
          ) : null}
          {sessions ? (
            <p className="grid gap-0.5">
              <span className="font-medium text-foreground">{deviceCopy.ai.sessionsDir}</span>
              <FolderPath path={sessions} shown={display[sessions]} />
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

function choiceNote(item: ProviderStatus): string {
  const summary = providerStatusSummary(item)
  if (summary.state !== "needs_setup") return summary.label
  const later = "之后在「我的设备」处理"
  return `${summary.label} · ${summary.detail ? `${summary.detail}，${later}` : later}`
}

/** Instant-save execution model picker (only custom text shows `保存`). */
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

  if (models && !typing) {
    return (
      <div className="grid gap-1 text-sm">
        <Select
          label={deviceCopy.executionModel.label}
          className="w-full"
          name="execution_model"
          disabled={working}
          value={"arc:" + model}
          onValueChange={(selected) => {
            const value = selected.slice(4)
            if (value === otherModel) {
              setTyping(true)
              setDraft(model)
            } else if (value !== model) {
              void save(value)
            }
          }}
          options={[
            { value: "arc:", label: deviceCopy.executionModel.default },
            ...(modelTyped(model, models) ? [{ value: "arc:" + model, label: model }] : []),
            ...models.map((choice) => ({ value: "arc:" + choice.id, label: choice.name })),
            { value: "arc:" + otherModel, label: deviceCopy.executionModel.other },
          ]}
        />
      </div>
    )
  }

  return (
    <form className="flex min-w-0 items-end gap-2" onSubmit={(event) => { event.preventDefault(); if (!working && dirty) void save(draft.trim()) }}>
      <div className="min-w-0 flex-1 text-sm">
        <Input
          label={deviceCopy.executionModel.label}
          name="execution_model"
          value={draft}
          disabled={working}
          placeholder={deviceCopy.executionModel.default}
          onChange={(event) => {
            setTyping(true)
            setDraft(event.target.value)
          }}
        />
      </div>
      {dirty ? <Button type="submit" variant="secondary" disabled={working}><BusyIcon busy={busy} />保存</Button> : null}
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
            setDraft(model)
          }}
        >
          <List aria-hidden="true" />
        </Button>
      ) : null}
    </form>
  )
}

function EndpointDetails({
  endpoint,
  working,
  busy,
  save,
  provider = "opencode",
}: {
  endpoint: ProviderEndpoint | null
  working: boolean
  busy: string
  save(key: string, value: Omit<Change, "provider">): Promise<boolean>
  provider?: ProviderId
}) {
  const [protocol, setProtocol] = useState<EndpointProtocol>(endpoint?.protocol ?? "openai_compatible")
  const [baseUrl, setBaseUrl] = useState(endpoint?.base_url ?? "")
  const [modelText, setModelText] = useState(endpoint?.models.join("\n") ?? "")
  const [token, setToken] = useState("")
  const [deleting, setDeleting] = useState(false)
  const models = parseEndpointModelLines(modelText)
  const dirty = Boolean(token.trim())
    || protocol !== (endpoint?.protocol ?? "openai_compatible")
    || baseUrl.trim() !== (endpoint?.base_url ?? "")
    || models.join("\n") !== (endpoint?.models.join("\n") ?? "")

  return (
    <form
      className="grid gap-2.5"
      onSubmit={(event) => {
        event.preventDefault()
        if (working || !dirty || !baseUrl.trim() || !models.length) return
        void save("endpoint", {
          ...(provider === "pi" ? { pi_endpoint: { protocol, base_url: baseUrl.trim(), models, ...(token.trim() ? { api_key: token.trim() } : {}) } } : { opencode_endpoint: { protocol, base_url: baseUrl.trim(), models, ...(token.trim() ? { api_key: token.trim() } : {}) } }),
        }).then((saved) => {
          if (saved) {
            setToken("")
            toast("已保存", { tone: "success" })
          }
        })
      }}
    >
      <div className="grid gap-1 text-sm">
        <Select
          label={deviceCopy.ai.protocol}
          className="w-full"
          disabled={working}
          value={"arc:" + protocol}
          onValueChange={(selected) => setProtocol(selected.slice(4) as EndpointProtocol)}
          options={Object.entries(endpointProtocolLabels).map(([value, label]) => ({ value: "arc:" + value, label }))}
        />
      </div>
      <Input label="Base URL" type="url" required spellCheck={false} maxLength={2048} value={baseUrl} disabled={working} onChange={(event) => setBaseUrl(event.target.value)} />
      <Input
        label={deviceCopy.ai.apiKey}
        type="password"
        autoComplete="new-password"
        data-1p-ignore=""
        spellCheck={false}
        maxLength={4096}
        placeholder={endpoint?.has_api_key ? deviceCopy.ai.savedKeyPlaceholder : deviceCopy.ai.emptyKeyPlaceholder}
        value={token}
        disabled={working}
        onChange={(event) => setToken(event.target.value)}
      />
      <Textarea label={deviceCopy.ai.modelsField} required spellCheck={false} value={modelText} disabled={working} onChange={(event) => setModelText(event.target.value)} />
      <p className="text-sm text-secondary">模型名填 {provider === "pi" ? `vibeface/${models[0] ?? "<模型名>"}` : `custom/${models[0] ?? "<模型名>"}`}</p>
      {dirty || endpoint ? (
        <div className="flex flex-wrap gap-2">
          {dirty ? (
            <Button type="submit" variant="secondary" size="sm" disabled={working || !baseUrl.trim() || !models.length}>
              <BusyIcon busy={busy === `${provider}:endpoint`} />保存
            </Button>
          ) : null}
          {!endpoint ? null : deleting ? (
            <>
              <Button type="button" variant="ghost" size="sm" autoFocus onClick={() => setDeleting(false)}>取消</Button>
              <Button type="button" variant="danger" size="sm" disabled={working} onClick={() => {
                setDeleting(false)
                void save("endpoint_delete", provider === "pi" ? { pi_endpoint: null } : { opencode_endpoint: null }).then((ok) => {
                  if (ok) toast("已删除", { tone: "success" })
                })
              }}>
                <BusyIcon busy={busy === `${provider}:endpoint_delete`} />删除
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
              label={deviceCopy.folderPath}
              aria-label={deviceCopy.folderPath}
              className="min-w-0 font-mono"
              placeholder={roots.length || suggested.length ? deviceCopy.otherFolder : "~/projects"}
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
        <div key={ids[index] ?? index} className="grid gap-2.5 border-t pt-3">
          <div className="grid gap-2 sm:grid-cols-2">
            <Select
              label={deviceCopy.ai.backupAi(index)}
              disabled={disabled}
              value={"arc:" + candidate.provider}
              onValueChange={(selected) => {
                const provider = providerIds.find((item) => item === selected.slice(4))
                if (provider) update(index, { provider, model: "", reasoning_effort: null })
              }}
              options={providerIds.map((provider) => ({ value: "arc:" + provider, label: providerNames[provider] }))}
            />
            <Input
              label={deviceCopy.ai.modelName}
              aria-label={deviceCopy.ai.backupModel(index)}
              placeholder={deviceCopy.ai.modelName}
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
              <span className="text-sm text-secondary">{deviceCopy.ai.effortAuto}</span>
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
        <Plus aria-hidden="true" />添加
      </Button>
    </div>
  )
}
