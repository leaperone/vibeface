// Preserve each original request across navigation. After a connection change, only
// a read from the original target can enable a manual resubmission of that request.

import { botErrorMessage, buildRetryTicketInput, createCallRef, isUncertainWriteError, validateCallRef, validateDispatchDraft } from './bots.ts'
import {
  createTicket,
  getTicket,
  ticketReceipt,
  validateTicketId,
  type RpcCaller,
  type TicketCreateInput,
  type TicketDetail,
  type TicketSummary,
} from './tickets.ts'

import type { NodeInfo } from './nodes.ts'

export interface TicketSubmissionConnection {
  readonly networkId: string
  readonly generation: number
  isCurrent(): boolean
  rpc: RpcCaller
}

export interface ReadyConnectionLike {
  readonly principal: { readonly network_id: string }
  readonly generation: number
  isCurrent(): boolean
  rpc: RpcCaller
}

export function toTicketSubmissionConnection(
  ready: ReadyConnectionLike | null,
  rpcOverride?: RpcCaller | null,
): TicketSubmissionConnection | null {
  if (!ready) return null
  const rpc = rpcOverride ?? ready.rpc
  return {
    networkId: ready.principal.network_id,
    generation: ready.generation,
    isCurrent: () => ready.isCurrent(),
    rpc,
  }
}

export type TicketSubmissionScope =
  | { readonly kind: 'create'; readonly networkId: string }
  | { readonly kind: 'ticket-retry'; readonly networkId: string; readonly ticketId: string }

export function createTicketScope(networkId: string): TicketSubmissionScope {
  return { kind: 'create', networkId }
}

export function ticketRetryScope(networkId: string, ticketId: string): TicketSubmissionScope {
  return { kind: 'ticket-retry', networkId, ticketId }
}

// A retry started in chat and one started from ticket details refer to the same original work.
function ticketSubmissionScopeKey(scope: TicketSubmissionScope): string {
  return JSON.stringify([scope.networkId, scope.kind, scope.kind === 'ticket-retry' ? scope.ticketId : null])
}

export interface FrozenTicketRequest {
  readonly call_ref: string
  readonly target_node: string
  readonly title: string
  readonly prompt: string
  readonly cwd: string
  readonly agent: string
  readonly model?: string
  readonly effort?: string
  readonly isolation?: string
}

export type UncertainTicketSubmission =
  | {
      readonly kind: 'uncertain'
      readonly phase: 'needs_reconcile'
      readonly networkId: string
      readonly request: FrozenTicketRequest
      readonly reason: 'interrupted' | 'error' | 'reconcile_failed'
      readonly message: string
    }
  | {
      readonly kind: 'uncertain'
      readonly phase: 'reconciling'
      readonly networkId: string
      readonly request: FrozenTicketRequest
      readonly reason: 'interrupted' | 'error' | 'not_found' | 'reconcile_failed'
      readonly message: string
    }
  | {
      readonly kind: 'uncertain'
      readonly phase: 'ready_to_resubmit'
      readonly networkId: string
      readonly request: FrozenTicketRequest
      readonly reason: 'not_found'
      readonly message: string
      readonly reconciledGeneration: number
    }

export type TicketSubmissionEntry =
  | { readonly kind: 'idle' }
  | { readonly kind: 'preparing'; readonly networkId: string; readonly request: null }
  | {
      readonly kind: 'submitting'
      readonly networkId: string
      readonly generation: number
      readonly request: FrozenTicketRequest
    }
  | UncertainTicketSubmission

export const IDLE_TICKET_SUBMISSION: TicketSubmissionEntry = Object.freeze({ kind: 'idle' })

export type TicketSubmitResult =
  | { readonly outcome: 'created'; readonly ticket: TicketDetail }
  | { readonly outcome: 'uncertain'; readonly message: string }
  | { readonly outcome: 'rejected'; readonly error: string }
  | { readonly outcome: 'interrupted' }
  | { readonly outcome: 'blocked'; readonly error: string }
  | { readonly outcome: 'busy' }

export type TicketReconcileResult =
  | { readonly outcome: 'found'; readonly ticket: TicketSummary }
  | { readonly outcome: 'not_found' }
  | { readonly outcome: 'failed'; readonly error: string }
  | { readonly outcome: 'interrupted' }
  | { readonly outcome: 'noop' }

export interface TicketSubmissionStoreOptions {
  callRefFactory?: () => string
}

type TicketInput = TicketCreateInput | (() => Promise<TicketCreateInput>) | null

export async function prepareTicketRetry(
  rpc: RpcCaller,
  ticketId: string,
  nodes: readonly NodeInfo[],
): Promise<TicketCreateInput> {
  const detail = await getTicket(rpc, ticketId)
  if (detail.ticket_id !== ticketId) throw new Error('工单与原请求不符。')
  const validation = validateDispatchDraft(detail, nodes)
  if (validation) throw new Error(validation + ' 可打开原工单详情修改后再派发。')
  return buildRetryTicketInput(detail)
}

export interface TicketSubmissionStore {
  getEntry(scope: TicketSubmissionScope | null): TicketSubmissionEntry
  subscribe(listener: () => void): () => void
  syncConnection(connection: TicketSubmissionConnection | null): void
  submit(
    scope: TicketSubmissionScope,
    connection: TicketSubmissionConnection | null,
    input: TicketInput,
    options?: { actionLabel?: string },
  ): Promise<TicketSubmitResult>
  reconcile(
    scope: TicketSubmissionScope,
    connection: TicketSubmissionConnection | null,
  ): Promise<TicketReconcileResult>
}

const MSG_OFFLINE_SUBMIT = '当前离线，连上设备后再派发。'
const MSG_OFFLINE_RECONCILE = '当前离线，连上设备后再刷新状态。'
const MSG_INTERRUPTED_SUBMIT = '连接已切换，派发结果尚未确认。请先刷新状态，查看工单是否已创建。'
const MSG_INTERRUPTED_RECONCILE = '连接已切换，暂时无法确认派发结果。请先刷新状态。'
const MSG_NEED_RECONCILE = '请先刷新状态，查看工单是否已创建。'
const MSG_NOT_FOUND_RESUBMIT = '暂时没看到这张工单。重试会沿用原来的内容、目标节点和编号。'

export function isTicketSubmissionGuarded(entry: TicketSubmissionEntry): boolean {
  return entry.kind !== 'idle'
}

export function isTicketSubmissionBusy(entry: TicketSubmissionEntry): boolean {
  return entry.kind === 'preparing' || entry.kind === 'submitting' || (entry.kind === 'uncertain' && entry.phase === 'reconciling')
}

export function canExplicitReconcile(
  entry: TicketSubmissionEntry,
  connection: TicketSubmissionConnection | null,
): boolean {
  return (
    connection !== null &&
    connection.isCurrent() &&
    entry.kind === 'uncertain' &&
    entry.phase !== 'reconciling' &&
    entry.networkId === connection.networkId
  )
}

export function canManualResubmit(
  entry: TicketSubmissionEntry,
  connection: TicketSubmissionConnection | null,
): boolean {
  return (
    connection !== null &&
    connection.isCurrent() &&
    entry.kind === 'uncertain' &&
    entry.phase === 'ready_to_resubmit' &&
    entry.networkId === connection.networkId &&
    entry.reconciledGeneration === connection.generation
  )
}

export function isUncertainTicketWriteError(error: unknown): boolean {
  if (typeof error === 'object' && error && 'responded' in error && error.responded) {
    return 'code' in error && error.code === 'outcome_unknown'
  }
  const raw = error instanceof Error ? error.message : String(error ?? '')
  if (
    /outcome unknown|设备连接已切换|结果未知|结果需要确认|不会自动重发|stream reset|connection reset|broken pipe|econnreset/i.test(
      raw,
    )
  ) {
    return true
  }
  return isUncertainWriteError(error)
}

export function freezeTicketRequest(
  input: TicketCreateInput,
  callRefFactory: () => string = createCallRef,
): FrozenTicketRequest {
  const title = input.title.trim()
  const prompt = input.prompt.trim()
  const cwd = input.cwd.trim()
  const targetNode = input.target_node?.trim() ?? ''
  const agent = input.agent?.trim() ?? ''
  const model = input.model?.trim()
  const effort = input.effort?.trim()
  const isolation = input.isolation?.trim()
  const callRef = (input.call_ref?.trim() || callRefFactory()).trim()

  if (!title) throw new Error('请填写工单标题。')
  if (!prompt) throw new Error('请填写任务内容。')
  if (!cwd) throw new Error('请填写执行目录。')
  if (!targetNode) throw new Error('请先选择目标节点。')
  if (!agent) throw new Error('请选择执行代理。')
  if (!validateCallRef(callRef)) throw new Error('无效的请求编号。')

  const frozen: FrozenTicketRequest = {
    call_ref: callRef,
    target_node: targetNode,
    title,
    prompt,
    cwd,
    agent,
    ...(model ? { model } : {}),
    ...(effort ? { effort } : {}),
    ...(isolation ? { isolation } : {}),
  }
  return Object.freeze(frozen)
}

export function createTicketSubmissionStore(
  options: TicketSubmissionStoreOptions = {},
): TicketSubmissionStore {
  const nextCallRef = options.callRefFactory ?? createCallRef

  const entries = new Map<string, TicketSubmissionEntry>()
  const owners = new Map<string, TicketSubmissionConnection>()
  const listeners = new Set<() => void>()

  function notify() {
    for (const listener of listeners) listener()
  }

  function setEntry(key: string, entry: TicketSubmissionEntry | null, owner?: TicketSubmissionConnection) {
    if (entry) entries.set(key, Object.freeze(entry))
    else entries.delete(key)
    if (owner) owners.set(key, owner)
    else owners.delete(key)
    notify()
  }

  function interrupted(
    entry: Exclude<TicketSubmissionEntry, { kind: 'idle' | 'preparing' }>,
  ): Extract<UncertainTicketSubmission, { phase: 'needs_reconcile' }> {
    return {
      kind: 'uncertain',
      phase: 'needs_reconcile',
      networkId: entry.networkId,
      request: entry.request,
      reason: 'interrupted',
      message: entry.kind === 'uncertain' && entry.phase === 'reconciling'
        ? MSG_INTERRUPTED_RECONCILE
        : MSG_INTERRUPTED_SUBMIT,
    }
  }

  function syncConnection(connection: TicketSubmissionConnection | null) {
    let changed = false
    for (const [key, owner] of owners) {
      if (connection?.isCurrent() && owner.isCurrent() &&
          connection.networkId === owner.networkId && connection.generation === owner.generation) continue
      const entry = entries.get(key)
      if (entry?.kind === 'preparing') {
        entries.delete(key)
        changed = true
      } else if (entry && entry.kind !== 'idle') {
        entries.set(key, Object.freeze(interrupted(entry)))
        changed = true
      }
      owners.delete(key)
    }
    if (changed) notify()
  }

  // An old callback can only settle the exact operation that created it.
  function active(key: string, entry: Exclude<TicketSubmissionEntry, { kind: 'idle' }>) {
    if (entries.get(key) !== entry) return false
    if (owners.get(key)?.isCurrent()) return true
    setEntry(key, entry.kind === 'preparing' ? null : interrupted(entry))
    return false
  }

  function getEntry(scope: TicketSubmissionScope | null): TicketSubmissionEntry {
    if (!scope) return IDLE_TICKET_SUBMISSION
    return entries.get(ticketSubmissionScopeKey(scope)) ?? IDLE_TICKET_SUBMISSION
  }

  async function submit(
    scope: TicketSubmissionScope,
    connection: TicketSubmissionConnection | null,
    input: TicketInput,
    opts: { actionLabel?: string } = {},
  ): Promise<TicketSubmitResult> {
    const actionLabel = opts.actionLabel ?? '创建工单'
    if (!connection || !connection.isCurrent()) {
      return { outcome: 'blocked', error: MSG_OFFLINE_SUBMIT }
    }
    if (connection.networkId !== scope.networkId) {
      return { outcome: 'blocked', error: MSG_INTERRUPTED_SUBMIT }
    }

    syncConnection(connection)
    const key = ticketSubmissionScopeKey(scope)
    const current = entries.get(key) ?? IDLE_TICKET_SUBMISSION

    if (current.kind === 'submitting' || current.kind === 'preparing') {
      return { outcome: 'busy' }
    }

    let request: FrozenTicketRequest
    if (current.kind === 'uncertain') {
      if (current.phase === 'reconciling') {
        return { outcome: 'busy' }
      }
      if (
        current.phase !== 'ready_to_resubmit' ||
        current.networkId !== connection.networkId ||
        current.reconciledGeneration !== connection.generation
      ) {
        return { outcome: 'blocked', error: MSG_NEED_RECONCILE }
      }
      // Replay the exact frozen payload including target_node and call_ref.
      request = current.request
    } else {
      if (!input) {
        return { outcome: 'blocked', error: '缺少工单派发内容。' }
      }
      if (typeof input === 'function') {
        // Reserve the original ticket before reading details. A second screen cannot
        // dispatch a competing retry while this read is outstanding.
        const preparation = { kind: 'preparing' as const, networkId: scope.networkId, request: null }
        setEntry(key, preparation, connection)
        try {
          input = await input()
          if (!active(key, preparation)) return { outcome: 'interrupted' }
        } catch (err) {
          if (!active(key, preparation)) return { outcome: 'interrupted' }
          setEntry(key, null)
          return { outcome: 'blocked', error: botErrorMessage(err, '读取原工单详情') }
        }
      }
      try {
        request = freezeTicketRequest(input, nextCallRef)
      } catch (err) {
        setEntry(key, null)
        return { outcome: 'blocked', error: botErrorMessage(err, actionLabel) }
      }
    }

    const attempt = {
      kind: 'submitting' as const,
      networkId: connection.networkId,
      generation: connection.generation,
      request,
    }
    setEntry(key, attempt, connection)
    try {
      const created = await createTicket(connection.rpc, request)
      if (!active(key, attempt)) return { outcome: 'interrupted' }
      if (!created || !validateTicketId(created.ticket_id) || created.call_ref !== request.call_ref || created.target_node !== request.target_node) {
        throw Object.assign(new Error('还不能确定工单是否已派发。'), { code: 'outcome_unknown' })
      }
      setEntry(key, null)
      return { outcome: 'created', ticket: created }
    } catch (err) {
      if (!active(key, attempt)) return { outcome: 'interrupted' }
      const error = botErrorMessage(err, actionLabel)
      if (!isUncertainTicketWriteError(err)) {
        setEntry(key, null)
        return { outcome: 'rejected', error: actionLabel === '创建工单' ? '工单创建失败。' : '工单派发失败。' }
      }
      const message = error + MSG_NEED_RECONCILE
      setEntry(key, { ...interrupted(attempt), reason: 'error', message })
      return { outcome: 'uncertain', message }
    }
  }

  async function reconcile(
    scope: TicketSubmissionScope,
    connection: TicketSubmissionConnection | null,
  ): Promise<TicketReconcileResult> {
    if (!connection?.isCurrent() || connection.networkId !== scope.networkId) {
      return { outcome: 'failed', error: MSG_OFFLINE_RECONCILE }
    }
    syncConnection(connection)
    const key = ticketSubmissionScopeKey(scope)
    const current = entries.get(key)
    if (!current || current.kind !== 'uncertain') {
      return { outcome: 'noop' }
    }
    if (current.phase === 'reconciling') {
      return { outcome: 'noop' }
    }

    const attempt = {
      ...current,
      phase: 'reconciling' as const,
    }
    setEntry(key, attempt, connection)
    const { request, networkId } = current
    try {
      const found = await ticketReceipt(connection.rpc, request.target_node, request.call_ref)
      if (!active(key, attempt)) return { outcome: 'interrupted' }
      if (found) {
        setEntry(key, null)
        return { outcome: 'found', ticket: found }
      }
      setEntry(key, {
        kind: 'uncertain', phase: 'ready_to_resubmit', networkId, request,
        reason: 'not_found', message: MSG_NOT_FOUND_RESUBMIT,
        reconciledGeneration: connection.generation,
      }, connection)
      return { outcome: 'not_found' }
    } catch (err) {
      if (!active(key, attempt)) return { outcome: 'interrupted' }
      const message = botErrorMessage(err, '刷新状态') + '暂时查不到结果，请稍后刷新。'
      setEntry(key, {
        kind: 'uncertain', phase: 'needs_reconcile', networkId, request,
        reason: 'reconcile_failed', message,
      })
      return { outcome: 'failed', error: message }
    }
  }

  return {
    getEntry,
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    syncConnection,
    submit,
    reconcile,
  }
}

/** Shared session-scoped store preserving guarded ticket submissions across route navigation and remounts. */
export const ticketSubmissionStore = createTicketSubmissionStore()
