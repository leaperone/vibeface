// Typed RPC helpers for member Nodes, remote node/provider settings, probes, and joins.
import type { ChangedEvent } from './lib/progress.ts'
import type { RpcCaller } from './tickets.ts'

export interface NodeInfo {
  device_id: string
  name: string
  local: boolean
  online: boolean
  revoked: boolean
  max_seq: number
  head_hash: string
  capabilities?: Record<string, unknown> | null
}

export interface ProviderChangeInput {
  provider: string
  target_node?: string
  execution?: boolean
  execution_model?: string | null
  bin?: string | null
  connect_local?: boolean
  env?: Record<string, string | null>
}

export async function listNodes(rpc: RpcCaller): Promise<NodeInfo[]> {
  const res = (await rpc('nodes', {})) as { nodes?: NodeInfo[] }
  return Array.isArray(res?.nodes) ? res.nodes : []
}

interface NodeFeed {
  rpc: RpcCaller
  isCurrent(): boolean
  subscribe(listener: (event: ChangedEvent) => void): () => void
}

/** Rereads the nodes whenever the Node reports a change, such as a member going offline. Failed reads keep the last list. */
export function watchNodes(feed: NodeFeed, apply: (nodes: NodeInfo[]) => void, delayMs = 250): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null
  let stopped = false, reading = false, again = false
  const read = async () => {
    timer = null
    reading = true
    do {
      again = false
      try {
        const nodes = await listNodes((method, params) => feed.rpc(method, params))
        if (!stopped && feed.isCurrent()) apply(nodes)
      } catch { /* The next change or a manual refresh reads again. */ }
    } while (again && !stopped)
    reading = false
  }
  const stop = feed.subscribe(event => {
    if (event.type !== 'resync' && event.type !== 'invalidate') return
    if (reading) again = true
    else timer ??= setTimeout(() => void read(), delayMs)
  })
  return () => {
    stopped = true
    if (timer) clearTimeout(timer)
    stop()
  }
}

export async function getNodeSettings(rpc: RpcCaller, targetNode?: string): Promise<Record<string, unknown>> {
  return (await rpc('node_settings', targetNode ? { target_node: targetNode } : {})) as Record<string, unknown>
}

export async function configureNodeRoots(
  rpc: RpcCaller,
  roots: string[],
  targetNode?: string,
): Promise<Record<string, unknown>> {
  const params: Record<string, unknown> = { roots }
  if (targetNode) params.target_node = targetNode
  return (await rpc('configure_node', params)) as Record<string, unknown>
}

export async function configureProvider(
  rpc: RpcCaller,
  input: ProviderChangeInput,
): Promise<Record<string, unknown>> {
  return (await rpc('configure_provider', { ...input })) as Record<string, unknown>
}

export async function probeProviders(
  rpc: RpcCaller,
  opts: { target_node?: string; provider?: string } = {},
): Promise<Record<string, unknown>> {
  const params: Record<string, unknown> = {}
  if (opts.target_node) params.target_node = opts.target_node
  if (opts.provider) params.provider = opts.provider
  return (await rpc('probe_providers', params)) as Record<string, unknown>
}
