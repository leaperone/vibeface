import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, extname, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext, Script } from 'node:vm'
import { JsxEmit, ModuleKind, transpileModule } from 'typescript'
import type { ConnectionEntry } from '../lib/node.ts'
import type { DeviceChannel, Transport } from '../lib/transport.ts'

type DialOptions = NonNullable<Parameters<Transport['connectDevice']>[1]>

const networkId = 'a'.repeat(64)
const clientId = 'b'.repeat(64)
const nodeA = '1'.repeat(64)
const nodeB = '2'.repeat(64)
const identityDir = fileURLToPath(new URL('./', import.meta.url))
const settle = () => new Promise<void>(resolve => setImmediate(resolve))

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (cause: unknown) => void
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail })
  return { promise, resolve, reject }
}

function createHookHarness() {
  const values: unknown[] = []
  const effects = new Map<number, { dependencies?: readonly unknown[]; cleanup?: () => void }>()
  const memos = new Map<number, { value: unknown; dependencies?: readonly unknown[] }>()
  const afterRender: (() => void)[] = []
  let cursor = 0
  const same = (previous?: readonly unknown[], next?: readonly unknown[]) =>
    previous !== undefined && next !== undefined && previous.length === next.length && previous.every((value, index) => Object.is(value, next[index]))
  const react = {
    createContext: (value: unknown) => ({ value, Provider: ({ value: next, children }: { value: unknown; children: unknown }) => ({ value: next, children }) }),
    useContext: (context: { value: unknown }) => context.value,
    useState(initial: unknown) {
      const index = cursor++
      if (!(index in values)) values[index] = typeof initial === 'function' ? initial() : initial
      return [values[index], (next: unknown) => {
        values[index] = typeof next === 'function' ? next(values[index]) : next
      }]
    },
    useRef(initial: unknown) {
      const index = cursor++
      if (!(index in values)) values[index] = { current: initial }
      return values[index]
    },
    useMemo(read: () => unknown, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = memos.get(index)
      if (!previous || !same(previous.dependencies, dependencies)) {
        const value = read()
        memos.set(index, { value, dependencies: dependencies?.slice() })
        return value
      }
      return previous.value
    },
    useCallback(callback: unknown, dependencies?: readonly unknown[]) {
      return react.useMemo(() => callback, dependencies)
    },
    useEffect(run: () => (() => void) | void, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = effects.get(index)
      if (!previous || !same(previous.dependencies, dependencies)) {
        afterRender.push(() => {
          previous?.cleanup?.()
          effects.set(index, { dependencies: dependencies?.slice(), cleanup: run() ?? undefined })
        })
      }
    },
  }
  return {
    react,
    flushEffects() { for (const run of afterRender.splice(0)) run() },
    resetCursor() { cursor = 0 },
    unmount() {
      for (const effect of effects.values()) effect.cleanup?.()
      effects.clear()
      memos.clear()
    },
  }
}

type DialAttempt = {
  entry: ConnectionEntry
  options: DialOptions
  resolve: (channel: DeviceChannel) => void
  reject: (cause: unknown) => void
}

function mountReconnectHarness(options: {
  lastEntry: ConnectionEntry
  entrances: unknown[]
  requestHandler: (entry: ConnectionEntry, method: string, params?: unknown) => Promise<unknown>
  withLan?: boolean
}) {
  const hooks = createHookHarness()
  const storage = new Map<string, string>([
    ['vibeface.last-authenticated', JSON.stringify({ entry: options.lastEntry, networkId })],
    ['vibeface.connections', JSON.stringify([options.lastEntry])],
    [`vibeface.network-for.${options.lastEntry.device_id}`, JSON.stringify(networkId)],
    [`vibeface.entrances.${networkId}`, JSON.stringify(options.entrances)],
  ])
  const dials: DialAttempt[] = []
  const timers = new Map<number, { fn: () => void; delay: number }>()
  let nextTimer = 1
  const sandbox = createContext({
    URL, URLSearchParams, AbortController, TextEncoder, TextDecoder, Uint8Array, Error, JSON, Promise,
    crypto: globalThis.crypto, console,
    setTimeout(fn: () => void, delay = 0) {
      const id = nextTimer++
      timers.set(id, { fn, delay })
      return id
    },
    clearTimeout(id: number) { timers.delete(id) },
    setInterval() { return nextTimer++ },
    clearInterval() {},
  })
  const modules = new Map<string, { exports: Record<string, unknown> }>()
  const load = (filename: string): Record<string, unknown> => {
    const cached = modules.get(filename)
    if (cached) return cached.exports
    const module = { exports: {} }
    modules.set(filename, module)
    const compiled = transpileModule(readFileSync(filename, 'utf8'), {
      compilerOptions: { module: ModuleKind.CommonJS, jsx: JsxEmit.ReactJSX },
    }).outputText
    new Script(`(function (exports, require, module) {\n${compiled}\n})`, { filename }).runInContext(sandbox)(
      module.exports,
      (specifier: string) => {
        if (specifier === 'react') return hooks.react
        if (specifier === 'react/jsx-runtime') return { jsx: (type: unknown, props: Record<string, unknown>) => ({ type, props }), jsxs: (type: unknown, props: Record<string, unknown>) => ({ type, props }) }
        if (specifier.endsWith('/lib/secure.ts')) return {
          secureKit: () => ({
            verifyAuthentication: () => ({
              auth: { now_ms: Date.now(), local_auto_access: null },
              principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 },
              view,
            }),
            verifyAddress: () => true,
            verifyRemoval: () => false,
            verifyState: () => { throw new Error('unused') },
            sealPackage: () => new Uint8Array(),
            openPackage: async () => { throw new Error('unused') },
            Identity: { generate: () => { throw new Error('unused') } },
          }),
          recoveryCode: async () => 'ABCDEF12',
          recoveryFileName: (code: string) => `vibeface-recovery-${code}.json`,
        }
        if (!specifier.startsWith('.')) return createRequire(filename)(specifier)
        const base = resolve(dirname(filename), specifier)
        const resolved = extname(base) ? base : [`${base}.ts`, `${base}.tsx`].find(candidate => { try { readFileSync(candidate); return true } catch { return false } })!
        return load(resolved)
      },
      module,
    )
    return module.exports
  }
  const view = {
    network_id: networkId,
    epoch: 1,
    recovery_key: '9'.repeat(64),
    pending: null,
    members: [
      { device_id: nodeA, name: 'Mac', kind: 'node', manage: true },
      { device_id: nodeB, name: 'Cloud', kind: 'node', manage: false },
      { device_id: clientId, name: 'Phone', kind: 'client', manage: true },
    ],
    revoked: [],
  }
  const { DeviceProvider } = load(resolve(identityDir, 'context.tsx')) as {
    DeviceProvider: (props: Record<string, unknown>) => { props: { value: Record<string, any> } }
  }
  let emitLan: (sightings: Array<{ tag: string; addrs: string[] }>) => void = () => {}
  const platform = {
    self: '这台手机',
    foreground: () => true,
    onForeground: () => () => {},
    ...(options.withLan
      ? {
          lan: {
            watch(listener: (sightings: Array<{ tag: string; addrs: string[] }>) => void) {
              emitLan = listener
              return () => {}
            },
            names: (tag: string, net: string, id: string) => net === networkId && tag === id,
          },
        }
      : {}),
    storage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => { storage.set(key, value) },
    },
    outbox: { all: async () => [], put: async () => {}, delete: async () => {} },
    notifier: { name: '通知', permission: async () => 'granted', request: async () => 'granted', show: () => {} },
    reserveDeliveryIntent: async () => { throw new Error('unused') },
    saveRecovery() {},
    secure: {
      verify: () => {},
    },
    transport: {
      initClient: async () => ({ deviceId: clientId }),
      connectDevice: (entry: ConnectionEntry, dialOptions: DialOptions) => {
        const handle = deferred<DeviceChannel>()
        const attempt: DialAttempt = { entry, options: dialOptions, resolve: handle.resolve, reject: handle.reject }
        dials.push(attempt)
        dialOptions.signal?.addEventListener('abort', () => handle.reject(new Error('aborted')), { once: true })
        return handle.promise
      },
      signClient: async () => '0'.repeat(128),
    },
  }
  const makeChannel = (entry: ConnectionEntry, actualDeviceId = entry.device_id): DeviceChannel => ({
    deviceId: actualDeviceId,
    idle: () => true,
    lastFrameAt: () => Date.now(),
    close() {},
    request: (method, params) => options.requestHandler(entry, method, params),
  })
  const render = () => {
    hooks.resetCursor()
    const tree = DeviceProvider({ platform, children: null })
    hooks.flushEffects()
    return tree.props.value
  }
  const fireTimers = async (maxDelay: number) => {
    for (const [id, item] of [...timers.entries()]) {
      if (item.delay <= maxDelay) {
        timers.delete(id)
        item.fn()
      }
    }
    for (let i = 0; i < 6; i += 1) await settle()
  }
  return { render, dials, makeChannel, fireTimers, emitLan: (sightings: Array<{ tag: string; addrs: string[] }>) => emitLan(sightings), unmount: hooks.unmount }
}

test('reconnectThrough races public member node at 250ms while last-used node stalls and aborts the slow dial', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: 'https://cloud.example.com', public: true, direct: [], last_ok_ms: 20 },
  ]
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    requestHandler: async (entry, method) => {
      if (method === 'info') return { device_id: entry.device_id, name: entry.device_id === nodeB ? 'Cloud' : 'Mac', version: 'test', initialized: true, network_id: networkId }
      if (method === 'authenticate') return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      if (method === 'subscribe') return { vector: {}, replay: 'exact' }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      if (method === 'joins') return { joins: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    assert.deepEqual(harness.dials.map(item => item.entry.device_id), [nodeA], 'starts head way immediately')

    await harness.fireTimers(250)
    assert.deepEqual(harness.dials.map(item => item.entry.device_id), [nodeA, nodeB], 'starts public member node at 250ms')

    harness.dials[1].resolve(harness.makeChannel(harness.dials[1].entry))
    for (let i = 0; i < 8; i += 1) await settle()
    const device = harness.render()
    assert.equal(device.phase, 'ready')
    assert.equal(device.ready?.entry.device_id, nodeB)
    assert.equal(harness.dials[0].options.signal?.aborted, true, 'stalled last-used node dial is aborted once cloud node wins')
  } finally { harness.unmount() }
})

test('when a non-own raced winner has not synced membership yet, aborted candidates in that batch still get retried', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: 'https://cloud.example.com', public: true, direct: [], last_ok_ms: 20 },
  ]
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    requestHandler: async (entry, method) => {
      if (method === 'info') return { device_id: entry.device_id, name: entry.device_id === nodeB ? 'Cloud' : 'Mac', version: 'test', initialized: true, network_id: networkId }
      if (method === 'authenticate') {
        if (entry.device_id === nodeB) return { principal: null, initialized: true, network_id: networkId, revoked: false }
        return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      }
      if (method === 'subscribe') return { vector: {}, replay: 'exact' }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      if (method === 'joins') return { joins: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    await harness.fireTimers(250)
    assert.deepEqual(harness.dials.map(item => item.entry.device_id), [nodeA, nodeB])

    // Cloud node wins the TCP/Noise race first, then reports principal: null (unsynced).
    harness.dials[1].resolve(harness.makeChannel(harness.dials[1].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    // nodeA (which was aborted only because nodeB won transport) must be retried in the next batch.
    assert.equal(harness.dials.length, 3)
    assert.equal(harness.dials[2].entry.device_id, nodeA)
    harness.dials[2].resolve(harness.makeChannel(harness.dials[2].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    const device = harness.render()
    assert.equal(device.phase, 'ready')
    assert.equal(device.ready?.entry.device_id, nodeA)
  } finally { harness.unmount() }
})

test('a non-own raced winner with mismatched device_id does not falsely unpair the device', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: 'https://cloud.example.com', public: true, direct: [], last_ok_ms: 20 },
  ]
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    requestHandler: async (entry, method) => {
      if (method === 'info') {
        return { device_id: entry.device_id === nodeB ? 'f'.repeat(64) : entry.device_id, name: 'Node', version: 'test', initialized: true, network_id: networkId }
      }
      if (method === 'authenticate') return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      if (method === 'subscribe') return { vector: {}, replay: 'exact' }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      if (method === 'joins') return { joins: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    await harness.fireTimers(250)

    // Non-own nodeB returns a mismatched device_id in info -> must skip nodeB and retry nodeA instead of unpairing.
    harness.dials[1].resolve(harness.makeChannel(harness.dials[1].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    assert.equal(harness.dials.length, 3)
    assert.equal(harness.dials[2].entry.device_id, nodeA)
    harness.dials[2].resolve(harness.makeChannel(harness.dials[2].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    const device = harness.render()
    assert.equal(device.phase, 'ready')
    assert.equal(device.ready?.entry.device_id, nodeA)
  } finally { harness.unmount() }
})

test('when a raced winner fails info with a transport error, aborted candidates in that batch still get retried', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: 'https://cloud.example.com', public: true, direct: [], last_ok_ms: 20 },
  ]
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    requestHandler: async (entry, method) => {
      if (method === 'info') {
        if (entry.device_id === nodeB) throw new Error('connection dropped during info')
        return { device_id: entry.device_id, name: 'Mac', version: 'test', initialized: true, network_id: networkId }
      }
      if (method === 'authenticate') return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      if (method === 'subscribe') return { vector: {}, replay: 'exact' }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      if (method === 'joins') return { joins: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    await harness.fireTimers(250)
    assert.deepEqual(harness.dials.map(item => item.entry.device_id), [nodeA, nodeB])

    // nodeB wins transport, then drops during info RPC -> nodeA must be retried in the next batch.
    harness.dials[1].resolve(harness.makeChannel(harness.dials[1].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    assert.equal(harness.dials.length, 3)
    assert.equal(harness.dials[2].entry.device_id, nodeA)
    harness.dials[2].resolve(harness.makeChannel(harness.dials[2].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    const device = harness.render()
    assert.equal(device.phase, 'ready')
    assert.equal(device.ready?.entry.device_id, nodeA)
  } finally { harness.unmount() }
})

test('a subscription can start during the identity check but cannot publish a mismatched network', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
  ]
  let infoCount = 0
  let subscribeStarted = false
  const postAuthInfo = deferred<unknown>()
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    requestHandler: async (entry, method) => {
      if (method === 'info') {
        infoCount += 1
        if (infoCount === 1) {
          return { device_id: entry.device_id, name: 'Mac', version: 'test', initialized: true, network_id: networkId }
        }
        return postAuthInfo.promise
      }
      if (method === 'authenticate') {
        return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      }
      if (method === 'subscribe') {
        subscribeStarted = true
        return { vector: {}, replay: 'exact' }
      }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    harness.dials[0].resolve(harness.makeChannel(harness.dials[0].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    assert.equal(infoCount, 2, 'post-auth info has started')
    assert.equal(subscribeStarted, true, 'subscribe overlaps concurrently while post-auth info is still pending')
    assert.equal(harness.render().ready, null, 'ready must not publish before post-auth info check passes')

    // Returning a mismatched network_id from post-auth info must reject authentication rather than publishing ready.
    postAuthInfo.resolve({ device_id: nodeA, name: 'Mac', version: 'test', initialized: true, network_id: 'f'.repeat(64) })
    for (let i = 0; i < 8; i += 1) await settle()
    const device = harness.render()
    assert.equal(device.ready, null)
    assert.equal(device.phase, 'unpaired')
  } finally { harness.unmount() }
})

test('a matching LAN sighting restarts a delayed reconnect', async () => {
  const lastEntry: ConnectionEntry = { kind: 'gateway', address: 'https://mac.example.com', device_id: nodeA }
  const entrances = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://mac.example.com', public: true, direct: [], last_ok_ms: 10 },
  ]
  const harness = mountReconnectHarness({
    lastEntry,
    entrances,
    withLan: true,
    requestHandler: async (entry, method) => {
      if (method === 'info') return { device_id: entry.device_id, name: 'Mac', version: 'test', initialized: true, network_id: networkId }
      if (method === 'authenticate') return { principal: { network_id: networkId, device_id: clientId, source: 'membership', can_manage: true, epoch: 1 }, state: {}, now_ms: Date.now() }
      if (method === 'subscribe') return { vector: {}, replay: 'exact' }
      if (method === 'entrances') return { entrances: [], gateways: [] }
      return {}
    },
  })
  try {
    harness.render()
    await settle()
    await harness.fireTimers(0)
    // Fail the entire first attempt so reconnect enters backoff timer wait.
    harness.dials[0].reject(new Error('offline'))
    await settle()
    if (harness.dials[1]) harness.dials[1].reject(new Error('relay offline'))
    for (let i = 0; i < 6; i += 1) await settle()
    const failedCount = harness.dials.length
    assert.ok(failedCount >= 1)

    // Unrelated LAN sighting must not wake the backoff timer.
    harness.emitLan([{ tag: '9'.repeat(64), addrs: ['192.168.1.99:7001'] }])
    await harness.fireTimers(0)
    assert.equal(harness.dials.length, failedCount)

    // Matching LAN sighting for our member Node wakes retryNow (0ms timer) and dials LAN first.
    harness.emitLan([{ tag: nodeA, addrs: ['192.168.1.5:7001'] }])
    await harness.fireTimers(0)
    assert.equal(harness.dials.length, failedCount + 1)
    assert.equal(harness.dials[failedCount].entry.kind, 'lan')
    assert.equal(harness.dials[failedCount].entry.device_id, nodeA)
    harness.dials[failedCount].resolve(harness.makeChannel(harness.dials[failedCount].entry))
    for (let i = 0; i < 8; i += 1) await settle()

    const device = harness.render()
    assert.equal(device.phase, 'ready')
    assert.equal(device.ready?.entry.kind, 'lan')
  } finally { harness.unmount() }
})
