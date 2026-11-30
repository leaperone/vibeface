import { BotFace } from '@/components/app/bot-face'
import { presenceElapsed,type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { TextShimmer } from '@vibeface/uiarc/text-shimmer/text-shimmer.tsx'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import type { ComponentProps } from 'react'

/**
 * What the bot is doing about the newest message: its face, the recorded state and, after a real wait, the time so far.
 * The label is the announcement; the clock stays out of it so a screen reader is not interrupted every second.
 */
export function ReplyPresenceLine({ presence, bot }: { presence: ReplyPresence; bot?: ComponentProps<typeof BotFace>['bot'] | null }) {
  const elapsed = presenceElapsed(presence, useNow(1000, presence.since != null))
  return <p role="status" className="flex min-h-7 items-center gap-2 text-sm text-secondary">
    {bot ? <BotFace bot={bot} mood={presence.phase === 'unreachable' ? 'asleep' : 'thinking'} size={24} /> : null}
    <TextShimmer active={presence.active}>{presence.label}</TextShimmer>
    {elapsed ? <span aria-hidden="true" className="tabular-nums">{elapsed}</span> : null}
  </p>
}
