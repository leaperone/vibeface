import { lanAddrs, validEndpoint, validTarget } from './transport.ts'
import type { ChangedEvent } from './progress.ts'
import { failureKinds, humanError, type FailureKind } from './errors.ts'

/**
 * How this device reaches a Node: through a Gateway's web address, over the cookie-bound local page of the computer
 * it runs on, or straight to it on this LAN (the app only) at the `ip:port` it was last seen at. A `lan` entry with
 * `relay` is the app's native dial across networks: public addresses, hole punching, or the relay the grant opens.
 * The grant is never stored.
 */
export type ConnectionEntry =
  | { kind: 'gateway'; address: string; device_id: string }
  | { kind: 'local'; address: string; device_id: string }
  | { kind: 'lan'; addrs: string[]; device_id: string; relay?: RelayGrant }
/** What `relay_grant` answered: the relay to use and the token that lets this app through it. */
export type RelayGrant = { url: string | null; token: string | null }
export type PublicIdentity = { deviceId: string }
/** A Web entry forwards a session to any Node in the network, so a manager reaches another computer through the one it is on. */
export const throughEntry = (via: ConnectionEntry, deviceId: string): ConnectionEntry | undefined =>
  via.kind === 'gateway' ? { kind: 'gateway', address: via.address, device_id: deviceId } : undefined
export type ClientPrincipal = { network_id: string; device_id: string; epoch: number } & ({ source: 'membership'; can_manage: boolean } | { source: 'local_session'; can_manage: false })
export type EntryInfo = { device_id: string; name: string; version: string; initialized: boolean; network_id: string | null; connection_entry?: ConnectionEntry }
export type ReadyConnection = {
  readonly generation: number
  entry: ConnectionEntry
  principal: ClientPrincipal
  info: EntryInfo
  request(method: string, params?: Record<string, unknown>): Promise<unknown>
  rpc(method: string, params?: Record<string, unknown>): Promise<unknown>
  subscribe(listener: (event: ChangedEvent) => void): () => void
  isCurrent(): boolean
  /** The entry has not yet seen everything this page showed; keep what is on screen meanwhile. */
  catchingUp?(): boolean
  /**
   * How the Node resumed this session's subscription: `events` or `none` means it pushes everything after what this
   * device saw, so what the previous session read on the same entry stays valid; `resync` needs a full read.
   */
  replay?: Replay
}
export type Replay = 'events' | 'resync' | 'none'
export const parseReplay = (value: unknown): Replay => value === 'events' || value === 'none' ? value : 'resync'
export type Member = { device_id: string; kind: 'node' | 'client'; name: string; manage: boolean }
type Revocation = { device_id: string; cutoff_seq: number; cutoff_hash: string | null }
/** A recovery that replaces the directory once `effective_at_ms` passes, unless a manager of this one stops it. */
export type PendingRecovery = { checkpoint: string; effective_at_ms: number; members: Member[] }
export type MembershipView = { network_id: string; epoch: number; recovery_key: string; heads: string[]; members: Member[]; revoked: Revocation[]; attesters: string[]; pending: PendingRecovery | null; stopped: string[] }
type JoinStatus = 'pending' | 'confirming' | 'joined' | 'rejected' | 'withdrawn' | 'expired'
/** One join request as the entry Node stores it; `code` is filled in once both nonces are known. */
export type JoinRequest = {
  join_id: string; status: JoinStatus; network_id: string; invite_id: string; device_id: string; kind: 'node' | 'client'; name: string; commit: string
  admin_id: string | null; admin_name?: string; admin_nonce: string | null; joiner_nonce: string | null; reason: string | null; expires_at_ms: number; code?: string
}
export type LocalSetup = { kind: 'uninitialized'; entry: ConnectionEntry; capability: string } | { kind: 'initialized'; entry: ConnectionEntry; removed: boolean; local_launch?: { url: string; device_id: string; token: string } }
export type BackupPolicy = { automatic: boolean; candidates: { provider: ProviderId; model: string; reasoning_effort: string | null }[] }
export type ManagerSettings = { provider: ProviderId; workspace: string; model: string; reasoning_effort: string | null; backup: BackupPolicy }
export type NodeSettings = { roots: string[]; manager: ManagerSettings | null }
export type ProviderId = 'codex' | 'cursor' | 'claude' | 'pi' | 'opencode' | 'antigravity'
export const providerNames: Record<ProviderId, string> = { codex: 'Codex', cursor: 'Cursor', claude: 'Claude Code', pi: 'pi', opencode: 'opencode', antigravity: 'Antigravity' }
export const localProviderIds = ['codex', 'claude', 'cursor', 'antigravity'] as const satisfies readonly ProviderId[]
const authenticationSources = ['environment', 'imported_cli_login', 'private_login', 'local_cli_login', 'system_server', 'provider_default'] as const
export const authenticationSourceLabels: Record<typeof authenticationSources[number], string> = {
  environment: '使用已配置的环境变量认证', imported_cli_login: '已复用本机 CLI 登录',
  private_login: '使用节点独立登录', local_cli_login: '使用本机 CLI 登录', system_server: '使用外部 Codex 服务登录', provider_default: '使用程序默认认证',
}
type ProviderRole = 'agent' | 'execution'
export type ProviderIssue = { code: 'bin_missing'; path: string } | { code: 'env_missing'; name: string } | { code: 'launch_failed'; detail: string } | { code: 'config_invalid' }
  | { code: 'app_server_not_found' } | { code: 'app_server_unreachable'; detail: string } | { code: 'workspace_missing'; path: string }
/** The Codex App Server as the device sees it, live or from a fresh handshake. */
export type AppServerLink = { state: 'off' } | { state: 'starting' } | { state: 'connected'; socket: string; user_agent: string }
  | { state: 'not_found'; candidates: string[] } | { state: 'handshake_failed'; socket: string; reason: string } | { state: 'launch_failed'; reason: string }
export type AppServerMode = 'system' | 'spawn'
/** A private settings edit on the connected computer; local completion never enables a use. */
export type ProviderChange = {
  provider: ProviderId; bot?: boolean; execution?: boolean; execution_model?: string; bin?: string
  env?: Record<string, string | null>; app_server?: { mode: AppServerMode; socket: string | null }; connect_local?: boolean
  /** opencode only. `null` removes the endpoint and its token; `api_key` omitted keeps the stored token, `null` deletes it. */
  opencode_endpoint?: { protocol: EndpointProtocol; base_url: string; models: string[]; api_key?: string | null } | null
  /** Pi's Node-owned compatible model service. */
  pi_endpoint?: { protocol: EndpointProtocol; base_url: string; models: string[]; api_key?: string | null } | null
}
const endpointProtocols = ['openai_compatible', 'anthropic', 'openai'] as const
export type EndpointProtocol = typeof endpointProtocols[number]
export const endpointProtocolLabels: Record<EndpointProtocol, string> = {
  openai_compatible: 'OpenAI 兼容',
  anthropic: 'Anthropic',
  openai: 'OpenAI',
}
/** Split an OpenCode model list: commas, Chinese commas, or newlines, trimmed and de-duplicated. */
export function parseEndpointModelLines(modelText: string): string[] {
  return [...new Set(modelText.split(/[,，\n]/).map((model) => model.trim()).filter(Boolean))]
}
/** opencode's custom model service; its models run as `custom/<model>`. The token never comes back, only whether one is stored. */
export type ProviderEndpoint = { protocol: EndpointProtocol; base_url: string; models: string[]; has_api_key: boolean }
export function canSetProviderEnvironment(provider: ProviderId, name: string): boolean {
  return provider !== 'cursor' || !['CURSOR_API_KEY', 'CURSOR_AUTH_TOKEN', 'AGENT_CLI_CREDENTIAL_STORE'].includes(name)
}
/** `socket` is required when enabling a system App Server connection. */
export type AppServer = { mode: AppServerMode; socket: string | null; link: AppServerLink }
export type ProviderObservation = {
  status: 'confirmed' | 'rejected' | 'unknown'
  evidence: 'binary_discovery' | 'launch_prerequisites' | 'app_server_handshake' | 'app_server_starting' | 'app_server_unavailable' | 'managed_launch_failed' | 'configuration_invalid' | 'authentication_not_observed' | 'model_catalog_not_observed' | 'readiness_not_observed' | 'prerequisites_rejected' | 'provider_probe'
}
export type ProviderObservations = Record<'installed' | 'launchable' | 'authenticated' | 'model_known' | 'ready', ProviderObservation>
export const providerObservationLabels: Record<string, string> = { installed: '程序安装', launchable: '程序启动', authenticated: '认证状态', model_known: '模型可用性', ready: '完整可用性' }
export const providerObservationStates: Record<ProviderObservation['status'], string> = { confirmed: '已确认', rejected: '未满足', unknown: '未验证' }
/**
 * One local provider of the connected Node. `roles` is what it runs now: `agent` while the bot
 * runs on it, `execution` while it executes tasks; `off` means it runs nothing.
 * Variable values never come back, only whether each is set.
 */
export type ProviderStatus = {
  provider: ProviderId; roles: ProviderRole[]; supports: ProviderRole[]; bin: string; app_server: AppServer | null
  execution_model: string; execution_readiness: ProviderReadiness
  setup: { directory: string | null; command: string } | null
  authentication_source: typeof authenticationSources[number]
  /** Whether its program is on that device. */
  installed: boolean
  /** Codex only: the Codex folder and the sessions folder the device uses. */
  home: string | null; sessions: string | null
  env: { name: string; set: boolean; inherited: boolean; required: boolean }[]
  state: 'ready' | 'unverified' | 'needs_setup' | 'starting' | 'off'; issues: ProviderIssue[]
  readiness: ProviderReadiness
  probe: { provider: ProviderId; config_id: string; checked_at_ms: number | null; launch: { state: 'unchecked' | 'starting' | 'launchable' } | { state: 'failed'; issue: ProbeIssue }; authentication: 'unverified' | 'authenticated' | 'not_required' | 'sign_in_required'; catalog: ModelCatalog; version: string | null }
  observed: ProviderObservations
  /** opencode only; always `null` for the other providers. */
  endpoint: ProviderEndpoint | null
}
export type NodeSettingsResponse = {
  settings: NodeSettings
  defaults: Pick<ManagerSettings, 'workspace'>
  readiness: { manager: ProviderReadiness | null }
  providers: ProviderStatus[]
  /** How Settings shows each path under the home folder (`~/…`); edits still use the full path. */
  display_paths: Record<string, string>
  /** Usual project folders on that device not yet among its folders, offered with one click. */
  suggested_roots: string[]
}

export function record(value: unknown, label = '设备响应'): Record<string, unknown> {
  if (!isRecord(value)) throw new Error(`${label}格式无效。`)
  return value
}
export function isRecord(value: unknown): value is Record<string, unknown> { return value !== null && typeof value === 'object' && !Array.isArray(value) }
export function isText(value: unknown): value is string { return typeof value === 'string' }
export function isSafeInteger(value: unknown): value is number { return typeof value === 'number' && Number.isSafeInteger(value) }
export function text(value: unknown, label = '文本'): string {
  if (!isText(value) || !value) throw new Error(`${label}缺失或格式无效。`)
  return value
}
export function boolean(value: unknown, error = '设备返回的状态格式无效。'): boolean { if (typeof value !== 'boolean') throw new Error(error); return value }
function integer(value: unknown): number { if (!isSafeInteger(value) || value < 1) throw new Error('设备返回的编号或版本无效。'); return value }
function strings(value: unknown): string[] { return array(value).map(item => text(item)) }
export function array(value: unknown, error = '设备返回的列表格式无效。'): unknown[] { if (!Array.isArray(value)) throw new Error(error); return value }
/** An entry as Nodes send it and this device stores it: `{address, device_id}`, plus `local: true` for a local page, or `{device_id, addrs}` on the LAN. */
export function parseEntry(value: unknown): ConnectionEntry {
  const v = record(value, '访问地址')
  const device_id = validTarget(v.device_id)
  if (v.address === undefined) {
    const addrs = lanAddrs(v.addrs)
    if (!addrs.length) throw new Error('访问地址缺失或格式无效。')
    return { kind: 'lan', addrs, device_id }
  }
  const address = validEndpoint(text(v.address))
  if (v.local !== true) return { kind: 'gateway', address, device_id }
  if (address !== (globalThis as { location?: { origin: string } }).location?.origin) throw new Error('本机打开时只能连这个节点。')
  return { kind: 'local', address, device_id }
}
export const entryJson = (entry: ConnectionEntry) => entry.kind === 'lan' ? { device_id: entry.device_id, addrs: entry.addrs }
  : { address: entry.address, device_id: entry.device_id, ...entry.kind === 'local' ? { local: true } : {} }
/** Where `entry` goes, as people read it: its web address, or on the LAN the `ip:port` it was last reached at. */
export const entryAddress = (entry: ConnectionEntry) => entry.kind === 'lan' ? entry.addrs[0] : entry.address
/** One key per way in; a Node has one LAN entry, whose addresses change. */
export const entryKey = (entry: ConnectionEntry) => entry.kind === 'lan' ? `lan:${entry.device_id}` : `${entry.address}:${entry.device_id}:${entry.kind === 'local'}`
export function parseInfo(value: unknown): EntryInfo {
  const v = record(value)
  const initialized = boolean(v.initialized)
  return {
    device_id: validTarget(v.device_id), name: text(v.name), version: text(v.version), initialized,
    network_id: v.network_id === null ? null : validTarget(v.network_id),
    ...(v.connection_entry === undefined ? {} : { connection_entry: parseEntry(v.connection_entry) }),
  }
}
export function parseMember(value: unknown): Member {
  const v = record(value)
  if (v.kind !== 'node' && v.kind !== 'client') throw new Error('设备类型无效。')
  const member: Member = { device_id: validTarget(v.device_id), kind: v.kind, name: text(v.name), manage: boolean(v.manage) }
  if (member.kind === 'node' && member.manage) throw new Error('设备权限无效。')
  return member
}
function cutoff(value: unknown): number { if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) throw new Error('撤销记录无效。'); return value }
export function parseView(value: unknown): MembershipView {
  const v = record(value)
  return {
    network_id: validTarget(v.network_id), epoch: integer(v.epoch), recovery_key: validTarget(v.recovery_key), heads: strings(v.heads), members: array(v.members).map(parseMember),
    revoked: array(v.revoked).map(item => { const r = record(item); return { device_id: validTarget(r.device_id), cutoff_seq: cutoff(r.cutoff_seq), cutoff_hash: r.cutoff_hash === null ? null : text(r.cutoff_hash) } }),
    attesters: strings(v.attesters),
    pending: v.pending === null ? null : (({ checkpoint, effective_at_ms, members }) => ({ checkpoint: text(checkpoint), effective_at_ms: integer(effective_at_ms), members: array(members).map(parseMember) }))(record(v.pending)),
    stopped: strings(v.stopped),
  }
}
/** The Node's clock in an answer that carries one. */
export const nodeNow = (answer: Record<string, unknown>) => typeof answer.now_ms === 'number' ? answer.now_ms : undefined
export function parsePrincipal(value: unknown): ClientPrincipal {
  const v = record(value)
  const principal = { network_id: validTarget(v.network_id), device_id: validTarget(v.device_id), epoch: integer(v.epoch) }
  if (v.source === 'local_session') {
    if (v.can_manage !== false) throw new Error('本机会话不能取得设备管理权限。')
    return { ...principal, source: 'local_session', can_manage: false }
  }
  if (v.source !== 'membership') throw new Error('设备返回的身份信息认不出来。')
  return { ...principal, source: 'membership', can_manage: boolean(v.can_manage) }
}
const hex32 = (value: unknown) => value === null || value === undefined ? null : validTarget(value)
export function parseJoinRequest(value: unknown): JoinRequest {
  const v = record(value, '加入请求')
  if (!['pending', 'confirming', 'joined', 'rejected', 'withdrawn', 'expired'].includes(v.status as string)) throw new Error('加入状态无效。')
  if (v.kind !== 'node' && v.kind !== 'client') throw new Error('设备类型无效。')
  if (typeof v.invite_id !== 'string' || !/^[a-f0-9]{32}$/.test(v.invite_id)) throw new Error('加入请求无效。')
  return {
    join_id: text(v.join_id), status: v.status as JoinStatus, network_id: validTarget(v.network_id), invite_id: v.invite_id, device_id: validTarget(v.device_id),
    kind: v.kind, name: text(v.name), commit: validTarget(v.commit), admin_id: hex32(v.admin_id), admin_nonce: hex32(v.admin_nonce), joiner_nonce: hex32(v.joiner_nonce),
    reason: typeof v.reason === 'string' ? v.reason : null, expires_at_ms: integer(v.expires_at_ms),
    ...(typeof v.admin_name === 'string' ? { admin_name: v.admin_name } : {}),
  }
}
export function parseLocalSetup(value: unknown, origin: string): LocalSetup {
  const v = record(value, '本机设置')
  let setup: LocalSetup
  if (v.kind === 'uninitialized') {
    const invitation = record(v.invitation, '本机初始化')
    setup = { kind: 'uninitialized', entry: parseEntry({ address: invitation.url, device_id: invitation.device_id }), capability: validTarget(invitation.capability) }
  } else if (v.kind === 'initialized') {
    const entry = parseEntry(v.entry)
    setup = { kind: 'initialized', entry, removed: boolean(v.removed) }
    if (v.local_launch !== undefined) {
      const launch = record(v.local_launch), url = new URL(text(launch.url)), device_id = validTarget(launch.device_id), token = text(launch.token)
      if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !url.port || url.username || url.password || url.pathname !== '/' || url.search || url.hash || device_id !== entry.device_id || !/^[a-f0-9]{64}$/.test(token)) throw new Error('本机链接和这个节点对不上。')
      setup.local_launch = { url: url.origin, device_id, token }
    }
  }
  else throw new Error('本机设置状态无效。')
  if (setup.entry.kind !== 'gateway' || setup.entry.address !== origin) throw new Error('本机设置和当前页面对不上。')
  return setup
}
/** The usual project folders the device found, each named as Settings shows paths, for adding with one tap. */
export function folderSuggestions(response: NodeSettingsResponse): { path: string; label: string }[] {
  return response.suggested_roots.filter((path) => !response.settings.roots.includes(path)).map((path) => ({ path, label: response.display_paths[path] ?? path }))
}

/**
 * Turning a bot on. On a device not set up yet (no bot, no tasks, no folders) it also runs its tasks, so the first work
 * request does not stop at a switch; once someone has set it up, their choice stands.
 */
export function botOnChange(response: NodeSettingsResponse, provider: ProviderStatus): { bot: true; execution?: true } {
  const first = response.settings.manager === null && !response.settings.roots.length && !response.providers.some((item) => item.roles.includes('execution'))
  return first && provider.supports.includes('execution') ? { bot: true, execution: true } : { bot: true }
}

/**
 * An unused program with prerequisites present can be tried; authentication and model availability remain unverified.
 * A used provider keeps the state the device reports.
 */
export type Availability = Exclude<ProviderStatus['state'], 'off'> | 'missing'
export function summaryReadiness(item: Pick<ProviderStatus, 'roles' | 'readiness' | 'execution_readiness'>): ProviderReadiness {
  return item.roles.includes('execution') && !item.roles.includes('agent') ? item.execution_readiness : item.readiness
}
export function availability(item: Pick<ProviderStatus, 'app_server' | 'state' | 'installed' | 'env'> | Pick<ProviderStatus, 'app_server' | 'installed' | 'roles' | 'readiness' | 'execution_readiness'>): Availability {
  const launches = item.app_server?.mode !== 'system'
  if ('roles' in item) return !launches || item.installed ? summaryReadiness(item).state : 'missing'
  if (item.state !== 'off') return item.state
  if (!launches) return 'unverified'
  if (!item.installed) return 'missing'
  if (item.env.some((row) => row.required && !row.set && !row.inherited)) return 'needs_setup'
  return 'unverified'
}

/** Providers in use, installed, or configured to connect to an external App Server get a row; others fold away. */
export function providerGroups(providers: readonly ProviderStatus[]): { shown: ProviderStatus[]; folded: ProviderStatus[] } {
  const shown = providers.filter((item) => item.installed || item.roles.length > 0 || item.app_server?.mode === 'system' || item.endpoint !== null)
  return { shown, folded: providers.filter((item) => !shown.includes(item)) }
}

/** True when the device uses split Bot/Execution tools, multiple execution tools, or backup models. */
export function usesMultiToolMode(response: Pick<NodeSettingsResponse, 'settings' | 'providers'>): boolean {
  const manager = response.settings.manager
  const execution = response.providers.filter((item) => item.roles.includes('execution'))
  if (manager && manager.backup.candidates.length > 0) return true
  if (execution.length > 1) return true
  if (!manager) return execution.length > 0
  const managerProvider = response.providers.find((item) => item.provider === manager.provider)
  const expectsExecution = managerProvider?.supports.includes('execution') ?? true
  return expectsExecution ? execution.length !== 1 || execution[0].provider !== manager.provider : execution.length > 0
}

const keyServices: Record<string, string> = { OPENAI_API_KEY: 'OpenAI', ANTHROPIC_API_KEY: 'Anthropic', GEMINI_API_KEY: 'Gemini', PI_ENDPOINT_API_KEY: 'Pi 模型服务' }
/** A required key variable named after its service when recognized. */
export const providerKeyName = (name: string) => keyServices[name] ? `${keyServices[name]} 密钥` : name

const effortLabels: Record<string, string> = { none: '关闭', off: '关闭', minimal: '极简', low: '低', medium: '中', high: '高', xhigh: '很高', max: '最高' }
/** Human-readable label for a reasoning effort level. */
export const effortLabel = (effort: string | null) => !effort ? '自动' : effortLabels[effort] ?? effort

export function providerIssueText(provider: ProviderId, issue: ProviderIssue, subject: 'computer' | 'node' = 'computer'): string {
  const name = providerNames[provider]
  const where = subject === 'node' ? '这个节点' : '这台电脑'
  switch (issue.code) {
    case 'bin_missing': return `找不到 ${name} 程序`
    case 'env_missing': return `缺少 ${providerKeyName(issue.name)}`
    case 'launch_failed': return `${name} 没能启动`
    case 'config_invalid': return `${name} 的配置文件读不了`
    case 'app_server_not_found': return `没找到${where}上运行的 Codex`
    case 'app_server_unreachable': return `连不上${where}上的 Codex`
    case 'workspace_missing': return 'Bot 运行目录不存在'
  }
}

/** The first actionable setup issue for a provider, skipping environment keys that the provider forbids setting. */
export function providerPrimaryIssue(item: ProviderStatus): ProviderIssue | undefined {
  if (item.state === 'needs_setup') {
    const reported = item.issues.find((issue) => issue.code !== 'env_missing' || canSetProviderEnvironment(item.provider, issue.name))
    if (reported) return reported
  }
  const launches = item.app_server?.mode !== 'system'
  if (launches && !item.installed) return { code: 'bin_missing', path: item.bin }
  const missingKey = launches ? item.env.find((row) => row.required && !row.set && !row.inherited && canSetProviderEnvironment(item.provider, row.name)) : undefined
  if (missingKey) return { code: 'env_missing', name: missingKey.name }
  return undefined
}

export const providerNeedsLogin = (item: ProviderStatus) => Boolean(item.setup && item.probe.authentication === 'sign_in_required')

/** One concise 2–3 char status badge and optional short detail for a provider row. */
export function providerStatusSummary(item: ProviderStatus, subject: 'computer' | 'node' = 'computer'): { state: Availability; label: string; detail: string | null } {
  const state = availability(item)
  const issue = providerPrimaryIssue(item)
  if (state === 'ready') return { state, label: '就绪', detail: null }
  if (state === 'starting') return { state, label: '启动中', detail: '等待服务启动' }
  if (state === 'missing') return { state, label: '未安装', detail: null }
  if (state === 'needs_setup') {
    if (issue?.code === 'env_missing') return { state, label: '缺密钥', detail: providerIssueText(item.provider, issue, subject) }
    if (providerNeedsLogin(item)) return { state, label: '需登录', detail: item.provider === 'cursor' ? '需登录 Cursor 订阅' : `需登录 ${providerNames[item.provider]}` }
    if (issue) return { state, label: '需配置', detail: providerIssueText(item.provider, issue, subject) }
    const readiness = summaryReadiness(item)
    return { state, label: '需配置', detail: 'issue' in readiness ? probeIssueText(item.provider, readiness.issue) : null }
  }
  return { state, label: '可用', detail: null }
}

/** State-driven single row action (OpenBot pattern): surfaces the one action that unblocks this provider. */
export function providerRowAction(item: ProviderStatus): { kind: 'key' | 'login' | 'spawn' | 'config'; label: string } {
  const issue = providerPrimaryIssue(item)
  if (issue?.code === 'env_missing') return { kind: 'key', label: '填密钥' }
  if (providerNeedsLogin(item)) return { kind: 'login', label: '登录' }
  if ((issue?.code === 'app_server_not_found' || issue?.code === 'app_server_unreachable') && item.app_server?.mode === 'system') {
    return { kind: 'spawn', label: '改用内置' }
  }
  return { kind: 'config', label: '配置' }
}

/** High-level summary of a node's Bot and Execution configuration for device overview cards. */
export function nodeAiOverview(response: NodeSettingsResponse, subject: 'computer' | 'node' = 'computer') {
  const manager = response.settings.manager
  const primary = manager ? response.providers.find((item) => item.provider === manager.provider) ?? null : null
  const executionProviders = response.providers.filter((item) => item.roles.includes('execution'))
  const multiTool = usesMultiToolMode(response)
  const backupCount = manager?.backup.candidates.length ?? 0
  const activeProviders = response.providers.filter((item) => item.roles.length > 0)
  const problemProvider = activeProviders.find((item) => {
    const state = availability(item)
    return state === 'needs_setup' || state === 'missing'
  }) ?? null
  const problem = problemProvider
    ? providerStatusSummary(problemProvider, subject).detail ?? `找不到 ${providerNames[problemProvider.provider]} 程序`
    : null
  return { primary, executionProviders, multiTool, backupCount, folderCount: response.settings.roots.length, installedCount: response.providers.filter((item) => item.installed).length, problem }
}

export function parseNodeSettings(value: unknown): NodeSettingsResponse {
  const v = record(value, '设备设置'), settings = record(v.settings), defaults = record(v.defaults), readiness = record(v.readiness)
  let manager: ManagerSettings | null = null
  if (settings.manager !== null) {
    const m = record(settings.manager)
    if (typeof m.model !== 'string') throw new Error('Bot 设置格式不对。')
    manager = { provider: oneOf(m.provider, providerIds), workspace: text(m.workspace), model: m.model, reasoning_effort: m.reasoning_effort === null ? null : text(m.reasoning_effort), backup: parseBackupPolicy(m.backup) }
  }
  return {
    settings: { roots: strings(settings.roots), manager },
    defaults: { workspace: text(defaults.workspace) },
    readiness: { manager: readiness.manager === null ? null : parseProviderReadiness(readiness.manager) },
    providers: array(v.providers).map(parseProvider),
    display_paths: Object.fromEntries(Object.entries(record(v.display_paths)).map(([path, shown]) => [path, text(shown)])),
    suggested_roots: strings(v.suggested_roots),
  }
}
const relayStates = ['off', 'checking', 'announced', 'unreachable'] as const
/** This Node's open relay for other people's devices; `announced` once a neighbour reached it from outside. */
export type RelaySettings = {
  volunteer: boolean; url: string | null; listen: string | null; rate: number; max_clients: number; max_clients_per_ip: number
  status: typeof relayStates[number]; error: string | null
}
/** `share_link`: this Node's node link, `vibeface://node/<device-id>?addr=…&relay=…`, which another Node takes as its bootstrap. */
export function parseShareLink(value: unknown): string {
  const link = text(record(value, '节点链接').link)
  if (!/^vibeface:\/\/node\/[0-9a-f]{64}(\?\S*)?$/.test(link)) throw new Error('节点链接格式无效。')
  return link
}
/** The limits `configure_relay` applies when turned on without them: bytes per second per connection, connections, connections per IP. */
export const relayDefaults = { rate: 16384, max_clients: 128, max_clients_per_ip: 8 } as const
export function parseRelaySettings(value: unknown): RelaySettings {
  const v = record(value, '转发设置'), status = relayStates.find(state => state === v.status)
  const count = (input: unknown) => { if (typeof input !== 'number' || !Number.isSafeInteger(input) || input < 0) throw new Error('转发设置格式无效。'); return input }
  const optional = (input: unknown) => input === null ? null : text(input)
  if (!status) throw new Error('转发设置格式无效。')
  return {
    volunteer: boolean(v.volunteer), url: optional(v.url), listen: optional(v.listen),
    rate: count(v.rate), max_clients: count(v.max_clients), max_clients_per_ip: count(v.max_clients_per_ip),
    status, error: optional(v.error),
  }
}
export const providerIds: readonly ProviderId[] = ['codex', 'cursor', 'claude', 'pi', 'opencode', 'antigravity']
/** A provider named by a peer's capabilities, or null when it names none this client knows. */
export const asProvider = (value: unknown): ProviderId | null => providerIds.includes(value as ProviderId) ? value as ProviderId : null
const providerRoles: ProviderRole[] = ['agent', 'execution']
const providerStates: ProviderStatus['state'][] = ['ready', 'unverified', 'needs_setup', 'starting', 'off']
const observationEvidence: ProviderObservation['evidence'][] = ['binary_discovery', 'launch_prerequisites', 'app_server_handshake', 'app_server_starting', 'app_server_unavailable', 'managed_launch_failed', 'configuration_invalid', 'authentication_not_observed', 'model_catalog_not_observed', 'readiness_not_observed', 'prerequisites_rejected', 'provider_probe']
function oneOf<T extends string>(value: unknown, options: readonly T[]): T {
  if (!options.includes(value as T)) throw new Error('AI 状态格式不对。')
  return value as T
}
function parseIssue(value: unknown): ProviderIssue {
  const v = record(value)
  switch (v.code) {
    case 'bin_missing': return { code: v.code, path: text(v.path) }
    case 'env_missing': return { code: v.code, name: text(v.name) }
    case 'launch_failed': return { code: v.code, detail: text(v.detail) }
    case 'config_invalid': return { code: v.code }
    case 'app_server_not_found': return { code: v.code }
    case 'app_server_unreachable': return { code: v.code, detail: text(v.detail) }
    case 'workspace_missing': return { code: v.code, path: text(v.path) }
    default: throw new Error('AI 状态格式不对。')
  }
}
const probeCodes = ['not_installed', 'config_invalid', 'missing_credential', 'launch_unverified', 'launch_failed', 'sign_in_required', 'authentication_unverified', 'catalog_unavailable', 'model_unverified', 'model_unavailable'] as const
export type ProbeCode = typeof probeCodes[number]
export type ProbeIssue = { stage: 'install' | 'launch' | 'authentication' | 'model_list'; code: ProbeCode; kind?: FailureKind; safe_error?: string }
export type ProviderReadiness = { state: 'ready' | 'starting' } | { state: 'unverified' | 'needs_setup'; issue: ProbeIssue }
export type ModelEffort = { state: 'unknown' | 'provider_controlled' } | { state: 'selectable'; options: string[]; default: string | null }
export type ModelChoice = { id: string; name: string; default: boolean; effort: ModelEffort }
export type ModelCatalog = { state: 'unavailable'; reason: ProbeCode } | { state: 'available'; models: ModelChoice[]; coverage: 'partial' | 'complete' | 'account_available' }
function parseProbeIssue(value: unknown): ProbeIssue {
  const v = record(value, '检查原因')
  return { stage: oneOf(v.stage, ['install', 'launch', 'authentication', 'model_list']), code: oneOf(v.code, probeCodes), ...(v.kind == null ? {} : { kind: oneOf(v.kind, failureKinds) }), ...(v.safe_error == null ? {} : { safe_error: text(v.safe_error) }) }
}
export function parseProviderReadiness(value: unknown): ProviderReadiness {
  const v = record(value, 'AI 检查结果')
  if (v.state === 'ready' || v.state === 'starting') return { state: v.state }
  return { state: oneOf(v.state, ['unverified', 'needs_setup']), issue: parseProbeIssue(v.issue) }
}
export function parseProviderModels(value: unknown): ModelCatalog {
  const v = record(value, '模型列表')
  if (v.state === 'unavailable') return { state: v.state, reason: oneOf(v.reason, probeCodes) }
  if (v.state !== 'available') throw new Error('模型列表状态无效。')
  const models = array(v.models).map((item): ModelChoice => {
    const model = record(item, '模型'), effort = record(model.effort)
    return { id: text(model.id), name: text(model.name), default: boolean(model.default), effort: effort.state === 'selectable'
      ? { state: effort.state, options: strings(effort.options), default: effort.default === null ? null : text(effort.default) }
      : { state: oneOf(effort.state, ['unknown', 'provider_controlled']) } }
  })
  return { state: v.state, models, coverage: oneOf(v.coverage, ['partial', 'complete', 'account_available']) }
}
export const modelTyped = (model: string, models: ModelChoice[] | null) => Boolean(model) && !models?.some((choice) => choice.id === model)
export function parseBackupPolicy(value: unknown): BackupPolicy {
  const policy = record(value, '备用策略')
  const candidates = array(policy.candidates).map((value) => {
    const candidate = record(value)
    return { provider: oneOf(candidate.provider, providerIds), model: text(candidate.model), reasoning_effort: candidate.reasoning_effort === null ? null : text(candidate.reasoning_effort) }
  })
  const automatic = boolean(policy.automatic)
  if (candidates.length > 5 || new Set(candidates.map((item) => `${item.provider}:${item.model}`)).size !== candidates.length || automatic && !candidates.length) throw new Error('备用策略需要 1 至 5 个不同的模型。')
  return { automatic, candidates }
}
export function effortOptions(provider: ProviderId): string[] {
  switch (provider) {
    case 'codex': return ['none', 'minimal', 'low', 'medium', 'high', 'xhigh']
    case 'claude': return ['low', 'medium', 'high', 'max']
    case 'pi': return ['off', 'minimal', 'low', 'medium', 'high', 'xhigh']
    case 'antigravity': return ['low', 'medium', 'high', 'xhigh', 'max']
    case 'cursor': case 'opencode': return []
  }
}
export function probeIssueText(provider: ProviderId, issue: ProbeIssue): string {
  const name = providerNames[provider]
  const messages: Record<ProbeCode, string> = {
    not_installed: `找不到 ${name} 程序，请在运行设备安装或检查路径`, config_invalid: `${name} 配置无法读取，请检查运行设备上的配置`,
    missing_credential: `${name} 缺少认证信息，请在运行设备设置`, launch_unverified: `${name} 尚未检查启动，请检查可用性`,
    launch_failed: `${name} 没能启动，请在运行设备检查程序`, sign_in_required: provider === 'cursor' ? 'Cursor 需要在运行设备上完成官方 CLI 订阅登录' : `${name} 需要完成认证，请在运行设备登录或配置 API 密钥`,
    authentication_unverified: `${name} 认证状态尚未确认，可发送消息或先检查可用性`, catalog_unavailable: `${name} 模型列表暂不可用，可继续手填模型`,
    model_unverified: `${name} 尚未确认这个模型，可发送消息或先检查可用性`, model_unavailable: `${name} 无法使用所选模型，请检查模型设置`,
  }
  return messages[issue.code]
}
export const appServerLinkLabels: Record<AppServerLink['state'], string> = {
  connected: '已连接',
  starting: '连接中',
  off: '未启用',
  not_found: '未找到',
  handshake_failed: '连不上',
  launch_failed: '未启动',
}
/** Apply a model pick to the bot manager, dropping reasoning effort when that model is provider-controlled. */
export function managerAfterModelPick(
  manager: ManagerSettings,
  models: readonly ModelChoice[] | null,
  nextModel: string,
): ManagerSettings | null {
  if (nextModel === manager.model) return null
  if (manager.provider === 'cursor' && !nextModel.trim()) return null
  const nextChoice = models?.find((item) => (nextModel ? item.id === nextModel : item.default))
  const nextEffort = nextChoice?.effort.state === 'provider_controlled' ? null : manager.reasoning_effort
  return { ...manager, model: nextModel, reasoning_effort: nextEffort }
}
export function parseAppServerLink(value: unknown): AppServerLink {
  const v = record(value, 'App Server 状态')
  switch (v.state) {
    case 'off': case 'starting': return { state: v.state }
    case 'connected': return { state: v.state, socket: text(v.socket), user_agent: text(v.user_agent) }
    case 'not_found': return { state: v.state, candidates: strings(v.candidates) }
    case 'handshake_failed': return { state: v.state, socket: text(v.socket), reason: text(v.reason) }
    case 'launch_failed': return { state: v.state, reason: text(v.reason) }
    default: throw new Error('App Server 状态格式不对。')
  }
}
function parseAppServer(value: unknown): AppServer | null {
  if (value === null) return null
  const v = record(value, 'App Server 设置')
  return { mode: oneOf(v.mode, ['system', 'spawn'] as const), socket: v.socket === null ? null : text(v.socket), link: parseAppServerLink(v.link) }
}
export function parseProvider(value: unknown): ProviderStatus {
  const v = record(value), probe = record(v.probe), launch = record(probe.launch)
  const provider = oneOf(v.provider, providerIds)
  const setup = v.setup === null ? null : record(v.setup, 'AI 配置方式')
  if (oneOf(probe.provider, providerIds) !== provider) throw new Error('检查结果和 AI 服务不一致。')
  if (typeof v.execution_model !== 'string') throw new Error('执行任务模型格式不对。')
  if (v.execution_readiness === undefined || v.execution_readiness === null) throw new Error('执行任务可用性格式不对。')
  const launchState = launch.state === 'failed' ? { state: 'failed' as const, issue: parseProbeIssue(launch.issue) } : { state: oneOf(launch.state, ['unchecked', 'starting', 'launchable'] as const) }
  if (probe.checked_at_ms !== null && (typeof probe.checked_at_ms !== 'number' || !Number.isSafeInteger(probe.checked_at_ms) || probe.checked_at_ms < 0)) throw new Error('检查时间无效。')
  const observed = record(v.observed)
  const endpoint = v.endpoint === null ? null : record(v.endpoint, '自定义模型服务')
  if (endpoint && provider !== 'opencode' && provider !== 'pi') throw new Error('只有 opencode 和 pi 可以使用自定义模型服务。')
  return {
    provider,
    endpoint: endpoint === null ? null : { protocol: oneOf(endpoint.protocol, endpointProtocols), base_url: text(endpoint.base_url), models: strings(endpoint.models), has_api_key: boolean(endpoint.has_api_key) },
    authentication_source: oneOf(v.authentication_source, authenticationSources),
    setup: setup === null ? null : { directory: setup.directory === null ? null : text(setup.directory), command: text(setup.command) },
    roles: array(v.roles).map(role => oneOf(role, providerRoles)), supports: array(v.supports).map(role => oneOf(role, providerRoles)),
    installed: boolean(v.installed), bin: text(v.bin), app_server: parseAppServer(v.app_server),
    home: v.home === null ? null : text(v.home), sessions: v.sessions === null ? null : text(v.sessions),
    env: array(v.env).map(row => { const r = record(row); return { name: text(r.name), set: boolean(r.set), inherited: boolean(r.inherited), required: boolean(r.required) } }),
    state: oneOf(v.state, providerStates), issues: array(v.issues).map(parseIssue),
    readiness: parseProviderReadiness(v.readiness), execution_model: v.execution_model, execution_readiness: parseProviderReadiness(v.execution_readiness),
    probe: { provider: oneOf(probe.provider, providerIds), config_id: text(probe.config_id), checked_at_ms: probe.checked_at_ms, launch: launchState, authentication: oneOf(probe.authentication, ['unverified', 'authenticated', 'not_required', 'sign_in_required']), catalog: parseProviderModels(probe.catalog), version: probe.version === null ? null : text(probe.version) },
    observed: {
      installed: parseObservation(observed.installed), launchable: parseObservation(observed.launchable),
      authenticated: parseObservation(observed.authenticated), model_known: parseObservation(observed.model_known), ready: parseObservation(observed.ready),
    },
  }
}
function parseObservation(value: unknown): ProviderObservation {
  const observation = record(value)
  return { status: oneOf(observation.status, ['confirmed', 'rejected', 'unknown']), evidence: oneOf(observation.evidence, observationEvidence) }
}
export function canonical(value: unknown): string {
  if (value === null || typeof value === 'string' || typeof value === 'boolean') return JSON.stringify(value)
  if (typeof value === 'number' && Number.isFinite(value)) return JSON.stringify(value)
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`
  if (isRecord(value)) return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${canonical(value[key])}`).join(',')}}`
  throw new Error('待确认的内容格式不对。')
}
export function same(left: unknown, right: unknown): boolean { return canonical(left) === canonical(right) }
export const messageOf = (error: unknown, action?: string) => error instanceof Error ? humanError(error.message, (error as { code?: unknown }).code, action) : humanError(String(error), undefined, action)
export function deviceName(value: string): string {
  const name = value.trim()
  if (!name || new TextEncoder().encode(name).length > 128 || /[\u0000-\u001f\u007f]/.test(name)) throw new Error('设备名称需要 1 至 128 字节，不能包含控制字符。')
  return name
}
