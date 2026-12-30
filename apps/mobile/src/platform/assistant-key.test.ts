import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { moduleLoader } from '../../../app/src/lib/test-harness.ts'
import type * as AssistantKeys from './assistant-key.ts'

function fixture(request?: typeof fetch) {
  const values = new Map<string, string>()
  const load = moduleLoader(createContext({ URL, fetch: request, AbortController, setTimeout, clearTimeout }), name => {
    if (name === './files') return { privateFiles: { run: (work: () => unknown) => work() } }
    if (name === 'expo-secure-store') return {
      WHEN_UNLOCKED_THIS_DEVICE_ONLY: 17,
      async getItemAsync(key: string) { return values.get(key) ?? null },
      async setItemAsync(key: string, value: string, options: { keychainAccessible: number }) {
        assert.equal(options.keychainAccessible, 17)
        values.set(key, value)
      },
      async deleteItemAsync(key: string) { values.delete(key) },
    }
    throw new Error('Unexpected dependency')
  })
  return load(fileURLToPath(new URL('./assistant-key.ts', import.meta.url))) as typeof AssistantKeys
}

const settings = { apiBaseUrl: 'https://example.com/v1', apiModel: 'model', apiKey: 'test-value' }

test('phone API binds the saved key to the endpoint without returning it in the display fields', async () => {
  const keys = fixture()
  assert.equal(await keys.loadAssistantKey(), null)
  const display = await keys.saveAssistantKey({ ...settings, apiBaseUrl: settings.apiBaseUrl + '/' })
  assert.deepEqual({ ...display }, { apiBaseUrl: settings.apiBaseUrl, apiModel: settings.apiModel })
  assert.deepEqual({ ...await keys.loadAssistantKey() }, settings)
  await keys.removeAssistantKey()
  assert.equal(await keys.loadAssistantKey(), null)
})

test('untrusted addresses and incomplete edits cannot replace the saved API settings', async () => {
  const keys = fixture()
  await keys.saveAssistantKey(settings)
  for (const apiBaseUrl of ['http://example.com', 'https://user@example.com', 'https://example.com/?query', 'bad']) {
    await assert.rejects(keys.saveAssistantKey({ ...settings, apiBaseUrl }))
  }
  await assert.rejects(keys.saveAssistantKey({ ...settings, apiKey: ' ' }))
  await assert.rejects(keys.saveAssistantKey({ ...settings, apiModel: '' }))
  assert.deepEqual({ ...await keys.loadAssistantKey() }, settings)
})

test('direct requests validate even after a failed save and never reuse a key at a different endpoint', async () => {
  const keys = fixture()
  const insecure = { ...settings, apiBaseUrl: 'http://example.com/v1' }
  await assert.rejects(keys.saveAssistantKey(insecure))
  await assert.rejects(keys.assistantRequest(insecure))
  const model = await keys.saveAssistantKey(settings)
  assert.equal((await keys.assistantRequest(model)).apiKey, settings.apiKey)
  await assert.rejects(keys.assistantRequest({ ...model, apiBaseUrl: 'https://elsewhere.example/v1' }))
  await assert.rejects(keys.assistantRequest({ ...model, apiModel: 'other' }))
  await keys.removeAssistantKey()
  await assert.rejects(keys.assistantRequest(model))
})

test('editing the model keeps the key at its own service and probing never overwrites it or sends a chat', async () => {
  const targets: string[] = []
  const keys = fixture(async (url, options) => {
    targets.push(String(url))
    assert.equal(options?.body, undefined)
    assert.equal(options?.redirect, 'error')
    assert.equal(new Headers(options?.headers).get('authorization'), 'Bearer ' + settings.apiKey)
    return Response.json({ data: [{ id: 'model2' }] })
  })
  const previous = await keys.saveAssistantKey(settings)
  const change = { ...previous, apiModel: 'model2', apiKey: '' }
  const redirected = { ...change, apiBaseUrl: 'https://other.example/v1' }
  await assert.rejects(keys.checkAssistantConnection(redirected, true))
  await assert.rejects(keys.saveAssistantKey(redirected, true))
  assert.equal(await keys.checkAssistantConnection(change, true), 'listed')
  assert.equal((await keys.loadAssistantKey())?.apiModel, 'model')
  assert.deepEqual(targets, [settings.apiBaseUrl + '/models'])
  await keys.saveAssistantKey(change, true)
  assert.deepEqual({ ...await keys.loadAssistantKey() }, { ...settings, apiModel: 'model2' })
})

test('an unsuccessful connection check never reports a model as available', async () => {
  const keys = fixture(async () => new Response('', { status: 401 }))
  assert.equal(await keys.checkAssistantConnection(settings), 'denied')
  assert.equal(await keys.loadAssistantKey(), null)
  const empty = fixture(async () => Response.json({ data: [] }))
  assert.equal(await empty.checkAssistantConnection(settings), 'unlisted')
})
