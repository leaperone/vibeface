// Stateless inference adapter. Bot history and delivery receipts are owned by the caller.
import type { RpcCaller } from './tickets.ts'

export type AssistantProviderMode = 'node_agent' | 'local_api_key'

export interface ChatMessage {
  role: 'system' | 'user' | 'assistant'
  content: string
}

export interface AssistantConfig {
  mode: AssistantProviderMode
  apiBaseUrl: string
  apiKey: string
  apiModel: string
  targetNode?: string
  nodeAgent?: string
  nodeModel?: string
  includeRecentTickets: boolean
}

export const DEFAULT_ASSISTANT_CONFIG: AssistantConfig = {
  mode: 'node_agent',
  apiBaseUrl: 'https://api.openai.com/v1',
  apiKey: '',
  apiModel: 'gpt-4.1-mini',
  includeRecentTickets: true,
}

export interface NodeChatResponse {
  text: string
  agent: string
  model?: string | null
  target_node: string
}

export async function sendAssistantMessage(
  config: AssistantConfig,
  messages: ChatMessage[],
  rpc?: RpcCaller,
): Promise<string> {
  if (messages.length === 0) {
    throw new Error('at least one message is required')
  }
  if (config.mode === 'node_agent') {
    if (!rpc) throw new Error('not connected to a Vibeface Node')
    const params: Record<string, unknown> = {
      messages,
      include_recent_tickets: config.includeRecentTickets,
    }
    if (config.targetNode) params.target_node = config.targetNode
    if (config.nodeAgent) params.agent = config.nodeAgent
    if (config.nodeModel) params.model = config.nodeModel
    const reply = (await rpc('node_chat', params)) as NodeChatResponse
    return reply.text
  }

  const key = config.apiKey.trim()
  if (!key) throw new Error('local API key is required in Local API Key mode')
  const url = `${config.apiBaseUrl.replace(/\/+$/, '')}/chat/completions`
  const endpoint = new URL(url)
  if (endpoint.protocol !== 'https:' || endpoint.username || endpoint.password || endpoint.search || endpoint.hash) {
    throw new Error('Invalid API endpoint')
  }
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), 90000)
  try {
    const response = await fetch(url, {
      method: 'POST',
      signal: controller.signal,
      redirect: 'error',
      credentials: 'omit',
      headers: {
        'content-type': 'application/json',
        authorization: `Bearer ${key}`,
      },
      body: JSON.stringify({
        model: config.apiModel,
        messages,
      }),
    })
    if (!response.ok) {
      throw new Error(`local API error (HTTP ${response.status})`)
    }
    const data = (await response.json()) as {
      choices?: Array<{ message?: { content?: string } }>
    }
    const text = data.choices?.[0]?.message?.content
    if (typeof text !== 'string') {
      throw new Error('local API response missing message content')
    }
    return text
  } finally {
    clearTimeout(timeout)
  }
}
