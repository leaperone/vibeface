import type { NodeInfo } from './nodes.ts'

export const BOT_AGENTS = ['codex', 'claude', 'antigravity'] as const

function strings(value: unknown): string[] {
  return Array.isArray(value) ? [...new Set(value.filter((s): s is string => typeof s === 'string' && !!s.trim()))] : []
}

export function executionTarget(nodes: readonly NodeInfo[], target?: string | null) {
  const node = nodes.find(n => n.device_id === target && !n.revoked)
  const caps = node?.capabilities
  const unavailable = strings(caps?.unavailable_agents)
  const agents = strings(caps?.execution).filter(agent => BOT_AGENTS.some(id => id === agent) && !unavailable.includes(agent))
  const projects = strings(caps?.projects)
  return { node, agents, projects, unavailable, known: Array.isArray(caps?.execution) }
}

type Target = { target_node?: string | null; cwd: string; agent: string; model?: string | null }

export function changeTarget<T extends Target>(prev: T, target_node: string | null, nodes: readonly NodeInfo[]): T {
  if ((prev.target_node ?? null) === target_node) return prev
  const { agents, projects } = executionTarget(nodes, target_node)
  const agent = agents.length === 1 && !agents.includes(prev.agent) ? agents[0] : prev.agent
  return { ...prev, target_node, agent, cwd: projects.length === 1 ? projects[0] : '', model: '' }
}

export function changeAgent<T extends Target>(prev: T, agent: string): T {
  return prev.agent === agent ? prev : { ...prev, agent, model: '' }
}

export function targetProblem(draft: Target, nodes: readonly NodeInfo[]): string | null {
  const { node, known, agents, unavailable } = executionTarget(nodes, draft.target_node)
  if (!node || !node.online && !node.local) return null
  if (unavailable.includes(draft.agent) || known && !agents.includes(draft.agent)) {
    return agents.length ? '目标节点无法使用这个代理，请更换代理。' : '目标节点没有可用的执行代理。'
  }
  const model = draft.model?.trim()
  const catalog = node.capabilities?.available_models
  if (model && catalog && typeof catalog === 'object') {
    const names = strings((catalog as Record<string, unknown>)[draft.agent])
    if (names.length && !names.includes(model)) return '所选模型不可用，请更换模型或留空使用节点默认值。'
  }
  return null
}
