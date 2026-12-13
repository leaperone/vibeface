import { unreadCounts } from "../chat/timeline.ts"
import type { Link } from "../lib/link.ts"
import { awaitsAnswer } from "./questions.ts"
import { isSessionNotification, type BotRecord, type NotificationRecord, type Question } from "./types.ts"

type Home = { narrow: boolean; conversation?: string; bots: readonly BotRecord[]; current: string }

/**
 * The bot `/` opens, or null to show the conversation list. A notification's conversation always opens; a
 * phone otherwise lands on the list, and a wide screen, whose sidebar is the list, opens the last one used.
 */
export function homeBot({ narrow, conversation, bots, current }: Home): BotRecord | null {
  const linked = conversation ? bots.find((bot) => bot.conversation_id === conversation) : undefined
  if (linked) return linked
  if (narrow) return null
  return bots.find((bot) => bot.conversation_id === current) ?? bots[0] ?? null
}

/** Empty home pane when a wide screen has the list beside it and no bot is open. */
export const homeEmptyCopy = { pickBot: "选一个 Bot 开始聊天" } as const

/** A connect attempt has failed and the next one has not got through yet, so a stopped Node never looks like an endless load. */
export function unreachable(link: Link): boolean {
  return link.kind === "offline" || (link.kind === "connecting" && link.attempt > 0)
}

/** What a list with no bot rows shows: placeholders while the first read is on its way, an unreachable network, else no bots yet. */
export function emptyHome({ synced, link }: { synced: boolean; link: Link }): "loading" | "unreachable" | "empty" {
  if (synced) return "empty"
  return unreachable(link) ? "unreachable" : "loading"
}

/** Bots by their newest message, newest first; ones without messages keep their order at the end. */
export function byRecent(bots: readonly BotRecord[]): BotRecord[] {
  return [...bots].sort((a, b) => (b.last_message?.created_at_ms ?? -1) - (a.last_message?.created_at_ms ?? -1))
}

type MainConversationAttentionInput = {
  bots: readonly Pick<BotRecord, "bot_id" | "conversation_id">[]
  notifications: readonly NotificationRecord[]
  questions: readonly Question[]
  ignoredNotifications: ReadonlySet<string>
  answered: Readonly<Record<string, string>>
  includeSessionNotifications: boolean
}

/** Main Bot list previews and unread counts, keyed by conversation. */
export function mainConversationAttention({
  bots, notifications, questions, ignoredNotifications, answered, includeSessionNotifications,
}: MainConversationAttentionInput) {
  const botsByConversation = new Map<string, Set<string>>()
  for (const bot of bots) {
    const ids = botsByConversation.get(bot.conversation_id) ?? new Set<string>()
    ids.add(bot.bot_id)
    botsByConversation.set(bot.conversation_id, ids)
  }
  const matchesMain = ({ conversation_id, target }: Pick<NotificationRecord, "conversation_id" | "target">) =>
    target?.kind === "bot_main" && botsByConversation.get(conversation_id)?.has(target.bot_id) === true

  const latestNotification = new Map<string, NotificationRecord>()
  const mainNotifications: NotificationRecord[] = []
  for (const item of notifications) {
    if (!matchesMain(item) || ignoredNotifications.has(item.notification_id)) continue
    if (!includeSessionNotifications && isSessionNotification(item)) continue
    mainNotifications.push(item)
    latestNotification.set(item.conversation_id, item)
  }
  // A question counts while it still waits and its notice is unread here: once the person has seen the card, the bot's
  // face keeps saying it waits on them, and the badge stops.
  const waiting = new Set(questions.filter((item) => matchesMain(item) && awaitsAnswer(item, answered)).map((item) => `question:${item.question_id}`))
  return { latestNotification, unread: unreadCounts(mainNotifications, waiting) }
}

/** Today shows the time, this year the date, older ones the year too. */
export function listTime(at: number, now: number): string {
  const date = new Date(at), today = new Date(now)
  if (date.toDateString() === today.toDateString()) return date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false })
  if (date.getFullYear() === today.getFullYear()) return `${date.getMonth() + 1}月${date.getDate()}日`
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()}`
}

/** The phone's bottom tabs; each is a root with no way back. */
export const tabs = ["/", "/settings"]

/** On a phone every page below a tab goes back one level; null on a tab. `bot`: the chat a device page was opened from, or a task's owner. */
export function backTo(pathname: string, bot?: string): string | null {
  if (tabs.includes(pathname)) return null
  // A device page opened from a chat goes back to that chat; a task conversation goes back to its bot.
  if (bot && (pathname.startsWith("/devices") || pathname.startsWith("/tasks/"))) return `/b/${encodeURIComponent(bot)}`
  const work = /^(\/b\/[^/]+)\/work\//.exec(pathname)
  if (work) return work[1]
  if (/^\/devices\/[^/]+/.test(pathname)) return "/devices"
  if (pathname.startsWith("/devices")) return "/settings"
  if (pathname.startsWith("/settings/lab/")) return "/settings/lab"
  if (pathname.startsWith("/settings/")) return "/settings"
  return "/"
}

/** `?bot=`: the chat a device page was opened from. */
export function botSearch(search: Record<string, unknown>): { bot?: string } {
  return typeof search.bot === "string" && search.bot ? { bot: search.bot } : {}
}
