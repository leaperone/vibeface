// Shared typed models and RPC helpers for Vibeface linear tickets.

export type TicketState = 'open' | 'finished' | 'cancelled'
export type TicketOutcome = 'completed' | 'failed' | 'rejected'

export interface TicketSummary {
  ticket_id: string
  call_ref: string
  title: string
  target_node: string
  dispatcher: string
  agent: string
  model?: string | null
  cwd: string
  state: TicketState
  outcome?: TicketOutcome | null
  failure_reason?: string | null
  cancel_reason?: string | null
  created_at_ms: number
  updated_at_ms: number
  finished_at_ms?: number | null
}

export interface TicketDetail extends TicketSummary {
  prompt: string
  effort?: string | null
  isolation?: string | null
  result_text: string
  failure_kind?: string | null
  cancelled_by?: string | null
}

export interface TicketLogLine {
  ts_ms: number
  stream: string
  text: string
}

export interface TicketLogsResponse {
  ticket_id: string
  target_node: string
  lines: TicketLogLine[]
  next_offset: number
  total_bytes: number
  truncated: boolean
}

export interface TicketCreateInput {
  title: string
  prompt: string
  cwd: string
  target_node?: string
  agent?: string
  model?: string
  effort?: string
  isolation?: string
  call_ref?: string
}

export type RpcCaller = (method: string, params: Record<string, unknown>) => Promise<unknown>

export function validateTicketId(id: string): boolean {
  return /^tkt-[0-9a-f]{64}$/.test(id)
}

export async function listTickets(
  rpc: RpcCaller,
  opts: { state?: TicketState; target_node?: string; limit?: number } = {},
): Promise<TicketSummary[]> {
  const params: Record<string, unknown> = {}
  if (opts.state) params.state = opts.state
  if (opts.target_node) params.target_node = opts.target_node
  if (opts.limit !== undefined) params.limit = opts.limit
  const res = (await rpc('ticket_list', params)) as { tickets?: TicketSummary[] }
  return Array.isArray(res?.tickets) ? res.tickets : []
}

/** Only an explicit empty result from the original target permits a manual resubmission. */
export async function ticketReceipt(
  rpc: RpcCaller,
  targetNode: string,
  callRef: string,
): Promise<TicketSummary | null> {
  const response = (await rpc('ticket_list', {
    target_node: targetNode,
    call_ref: callRef,
  })) as { tickets?: TicketSummary[] }
  const tickets = response?.tickets
  if (!Array.isArray(tickets) || tickets.length > 1) throw new Error('工单回执不完整。')
  if (!tickets.length) return null
  const ticket = tickets[0]
  if (!ticket || !validateTicketId(ticket.ticket_id) ||
      ticket.call_ref !== callRef || ticket.target_node !== targetNode) {
    throw new Error('工单回执与原请求不符。')
  }
  expectTicketSync(ticket.ticket_id)
  return ticket
}

export async function getTicket(rpc: RpcCaller, ticketId: string): Promise<TicketDetail> {
  if (!validateTicketId(ticketId)) {
    throw new Error("ticket_id must be 'tkt-' followed by 64 lowercase hex characters")
  }
  return (await rpc('ticket_get', { ticket_id: ticketId })) as TicketDetail
}

/** How long a just-dispatched ticket may take to reach the connected node before it counts as missing. */
export const TICKET_SYNC_GRACE_MS = 30_000

// Only a receipt from another node can show a ticket the connected node does not have yet.
const syncDeadlines = new Map<string, number>()

export function expectTicketSync(ticketId: string | null | undefined) {
  if (ticketId) syncDeadlines.set(ticketId, Date.now() + TICKET_SYNC_GRACE_MS)
}

/** Reads a ticket for display, waiting out the gap before a just-dispatched ticket syncs to this node. */
export async function awaitTicket(
  rpc: RpcCaller,
  ticketId: string,
  wait: { current: () => boolean; onWait: () => void; intervalMs?: number },
): Promise<TicketDetail> {
  for (;;) {
    try {
      const ticket = await getTicket(rpc, ticketId)
      syncDeadlines.delete(ticketId)
      return ticket
    } catch (error) {
      const missing = error instanceof Error && /ticket not found|unknown ticket/i.test(error.message)
      if (!missing || Date.now() >= (syncDeadlines.get(ticketId) ?? 0) || !wait.current()) throw error
      wait.onWait()
      await new Promise((resolve) => setTimeout(resolve, wait.intervalMs ?? 2000))
      if (!wait.current()) throw error
    }
  }
}

export async function createTicket(rpc: RpcCaller, input: TicketCreateInput): Promise<TicketDetail> {
  const params: Record<string, unknown> = {
    title: input.title,
    prompt: input.prompt,
    cwd: input.cwd,
  }
  if (input.target_node) params.target_node = input.target_node
  if (input.agent) params.agent = input.agent
  if (input.model) params.model = input.model
  if (input.effort) params.effort = input.effort
  if (input.isolation) params.isolation = input.isolation
  if (input.call_ref) params.call_ref = input.call_ref
  const ticket = (await rpc('ticket_create', params)) as TicketDetail
  expectTicketSync(ticket?.ticket_id)
  return ticket
}

export async function cancelTicket(
  rpc: RpcCaller,
  ticketId: string,
  reason?: string,
): Promise<TicketDetail> {
  if (!validateTicketId(ticketId)) {
    throw new Error("ticket_id must be 'tkt-' followed by 64 lowercase hex characters")
  }
  const params: Record<string, unknown> = { ticket_id: ticketId }
  if (reason) params.reason = reason
  return (await rpc('ticket_cancel', params)) as TicketDetail
}

export async function getTicketLogs(
  rpc: RpcCaller,
  ticketId: string,
  opts: { offset?: number; limit?: number; tail?: boolean } = {},
): Promise<TicketLogsResponse> {
  if (!validateTicketId(ticketId)) {
    throw new Error("ticket_id must be 'tkt-' followed by 64 lowercase hex characters")
  }
  const params: Record<string, unknown> = {
    ticket_id: ticketId,
    tail: opts.tail ?? true,
  }
  if (opts.offset !== undefined) params.offset = opts.offset
  if (opts.limit !== undefined) params.limit = opts.limit
  return (await rpc('ticket_logs', params)) as TicketLogsResponse
}
