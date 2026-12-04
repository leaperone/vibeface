import { Link } from '@tanstack/react-router'
import { presenceElapsed, type HandoffItem, type HandoffSummary } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { TextShimmer } from '@vibeface/uiarc/text-shimmer/text-shimmer.tsx'
import { ChevronRight, CircleQuestionMark, Hourglass, LoaderCircle, WifiOff } from 'lucide-react'

const VISIBLE_LIMIT = 2

/** Ticks independently so only the elapsed badge redraws every second, not the chat thread. */
function HandoffClock({ since, active }: { since: number | null; active: boolean }) {
  const now = useNow(1000, active && since != null)
  const elapsed = active ? presenceElapsed({ since }, now) : null
  return elapsed ? <span aria-hidden="true" className="shrink-0 whitespace-nowrap text-xs text-secondary tabular-nums">{elapsed}</span> : null
}

function HandoffIcon({ item }: { item: HandoffItem }) {
  if (item.stale) return <CircleQuestionMark aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-secondary" />
  if (item.away) return <WifiOff aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-secondary" />
  if (item.state === 'awaiting_children') return <Hourglass aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-secondary" />
  return <LoaderCircle aria-hidden="true" className={`mt-0.5 size-4 shrink-0 text-info ${item.active ? 'animate-spin motion-reduce:animate-none' : ''}`} />
}

/**
 * Read-only inline status strip for background tasks the bot handed off.
 * Bridges the two-layer handoff gap in the main conversation without exposing direct execution controls.
 */
export function HandoffStrip({ handoffs, botId, onOpenActivity, hideReassurance = false }: {
  handoffs: HandoffSummary
  botId: string
  onOpenActivity: (from: HTMLElement | null) => void
  hideReassurance?: boolean
}) {
  if (!handoffs.items.length) return null
  const visible = handoffs.items.slice(0, VISIBLE_LIMIT)
  const hidden = handoffs.items.length - visible.length
  return (
    <div role="region" aria-label="后台处理进度" className="grid min-w-0 rounded-panel border bg-surface px-3 py-1.5">
      <ul className="divide-y">
        {visible.map((item) => (
          <li key={item.work_id} className="min-w-0 py-0.5">
            <Link
              to="/b/$botId/work/$workId"
              params={{ botId, workId: item.work_id }}
              className="-mx-1.5 flex min-h-11 min-w-0 items-start gap-2.5 rounded-control px-2 py-2 transition-colors hover:bg-surface-muted/60 active:bg-surface-muted focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground"
            >
              <HandoffIcon item={item} />
              <span className="grid min-w-0 flex-1 gap-0.5">
                <span className="flex min-w-0 items-baseline justify-between gap-2">
                  <span className="min-w-0 truncate text-sm font-medium text-foreground">{item.title}</span>
                  <HandoffClock since={item.since} active={item.active} />
                </span>
                <span className="flex min-w-0 items-center gap-1 text-sm text-secondary">
                  <span className="max-w-[40%] shrink truncate">{item.device}</span>
                  <span aria-hidden="true" className="shrink-0">·</span>
                  <span className="min-w-0 flex-1 truncate">
                    {item.active ? <><span className="sr-only">{item.step}</span><span aria-hidden="true"><TextShimmer active>{item.step}</TextShimmer></span></> : item.step}
                  </span>
                </span>
              </span>
              <ChevronRight aria-hidden="true" className="mt-1 size-4 shrink-0 text-secondary" />
            </Link>
          </li>
        ))}
      </ul>
      {hidden > 0 ? (
        <div className="border-t pt-0.5">
          <button
            type="button"
            onClick={(event) => onOpenActivity(event.currentTarget)}
            className="-mx-1.5 flex min-h-11 w-[calc(100%+0.75rem)] items-center justify-between gap-2 rounded-control px-2 py-2 text-sm text-secondary transition-colors hover:bg-surface-muted/60 hover:text-foreground active:bg-surface-muted focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground"
          >
            <span>还有 {hidden} 项进行中</span>
            <ChevronRight aria-hidden="true" className="size-4 shrink-0" />
          </button>
        </div>
      ) : null}
      {!hideReassurance && handoffs.reassurance ? (
        <p role="status" className="border-t px-0.5 pb-1 pt-2 text-xs text-secondary">{handoffs.reassurance}</p>
      ) : null}
    </div>
  )
}
