import * as SecureStore from 'expo-secure-store'
import type { AssistantConfig } from '@vibeface/client/assistant-chat.ts'
import { privateFiles } from './files'

const storageKey = 'vibeface.local-assistant'
type Credentials = Pick<AssistantConfig, 'apiBaseUrl' | 'apiModel' | 'apiKey'>

function validated({ apiBaseUrl, apiModel, apiKey }: Credentials): Credentials {
  let url: URL
  try { url = new URL(apiBaseUrl.trim()) }
  catch { throw new Error('请填写完整的 HTTPS 服务地址。') }
  if (url.protocol !== 'https:' || url.username || url.password || url.search || url.hash ||
    !apiModel.trim() || !apiKey.trim()) throw new Error('请检查 HTTPS 服务地址、模型和密钥。')
  return { apiBaseUrl: url.href.replace(/\/+$/, ''), apiModel: apiModel.trim(), apiKey: apiKey.trim() }
}

// A blank edit may reuse the saved key only at its original endpoint.
async function resolveInput(input: Credentials, reuse: boolean) {
  if (input.apiKey.trim() || !reuse) return validated(input)
  const saved = await loadAssistantKey()
  if (!saved || saved.apiBaseUrl !== input.apiBaseUrl.trim()) throw new Error('服务地址变化后请重新填写密钥。')
  return validated({ ...input, apiKey: saved.apiKey })
}

export async function checkAssistantConnection(input: Credentials, reuse = false) {
  const { apiBaseUrl, apiModel, apiKey } = await resolveInput(input, reuse)
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), 12000)
  try {
    const response = await fetch(apiBaseUrl + '/models', {
      headers: { authorization: 'Bearer ' + apiKey },
      signal: controller.signal, redirect: 'error', credentials: 'omit',
    })
    if (response.status === 401 || response.status === 403) return 'denied'
    if (!response.ok) return 'unavailable'
    const body = await response.json()
    if (!Array.isArray(body?.data)) return 'unavailable'
    return body.data.some((item: { id?: string }) => item?.id === apiModel) ? 'listed' : 'unlisted'
  } finally {
    clearTimeout(timer)
  }
}

export async function saveAssistantKey(input: Credentials, reuse = false) {
  const credentials = await resolveInput(input, reuse)
  await privateFiles.run(() => SecureStore.setItemAsync(storageKey, JSON.stringify(credentials), {
    keychainAccessible: SecureStore.WHEN_UNLOCKED_THIS_DEVICE_ONLY,
  }))
  return { apiBaseUrl: credentials.apiBaseUrl, apiModel: credentials.apiModel }
}

export async function loadAssistantKey() {
  const value = await privateFiles.run(() => SecureStore.getItemAsync(storageKey))
  return value === null ? null : validated(JSON.parse(value))
}

export function removeAssistantKey() {
  return SecureStore.deleteItemAsync(storageKey)
}

export async function assistantRequest(model: Omit<Credentials, 'apiKey'>): Promise<AssistantConfig> {
  const value = await loadAssistantKey()
  if (!value || value.apiBaseUrl !== model.apiBaseUrl || value.apiModel !== model.apiModel) {
    throw new Error('手机 API 已变化，请重新选择回复方式。')
  }
  return { ...value, mode: 'local_api_key', includeRecentTickets: false }
}
