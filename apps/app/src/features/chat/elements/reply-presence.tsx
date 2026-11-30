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
 * What the bot is doing about the newest message: its face, the recorded state and, after a real wait, the time so far.
 * The shimmer marks itself busy, which can hold a screen reader back, so the label is announced from its own plain copy.
 * A tool that starts and ends many times a turn is shown, not announced, and the clock stays out of it altogether.
 */
export function ReplyPresenceLine({ presence, bot }: { presence: ReplyPresence; bot?: ComponentProps<typeof BotFace>['bot'] | null }) {
  return <p className="flex min-h-7 items-center gap-2 text-sm text-secondary">
    {bot ? <BotFace bot={bot} mood={presenceMood(presence)} size={24} /> : null}
    <span role="status" className="sr-only">{announced(presence.phase) ? presence.label : ''}</span>
    <span aria-hidden="true" className="min-w-0"><TextShimmer active={presence.active}>{presence.label}</TextShimmer></span>
    <PresenceClock presence={presence} />
  </p>
}
