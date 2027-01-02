import { useEffect, useReducer } from 'react'
import { proposalAwaitingSync, type BotProposal } from './bots.ts'
import { useBotsState } from './bots-context.tsx'
import type { ProposalDecisionState } from './bots-store.ts'
import { TICKET_SYNC_GRACE_MS, type RpcCaller } from './tickets.ts'

/** Only a proposal read from the connected node can be acted on; a saved copy is read-only. */
export function useLiveProposalRpc(proposal: BotProposal, rpc: RpcCaller | null): RpcCaller | null {
  const { connected, threads } = useBotsState()
  if (!rpc || !connected) return null
  const live = Object.values(threads).some(({ thread }) =>
    thread?.messages.some(message => message.proposals.some(item => item.proposal_id === proposal.proposal_id)))
  return live ? rpc : null
}

// Outlives remounts, so reopening a conversation does not hide the recovery action again.
const firstSeen = new Map<string, number>()

/** True while a confirmed proposal is most likely still on its way. Recovery is offered afterwards. */
export function useDispatchSettling(proposal: BotProposal, decision: ProposalDecisionState): boolean {
  const id = proposal.proposal_id
  const [, expire] = useReducer((n: number) => n + 1, 0)
  const awaiting = proposalAwaitingSync(proposal)
  if (awaiting && !firstSeen.has(id)) firstSeen.set(id, Date.now())
  const left = awaiting ? firstSeen.get(id)! + TICKET_SYNC_GRACE_MS - Date.now() : 0
  const settling = left > 0
  useEffect(() => {
    if (!settling) return
    const timer = setTimeout(expire, left)
    return () => clearTimeout(timer)
  }, [id, settling])
  return settling && !decision.error && !decision.uncertain
}
