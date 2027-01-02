// One Node's allowed folders and execution agents, and the path this session takes to it.
import { array, boolean, isRecord, messageOf, record, text, type ConnectionEntry } from './lib/node.ts'
import { configureNodeRoots, configureProvider, getNodeSettings, probeProviders } from './nodes.ts'
import type { RpcCaller } from './tickets.ts'

export interface NodeProvider {
  provider: string
  label: string
  enabled: boolean
  model: string | null
  status: string
  tone: 'success' | 'neutral' | 'warning'
  detail: string | null
}

export interface NodeSettings {
  roots: string[]
  suggested: string[]
  providers: NodeProvider[]
  displayPaths: Record<string, string>
}

export const nodeSettingsCopy = {
  fallbackName: '节点设置',
  loading: '正在读取节点设置…',
  refresh: '刷新',
  roots: '允许的工作目录',
  rootsHint: '执行代理只能在这些目录里工作。',
  noRoots: '还没有允许的工作目录。',
  rootInput: '添加目录',
  rootPlaceholder: '~/projects',
  add: '添加',
  remove: '移除',
  suggested: '建议添加',
  providers: '执行代理',
  providersHint: '打开后，这个节点可以用它执行工单。',
  probe: '检查可用性',
  probing: '正在检查…',
  probed: '已重新检查执行代理。',
  saved: '已保存。',
}

const issues: Record<string, [string, string]> = {
  not_installed: ['未安装', '在这个节点上找不到程序。'],
  config_invalid: ['需配置', '读不了配置，请在这个节点上检查。'],
  missing_credential: ['缺密钥', '请在这个节点上设置认证信息。'],
  launch_failed: ['启动失败', '程序没能启动，请在这个节点上检查。'],
  sign_in_required: ['需登录', '请在这个节点上登录或设置 API 密钥。'],
  model_unavailable: ['模型不可用', '所选模型不可用，请检查模型设置。'],
}

function parseProvider(value: unknown): NodeProvider {
  const v = record(value)
  const readiness = record(v.readiness)
  const code = isRecord(readiness.issue) ? String(readiness.issue.code) : ''
  const [status, tone, detail]: [string, NodeProvider['tone'], string | null] =
    readiness.state === 'ready' ? ['就绪', 'success', null]
    : readiness.state === 'starting' ? ['启动中', 'neutral', null]
    : readiness.state === 'needs_setup' ? [issues[code]?.[0] ?? '需配置', 'warning', issues[code]?.[1] ?? null]
    : code === 'launch_unverified' ? ['未检查', 'neutral', null]
    : ['可用', 'neutral', null]
  return {
    provider: text(v.provider), label: text(v.label), enabled: boolean(v.execution),
    model: typeof v.execution_model === 'string' ? v.execution_model : null, status, tone, detail,
  }
}

const paths = (value: unknown) => array(value).map(item => text(item))

export function parseNodeSettings(value: unknown): NodeSettings {
  const v = record(value)
  return {
    roots: paths(record(v.settings).roots),
    suggested: paths(v.suggested_roots),
    providers: array(v.providers).map(parseProvider),
    displayPaths: isRecord(v.display_paths) ? v.display_paths as Record<string, string> : {},
  }
}

export const readNodeSettings = async (rpc: RpcCaller, target: string) =>
  parseNodeSettings(await getNodeSettings(rpc, target))

export const saveNodeRoots = async (rpc: RpcCaller, target: string, roots: string[]) =>
  parseNodeSettings(await configureNodeRoots(rpc, roots, target))

export const setProviderEnabled = async (rpc: RpcCaller, target: string, provider: string, execution: boolean) =>
  parseNodeSettings(await configureProvider(rpc, { provider, target_node: target, execution }))

export const checkProviders = async (rpc: RpcCaller, target: string) =>
  array(record(await probeProviders(rpc, { target_node: target })).providers).map(parseProvider)

/** Why a settings write failed; `unknown` when it may still have landed. */
export function settingsWriteError(error: unknown): { unknown: boolean; message: string } {
  const raw = error instanceof Error ? error.message : String(error)
  const unknown = (isRecord(error) && error.code === 'outcome_unknown') || /outcome unknown|timed out/i.test(raw)
  return { unknown, message: unknown ? '这次修改的结果还没确认。请看刷新后的设置，再决定是否重试。' : messageOf(error, '保存设置') }
}

export interface ConnectionHop { name: string; via?: string; address?: string }

/** The way this session reaches its Node, hop by hop, from the `session_path` the Node adds to `nodes`. */
export async function connectionHops(
  rpc: RpcCaller,
  { entry, client, node, nameFor }: { entry: ConnectionEntry; client: string; node: string; nameFor(id: string): string | undefined },
): Promise<ConnectionHop[]> {
  const res = (await rpc('nodes', {})) as { session_path?: { kind?: string; upstream_device_id?: string; return_path?: { kind?: string; url?: string } | null } | null }
  const path = res?.session_path
  const back = path?.return_path
  const carried = back?.kind === 'relay' ? [{ name: '转发服务', address: back.url }] : []
  const transport = back?.kind === 'relay' ? '经转发服务' : back?.kind === 'direct' ? '直连' : '传输方式未知'
  const start = { name: client }
  if (entry.kind === 'lan') {
    if (!entry.relay) return [start, { name: node, via: '局域网直连', address: entry.addrs[0] }]
    return [start, ...carried, { name: node, via: transport }]
  }
  if (path?.kind === 'gateway') {
    return [start, { name: '转发节点', via: '加密转发', address: entry.address }, { name: node, via: '直连' }]
  }
  if (path?.kind === 'quic' && path.upstream_device_id) {
    return [start, { name: nameFor(path.upstream_device_id) || '转发节点', via: '加密转发', address: entry.address }, ...carried, { name: node, via: transport }]
  }
  return [start, { name: node, via: path?.kind === 'websocket' ? '直连' : '传输方式未知', address: entry.address }]
}
