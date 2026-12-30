import type { AssistantConfig, ChatMessage } from '@vibeface/client/assistant-chat.ts'

export interface DirectApiModel {
  apiBaseUrl: string
  apiModel: string
}

export interface DirectApiCredentials extends DirectApiModel {
  apiKey: string
}

export type DirectMessageRunner = (
  config: AssistantConfig,
  messages: ChatMessage[],
) => Promise<string>

export function scopeKeyFor(networkId: string, deviceId: string): string {
  return JSON.stringify([networkId, deviceId])
}

export function directApiHost(apiBaseUrl: string): string {
  try {
    return new URL(apiBaseUrl).host
  } catch {
    return apiBaseUrl
  }
}

export function validateDirectApiInput(input: DirectApiCredentials): DirectApiCredentials {
  let url: URL
  try {
    url = new URL(input.apiBaseUrl.trim())
  } catch {
    throw new Error('请填写完整的 HTTPS 服务地址。')
  }
  if (url.protocol !== 'https:') {
    throw new Error('服务地址必须使用 HTTPS。')
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Error('服务地址不能包含账号信息、查询参数或锚点。')
  }
  const apiModel = input.apiModel.trim()
  const apiKey = input.apiKey.trim()
  if (!apiModel || !apiKey) {
    throw new Error('请填写模型名称和 API Key。')
  }
  return {
    apiBaseUrl: url.href.replace(/\/+$/, ''),
    apiModel,
    apiKey,
  }
}

/**
 * In-memory, network/device-scoped store for explicitly authorized HTTPS OpenAI-compatible API keys.
 * Keys are never written to localStorage, sessionStorage, or IndexedDB.
 */
export function createDirectApiStore() {
  const keys = new Map<string, DirectApiCredentials>()
  const listeners = new Set<() => void>()
  let revision = 0

  function notify() {
    revision++
    for (const listener of listeners) listener()
  }

  function subscribe(listener: () => void) {
    listeners.add(listener)
    return () => {
      listeners.delete(listener)
    }
  }

  function version() {
    return revision
  }

  function set(scopeKey: string, input: DirectApiCredentials): DirectApiModel {
    const validated = validateDirectApiInput(input)
    keys.set(scopeKey, validated)
    notify()
    return {
      apiBaseUrl: validated.apiBaseUrl,
      apiModel: validated.apiModel,
    }
  }

  function get(scopeKey: string): DirectApiCredentials | null {
    return keys.get(scopeKey) ?? null
  }

  function model(scopeKey: string): DirectApiModel | null {
    const saved = keys.get(scopeKey)
    return saved ? { apiBaseUrl: saved.apiBaseUrl, apiModel: saved.apiModel } : null
  }

  function hasMatchingKey(scopeKey: string, target: DirectApiModel | null | undefined): boolean {
    if (!target) return false
    const saved = keys.get(scopeKey)
    return Boolean(
      saved &&
        saved.apiBaseUrl === target.apiBaseUrl &&
        saved.apiModel === target.apiModel,
    )
  }

  function clear(scopeKey: string) {
    if (!keys.delete(scopeKey)) return
    notify()
  }

  function clearAll() {
    if (keys.size === 0) return
    keys.clear()
    notify()
  }

  function buildRequest(scopeKey: string, target: DirectApiModel): AssistantConfig {
    const saved = keys.get(scopeKey)
    if (!saved || saved.apiBaseUrl !== target.apiBaseUrl || saved.apiModel !== target.apiModel) {
      throw new Error('当前页面未设置匹配的 API Key，请重新填写。')
    }
    return {
      ...saved,
      mode: 'local_api_key',
      includeRecentTickets: false,
    }
  }

  async function ask(
    scopeKey: string,
    target: DirectApiModel,
    messages: ChatMessage[],
    current: () => boolean,
    runner: DirectMessageRunner,
  ): Promise<string> {
    const config = buildRequest(scopeKey, target)
    if (!current() || messages.some((message) => message.content.includes(config.apiKey))) {
      throw new Error('无法发送此消息。')
    }
    const reply = await runner(config, messages)
    if (reply.includes(config.apiKey)) {
      throw new Error('无法保存回复。')
    }
    return reply
  }

  return {
    subscribe,
    version,
    set,
    get,
    model,
    hasMatchingKey,
    clear,
    clearAll,
    buildRequest,
    ask,
  }
}

export const directApiStore = createDirectApiStore()
