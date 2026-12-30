/** Today shows the time, this year the date, older ones the year too; same as the web list. */
export function listTime(at: number, now: number): string {
  const date = new Date(at), today = new Date(now)
  const year = date.getFullYear()
  if (year === today.getFullYear()) {
    const month = date.getMonth(), day = date.getDate()
    if (month === today.getMonth() && day === today.getDate()) {
      const h = date.getHours(), m = date.getMinutes()
      return `${h < 10 ? '0' : ''}${h}:${m < 10 ? '0' : ''}${m}`
    }
    return `${month + 1}月${day}日`
  }
  return `${year}/${date.getMonth() + 1}/${date.getDate()}`
}

/** End a short group with one timestamp. Always show errors and the newest message time. */
export function showMessageTime(messages: readonly { created_at_ms: number; role: string }[], index: number) {
  const current = messages[index]
  const next = messages[index + 1]
  if (!next || current.role === 'error') return true
  const gap = next.created_at_ms - current.created_at_ms
  return gap < 0 || gap >= 5 * 60_000 ||
    new Date(current.created_at_ms).getDate() !== new Date(next.created_at_ms).getDate()
}
