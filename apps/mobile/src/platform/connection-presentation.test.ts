import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { accessOf } from '@vibeface/client/identity/access.ts'
import { offlineCopy } from '@vibeface/client/identity/copy.ts'
import { connectionPath } from '@vibeface/client/lib/entrances.ts'
import { connectionCapsuleLabels, warmReconnect, warmReconnectBanner, type Link } from '@vibeface/client/lib/link.ts'
import { unreachable } from '@vibeface/client/workspace/home.ts'
import { hookHarness, moduleLoader } from '../../../app/src/lib/test-harness.ts'
import { decodeLastSeen, displayLastSeen, projectLastSeen } from '../data/last-seen.ts'
import type { Connection, Session } from '../data/types.ts'

type Element = { type: unknown; key?: string; props: Record<string, unknown> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const ui = new Proxy({}, { get: (_target, name) => String(name) })
function elements(node: unknown): Element[] {
  if (Array.isArray(node)) return node.flatMap(elements)
  if (!node || typeof node !== 'object' || !('props' in node)) return []
  const element = node as Element
  return [element, ...elements(element.props.children)]
}
function text(node: unknown): string {
  if (Array.isArray(node)) return node.map(text).join('')
  if (node && typeof node === 'object' && 'props' in node) return text((node as Element).props.children)
  return typeof node === 'string' || typeof node === 'number' ? String(node) : ''
}
function fixture() {
  const hooks = hookHarness(true)
  let retries = 0
  const ready = { principal: { network_id: 'network', device_id: 'phone', source: 'membership' }, entry: { kind: 'lan', device_id: 'computer' }, info: { name: '工作电脑' }, generation: 1, isCurrent: () => true }
  const device = { identity: { deviceId: 'phone' }, ready: ready as typeof ready | null, phase: 'ready', link: { kind: 'online', catchingUp: false } as Link, queued: null as number | null,
    entries: [ready.entry], entrances: [], recovery: null, recovered: false, joining: null, entry: ready.entry, entryName: () => '工作电脑',
    displayScope: { network_id: 'network', device_id: 'phone', entry_device_id: 'computer' } as { network_id: string; device_id: string; entry_device_id: string } | null,
    connectionGeneration: () => 1, retryNow() { retries++ }, directory: null, retryAt: null as number | null,
    join: async () => {}, cancelJoin() {}, leave: async () => {} }
  let connection: Connection
  let session: Session = { phase: 'ready' }
  const load = moduleLoader(createContext({ JSON, Map, Set, Proxy, Date, Error, Promise }), (specifier) => {
    if (specifier === 'react') return { ...hooks.react, createContext: (value: unknown) => ({ value, Provider: 'Provider' }) }
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' }
    if (specifier === '@vibeface/client/identity/context.tsx') return { useDevice: () => device }
    if (specifier === '@vibeface/client/identity/access.ts') return { accessOf }
    if (specifier === '@vibeface/client/identity/copy.ts') return { offlineCopy }
    if (specifier === '@vibeface/client/lib/entrances.ts') return { connectionPath }
    if (specifier === '@vibeface/client/lib/link.ts') return { connectionCapsuleLabels, warmReconnect, warmReconnectBanner }
    if (specifier === '@vibeface/client/lib/node.ts') return { entryAddress: () => 'https://computer.example', messageOf: () => '' }
    if (specifier === '@vibeface/client/workspace/labels.ts') return { entryLabel: () => '工作电脑', queueMainTextRefusal: () => null }
    if (specifier === '@vibeface/client/workspace/home.ts') return { unreachable }
    if (specifier === '@vibeface/client/workspace/context.tsx') return { WorkspaceProvider: 'SharedWorkspace' }
    if (specifier === '@vibeface/client/workspace/storage.ts') return { storageOf: () => ({ readStorage() {}, writeStorage() {} }), networkKey: (k: string) => k }
    if (specifier === '@vibeface/client/bots-context.tsx') return { BotsProvider: 'BotsProvider', useBots: () => ({ state: { bots: [], selectedBotId: null } }) }
    if (specifier === '@/features/bots/phone-context') return { usePhoneBots: () => null }
    if (specifier === '@/platform') return { mobilePlatform: { storage: {}, outbox: { all: async () => [] }, onForeground: () => () => {} } }
    if (specifier === './last-seen') return { decodeLastSeen, displayLastSeen, projectLastSeen }
    if (specifier === './cached') return { localConversations: { read: () => undefined, keys: () => [] }, cachedConversation: () => undefined, pendingOnlyConversation: () => undefined }
    if (specifier === './context') return { WorkspaceProvider: 'WorkspaceProvider' }
    if (specifier === '@/data/context') return { useWorkspace: () => ({ connection, session, members: [] }) }
    if (specifier === '@/components/kit') return { toneText: { neutral: 'text-muted', info: 'text-info', success: 'text-success' } }
    if (specifier === '@/lib/utils') return { cn: (...values: unknown[]) => values.filter(Boolean).join(' ') }
    if (specifier === 'expo-router') return { useRouter: () => ({ push() {} }), usePathname: () => '/' }
    return ui
  }, filename => readFileSync(filename, 'utf8') + (filename.endsWith('/data/live.tsx') ? '\nexport { Device, useConnection, BotSession, LiveBridge }' : ''))
  const live = load(fileURLToPath(new URL('../data/live.tsx', import.meta.url)))
  const pill = load(fileURLToPath(new URL('../components/connection-pill.tsx', import.meta.url)))
  function call(component: unknown, props = {}) {
    assert.equal(typeof component, 'function')
    hooks.reset()
    return Reflect.apply(component as (props: object) => Element, undefined, [props])
  }
  function render() {
    const read = live.useConnection
    assert(typeof read === 'function')
    const current = Reflect.apply(read, undefined, [])
    connection = current.connection
    session = current.session
    return { connection, session, bar: call(pill.OfflineBar) }
  }
  return {
    device,
    ready,
    live,
    render,
    layout: (children: unknown = 'route-screen') => call(live.Device, { children }),
    session: () => call(live.BotSession),
    retries: () => retries,
  }
}

function findSharedWorkspace(tree: Element) {
  return elements(tree).find(element => element.type === 'SharedWorkspace')
}

function findRoutes(tree: Element) {
  return elements(tree).find(element => element.type === 'WorkspaceProvider')
}

test('native warm reconnect retains its workspace and shows recent records without an offline retry bar', () => {
  const app = fixture()
  const initial = app.layout()
  const initialShared = findSharedWorkspace(initial)
  assert.ok(initialShared)
  assert.equal(app.render().bar, null)
  app.device.phase = 'reconnecting'
  for (const link of [{ kind: 'offline', attempt: 1, retryInMs: 500, reason: 'closed' }, { kind: 'connecting', attempt: 1 }] satisfies Link[]) {
    app.device.link = link
    const retained = app.layout()
    const retainedShared = findSharedWorkspace(retained)
    assert.ok(retainedShared)
    assert.equal(retainedShared.type, initialShared.type)
    assert.equal(retainedShared.key, initialShared.key)
    assert.equal(retainedShared.props.connection, app.ready)
    const { connection, bar } = app.render()
    assert.equal(connection.state, 'reconnecting')
    assert.equal(text(bar), '正在恢复连接，显示最近记录')
    assert.equal(bar.props.role, 'status')
    assert.equal(elements(bar).some(element => element.type === 'Button'), false)
  }
  app.device.queued = 2
  assert.equal(text(app.render().bar), '恢复连接中，排队第 2 位')
  app.device.link = { kind: 'offline', attempt: 2, retryInMs: 1000, reason: 'unreachable' }
  const failed = app.render()
  assert.equal(failed.connection.state, 'offline')
  const buttons = elements(failed.bar).filter(element => element.type === 'Button')
  const retry = buttons[0]?.props.onPress
  assert.equal(typeof retry, 'function')
  Reflect.apply(retry as () => void, undefined, [])
  assert.equal(app.retries(), 1)
  assert.ok(buttons.some(button => text(button).includes('排查连接')), 'paired offline bar offers user-initiated diagnosis')
  app.device.link = { kind: 'online', catchingUp: false }
  app.device.phase = 'ready'
  assert.equal(app.render().connection.state, 'online')
  assert.equal(app.render().bar, null)
})

test('native cold reconnect never claims that a live screen is being restored', () => {
  const app = fixture()
  app.device.ready = null
  app.device.phase = 'reconnecting'
  app.device.link = { kind: 'offline', attempt: 1, retryInMs: 500, reason: 'closed' }
  assert.equal(app.render().connection.state, 'offline')
  assert.equal(findSharedWorkspace(app.layout()), undefined)
})

test('Device preserves the active route subtree across offline/live transitions in the same scope, isolates by network + device, and guards stale live state', () => {
  const app = fixture()
  // Start cold offline (ready = null) with paired displayScope.
  app.device.ready = null
  app.device.phase = 'reconnecting'
  const offlineTree = app.layout('active-bot-route')
  const offlineScoped = findRoutes(offlineTree)
  assert.ok(offlineScoped)
  assert.equal(offlineScoped.key, 'network:phone')
  assert.equal(offlineScoped.props.children, 'active-bot-route')
  assert.equal(findSharedWorkspace(offlineTree), undefined)
  assert.equal(offlineTree.props.value, null, 'offline routes have no live context')

  // Connect to the same network + device: SharedWorkspace mounts as a sibling, while Routes stays mounted with the same key.
  app.device.ready = app.ready
  app.device.phase = 'ready'
  const liveTree = app.layout('active-bot-route')
  const liveScoped = findRoutes(liveTree)
  assert.ok(liveScoped)
  assert.equal(liveTree.type, offlineTree.type)
  assert.equal(liveScoped.type, offlineScoped.type)
  assert.equal(liveScoped.key, offlineScoped.key)
  assert.ok(findSharedWorkspace(liveTree))
  assert.notEqual(findSharedWorkspace(liveTree)?.key, liveScoped.key)

  // Publish live state while remaining in the same network.
  const bridge = elements(liveTree).find(element => element.type === app.live.LiveBridge)!
  const fakeShared = { marker: 'net-1-live' }
  const fakeWorkspace = { networkId: 'network', deviceId: 'phone', marker: 'net-1-ws' }
  ;(bridge.props.onPublish as (next: unknown) => void)({
    ready: app.ready,
    shared: fakeShared,
    workspace: fakeWorkspace,
  })
  const publishedLive = app.layout('active-bot-route')
  assert.equal(publishedLive.props.value, fakeShared)
  assert.equal(findSharedWorkspace(publishedLive), findSharedWorkspace(liveTree), 'publishing must not remount or render the producer')
  const publishedProvider = elements(publishedLive).find(element => element.type === 'WorkspaceProvider')!
  assert.equal(publishedProvider.props.value, fakeWorkspace)

  // Drop back to cold offline in the same scope: stale live shared/workspace is immediately guarded, while Routes stays mounted.
  app.device.ready = null
  app.device.phase = 'reconnecting'
  const afterDrop = app.layout('active-bot-route')
  assert.equal(afterDrop.props.value, null, 'must never expose stale Shared after ready drops')
  assert.notEqual(elements(afterDrop).find(element => element.type === 'WorkspaceProvider')!.props.value, fakeWorkspace)
  assert.equal(findRoutes(afterDrop)?.key, 'network:phone')

  // Switch network: Routes key changes to isolate route/state, and stale net-1 live state cannot leak.
  const otherReady = { ...app.ready, principal: { network_id: 'other-network', device_id: 'phone', source: 'membership' }, generation: 2 }
  app.device.ready = otherReady
  app.device.displayScope = { network_id: 'other-network', device_id: 'phone', entry_device_id: 'computer' }
  const switchedNet = app.layout('active-bot-route')
  assert.equal(findRoutes(switchedNet)?.key, 'other-network:phone')
  assert.equal(findSharedWorkspace(switchedNet)?.key, 'live:other-network:phone')
  assert.notEqual(findSharedWorkspace(switchedNet)?.key, findSharedWorkspace(liveTree)?.key)
  assert.equal(switchedNet.props.value, null, 'must never leak previous network Shared into new network')

  // Switch device identity: Routes key changes again.
  app.device.ready = { ...otherReady, principal: { network_id: 'other-network', device_id: 'tablet', source: 'membership' }, generation: 3 }
  app.device.identity.deviceId = 'tablet'
  const switchedDevice = app.layout('active-bot-route')
  assert.equal(findRoutes(switchedDevice)?.key, 'other-network:tablet')
})

test('the Bot store survives the live-to-offline transition and resets with device identity', () => {
  const app = fixture()
  const before = app.session()
  assert.ok(findSharedWorkspace(app.layout()))
  app.device.ready = null
  app.device.phase = 'reconnecting'
  assert.equal(findSharedWorkspace(app.layout()), undefined)
  const offline = app.session()
  assert.equal(before.type, 'BotsProvider')
  assert.equal(offline.type, before.type)
  assert.equal(offline.key, before.key)
  assert.equal((offline.props.children as Element).type, (before.props.children as Element).type)
  app.device.identity.deviceId = 'another'
  assert.notEqual(app.session().key, before.key)
})
