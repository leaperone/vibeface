// Typed models, boundary parsers, and RPC helpers for durable shared Bots.
// All wire payloads use snake_case JSON over the existing rpc(method, params) transport
// and never carry model API keys or external credentials.

import { BOT_AGENTS, targetProblem } from './execution-target.ts'
import { humanError } from './lib/errors.ts'
import { isRecord, messageOf } from './lib/node.ts'
import type { NodeInfo } from './nodes.ts'
import {
  expectTicketSync,
  type RpcCaller,
  type TicketCreateInput,
  type TicketDetail,
  type TicketOutcome,
  type TicketState,
  type TicketSummary,
} from './tickets.ts'

export { BOT_AGENTS }
export type BotAgent = (typeof BOT_AGENTS)[number]

export const BOT_AGENT_LABELS: Record<BotAgent, string> = {
  codex: 'Codex',
  claude: 'Claude Code',
  antigravity: 'Antigravity',
}

export function isBotAgent(value: unknown): value is BotAgent {
  return typeof value === 'string' && (BOT_AGENTS as readonly string[]).includes(value)
}

export interface BotProfile {
  call_ref: string
  bot_id: string
  name: string
  instructions: string
  memory: string
  project: string
  agent: string
  model?: string | null
  target_node?: string | null
  cwd: string
  revision: string
  revision_order: string
  updated_at_ms: number
}

export interface TicketDraft {
  depends_on?: number[]
  title: string
  prompt: string
  cwd: string
  target_node?: string | null
  agent: string
  model?: string | null
}

export type BotProposalState = 'pending' | 'dismissed' | 'dispatching' | 'linked'

export interface BotProposal {
  decision_ref?: string | null
  proposal_id: string
  draft: TicketDraft
  state: BotProposalState
  ticket_id?: string | null
  ticket?: TicketSummary | null
}

export type BotMessageRole = 'user' | 'assistant' | 'error'

export interface BotMessage {
  call_ref?: string | null
  message_id: string
  role: BotMessageRole
  content: string
  created_at_ms: number
  proposals: BotProposal[]
}

export interface BotThread {
  bot: BotProfile
  messages: BotMessage[]
  next_before?: string | null
  pending?: string | null
}

export type BotSendIntent = 'chat' | 'ticket'
export type BotProposalDecision = 'dispatch' | 'dismiss'

export interface BotCreateInput {
  call_ref: string
  name: string
  instructions?: string
  memory?: string
  project?: string
  agent?: string
  model?: string | null
  target_node?: string | null
  cwd?: string
}

export interface BotUpdateInput {
  bot_id: string
  revision: string
  call_ref: string
  name: string
  instructions: string
  memory: string
  project: string
  agent: string
  model?: string | null
  target_node?: string | null
  cwd: string
}

export interface BotGetOptions {
  before?: string
  limit?: number
}

export type BotWork =
  | { kind: 'confirm' | 'dismiss' | 'revise' | 'run_plan'; proposal_id: string; revision: string }
  | { kind: 'cancel'; ticket_id: string; revision: string }
  | { kind: 'automate'; revision: string }

export interface BotSendInput {
  work?: BotWork
  bot_id: string
  content: string
  call_ref: string
  intent?: BotSendIntent
}

export type BotDecideInput =
  | {
      bot_id: string
      proposal_id: string
      call_ref: string
      decision: 'dispatch'
      draft: TicketDraft
    }
  | {
      bot_id: string
      proposal_id: string
      call_ref: string
      decision: 'dismiss'
    }

// Must match Rust vibeface_protocol::validate_id (1-128 ASCII letters, digits, hyphens, dots, underscores; no colon).
const CALL_REF_PATTERN = /^[A-Za-z0-9._-]{1,128}$/

export function validateCallRef(callRef: string): boolean {
  return CALL_REF_PATTERN.test(callRef)
}

const WINDOWS_DRIVE_ABS_PATTERN = /^[A-Za-z]:[\\/]/
const WINDOWS_UNC_ABS_PATTERN = /^\\\\[^\\/\s]+\\[^\\/\s]+/

/** Returns true for POSIX absolute paths (/...) and Windows absolute paths (C:\..., C:/..., \\server\share...). */
export function isAbsoluteCwd(cwd: string): boolean {
  const trimmed = cwd.trim()
  if (!trimmed || /[\0\r\n]/.test(trimmed)) return false
  if (trimmed.startsWith('/')) return true
  if (WINDOWS_DRIVE_ABS_PATTERN.test(trimmed)) return true
  if (WINDOWS_UNC_ABS_PATTERN.test(trimmed)) return true
  return false
}

export function validateAgent(agent: string | null | undefined): string | null {
  const trimmed = agent?.trim() ?? ''
  if (!trimmed) return '请选择执行代理。'
  if (!isBotAgent(trimmed)) {
    return '执行代理仅支持 Codex、Claude Code 或 Antigravity，请重新选择。'
  }
  return null
}

function validateAbsoluteCwd(
  cwd: string | null | undefined,
  options: { allowEmpty?: boolean } = {},
): string | null {
  const trimmed = cwd?.trim() ?? ''
  if (!trimmed) {
    return options.allowEmpty ? null : '请填写执行目录。'
  }
  if (!isAbsoluteCwd(trimmed)) {
    return '执行目录必须是绝对路径（如 /Users/name/repo 或 C:\\work\\repo），不能使用相对路径。'
  }
  return null
}

/** Generate a valid protocol call_ref (UUID v4 when crypto.randomUUID is available). */
export function createCallRef(): string {
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID()
  }
  const bytes = new Uint8Array(16)
  if (typeof globalThis.crypto?.getRandomValues === 'function') {
    globalThis.crypto.getRandomValues(bytes)
  } else {
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Math.floor(Math.random() * 256)
    }
  }
  bytes[6] = (bytes[6] & 0x0f) | 0x40
  bytes[8] = (bytes[8] & 0x3f) | 0x80
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

function requireNonEmptyString(value: unknown, field: string): string {
  if (typeof value !== 'string' || !value.trim()) {
    throw new Error(`Invalid ${field}: expected non-empty string`)
  }
  return value
}

function requireString(value: unknown, field: string): string {
  if (typeof value !== 'string') {
    throw new Error(`Invalid ${field}: expected string`)
  }
  return value
}

function optionalNullableString(value: unknown, field: string): string | null {
  if (value === undefined || value === null) return null
  if (typeof value !== 'string') {
    throw new Error(`Invalid ${field}: expected string or null`)
  }
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : null
}

function requireNumber(value: unknown, field: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new Error(`Invalid ${field}: expected finite number`)
  }
  return value
}

function isTicketState(value: unknown): value is TicketState {
  return value === 'open' || value === 'finished' || value === 'cancelled'
}

function isTicketOutcome(value: unknown): value is TicketOutcome {
  return value === 'completed' || value === 'failed' || value === 'rejected'
}

function parseTicketSummary(value: unknown): TicketSummary {
  if (!isRecord(value)) throw new Error('Invalid ticket summary: expected object')
  const state = value.state
  if (!isTicketState(state)) throw new Error('Invalid ticket summary: invalid state')
  const outcomeRaw = value.outcome
  const outcome = outcomeRaw === undefined || outcomeRaw === null ? null : isTicketOutcome(outcomeRaw) ? outcomeRaw : null
  return {
    ticket_id: requireNonEmptyString(value.ticket_id, 'ticket_id'),
    call_ref: typeof value.call_ref === 'string' ? value.call_ref : '',
    title: requireString(value.title, 'title'),
    target_node: requireString(value.target_node, 'target_node'),
    dispatcher: typeof value.dispatcher === 'string' ? value.dispatcher : '',
    agent: requireString(value.agent, 'agent'),
    model: optionalNullableString(value.model, 'model'),
    cwd: requireString(value.cwd, 'cwd'),
    state,
    outcome,
    failure_reason: typeof value.failure_reason === 'string' ? value.failure_reason : null,
    cancel_reason: typeof value.cancel_reason === 'string' ? value.cancel_reason : null,
    created_at_ms: typeof value.created_at_ms === 'number' && Number.isFinite(value.created_at_ms) ? value.created_at_ms : 0,
    updated_at_ms: typeof value.updated_at_ms === 'number' && Number.isFinite(value.updated_at_ms) ? value.updated_at_ms : 0,
    finished_at_ms:
      value.finished_at_ms === undefined || value.finished_at_ms === null
        ? null
        : requireNumber(value.finished_at_ms, 'finished_at_ms'),
  }
}

export function parseBotProfile(value: unknown): BotProfile {
  if (!isRecord(value)) throw new Error('Invalid bot profile: expected object')
  return {
    bot_id: requireNonEmptyString(value.bot_id, 'bot_id'),
    name: requireNonEmptyString(value.name, 'name'),
    instructions: requireString(value.instructions ?? '', 'instructions'),
    memory: requireString(value.memory ?? '', 'memory'),
    project: requireString(value.project ?? '', 'project'),
    agent: requireNonEmptyString(value.agent, 'agent'),
    model: optionalNullableString(value.model, 'model'),
    target_node: optionalNullableString(value.target_node, 'target_node'),
    cwd: requireString(value.cwd ?? '', 'cwd'),
    call_ref: requireNonEmptyString(value.call_ref, 'call_ref'),
    revision: requireNonEmptyString(value.revision, 'revision'),
    revision_order: requireNonEmptyString(value.revision_order, 'revision_order'),
    updated_at_ms: requireNumber(value.updated_at_ms, 'updated_at_ms'),
  }
}

function parseTicketDraft(value: unknown): TicketDraft {
  if (!isRecord(value)) throw new Error('Invalid ticket draft: expected object')
  return {
    ...(Array.isArray(value.depends_on) && value.depends_on.length ? { depends_on: value.depends_on.map(i => requireNumber(i, 'step')) } : {}),
    title: requireString(value.title ?? '', 'draft.title'),
    prompt: requireString(value.prompt ?? '', 'draft.prompt'),
    cwd: requireString(value.cwd ?? '', 'draft.cwd'),
    target_node: optionalNullableString(value.target_node, 'draft.target_node'),
    agent: requireString(value.agent ?? '', 'draft.agent'),
    model: optionalNullableString(value.model, 'draft.model'),
  }
}

function isProposalState(value: unknown): value is BotProposalState {
  return value === 'pending' || value === 'dismissed' || value === 'dispatching' || value === 'linked'
}

function parseBotProposal(value: unknown): BotProposal {
  if (!isRecord(value)) throw new Error('Invalid bot proposal: expected object')
  if (!isProposalState(value.state)) throw new Error('Invalid bot proposal: invalid state')
  const ticketId = optionalNullableString(value.ticket_id, 'proposal.ticket_id')
  const ticket = value.ticket === undefined || value.ticket === null ? null : parseTicketSummary(value.ticket)
  return {
    decision_ref: optionalNullableString(value.decision_ref, 'decision_ref'),
    proposal_id: requireNonEmptyString(value.proposal_id, 'proposal_id'),
    draft: parseTicketDraft(value.draft),
    state: value.state,
    ticket_id: ticketId,
    ticket,
  }
}

function isMessageRole(value: unknown): value is BotMessageRole {
  return value === 'user' || value === 'assistant' || value === 'error'
}

function parseBotMessage(value: unknown): BotMessage {
  if (!isRecord(value)) throw new Error('Invalid bot message: expected object')
  if (!isMessageRole(value.role)) throw new Error('Invalid bot message: invalid role')
  const rawProposals = value.proposals === undefined ? [] : value.proposals
  if (!Array.isArray(rawProposals)) throw new Error('Invalid bot message: proposals must be array')
  return {
    call_ref: optionalNullableString(value.call_ref, 'call_ref'),
    message_id: requireNonEmptyString(value.message_id, 'message_id'),
    role: value.role,
    content: requireString(value.content ?? '', 'content'),
    created_at_ms: requireNumber(value.created_at_ms, 'created_at_ms'),
    proposals: rawProposals.map(parseBotProposal),
  }
}

export function parseBotThread(value: unknown): BotThread {
  if (!isRecord(value)) throw new Error('Invalid bot thread: expected object')
  if (!Array.isArray(value.messages)) throw new Error('Invalid bot thread: messages must be array')
  return {
    bot: parseBotProfile(value.bot),
    messages: value.messages.map(parseBotMessage),
    next_before: optionalNullableString(value.next_before, 'next_before'),
    pending: optionalNullableString(value.pending, 'pending'),
  }
}

function serializeTicketDraft(draft: TicketDraft): Record<string, unknown> {
  const title = draft.title.trim()
  const prompt = draft.prompt.trim()
  const cwd = draft.cwd.trim()
  const agent = draft.agent.trim()
  if (!title) throw new Error('请填写工单标题。')
  if (!prompt) throw new Error('请填写任务内容。')
  const cwdError = validateAbsoluteCwd(cwd)
  if (cwdError) throw new Error(cwdError)
  const agentError = validateAgent(agent)
  if (agentError) throw new Error(agentError)
  const params: Record<string, unknown> = { title, prompt, cwd, agent }
  if (draft.depends_on?.length) params.depends_on = draft.depends_on
  const targetNode = draft.target_node?.trim()
  if (!targetNode) throw new Error('请选择执行设备。')
  params.target_node = targetNode
  const model = draft.model?.trim()
  if (model) params.model = model
  return params
}

export async function listBots(rpc: RpcCaller): Promise<BotProfile[]> {
  const bots: BotProfile[] = []
  let after = ''
  for (;;) {
    const res = await rpc('bot_list', after ? { after } : {})
    if (!isRecord(res) || !Array.isArray(res.bots)) throw new Error('Invalid bot_list response')
    const page = res.bots.map(parseBotProfile)
    bots.push(...page)
    const next = res.next_after
    if (next == null) break
    if (typeof next !== 'string' || !validateCallRef(next) || next <= after || page.at(-1)?.bot_id !== next) {
      throw new Error('Invalid bot_list cursor')
    }
    after = next
  }
  return bots.sort((a, b) => b.updated_at_ms - a.updated_at_ms || a.bot_id.localeCompare(b.bot_id))
}

// Transport errors (including a definitive refusal) pass through unchanged. Once a write
// returns, an unreadable receipt is not proof that the operation failed.
function parseWriteReceipt<T>(value: unknown, parse: (value: unknown) => T): T {
  try {
    return parse(value)
  } catch {
    throw Object.assign(new Error('设备还没确认这次操作的结果。'), { code: 'outcome_unknown' })
  }
}

export async function createBot(rpc: RpcCaller, input: BotCreateInput): Promise<BotProfile> {
  const callRef = input.call_ref.trim()
  if (!validateCallRef(callRef)) throw new Error('无效的请求编号。')
  const name = input.name.trim()
  if (!name) throw new Error('请填写 Bot 名称。')
  const agent = (input.agent ?? 'codex').trim()
  const agentError = validateAgent(agent)
  if (agentError) throw new Error(agentError)
  const cwd = input.cwd ?? ''
  const cwdError = validateAbsoluteCwd(cwd, { allowEmpty: true })
  if (cwdError) throw new Error(cwdError)

  const params: Record<string, unknown> = {
    call_ref: callRef,
    name,
    agent,
  }
  if (input.instructions !== undefined) params.instructions = input.instructions
  if (input.memory !== undefined) params.memory = input.memory
  if (input.project !== undefined) params.project = input.project
  if (input.cwd !== undefined) params.cwd = cwd.trim()
  const model = input.model?.trim()
  if (model) params.model = model
  const targetNode = input.target_node?.trim()
  if (targetNode) params.target_node = targetNode

  return parseWriteReceipt(await rpc('bot_create', params), parseBotProfile)
}

export async function updateBot(rpc: RpcCaller, input: BotUpdateInput): Promise<BotProfile> {
  const callRef = input.call_ref.trim()
  if (!validateCallRef(callRef)) throw new Error('无效的请求编号。')
  const botId = input.bot_id.trim()
  if (!botId) throw new Error('缺少 Bot 编号。')
  const revision = input.revision.trim()
  if (!revision) throw new Error('缺少当前版本号。')
  const name = input.name.trim()
  if (!name) throw new Error('请填写 Bot 名称。')
  const agent = input.agent.trim()
  const agentError = validateAgent(agent)
  if (agentError) throw new Error(agentError)
  const cwdError = validateAbsoluteCwd(input.cwd, { allowEmpty: true })
  if (cwdError) throw new Error(cwdError)

  const params: Record<string, unknown> = {
    bot_id: botId,
    revision,
    call_ref: callRef,
    name,
    instructions: input.instructions,
    memory: input.memory,
    project: input.project,
    agent,
    cwd: input.cwd.trim(),
  }
  const model = input.model?.trim()
  if (model) params.model = model
  const targetNode = input.target_node?.trim()
  if (targetNode) params.target_node = targetNode

  return parseWriteReceipt(await rpc('bot_update', params), parseBotProfile)
}

export async function getBot(rpc: RpcCaller, botId: string, opts: BotGetOptions = {}): Promise<BotThread> {
  const id = botId.trim()
  if (!id) throw new Error('缺少 Bot 编号。')
  const params: Record<string, unknown> = { bot_id: id }
  if (opts.before) params.before = opts.before
  if (opts.limit !== undefined) params.limit = opts.limit
  return parseBotThread(await rpc('bot_get', params))
}

export async function sendBotMessage(rpc: RpcCaller, input: BotSendInput): Promise<BotThread> {
  const botId = input.bot_id.trim()
  if (!botId) throw new Error('缺少 Bot 编号。')
  const callRef = input.call_ref.trim()
  if (!validateCallRef(callRef)) throw new Error('无效的请求编号。')
  const content = input.content.trim()
  if (!content) throw new Error('先输入消息内容。')
  const params: Record<string, unknown> = {
    bot_id: botId,
    content,
    call_ref: callRef,
  }
  if (input.intent) params.intent = input.intent
  if (input.work) params.work = input.work
  return expectDispatched(parseWriteReceipt(await rpc('bot_send', params), parseBotThread))
}

export async function decideBotProposal(rpc: RpcCaller, input: BotDecideInput): Promise<BotThread> {
  const botId = input.bot_id.trim()
  if (!botId) throw new Error('缺少 Bot 编号。')
  const proposalId = input.proposal_id.trim()
  if (!proposalId) throw new Error('缺少提议编号。')
  const callRef = input.call_ref.trim()
  if (!validateCallRef(callRef)) throw new Error('无效的请求编号。')

  const params: Record<string, unknown> = {
    bot_id: botId,
    proposal_id: proposalId,
    call_ref: callRef,
    decision: input.decision,
  }
  if (input.decision === 'dispatch') {
    params.draft = serializeTicketDraft(input.draft)
  }
  return expectDispatched(parseWriteReceipt(await rpc('bot_decide', params), parseBotThread))
}

function expectDispatched(thread: BotThread): BotThread {
  for (const message of thread.messages) {
    for (const proposal of message.proposals) expectTicketSync(proposal.ticket_id ?? proposal.ticket?.ticket_id)
  }
  return thread
}

// --- Domain helpers shared by Web & Mobile ---

export function isTicketTerminal(ticket: Pick<TicketSummary, 'state'> | null | undefined): boolean {
  return ticket?.state === 'finished' || ticket?.state === 'cancelled'
}

export function ticketStatusBadge(ticket: Pick<TicketSummary, 'state' | 'outcome'>): {
  label: string
  tone: 'info' | 'success' | 'danger' | 'warning' | 'neutral'
} {
  if (ticket.state === 'open') return { label: '进行中', tone: 'info' }
  if (ticket.state === 'cancelled') return { label: '已取消', tone: 'neutral' }
  if (ticket.outcome === 'completed') return { label: '已完成', tone: 'success' }
  if (ticket.outcome === 'rejected') return { label: '已拒绝', tone: 'warning' }
  if (ticket.outcome === 'failed') return { label: '失败', tone: 'danger' }
  return { label: '已结束', tone: 'neutral' }
}

export function proposalAwaitingSync(proposal: BotProposal): boolean {
  if (proposal.state === 'dispatching') return true
  if (proposal.state === 'linked' && Boolean(proposal.ticket_id) && !proposal.ticket) return true
  return false
}

export function proposalHasActiveWork(proposal: BotProposal): boolean {
  if (proposalAwaitingSync(proposal)) return true
  return proposal.state === 'linked' && proposal.ticket?.state === 'open'
}

export function threadHasActiveWork(thread: BotThread | null | undefined): boolean {
  if (!thread) return false
  if (thread.pending) return true
  return thread.messages.some((message) => message.proposals.some(proposalHasActiveWork))
}

export type ResolvedTargetNode =
  | { kind: 'unset' }
  | { kind: 'matched'; node: NodeInfo; label: string }
  | { kind: 'unknown'; deviceId: string; label: string }

/**
 * Resolves a target_node ID strictly against known member nodes without any silent fallback.
 */
export function resolveTargetNode(targetNode: string | null | undefined, nodes: readonly NodeInfo[]): ResolvedTargetNode {
  const id = targetNode?.trim() ?? ''
  if (!id) return { kind: 'unset' }
  const node = nodes.find((item) => item.device_id === id)
  if (node) {
    const name = node.name.trim() || `${node.device_id.slice(0, 10)}…`
    return { kind: 'matched', node, label: name }
  }
  return { kind: 'unknown', deviceId: id, label: `${id.slice(0, 12)}…` }
}

/**
 * Validates a selected target_node against known non-revoked nodes.
 * Rejects unknown and revoked targets with an actionable refresh/reselection message.
 */
export function validateTargetNode(
  targetNode: string | null | undefined,
  nodes: readonly NodeInfo[],
  options: { allowUnset?: boolean } = {},
): { error: string | null; needsNodeRefresh: boolean } {
  const resolved = resolveTargetNode(targetNode, nodes)
  const hasActiveNodes = nodes.some((item) => !item.revoked)
  if (resolved.kind === 'unset') {
    if (options.allowUnset) return { error: null, needsNodeRefresh: false }
    return {
      error: hasActiveNodes
        ? '请先选择目标节点。'
        : '当前没有可选的在线或已知节点，请先刷新节点列表后重新选择。',
      needsNodeRefresh: !hasActiveNodes,
    }
  }
  if (resolved.kind === 'unknown') {
    return {
      error: '所选目标节点不在当前已知节点列表中，请刷新节点列表或重新选择可用节点。',
      needsNodeRefresh: true,
    }
  }
  if (resolved.node.revoked) {
    return {
      error: '所选节点已被移除，请刷新节点列表并改选其他节点。',
      needsNodeRefresh: true,
    }
  }
  return { error: null, needsNodeRefresh: false }
}

/**
 * Validates a ticket draft before dispatch.
 * Enforces known non-revoked target node, authorized agent, and absolute POSIX/Windows cwd.
 */
export function validateDispatchDraft(draft: TicketDraft, nodes: readonly NodeInfo[]): string | null {
  if (!draft.title.trim()) return '请填写工单标题。'
  if (!draft.prompt.trim()) return '请填写任务内容。'
  const targetCheck = validateTargetNode(draft.target_node, nodes)
  if (targetCheck.error) return targetCheck.error
  const agentError = validateAgent(draft.agent)
  if (agentError) return agentError
  const cwdError = validateAbsoluteCwd(draft.cwd)
  if (cwdError) return cwdError
  return targetProblem(draft, nodes)
}

export interface BotFormEditableFields {
  name: string
  instructions: string
  memory: string
  project: string
  agent: string
  model: string
  target_node: string | null
  cwd: string
}

/**
 * Validates Bot profile form inputs before create/update.
 * Target node and cwd may be empty, but when provided must be a known non-revoked node and absolute path.
 */
export function validateBotProfileInput(
  input: Pick<BotFormEditableFields, 'name' | 'agent' | 'target_node' | 'cwd'>,
  nodes: readonly NodeInfo[],
): string | null {
  if (!input.name.trim()) return '请填写 Bot 名称。'
  const agentError = validateAgent(input.agent)
  if (agentError) return agentError
  const targetCheck = validateTargetNode(input.target_node, nodes, { allowUnset: true })
  if (targetCheck.error) return targetCheck.error
  const cwdError = validateAbsoluteCwd(input.cwd, { allowEmpty: true })
  if (cwdError) return cwdError
  return null
}

export interface BotFieldDiff {
  field: keyof BotFormEditableFields
  label: string
  local: string
  remote: string
}

const BOT_FIELD_LABELS: Record<keyof BotFormEditableFields, string> = {
  name: '名称',
  project: '项目背景',
  instructions: '职责与指令',
  memory: '长期记忆',
  agent: '默认执行代理',
  model: '默认模型',
  target_node: '默认目标节点',
  cwd: '默认工作目录',
}

/** Computes changed fields between a local Bot settings form and the latest remote BotProfile. */
export function diffBotFormAgainstProfile(local: BotFormEditableFields, remote: BotProfile): BotFieldDiff[] {
  const fields: Array<keyof BotFormEditableFields> = [
    'name',
    'project',
    'instructions',
    'memory',
    'agent',
    'model',
    'target_node',
    'cwd',
  ]
  const diffs: BotFieldDiff[] = []
  for (const field of fields) {
    const localVal =
      field === 'target_node' || field === 'model'
        ? (local[field] ?? '').trim()
        : field === 'name' || field === 'agent' || field === 'cwd'
          ? local[field].trim()
          : local[field]
    const remoteRaw = remote[field] ?? ''
    const remoteVal =
      field === 'target_node' || field === 'model'
        ? remoteRaw.trim()
        : field === 'name' || field === 'agent' || field === 'cwd'
          ? remoteRaw.trim()
          : remoteRaw
    if (localVal !== remoteVal) {
      diffs.push({
        field,
        label: BOT_FIELD_LABELS[field],
        local: localVal || '（空）',
        remote: remoteVal || '（空）',
      })
    }
  }
  return diffs
}

/** Returns true when a refreshed remote BotProfile reflects an earlier pending bot_update payload. */
export function botProfileMatchesUpdate(remote: BotProfile, pending: BotUpdateInput): boolean {
  return (
    remote.bot_id === pending.bot_id &&
    remote.name.trim() === pending.name.trim() &&
    remote.instructions === pending.instructions &&
    remote.memory === pending.memory &&
    remote.project === pending.project &&
    remote.agent.trim() === pending.agent.trim() &&
    (remote.model?.trim() || null) === (pending.model?.trim() || null) &&
    (remote.target_node?.trim() || null) === (pending.target_node?.trim() || null) &&
    remote.cwd.trim() === pending.cwd.trim()
  )
}

/** Build a manual retry payload for a known terminal ticket with a fresh call_ref. */
export function buildRetryTicketInput(
  source: Pick<TicketDetail, 'title' | 'prompt' | 'cwd' | 'target_node' | 'agent' | 'model' | 'state'>,
  overrides: Partial<Pick<TicketCreateInput, 'title' | 'prompt' | 'cwd' | 'target_node' | 'agent' | 'model'>> = {},
  callRef = createCallRef(),
): TicketCreateInput {
  if (!isTicketTerminal(source)) {
    throw new Error('只有已结束或已取消的工单才能重新派发。')
  }
  if (!validateCallRef(callRef)) {
    throw new Error('无效的请求编号。')
  }
  const title = (overrides.title ?? source.title).trim()
  const prompt = (overrides.prompt ?? source.prompt).trim()
  const cwd = (overrides.cwd ?? source.cwd).trim()
  const targetNode = (overrides.target_node ?? source.target_node).trim()
  const agent = (overrides.agent ?? source.agent).trim()
  const model = (overrides.model !== undefined ? overrides.model : source.model ?? undefined)?.trim()
  if (!title) throw new Error('请填写工单标题。')
  if (!prompt) throw new Error('请填写任务内容。')
  const cwdError = validateAbsoluteCwd(cwd)
  if (cwdError) throw new Error(cwdError)
  if (!targetNode) throw new Error('请先选择目标节点。')
  const agentError = validateAgent(agent)
  if (agentError) throw new Error(agentError)
  return {
    title,
    prompt,
    cwd,
    target_node: targetNode,
    agent,
    ...(model ? { model } : {}),
    call_ref: callRef,
  }
}

/** Friendly Chinese error message for Bot operations without internal jargon. */
export function botErrorMessage(error: unknown, action = '这次操作'): string {
  const raw = error instanceof Error ? error.message : String(error ?? '')
  const code = isRecord(error) ? error.code : undefined
  if (/revision|conflict|stale|outdated/i.test(raw)) {
    return 'Bot 设置已在其他设备更新，请刷新后再保存。'
  }
  if (/proposal.*(not pending|already|decided|closed|dispatched|dismissed)/i.test(raw)) {
    return '这项任务提议已处理，已避免重复派发，请刷新查看最新状态。'
  }
  if (/bot not found|unknown bot/i.test(raw)) {
    return '找不到这个 Bot，可能还在同步。'
  }
  if (/call_ref.*reused|duplicate call_ref/i.test(raw)) {
    return '该请求编号已用于其他内容，未重复提交。'
  }
  return humanError(raw, code, action) || messageOf(error, action)
}

// Sent by Core only when the target was not reached and nothing was created.
const TARGET_UNREACHABLE = '无法连接目标节点，工单未创建。请确认该节点在线后重试。'

/** Copy for a definite refusal to create or dispatch a ticket. */
export function ticketRejectionMessage(error: unknown, fallback = '工单创建失败。'): string {
  const raw = error instanceof Error ? error.message : String(error ?? '')
  return raw === TARGET_UNREACHABLE ? TARGET_UNREACHABLE : fallback
}

/** Detect whether an RPC failure leaves the server write outcome uncertain (network/timeout/disconnect). */
export function isUncertainWriteError(error: unknown): boolean {
  if (isRecord(error) && error.code === 'outcome_unknown') return true
  if (isRecord(error) && error.responded === true) return false
  const raw = error instanceof Error ? error.message : String(error ?? '')
  if (/invalid|required|must be|missing|not pending|revision|conflict|revoked|not found|rejected|denied/i.test(raw)) {
    return false
  }
  return (
    /timed out|timeout|disconnected|closed|unreachable|network|fetch|unknown|切换|断开|没有回应|没有及时回复|结果未知|还没确认结果|结果还没确认/i.test(raw) ||
    !raw.trim()
  )
}
