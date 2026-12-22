import { BusyIcon,Details,InlineError,Segmented,SettingsDisclosure,SettingsRow,Skeleton,toast } from "@/components/arc/product-kit"
import { terms } from "@/lib/glossary"
import { useClipboard } from "@/lib/use-clipboard"
import { cn } from "@/lib/utils"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { deviceCopy, waitingCopy } from "@vibeface/client/identity/copy.ts"
import { webhookTestResult } from "@vibeface/client/lib/errors.ts"
import { parseTriageSettings } from "@vibeface/client/workspace/model.ts"
import { triageBudgetResetLine, triageBudgetUsageLine, triageEventQueueLine, triageUnknownEventsNote } from "@vibeface/client/workspace/labels.ts"
import type { Outlet,TriageSettings as Settings } from "@vibeface/client/workspace/types.ts"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Input } from "@vibeface/uiarc/input/input.tsx"
import { Select } from "@vibeface/uiarc/select/select.tsx"
import { CircleCheck,CircleHelp,CircleX,Clock,Copy,FolderTree,Inbox,Layers,MessageCircleQuestionMark,Plus,Send,Trash2,X,Zap,type LucideIcon } from "lucide-react"
import { useEffect,useMemo,useRef,useState } from "react"

const chat = terms.externalChat.label
const outlets: [Outlet, string, LucideIcon][] = [["record", waitingCopy.outlets.record, Inbox], ["both", waitingCopy.outlets.both, Layers]]
const outletOptions = outlets.map(([value, label, icon]) => ({ value, label, icon }))
const fieldLabel = "-mb-1 text-sm font-medium text-secondary"
type Config = Pick<Settings, "default_outlet" | "projects" | "webhook_url" | "scan_codex_sessions" | "codex_sessions">

/** Settings → 会话等你时, one folded row: where this device sends sessions that need the person, plus the external chat (Grok Bot) channel both ways. Saves on each change. */
export function TriageSettings() {
  const { ready } = useDevice()
  const [settings, setSettings] = useState<Settings | null>(null)
  const [busy, setBusy] = useState("")
  const [error, setError] = useState<unknown>(null)
  const [prefix, setPrefix] = useState("")
  const [url, setUrl] = useState("")
  const [secret, setSecret] = useState("")
  const [label, setLabel] = useState("")
  const [token, setToken] = useState("")
  const copyScope = useMemo(() => ({ ready, url: settings?.decision_url, token }), [ready, settings?.decision_url, token])
  const clipboard = useClipboard(copyScope, { duration: null, isCurrent: () => ready?.isCurrent() === true, onCopied: () => toast("已复制", { tone: "success" }), onFailed: () => toast("复制失败，请重试。", { tone: "warning" }) })
  const [test, setTest] = useState<{ ok: boolean; text: string } | null>(null)
  const [open, setOpen] = useState(false)
  const [confirming, setConfirming] = useState("")
  const sequence = useRef(0)

  async function call(key: string, method: string, params?: Record<string, unknown>) {
    if (!ready?.isCurrent()) return null
    const connection = ready, owner = ++sequence.current
    setBusy(key); setError(null)
    try {
      const result = await connection.request(method, params)
      if (owner === sequence.current && connection.isCurrent()) {
        const next = parseTriageSettings(method === "triage_settings" || method === "configure_triage" ? result : await connection.request("triage_settings"))
        setSettings(next); setUrl(next.webhook_url)
      }
      return result
    } catch (cause) {
      if (owner === sequence.current) setError(cause)
      return null
    } finally {
      if (owner === sequence.current) setBusy("")
    }
  }
  useEffect(() => { setSettings(null); void call("load", "triage_settings"); return () => { sequence.current += 1 } }, [ready])

  const header = <SettingsRow icon={terms.externalChat.icon} label={waitingCopy.forward} expanded={open} onClick={() => setOpen(!open)}>{settings && !open ? settings.webhook_url ? "已连接" : "未连接" : null}</SettingsRow>
  if (!open) return header
  if (!settings) return <>{header}<div className="px-4 py-3">{error ? <InlineError error={error} action={{ label: "重试", onClick: () => void call("load", "triage_settings") }} /> : <Skeleton className="h-8" />}</div></>
  const config: Config = { default_outlet: settings.default_outlet, projects: settings.projects, webhook_url: settings.webhook_url, scan_codex_sessions: settings.scan_codex_sessions, codex_sessions: settings.codex_sessions }
  const save = (key: string, patch: Partial<Config>, extra: Record<string, unknown> = {}) => {
    const next = { ...config, ...patch }
    return call(key, "configure_triage", { ...next, webhook_url: next.webhook_url.trim() || null, ...extra })
  }
  const addProject = () => {
    const path = prefix.trim()
    setPrefix("")
    // A project is added to differ from the default.
    if (path && !config.projects.some((item) => item.prefix === path)) void save("projects", { projects: [...config.projects, { prefix: path, outlet: config.default_outlet === "both" ? "record" : "both" }] })
  }
  const { pending, delivered, dead } = settings.outbox
  // Until a chat is connected there is nothing to forward, so only connecting shows.
  const connected = Boolean(settings.webhook_url)

  const webhookForm = <form className="grid gap-2" onSubmit={(event) => { event.preventDefault(); void save("webhook", { webhook_url: url }, secret ? { webhook_secret: secret } : {}).then((result) => { if (result !== null) setSecret((current) => current === secret ? "" : current) }) }}>
    <div className="grid gap-0.5">
      <p className="flex items-center gap-2 text-sm font-medium text-foreground"><Send aria-hidden="true" className="size-4" />把提醒发给{chat}
        <a href={waitingCopy.forwardHelp} target="_blank" rel="noopener noreferrer" aria-label={waitingCopy.howToConnect} title={waitingCopy.howToConnect} className="hit-area relative ms-auto text-secondary hover:text-foreground"><CircleHelp aria-hidden="true" className="size-4" /></a>
      </p>
      <p className="text-sm text-secondary">{waitingCopy.forwardHint}</p>
    </div>

    <Input label={waitingCopy.urlLabel} id="webhook-url" type="url" className="font-mono" placeholder="https://" value={url} onChange={(event) => setUrl(event.target.value)} />

    {confirming === "secret" ? <p className="text-sm text-foreground">清除后提醒发不出去</p> : null}
    <div className="flex min-w-0 gap-2">
      <Input label={waitingCopy.secretLabel} id="webhook-secret" type="password" autoComplete="new-password" minLength={16} maxLength={512} className="min-w-0" placeholder={settings.webhook_secret_set ? waitingCopy.secretSet : waitingCopy.secretUnset} value={secret} onChange={(event) => setSecret(event.target.value)} />
      {!settings.webhook_secret_set ? null : confirming === "secret" ? <>
        <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirming("")}>取消</Button>
        <Button type="button" size="sm" variant="danger" disabled={Boolean(busy)} onClick={() => { setConfirming(""); void save("webhook", {}, { webhook_secret: null }) }}>清除</Button>
      </> : <Button type="button" variant="ghost" size="md" aria-label={waitingCopy.clearSecret} title={waitingCopy.clearSecret} disabled={Boolean(busy)} onClick={() => setConfirming("secret")}><Trash2 aria-hidden="true" /></Button>}
    </div>
    <div className="flex flex-wrap items-center gap-2">
      <Button type="submit" variant="secondary" disabled={Boolean(busy) || (url.trim() === settings.webhook_url && !secret)}><BusyIcon busy={busy === "webhook"} />保存</Button>
      <Button type="button" variant="ghost" disabled={Boolean(busy) || !settings.webhook_url || !settings.webhook_secret_set} onClick={() => {
        setTest(null)
        void call("test", "test_webhook").then((result) => {
          const data = result as { ok?: boolean; status?: number | null; error?: string | null } | null
          if (data) setTest(webhookTestResult(data))
        })
      }}><BusyIcon busy={busy === "test"} icon={Zap} />测试</Button>
      {test ? <span role="status" className={cn("flex items-center gap-1 text-sm", test.ok ? "text-success" : "text-danger")}>{test.ok ? <CircleCheck aria-hidden="true" className="size-4" /> : <CircleX aria-hidden="true" className="size-4" />}{test.text}</span> : null}
      {pending + delivered + dead ? <ul aria-label="发送记录" className="ms-auto flex items-center gap-3 text-sm tabular-nums text-secondary">
        {([[delivered, waitingCopy.delivered, CircleCheck, "text-success"], [pending, waitingCopy.retrying, Clock, ""], [dead, waitingCopy.failed, CircleX, "text-danger"]] as const).map(([count, label, Icon, tone]) =>
          count ? <li key={label} className="flex items-center gap-1" title={label}><Icon aria-hidden="true" className={cn("size-4", tone)} /><span className="sr-only">{label} </span>{count}</li> : null)}
      </ul> : null}
    </div>
  </form>

  return <>
    {header}
    <div role="status" aria-label={waitingCopy.triageStatus} className="grid gap-1 px-4 py-3 text-sm text-secondary sm:ps-15">
      <p className="tabular-nums">{triageBudgetUsageLine(settings.status.budget)}</p>
      <p>{triageBudgetResetLine(settings.status.budget)}</p>
      <p>{triageEventQueueLine(settings.status)}</p>
      {settings.status.unknown_events ? <p>{triageUnknownEventsNote}</p> : null}
    </div>
    {connected ? <>
    <SettingsRow icon={MessageCircleQuestionMark} label={waitingCopy.defaultOutlet} stacked>
      <Segmented label={waitingCopy.defaultOutlet} labels fill value={config.default_outlet} disabled={Boolean(busy)} options={outletOptions} onChange={(value) => void save("default", { default_outlet: value })} />
    </SettingsRow>

    <SettingsDisclosure icon={FolderTree} label={waitingCopy.perFolder} value={config.projects.length || undefined} open={config.projects.length > 0}>
      {config.projects.length ? <ul className="grid gap-1">{config.projects.map((project) => <li key={project.prefix} className="flex min-h-9 min-w-0 items-center gap-2 rounded-control bg-surface-muted/60 ps-3">
        <span className="min-w-0 flex-1 truncate font-mono text-sm" title={project.prefix}>{project.prefix.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || project.prefix}</span>
        <Select label={`${project.prefix} 的去向`} disabled={Boolean(busy)} value={"arc:" + project.outlet} onValueChange={selected => { const value = selected.slice(4);  void save("projects", { projects: config.projects.map((item) => item.prefix === project.prefix ? { ...item, outlet: value as Outlet } : item) })  }} options={outlets.map(([value, text]) => ({ value: "arc:" + value, label: text }))} />
        <Button type="button" variant="ghost" size="md" aria-label={`移除 ${project.prefix}`} title="移除" disabled={Boolean(busy)} onClick={() => void save("projects", { projects: config.projects.filter((item) => item.prefix !== project.prefix) })}><X aria-hidden="true" /></Button>
      </li>)}</ul> : null}
      <div className="flex min-w-0 gap-2">
        <Input label={deviceCopy.folderPath} aria-label={deviceCopy.folderPath} className="min-w-0 font-mono" placeholder="~/projects" value={prefix} disabled={Boolean(busy)} onChange={(event) => setPrefix(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); addProject() } }} />
        <Button type="button" variant="secondary" disabled={Boolean(busy) || !prefix.trim()} onClick={addProject}><Plus aria-hidden="true" />添加</Button>
      </div>
    </SettingsDisclosure>
    </> : null}

    {/* Until a chat is connected the header opens straight onto connecting it. */}
    {connected ? <SettingsDisclosure icon={terms.externalChat.icon} label={chat} value="已连接">
      {webhookForm}

      <Details label={`让${chat}代你回答`}>
        <p className="flex items-center gap-2 text-sm text-foreground"><terms.secret.icon aria-hidden="true" className="size-4" />{chat}用这个地址和授权码回话</p>
        <span className={fieldLabel}>地址</span>
        <div className="flex min-w-0 items-center gap-1 rounded-control bg-surface-muted/60 ps-3">
          <code className="min-w-0 flex-1 truncate font-mono text-sm" title={settings.decision_url}>{settings.decision_url}</code>
          <Button type="button" variant="ghost" size="md" aria-label="复制地址" title="复制地址" onClick={() => void clipboard.copy(settings.decision_url)}><Copy aria-hidden="true" /></Button>
        </div>
        {token ? <div role="status" className="flex min-w-0 items-center gap-2 rounded-control border border-warning-border bg-warning-subtle px-3 py-2">
          <code className="min-w-0 flex-1 break-all font-mono text-sm">{token}</code>
          <Button type="button" variant="ghost" size="md" aria-label={waitingCopy.copyToken} title={waitingCopy.showOnce} onClick={() => void clipboard.copy(token)}><Copy aria-hidden="true" /></Button>
          <Button type="button" variant="ghost" size="md" aria-label="收起" title="收起" onClick={() => setToken("")}><X aria-hidden="true" /></Button>
        </div> : null}
        {settings.decision_tokens.length ? <ul className="grid gap-1">{settings.decision_tokens.map((item) => <li key={item.token_id} className="flex min-h-9 min-w-0 flex-wrap items-center gap-x-2 rounded-control bg-surface-muted/60 ps-3">
          {confirming === item.token_id ? <span className="order-first basis-full pt-2 text-sm text-foreground">撤销后它不能再代你回答</span> : null}
          <span className="min-w-0 flex-1 truncate text-sm">{item.label || waitingCopy.unnamedToken}</span>
          <span className="shrink-0 text-sm text-secondary tabular-nums">{new Date(item.created_ms).toLocaleDateString('zh-CN', { dateStyle: 'long' })}</span>
          {confirming === item.token_id ? <>
            <Button type="button" size="sm" variant="ghost" autoFocus onClick={() => setConfirming("")}>取消</Button>
            <Button type="button" size="sm" variant="danger" disabled={Boolean(busy)} onClick={() => { setConfirming(""); void call("revoke", "revoke_decision_token", { token_id: item.token_id }) }}>撤销</Button>
          </> : <Button type="button" variant="ghost" size="md" aria-label={waitingCopy.revokeNamed(item.label)} title="撤销" disabled={Boolean(busy)} onClick={() => setConfirming(item.token_id)}><Trash2 aria-hidden="true" /></Button>}
        </li>)}</ul> : null}
        <div className="flex min-w-0 gap-2">
          <Input label={waitingCopy.tokenName} aria-label={waitingCopy.tokenName} className="min-w-0" placeholder={chat} maxLength={64} value={label} disabled={Boolean(busy)} onChange={(event) => setLabel(event.target.value)} />
          <Button type="button" variant="secondary" disabled={Boolean(busy)} onClick={() => void call("token", "create_decision_token", { label: label.trim() || chat }).then((result) => {
            const value = (result as { token?: unknown } | null)?.token
            if (typeof value === "string") { setToken(value); setLabel("") }
          })}><BusyIcon busy={busy === "token"} icon={Plus} />{waitingCopy.createToken}</Button>
        </div>
      </Details>
    </SettingsDisclosure> : <div className="grid gap-3 px-4 py-3 sm:ps-15">
      {webhookForm}
    </div>}
    {error ? <div className="px-4 py-3"><InlineError error={error} /></div> : null}
  </>
}
