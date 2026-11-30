import { BotFace } from '@/components/app/bot-face'
import { presenceElapsed,presenceMood,type ReplyPresence } from '@vibeface/client/chat/presence.ts'
import { TextShimmer } from '@vibeface/uiarc/text-shimmer/text-shimmer.tsx'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import type { ComponentProps } from 'react'

/**
 * What the bot is doing about the newest message: its face, the recorded state and, after a real wait, the time so far.
 * The shimmer marks itself busy, which can hold a screen reader back, so the label is announced from its own plain copy;
 * the clock stays out of it so nobody is interrupted every second.
 */
export function ReplyPresenceLine({ presence, bot }: { presence: ReplyPresence; bot?: ComponentProps<typeof BotFace>['bot'] | null }) {
  const elapsed = presenceElapsed(presence, useNow(1000, presence.since != null))
  return <p className="flex min-h-7 items-center gap-2 text-sm text-secondary">
    {bot ? <BotFace bot={bot} mood={presenceMood(presence.phase)} size={24} /> : null}
    <span role="status" className="sr-only">{presence.label}</span>
    <span aria-hidden="true"><TextShimmer active={presence.active}>{presence.label}</TextShimmer></span>
    {elapsed ? <span aria-hidden="true" className="tabular-nums">{elapsed}</span> : null}
  </p>
}
