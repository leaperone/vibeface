import * as SecureStore from 'expo-secure-store'
import type { AssistantConfig } from '@vibeface/client/assistant-chat.ts'
import { privateFiles } from './files'

const storageKey = 'vibeface.local-assistant'
type Credentials = Pick<AssistantConfig, 'apiBaseUrl' | 'apiModel' | 'apiKey'>

function validated({ apiBaseUrl, apiModel, apiKey }: Credentials): Credentials {
  const url = new URL(apiBaseUrl.trim())
  if (url.protocol !== 'https:' || url.username || url.password || url.search || url.hash ||
    !apiModel.trim() || !apiKey.trim()) throw new Error('Invalid local assistant settings')
  return { apiBaseUrl: url.href.replace(/\/+$/, ''), apiModel: apiModel.trim(), apiKey: apiKey.trim() }
}

export async function saveAssistantKey(input: Credentials) {
  const credentials = validated(input)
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
