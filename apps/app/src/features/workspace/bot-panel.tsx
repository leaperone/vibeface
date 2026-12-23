import { Select } from "@vibeface/uiarc/select/select.tsx"
import { HistoryControls } from '../chat/history-controls'
"use client"

import { BotFace,botMood } from "@/components/app/bot-face"
import { EmptyState,SettingsGroup,SettingsRow,toast } from "@/components/arc/product-kit"
import { providerIcons } from "@/features/devices/ai-settings"
import { terms } from "@/lib/glossary"
import { cn } from "@/lib/utils"
import { webPlatform } from '@/lib/platform'
import { Link,useNavigate } from "@tanstack/react-router"
import { useAvatarPick } from "@vibeface/client/avatar/use-avatar-pick.ts"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { deviceCopy } from "@vibeface/client/identity/copy.ts"
import { asProvider,messageOf } from "@vibeface/client/lib/node.ts"
import { botCopy,botModelRows,folderLabels,formatWhen,projectChoices,projectKey,projectPlace,providerModelPreference,providerReasoningEffort,scheduleDetail,scheduleFrequency,scheduleNextRunCaption,scheduleNextRunPending,sortSchedules } from "@vibeface/client/workspace/bot-settings.ts"
import { useWorkspace } from "@vibeface/client/workspace/context.tsx"
import { contactCopy,quietScheduleRequest } from '@vibeface/client/chat/contact.ts'
import { notificationPreferences,watchNotificationPreferences } from '@vibeface/client/workspace/system-notifications.ts'
import { nodeName } from "@vibeface/client/workspace/labels.ts"
import type { ScheduleView } from "@vibeface/client/workspace/types.ts"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Drawer,DrawerContent } from "@vibeface/uiarc/drawer/drawer.tsx"
import { Switch } from '@vibeface/uiarc/switch/switch.tsx'
import { AlarmClock,Bell,BookOpen,Check,ChevronDown,CirclePause,Cpu,FolderOpen,Laptop,MessageCircle,MessagesSquare,NotebookPen,Pause,Play,Repeat,Trash2,WifiOff } from "lucide-react"
import { useEffect,useMemo,useRef,useState } from "react"
import { AvatarPicker } from "./avatar-picker"
import { ContextPanel,MemorySummary } from "./context-panel"
import { ActionButton } from "./present"
import { BotRequestDraft } from './bot-request'

/** A deleted schedule keeps its place for a moment, so a second click does not land on the next row. */
type Gap = { conversation_id: string; schedule: ScheduleView; index: number }
const GAP_MS = 4000

// The one title button on screen; a schedule card in the chat opens its panel on that schedule.
let showSchedule: ((id: string) => void) | null = null
export const openSchedule = (id: string) => showSchedule?.(id)

/** The chat route's title: the bot's avatar and name as one button that opens a view of the bot where its face can be picked, schedules paused, resumed or deleted and the bot itself deleted (packages/docs/design/bot-config.md section 5). */
export function BotPanelButton() {
  const workspace = useWorkspace()
  const { directory,ready } = useDevice()
  const networkId = ready?.principal.network_id ?? ''
  const preferences = useMemo(() => notificationPreferences(webPlatform.storage, networkId), [networkId])
  const [,refreshPreferences] = useState(0)
  useEffect(() => watchNotificationPreferences(networkId, () => refreshPreferences(value => value + 1)), [networkId])
  const settings = preferences.read()
  const [request,setRequest] = useState<{ key: string; text: string } | null>(null)
  const [open, setOpen] = useState(false)
  // While the panel is open, rows keep their places: a paused schedule moves to the end only on the next open, not from under the pointer.
  const order = useRef<string[]>([])
  // 取消 removes itself; focus goes back to the control that asked, or it would fall into the sheet's frame.
  const refocus = useRef<string | null>(null)
  const returnFocus = (key: string) => (node: HTMLElement | null) => { if (node && refocus.current === key) { refocus.current = null; node.focus() } }
  const [gaps, setGaps] = useState<Gap[]>([])
  const [confirming, setConfirming] = useState<string | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [contextOpen, setContextOpen] = useState(false)
  const [shownSchedule, setShownSchedule] = useState<string | null>(null)
  useEffect(() => { showSchedule = (id) => { order.current = []; setShownSchedule(id); setOpen(true) }; return () => { showSchedule = null } }, [])
  useEffect(() => { if (open && shownSchedule) requestAnimationFrame(() => document.getElementById(`schedule-${shownSchedule}`)?.scrollIntoView({ block: "center" })) }, [open, shownSchedule])
  // 去聊天里说 closes the panel onto the composer instead of the title button that opened it.
  const toComposer = useRef(false)
  const navigate = useNavigate()
  const bot = workspace.selectedBot
  useEffect(() => setRequest(null), [bot?.conversation_id,workspace.generation])
  useEffect(() => { if (request) requestAnimationFrame(() => document.getElementById('bot-request-text')?.focus()) }, [request?.key])
  const view = workspace.data?.bot_settings
  const owner = workspace.data?.conversation?.owner
  const ownerNode = workspace.nodes.find((node) => node.device_id === owner)
  // The pick on show belongs to one bot: switching bots drops it (useAvatarPick compares bot_id).
  const look = useAvatarPick(bot ?? { bot_id: "", avatar: null, avatar_version: null }, (version, avatar) => workspace.setBotAvatar(bot!.conversation_id, version, avatar),
    (caught) => toast(messageOf(caught, botCopy.changeLook), { tone: "danger", cause: caught }))
  if (!bot) return null
  const deleteHint = botCopy.deleteHint(workspace.primary === bot.conversation_id ? workspace.bots.find((item) => item.successor)?.name ?? null : null)
  const shown = { bot_id: bot.bot_id, avatar: look.avatar }
  const rank = (id: string) => { const at = order.current.indexOf(id); return at < 0 ? order.current.length : at }
  const schedules = sortSchedules(view?.schedules ?? []).sort((a, b) => rank(a.schedule_id) - rank(b.schedule_id))
  order.current = schedules.map((schedule) => schedule.schedule_id)
  const rows = schedules.map((schedule) => ({ schedule, deleted: false }))
  for (const gap of [...gaps].sort((a, b) => a.index - b.index)) {
    if (gap.conversation_id !== bot.conversation_id || rows.some((row) => row.schedule.schedule_id === gap.schedule.schedule_id)) continue
    rows.splice(Math.min(gap.index, rows.length), 0, { schedule: gap.schedule, deleted: true })
  }
  const remove = async (schedule: ScheduleView, index: number) => {
    const gap = { conversation_id: bot.conversation_id, schedule, index }
    setGaps((previous) => [...previous, gap])
    const drop = () => setGaps((previous) => previous.filter((item) => item !== gap))
    try { await workspace.controlSchedule(schedule.schedule_id, "delete") } catch (caught) { drop(); throw caught }
    setConfirming(null)
    window.setTimeout(drop, GAP_MS)
  }
  const running = asProvider(ownerNode?.capabilities?.manager)
  const models = botModelRows(bot, running)
  const empty = view && !bot.instructions.trim() && !rows.length && !view.memory.length && !view.skills.length
  const deviceName = owner ? nodeName(owner, { nodes: workspace.nodes, directory }) : ""
  const mood = botMood(bot, workspace)
  const lookup = { nodes: workspace.nodes, directory }
  const choices = projectChoices(workspace.nodes, (node, index) => nodeName(node.device_id, lookup, node.local ? "这台电脑" : deviceCopy.unnamed(index)))
  const projectNow = bot.project ? projectKey(bot.project) : ""
  const projectLabel = bot.project ? projectPlace(bot.project, owner, (id) => nodeName(id, lookup)) : folderLabels.none
  const moveProject = (key: string) => void workspace.setBotProject(bot.conversation_id, choices.find((item) => item.key === key)?.project ?? null)
    .catch((caught: unknown) => toast(messageOf(caught, "换文件夹"), { tone: "danger", cause: caught }))
  return <>
    <Button variant="ghost" type="button" className="-ms-1.5 flex min-w-0 items-center gap-2" aria-haspopup="dialog" title={bot.name} disabled={!view} onClick={() => { order.current = []; setOpen(true) }}>
      <BotFace bot={shown} mood={mood} size={32} />
      <span className="min-w-0 truncate">{bot.name}</span>
      <ChevronDown aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    </Button>
    <Drawer open={open && Boolean(view)} onOpenChange={(next) => { setOpen(next); setShownSchedule(null); setConfirming(null); setDeleting(false); setContextOpen(false) }}>
      <DrawerContent title={bot.name} description="在聊天里说一声就能改" className="!w-full max-sm:!border-l-0 gap-0 overflow-y-auto bg-surface-muted sm:!max-w-md" onCloseAutoFocus={(event) => {
        if (!toComposer.current) return
        toComposer.current = false
        const composer = document.getElementById("message-text")
        if (composer) { event.preventDefault(); composer.focus() }
      }}>
        <div className="flex-row items-center gap-3 px-4 pt-4 pb-6 pr-14">
          <BotFace bot={shown} mood={mood} size={48} />
          <span className="grid min-w-0 gap-0.5">


          </span>
        </div>
        {view ? contextOpen && workspace.data ? <ContextPanel bot={bot} data={workspace.data} nodes={workspace.nodes} connected={workspace.connectionOnline} memory={workspace} onBack={() => { refocus.current = "context"; setContextOpen(false) }} /> : <div className="grid gap-6 px-4 pb-[max(1.5rem,env(safe-area-inset-bottom))]">
          <HistoryControls key={`${workspace.generation}:${workspace.conversationId}`} workspace={workspace} sections={['skills', 'schedules', 'memory', 'memory_conflicts', 'memory_sync_conflicts']} />
          <SettingsGroup>
            <AvatarPicker botId={bot.bot_id} avatar={look.avatar} face={look.face} disabled={!workspace.writable} busy={look.pending} pick={look.pick} />
          </SettingsGroup>
          <SettingsGroup>
            {owner ? <SettingsRow icon={Laptop} label={botCopy.runDevice}>
              {ownerNode && !ownerNode.online ? <span className="inline-flex items-center gap-1 text-warning"><WifiOff aria-hidden="true" className="size-4" />离线</span> : null}
              <span className="max-w-48 truncate" title={deviceName}>{deviceName}</span>
            </SettingsRow> : null}
            {bot.project || choices.length ? <SettingsRow icon={FolderOpen} label={folderLabels.project}>
              {workspace.writable && choices.length ? <Select label={folderLabels.project} className="max-w-48" value={"arc:" + projectNow} onValueChange={selected => { const value = selected.slice(4);  moveProject(value)  }} options={[{ value: "arc:", label: folderLabels.none }, ...(bot.project && !choices.some((item) => item.key === projectNow) ? [{ value: "arc:" + projectNow, label: projectLabel }] : []), ...choices.map((item) => ({ value: "arc:" + item.key, label: item.label }))]} /> : <span className="max-w-48 truncate" title={bot.project?.cwd}>{projectLabel}</span>}
            </SettingsRow> : null}
            {models.length ? models.map(([provider, model]) => <SettingsRow key={provider} icon={providerIcons[provider]} label={providerModelPreference(provider)}>
              {model ? <span className="max-w-48 truncate font-mono" title={model}>{model}</span> : <span>设备默认</span>}
            </SettingsRow>) : <SettingsRow icon={Cpu} label="模型"><span>设备默认</span></SettingsRow>}
            {models.map(([provider]) => <SettingsRow key={`effort:${provider}`} icon={Cpu} label={providerReasoningEffort(provider)}><span>{bot.reasoning_efforts?.[provider] ?? "设备默认"}</span></SettingsRow>)}
            <SettingsRow icon={terms.primaryBot.icon} label={terms.primaryBot.label} description={botCopy.primaryHint}>
              {workspace.primary === bot.conversation_id ? <span className="inline-flex items-center gap-1 text-foreground"><Check aria-hidden="true" className="size-4 text-accent-strong" />是</span>
                : <ActionButton disabled={!workspace.writable} action={() => workspace.makePrimary(bot.conversation_id)}>{botCopy.makePrimary}</ActionButton>}
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup>
            <SettingsRow ref={returnFocus("context")} icon={MessagesSquare} label="上下文和会话" description="查看聊天、工作和会话摘要" onClick={() => setContextOpen(true)}>
              <span aria-hidden="true">查看</span>
            </SettingsRow>
          </SettingsGroup>
          {empty ? <EmptyState icon={NotebookPen} className="py-4" title={botCopy.empty}
            action={<Button type="button" size="sm" variant="secondary" onClick={() => { toComposer.current = true; setOpen(false) }}><MessageCircle aria-hidden="true" />去聊天里说</Button>} /> : null}
          <SettingsGroup title={botCopy.instructionsTitle}>
            <p className="px-4 py-3 whitespace-pre-wrap [overflow-wrap:anywhere]">{bot.instructions.trim() || botCopy.noInstructions}</p>
            <div className="px-4 pb-3"><Button type="button" variant="secondary" size="sm" onClick={() => setRequest({ key: 'profile', text: botCopy.rewriteInstructions(bot.instructions) })}>{botCopy.adjustInstructions}</Button></div>
          </SettingsGroup>
          <SettingsGroup title={botCopy.outreach}>
            <SettingsRow icon={Bell} label={contactCopy.notifyBot} description={contactCopy.scope}><Switch aria-label={contactCopy.notifyBotNamed(bot.name)} checked={!settings.mutedConversations.includes(bot.conversation_id)} disabled={!networkId} onCheckedChange={enabled => { try { const current = preferences.read(); preferences.write({ ...current, mutedConversations: enabled ? current.mutedConversations.filter(id => id !== bot.conversation_id) : [...current.mutedConversations, bot.conversation_id] }) } catch (cause) { toast(messageOf(cause), { tone: 'danger' }) } }} /></SettingsRow>
            {workspace.notificationButton.state !== 'on' ? <p className="px-4 pb-3 text-sm text-secondary">浏览器提醒尚未开启；解除静音不会申请系统权限。</p> : null}
          </SettingsGroup>
          {request ? <SettingsGroup title={botCopy.requestDraft}><div className="p-4"><BotRequestDraft key={`${workspace.generation}:${bot.conversation_id}:${request.key}`} bot={bot} initialText={request.text} onClose={() => setRequest(null)} /></div></SettingsGroup> : null}
          {rows.length ? <SettingsGroup title={`定时任务 · ${view.schedules.length}`}>
            <p className="px-4 pt-3 text-sm text-secondary">{contactCopy.pause}</p>
            {!workspace.connectionOnline || workspace.dataOrigin === 'cache' ? <p role="status" className="px-4 text-sm text-secondary">{botCopy.cachedScheduleNote}</p> : null}
            {rows.map(({ schedule, deleted }, index) => {
              const once = schedule.every_minutes === undefined
              const detail = scheduleDetail(schedule)
              const name = detail ? schedule.name : schedule.prompt
              const cause = [...workspace.data?.changes ?? []].reverse().find(record => record.change.kind === 'schedule' && record.change.schedule_id === schedule.schedule_id && record.cause)?.cause
              if (deleted) return <SettingsRow key={schedule.schedule_id} icon={Trash2} className="text-secondary" label={<span role="status"><span className="line-through">{schedule.name}</span> 已删除</span>} />
              return <SettingsRow key={schedule.schedule_id} id={`schedule-${schedule.schedule_id}`} icon={once ? AlarmClock : Repeat} className={cn(!schedule.enabled && "text-secondary", shownSchedule === schedule.schedule_id && "bg-accent/10")}
                label={<span title={name}>{name}</span>}
                description={<span className="flex flex-wrap items-center gap-x-1.5 tabular-nums">
                  {!schedule.enabled ? <span className="inline-flex items-center gap-1"><CirclePause aria-hidden="true" className="size-3.5" />已暂停</span>
                    : schedule.next_run_at_ms !== null ? <time dateTime={new Date(schedule.next_run_at_ms).toISOString()} title={formatWhen(schedule.next_run_at_ms)}>{scheduleNextRunCaption(schedule.next_run_at_ms)}</time> : <span>{scheduleNextRunPending}</span>}
                  {!schedule.enabled || schedule.next_run_at_ms !== null ? <span aria-hidden="true">·</span> : null}<span>{scheduleFrequency(schedule)}</span>
                  {detail ? <span className="basis-full truncate" title={detail}>{detail}</span> : null}
                  <span className="basis-full">{botCopy.savedScheduleTrigger}{once ? contactCopy.once : contactCopy.recurring}</span>
                  {cause && workspace.bots.some(item => item.conversation_id === cause.conversation_id) ? <Link to="/" search={{ conversation: cause.conversation_id, message: cause.message_id }} className="min-h-11 underline underline-offset-4" onClick={() => setOpen(false)}>{botCopy.viewOriginal}</Link> : null}
                </span>}>
                {confirming === schedule.schedule_id ? <>
                  <Button type="button" variant="ghost" autoFocus onClick={() => { refocus.current = schedule.schedule_id; setConfirming(null) }}>取消</Button>
                  <ActionButton variant="danger" disabled={!workspace.writable} action={() => remove(schedule, index)}>删除</ActionButton>
                </> : <span className="-me-2 flex">
                  <ActionButton variant="ghost" label={`${schedule.enabled ? botCopy.pauseSchedule : botCopy.resumeSchedule}：${schedule.name}`} disabled={!workspace.writable} action={() => workspace.controlSchedule(schedule.schedule_id, schedule.enabled ? "pause" : "resume")}>
                    {schedule.enabled ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}
                  </ActionButton>
                  <Button ref={returnFocus(schedule.schedule_id)} type="button" variant="ghost" size="md" aria-label="删除" title="删除" disabled={!workspace.writable} onClick={() => setConfirming(schedule.schedule_id)}>
                    <Trash2 aria-hidden="true" />
                  </Button>
                  {!once ? <Button type="button" variant="ghost" size="sm" onClick={() => setRequest({ key: `schedule:${schedule.schedule_id}`, text: quietScheduleRequest(schedule) })}>{botCopy.quietContact}</Button> : null}
                </span>}
              </SettingsRow>
            })}
          </SettingsGroup> : null}
          <SettingsGroup title="持久记忆"><div className="p-4"><MemorySummary key={workspace.conversationId} settings={view} context={workspace.data?.scheduler?.context} memory={workspace} /></div></SettingsGroup>
          {view.skills.length ? <SettingsGroup title={botCopy.skills(bot.skills, view.skills.length)}>
            {view.skills.map((skill) => <SettingsRow key={skill.skill_id} icon={BookOpen} label={<span title={skill.name}>{skill.name}</span>} description={skill.description || undefined} />)}
          </SettingsGroup> : null}
          <SettingsGroup>
            <SettingsRow ref={returnFocus("bot")} icon={Trash2} tone="danger" label="删除 Bot" description={deleting ? <span className="block truncate" title={deleteHint}>{deleteHint}</span> : undefined} onClick={deleting || !workspace.writable ? undefined : () => setDeleting(true)}>
              {deleting ? <>
                <Button type="button" variant="ghost" autoFocus onClick={() => { refocus.current = "bot"; setDeleting(false) }}>取消</Button>
                <ActionButton variant="danger" disabled={!workspace.writable} action={async () => { await workspace.deleteBot(bot.conversation_id); toast(`已删除「${bot.name}」`, { tone: "success" }); setOpen(false); void navigate({ to: "/" }) }}>删除</ActionButton>
              </> : null}
            </SettingsRow>
          </SettingsGroup>
        </div> : null}
      </DrawerContent>
    </Drawer>
  </>
}

