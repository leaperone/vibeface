import assert from 'node:assert/strict'
import test from 'node:test'
import {
  createDirectApiStore,
  directApiHost,
  scopeKeyFor,
  validateDirectApiInput,
} from './direct-api.ts'

test('validateDirectApiInput enforces HTTPS and strips trailing slashes', () => {
  const valid = validateDirectApiInput({
    apiBaseUrl: '  https://api.example.com/v1///  ',
    apiModel: ' gpt-4.1-mini ',
    apiKey: ' fixture-test-123 ',
  })
  assert.deepEqual(valid, {
    apiBaseUrl: 'https://api.example.com/v1',
    apiModel: 'gpt-4.1-mini',
    apiKey: 'fixture-test-123',
  })
  assert.equal(directApiHost(valid.apiBaseUrl), 'api.example.com')

  assert.throws(
    () =>
      validateDirectApiInput({
        apiBaseUrl: 'http://api.example.com/v1',
        apiModel: 'gpt-4.1-mini',
        apiKey: 'fixture-test-123',
      }),
    /HTTPS/,
  )
  assert.throws(
    () =>
      validateDirectApiInput({
        apiBaseUrl: 'https://user@api.example.com/v1',
        apiModel: 'gpt-4.1-mini',
        apiKey: 'fixture-test-123',
      }),
    /账号信息/,
  )
  assert.throws(
    () =>
      validateDirectApiInput({
        apiBaseUrl: 'https://api.example.com/v1?foo=1',
        apiModel: 'gpt-4.1-mini',
        apiKey: 'fixture-test-123',
      }),
    /查询参数/,
  )
  assert.throws(
    () =>
      validateDirectApiInput({
        apiBaseUrl: 'https://api.example.com/v1',
        apiModel: '   ',
        apiKey: 'fixture-test-123',
      }),
    /模型名称/,
  )
  assert.throws(
    () =>
      validateDirectApiInput({
        apiBaseUrl: 'https://api.example.com/v1',
        apiModel: 'gpt-4.1-mini',
        apiKey: '   ',
      }),
    /API Key/,
  )
})

test('createDirectApiStore isolates keys by network/device scope and stays memory-only', () => {
  const store = createDirectApiStore()
  const scopeA = scopeKeyFor('net-a', 'dev-1')
  const scopeB = scopeKeyFor('net-b', 'dev-1')
  let notifications = 0
  const unsub = store.subscribe(() => {
    notifications++
  })

  const model = store.set(scopeA, {
    apiBaseUrl: 'https://api.example.com/v1/',
    apiModel: 'gpt-4.1-mini',
    apiKey: 'sk-scope-a',
  })

  assert.deepEqual(model, {
    apiBaseUrl: 'https://api.example.com/v1',
    apiModel: 'gpt-4.1-mini',
  })
  assert.equal(store.hasMatchingKey(scopeA, model), true)
  assert.equal(store.hasMatchingKey(scopeB, model), false)
  assert.equal(store.get(scopeB), null)
  assert.equal(store.model(scopeB), null)
  assert.equal(
    store.hasMatchingKey(scopeA, {
      apiBaseUrl: 'https://other.example.com/v1',
      apiModel: 'gpt-4.1-mini',
    }),
    false,
  )

  store.clear(scopeA)
  assert.equal(store.get(scopeA), null)
  assert.equal(store.hasMatchingKey(scopeA, model), false)
  assert.equal(notifications, 2)
  unsub()
})

test('ask blocks key leaks, mismatched targets, stale sessions, and disables tools/tickets', async () => {
  const store = createDirectApiStore()
  const scope = scopeKeyFor('net-a', 'dev-1')
  const model = store.set(scope, {
    apiBaseUrl: 'https://api.example.com/v1',
    apiModel: 'gpt-4.1-mini',
    apiKey: 'fixture-secret-value',
  })

  let capturedMode: string | undefined
  let capturedIncludeTickets: boolean | undefined
  const reply = await store.ask(
    scope,
    model,
    [{ role: 'user', content: '你好' }],
    () => true,
    async (config) => {
      capturedMode = config.mode
      capturedIncludeTickets = config.includeRecentTickets
      return '你好，我在。'
    },
  )
  assert.equal(reply, '你好，我在。')
  assert.equal(capturedMode, 'local_api_key')
  assert.equal(capturedIncludeTickets, false)

  await assert.rejects(
    () =>
      store.ask(
        scope,
        model,
        [{ role: 'user', content: 'leak fixture-secret-value here' }],
        () => true,
        async () => 'ok',
      ),
    /无法发送此消息/,
  )

  await assert.rejects(
    () =>
      store.ask(
        scope,
        model,
        [{ role: 'user', content: 'hi' }],
        () => true,
        async () => 'echo fixture-secret-value',
      ),
    /无法保存回复/,
  )

  await assert.rejects(
    () =>
      store.ask(
        scope,
        model,
        [{ role: 'user', content: 'hi' }],
        () => false,
        async () => 'ok',
      ),
    /无法发送此消息/,
  )

  await assert.rejects(
    () =>
      store.ask(
        scope,
        { apiBaseUrl: 'https://other.example.com/v1', apiModel: 'gpt-4.1-mini' },
        [{ role: 'user', content: 'hi' }],
        () => true,
        async () => 'ok',
      ),
    /匹配的 API Key/,
  )
})
