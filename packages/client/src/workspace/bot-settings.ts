import type { TranscriptMessage } from "../chat/types.ts"
import { projectName } from "./questions.ts"
import type { BotChange, BotChangeRecord, BotProject, BotRecord, BotSchedule, BotSettings, NodeInfo, Overwritten, ScheduleView, SkillSet } from "./types.ts"
import type { Avatar } from "../avatar/face.ts"
import { avatarWords } from "../avatar/pick.ts"
import { providerIds, providerNames, type ProviderId } from "../lib/node.ts"

export function botModelRows(bot: Pick<BotRecord, "models" | "reasoning_efforts">, running: ProviderId | null): [ProviderId, string][] {
  return (running ? [running] : providerIds.filter((provider) => bot.models[provider] !== undefined || bot.reasoning_efforts?.[provider] !== undefined))
    .map((provider) => [provider, bot.models[provider] ?? ""])
}

/** A bot's project folder and the folder a device runs its bots in are different places, so they never share a name. */
export const folderLabels = { project: "项目文件夹", botRun: "Bot 运行目录", /** Empty project option. Do not merge into glossary “管理”. */ none: "不选" } as const

/** What a bot's own page says, the same on the web and the phone. `skills`: a bot with no list of its own uses them all. */
export const botCopy = {
  notFound: "找不到这个 Bot",
  instructionsTitle: "职责与合作约定",
  adjustInstructions: "调整合作约定",
  primaryHint: "接手没有 Bot 负责的会话",
  makePrimary: "设为主 Bot",
  /** The chat is kept but no longer listed; deleting the primary bot names the bot that takes its place. */
  deleteHint: (successor: string | null) => successor ? `「${successor}」接任主 Bot` : "停止回复，聊天不再显示",
  empty: "还没有说明、定时任务和笔记",
  skills: (skills: SkillSet, count: number) => skills === null ? "Skill · 全部可用" : `Skill · ${count}`,
  noInstructions: "还没有约定，可在聊天中告诉它。",
  requestSaved: "修改请求已保存在主聊天，等待 Bot 确认。",
  noPrimary: "还没有主 Bot。先在 Bot 信息里设一个。",
  rememberPreference: "记为这个 Bot 的偏好",
  requestDraft: "修改请求草稿",
  pauseSchedule: "暂停后续执行",
  resumeSchedule: "恢复后续执行",
  rewriteInstructions: (instructions: string) => `请把这个 Bot 的职责与合作约定改为：\n\n${instructions}`,
  saveInstructions: (instructions: string) => `请把下面内容保存为这个 Bot 的职责与合作约定：\n\n${instructions}`,
  outreach: "主动联系",
  changeLook: "换长相",
  runDevice: "运行设备",
  quietContact: "仅变化时联系",
  cachedScheduleNote: "当前显示上次保存的约定和时间。连接后可查看最新内容。",
  /** Link back to the request that produced these instructions. Do not merge into `adjustInstructions`. */
  viewOriginal: "查看原约定",
  sendToBot: "发送给 Bot",
  savedScheduleTrigger: "按已保存的约定触发。",
  /** Device/folder setup link on the create form. */
  goAdd: "去添加",
  /** Do not merge into `botReachCopy.setup`. */
  goSetup: "去设置",
}

/** An unconfirmed create keeps its fields; retrying sends them unchanged under the same ids. */
export const pendingBotCopy = {
  retry: "再试一次",
  unconfirmed: "上次没确认是否建好，内容保持不变。",
  rejected: "上次没建成，确认后可以修改。",
  namePlaceholder: "例如：项目 Bot",
  instructionsPlaceholder: "例如：帮我维护项目，回答问题并检查修改。",
  instructionsNote: "这些是可编辑的职责与合作约定，不改变设备或目录权限。",
  noFolders: "还没有可用的文件夹",
  foldersAfterDevice: "设备能运行 Bot 后就能选",
  createWhenOnline: "连上后就能创建。",
  responsibilityLabel: "它负责什么",
} as const

/** Tags and field labels on the web/mobile change card. Do not merge into `providerReasoningEffort` or `deletedNamed`. */
export const changeCopy = {
  reasoningEffort: "推理强度",
  newSkill: "新 Skill",
  newNote: "新笔记",
  newSchedule: "新定时任务",
  restored: "已恢复",
  paused: "已暂停",
  updated: "已更新",
  deleted: "已删除",
  forgotten: "已忘记",
  deviceDefault: "设备默认",
} as const

/** The heading of the card that lists what one turn changed in the bot. */
export function changeTitle(changes: readonly BotChange[]): string {
  const kind = changes[0]?.kind
  if (changes.some((change) => change.kind !== kind)) return changeCopy.updated
  if (kind === "profile") return "已更新 Bot"
  const items = changes as Extract<BotChange, { kind: "skill" | "schedule" | "memory" }>[]
  const added = items.every((item) => !item.before), removed = items.every((item) => !item.after)
  if (kind === "skill") return added ? "已存为 Skill" : removed ? "已删除 Skill" : "已更新 Skill"
  if (kind === "memory") return added ? "已记下" : removed ? "已忘记" : "已更新笔记"
  return added ? "已设定定时任务" : removed ? "已删除定时任务" : "已更新定时任务"
}

const settingNames = { name: "名称", instructions: "说明", skills: "Skill", avatar: "长相" } as const
const settingName = (item: Overwritten) => item.field === "model" ? `${providerNames[item.provider]} 模型` : item.field === "reasoning_effort" ? `${providerNames[item.provider]} 推理强度` : settingNames[item.field]

function settingWords(item: Overwritten): string {
  switch (item.field) {
    case "name": return `「${item.value}」`
    case "instructions": {
      const line = item.value.split("\n").map((text) => text.trim()).find(Boolean)
      return line ? `「${line.length > 24 ? `${line.slice(0, 24)}…` : line}」` : "空白"
    }
    case "model": return item.value ? `「${item.value}」` : changeCopy.deviceDefault
    case "reasoning_effort": return item.value ? `「${item.value}」` : changeCopy.deviceDefault
    case "skills": return item.value === null ? "全部可用" : `${item.value.length} 个`
    case "avatar": return item.value ? avatarWords(item.value) : "默认长相"
  }
}

/** A change another device replaced without seeing it: one line under it, and the button that sets it back. */
export const overwriteCopy = {
  restore: "改回我的",
  line: (item: Overwritten, bot: string, device: string) => {
    const name = settingName(item).replace(/^(?=[A-Za-z])/, " ").replace(/(?<=[A-Za-z])$/, " ")
    return `${device} 把 ${bot} 的${name}改成了${settingWords(item)}`
  },
}

/**
 * How "改回我的" writes the setting the usual way: the face through the face picker, any other setting by asking this
 * bot in its chat, as the change was made. `null` when the change did not set that field.
 */
export function restoreRequest(item: Overwritten, change: BotChange): { avatar: Avatar | null } | { text: string } | null {
  if (change.kind !== "profile") return null
  switch (item.field) {
    case "name": return change.name ? { text: `把名称改回「${change.name.after}」` } : null
    case "instructions": return change.instructions ? { text: `把说明改回下面这段：\n\n${change.instructions.after}` } : null
    case "model": return change.model ? { text: `把 ${providerNames[change.model.provider]} 模型改回${change.model.after ? `「${change.model.after}」` : changeCopy.deviceDefault}` } : null
    case "reasoning_effort": return change.reasoning_effort ? { text: `把 ${providerNames[change.reasoning_effort.provider]} 推理强度改回${change.reasoning_effort.after ? `「${change.reasoning_effort.after}」` : changeCopy.deviceDefault}` } : null
    case "skills": return change.skills ? { text: change.skills.after === null ? "把 Skill 改回全部可用" : `把 Skill 改回这几个：${change.skills.after.join("、")}` } : null
    case "avatar": return change.avatar ? { avatar: change.avatar.after } : null
  }
}

/** A bot's project folder by its name; the device is named too when it is not the one running the bot. */
export function projectPlace(project: BotProject, owner: string | null | undefined, deviceName: (deviceId: string) => string): string {
  const folder = projectName(project.cwd)
  return project.target_node === owner ? folder : `${deviceName(project.target_node)} · ${folder}`
}

type ProjectChoice = { key: string; project: BotProject; label: string }
export const projectKey = (project: BotProject) => JSON.stringify([project.target_node, project.cwd])

/** The folders a bot can work in: each folder of an online device that runs bots, named with its device. */
export function projectChoices(nodes: readonly NodeInfo[], deviceName: (node: NodeInfo, index: number) => string): ProjectChoice[] {
  return nodes.flatMap((node, index) => node.revoked || !node.online || !node.capabilities?.manager ? []
    : (node.capabilities.roots ?? []).map((cwd) => {
      const project = { target_node: node.device_id, cwd }
      return { key: projectKey(project), project, label: `${deviceName(node, index)} · ${projectName(cwd)}` }
    }))
}

/**
 * Where a new bot's folder gets set up when none is offered. Folders come only from devices that run a bot (`add`), and a
 * device's AI settings are editable only through the connected device `here`, by an admin or on that computer itself.
 */
export function folderSetup(nodes: readonly NodeInfo[], principal: { can_manage: boolean; source: string }, here: string): { add: boolean; device?: string } {
  const bots = nodes.filter((node) => !node.revoked && node.online && node.capabilities?.manager).map((node) => node.device_id)
  const add = bots.length > 0
  if (principal.can_manage) return { add, device: bots.includes(here) ? here : bots[0] ?? here }
  return { add, device: principal.source === "local_session" && (!add || bots.includes(here)) ? here : undefined }
}

const weekdays = "日一二三四五六"
const pad = (value: number) => String(value).padStart(2, "0")
const clock = (date: Date) => `${pad(date.getHours())}:${pad(date.getMinutes())}`

/** "一次", "每天 09:00", "每周一 09:00", "每 2 小时", "每 30 分钟"; times in the browser's time zone. */
export function scheduleFrequency(schedule: Pick<BotSchedule, "first_run_at_ms" | "every_minutes">): string {
  const first = new Date(schedule.first_run_at_ms), every = schedule.every_minutes
  if (every === undefined) return "一次"
  if (every === 10080) return `每周${weekdays[first.getDay()]} ${clock(first)}`
  if (every === 1440) return `每天 ${clock(first)}`
  if (every % 1440 === 0) return `每 ${every / 1440} 天 ${clock(first)}`
  if (every % 60 === 0) return `每 ${every / 60} 小时`
  return `每 ${every} 分钟`
}

/** The prompt when it says more than the name; a reminder's name is the first line of its note. */
export function scheduleDetail(schedule: Pick<BotSchedule, "name" | "prompt">): string | null {
  return schedule.prompt.trim() === schedule.name.trim() ? null : schedule.prompt
}

/** "今天 09:00", "明天 09:00", "10月22日 09:00"; another year adds the year. */
export function formatWhen(ms: number, now = Date.now()): string {
  const date = new Date(ms), today = new Date(now)
  const day = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime()
  const days = Math.round((day(date) - day(today)) / 86_400_000)
  if (days === 0) return `今天 ${clock(date)}`
  if (days === 1) return `明天 ${clock(date)}`
  const year = date.getFullYear() === today.getFullYear() ? "" : `${date.getFullYear()}年`
  return `${year}${date.getMonth() + 1}月${date.getDate()}日 ${clock(date)}`
}

/** "1 分钟后", "3 小时后", "2 天后"; a time already due reads "马上". */
export function formatIn(ms: number, now = Date.now()): string {
  const minutes = Math.ceil((ms - now) / 60_000)
  if (minutes <= 0) return "马上"
  if (minutes < 60) return `${minutes} 分钟后`
  if (minutes < 1440) return `${Math.round(minutes / 60)} 小时后`
  return `${Math.round(minutes / 1440)} 天后`
}

export const scheduleNextRunPending = "下次时刻待确认"

/** Next fire time as one line; the web still wraps a known time in `<time>`. */
export function scheduleNextRunCaption(nextRunAtMs: number, now = Date.now()): string {
  return `下次 ${formatWhen(nextRunAtMs, now)} · ${formatIn(nextRunAtMs, now)}`
}

/** Context-panel suffix after the frequency: unscheduled, or the next clock without the relative remainder. */
export function scheduleNextRunSuffix(nextRunAtMs: number | null, now = Date.now()): string {
  return nextRunAtMs === null ? " · 尚未安排下一次运行" : ` · 下次 ${formatWhen(nextRunAtMs, now)}`
}

export function providerModelPreference(provider: ProviderId): string {
  return `${providerNames[provider]} 模型偏好`
}

export function providerReasoningEffort(provider: ProviderId): string {
  return `${providerNames[provider]} 推理强度`
}

/**
 * Soonest next run first, paused last; ties keep the given order. A one-time schedule is done once its time passed: the Node
 * drops it on its next read, the list drops it now.
 */
export function sortSchedules<T extends Pick<ScheduleView, "enabled" | "next_run_at_ms" | "every_minutes" | "first_run_at_ms">>(schedules: readonly T[], now = Date.now()): T[] {
  const key = (schedule: T) => schedule.enabled ? schedule.next_run_at_ms ?? Number.MAX_SAFE_INTEGER : Number.MAX_VALUE
  return schedules.filter((schedule) => schedule.every_minutes !== undefined || schedule.first_run_at_ms > now).sort((a, b) => key(a) - key(b))
}

/** When this exact one-time schedule slot ran, as the time of its reply in the chat; null until it ran. */
export function firedAt(messages: readonly { in_reply_to?: string; created_at_ms: number }[], scheduleId: string, firstRunAtMs: number): number | null {
  const trigger = `schedule:${scheduleId}:${firstRunAtMs}`
  return messages.find((message) => message.in_reply_to === trigger)?.created_at_ms ?? null
}

export type DiffLine = { kind: "removed" | "added"; text: string }

/** Lines removed and added between two texts, in reading order; unchanged and blank lines are left out. */
export function lineDiff(before: string, after: string): DiffLine[] {
  let a = before.split("\n"), b = after.split("\n")
  let head = 0, tail = 0
  while (head < a.length && head < b.length && a[head] === b[head]) head += 1
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail += 1
  a = a.slice(head, a.length - tail); b = b.slice(head, b.length - tail)
  const keep = (lines: DiffLine[]) => lines.filter((line) => line.text.trim())
  // a huge rewrite reads as all-removed then all-added instead of a quadratic table.
  if (a.length * b.length > 1_000_000) return keep([...a.map((text) => ({ kind: "removed" as const, text })), ...b.map((text) => ({ kind: "added" as const, text }))])
  // Longest common subsequence table, filled from the end.
  const width = b.length + 1
  const common = new Uint16Array((a.length + 1) * width)
  for (let i = a.length - 1; i >= 0; i -= 1) {
    for (let j = b.length - 1; j >= 0; j -= 1) {
      common[i * width + j] = a[i] === b[j] ? common[(i + 1) * width + j + 1] + 1 : Math.max(common[(i + 1) * width + j], common[i * width + j + 1])
    }
  }
  const lines: DiffLine[] = []
  let i = 0, j = 0
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) { i += 1; j += 1 }
    else if (j >= b.length || i < a.length && common[(i + 1) * width + j] >= common[i * width + j + 1]) lines.push({ kind: "removed", text: a[i++] })
    else lines.push({ kind: "added", text: b[j++] })
  }
  return keep(lines)
}

/** `schedule:<schedule_id>:<slot_ms>` marks a reply a schedule produced. */
export function scheduleTrigger(inReplyTo: string | undefined): string | null {
  if (!inReplyTo?.startsWith("schedule:")) return null
  const rest = inReplyTo.slice("schedule:".length), end = rest.lastIndexOf(":")
  return end > 0 ? rest.slice(0, end) : null
}

/** Current name, else the last name a change gave it (a removed or past schedule), else a generic label. */
export function scheduleName(scheduleId: string, bot: BotSettings | undefined, changes: readonly BotChangeRecord[] = []): string {
  const current = bot?.schedules.find((item) => item.schedule_id === scheduleId)
  if (current) return current.name
  for (const record of [...changes].reverse()) {
    const change = record.change
    if (change.kind === "schedule" && change.schedule_id === scheduleId) return (change.after ?? change.before)?.name ?? "定时任务"
  }
  return "定时任务"
}

/** Composer target when the person opened the chat on a routine, the same on web and the phone. */
export function routineTargetLabel(name: string): string {
  return `例行任务 · ${name}`
}

/**
 * Where each turn's changes show: after the last reply to the person's message, else after that message.
 * A turn whose message is in another chat, such as one bot changing another, sits after the last message before it,
 * and `first` holds turns older than every message, oldest first.
 */
export function placeChanges(messages: readonly Pick<TranscriptMessage, "message_id" | "role" | "in_reply_to" | "created_at_ms">[], changes: readonly BotChangeRecord[]) {
  const anchor = new Map<string, string>()
  let monotonic = true
  let prevTime = -Infinity
  for (const message of messages) {
    if (message.created_at_ms < prevTime) monotonic = false
    prevTime = message.created_at_ms
    if (message.role === "user") anchor.set(message.message_id, message.message_id)
    else if (message.in_reply_to && anchor.has(message.in_reply_to)) anchor.set(message.in_reply_to, message.message_id)
  }
  const turns = new Map<string, BotChangeRecord[]>()
  for (const record of changes) {
    const cause = record.cause?.message_id ?? record.change_id
    const bucket = turns.get(cause)
    if (bucket) bucket.push(record)
    else turns.set(cause, [record])
  }
  const lastAtOrBefore = (time: number): string | undefined => {
    if (messages.length === 0) return undefined
    if (monotonic) {
      let lo = 0, hi = messages.length - 1, hit = -1
      while (lo <= hi) {
        const mid = (lo + hi) >> 1
        if (messages[mid].created_at_ms <= time) { hit = mid; lo = mid + 1 }
        else hi = mid - 1
      }
      return hit >= 0 ? messages[hit].message_id : undefined
    }
    for (let i = messages.length - 1; i >= 0; i -= 1) {
      if (messages[i].created_at_ms <= time) return messages[i].message_id
    }
    return undefined
  }
  const after = new Map<string, BotChangeRecord[][]>()
  const first: BotChangeRecord[][] = []
  for (const [cause, items] of turns) {
    const at = anchor.get(cause) ?? lastAtOrBefore(items[0].created_at_ms)
    if (at) {
      const bucket = after.get(at)
      if (bucket) bucket.push(items)
      else after.set(at, [items])
    } else first.push(items)
  }
  return { after, first }
}
