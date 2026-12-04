import { BotFace } from '@/components/app/bot-face'
import { announced,presenceElapsed,presenceMood,type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { TextShimmer } from '@vibeface/uiarc/text-shimmer/text-shimmer.tsx'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import type { ComponentProps } from 'react'

/** The time so far, once the wait is real. It ticks on its own so the face and the shimmer beside it do not redraw each second. */
function PresenceClock({ presence }: { presence: ReplyPresence }) {
  const elapsed = presenceElapsed(presence, useNow(1000, presence.since != null))
  return elapsed ? <span aria-hidden="true" className="shrink-0 whitespace-nowrap tabular-nums">{elapsed}</span> : null
}

/**
 * What the bot is doing about the newest message: its face, the recorded state, the time so far and, when a wait stretches,
 * a calm secondary reassurance line. The shimmer marks itself busy, which can hold a screen reader back, so the label is
 * announced from its own plain copy. A tool that starts and ends many times a turn is shown, not announced, and the clock stays out of it altogether.
 */
export function ReplyPresenceLine({ presence, bot }: { presence: ReplyPresence; bot?: ComponentProps<typeof BotFace>['bot'] | null }) {
  const spoken = announced(presence.phase)
    ? (presence.hint ? `${presence.label}，${presence.hint}` : presence.label)
    : (presence.hint ?? '')
  return <div className="flex min-h-7 items-start gap-2 text-sm text-secondary">
    {bot ? <span className="flex h-6 shrink-0 items-center"><BotFace bot={bot} mood={presenceMood(presence)} size={24} /></span> : null}
    <span role="status" className="sr-only">{spoken}</span>
    <div className="grid min-w-0 flex-1 gap-0.5 pt-0.5">
      <p aria-hidden="true" className="flex min-w-0 items-center gap-2">
        <span className="min-w-0"><TextShimmer active={presence.active}>{presence.label}</TextShimmer></span>
        <PresenceClock presence={presence} />
      </p>
      {presence.hint ? <p aria-hidden="true" className="text-xs text-secondary">{presence.hint}</p> : null}
    </div>
  </div>
}
