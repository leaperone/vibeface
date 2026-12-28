/** What a bot's own page says, the same on the web and the phone. */
export const botCopy = {
  notFound: "找不到这个 Bot",
}

/** `schedule:<schedule_id>:<slot_ms>` marks a reply a schedule produced. */
export function scheduleTrigger(inReplyTo: string | undefined): string | null {
  if (!inReplyTo?.startsWith("schedule:")) return null
  const rest = inReplyTo.slice("schedule:".length), end = rest.lastIndexOf(":")
  return end > 0 ? rest.slice(0, end) : null
}
