import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { dirname, extname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { hookHarness, moduleLoader } from './test-harness.ts'

// Renders real routes and feature components against a stand-in device, so a control that is no longer mounted fails.
export type Element = { type: unknown; key?: string; props: Record<string, any> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const stubs = (extra: Record<string, unknown> = {}) => new Proxy(extra, { get: (known, name) => name === '__esModule' ? false : String(name) in known ? known[String(name)] : String(name) })
const clientRoot = fileURLToPath(new URL('../../../../packages/client/src/', import.meta.url))
const slots = ['ListHeaderComponent', 'children', 'actions']

export const me = 'c'.repeat(64), entry = 'a'.repeat(64), other = 'd'.repeat(64), spare = 'e'.repeat(64), checkpoint = '8'.repeat(64)

export function governanceDevice(canManage = true, waiting = false) {
  const calls: unknown[][] = []
  const record = (name: string) => async (...args: unknown[]) => { calls.push([name, ...args]) }
  const members = [
    { device_id: me, kind: 'client', name: '我的设备', manage: canManage },
    { device_id: entry, kind: 'node', name: '书房', manage: false },
    { device_id: other, kind: 'client', name: '旧手机', manage: true },
    { device_id: spare, kind: 'node', name: '旧电脑', manage: false },
  ]
  const pending = waiting ? { checkpoint, effective_at_ms: Date.now() + 3_600_000, members: [members[1], { device_id: 'f'.repeat(64), kind: 'client', name: '新手机', manage: true }] } : null
  const device: Record<string, any> = {
    ready: { principal: { can_manage: canManage, network_id: 'b'.repeat(64), source: 'device' }, entry: { kind: 'gateway', address: 'https://node.example', device_id: entry }, generation: 1, isCurrent: () => true, subscribe: () => () => {}, rpc: async () => ({ nodes: [] }) },
    identity: { deviceId: me }, link: { kind: 'online' }, connectionGeneration: () => 1,
    directory: { members, revoked: [], pending, recovery_key: 'b'.repeat(64) },
    pendingRecovery: canManage ? pending : null, rotateHint: false, nodeClockOffset: 0, recoverySince: null,
    recovered: false, unsavedRecovery: null, review: null, joins: [], entries: [], entrances: [],
    savedRecovery: null,
    rotation: { busy: false, pending: false, done: false, error: '' },
    resumeRotation: record('resume'), clearRotationError() { if (!device.rotation.pending) device.rotation = { ...device.rotation, error: '' } },
    forgetUnsavedRecovery() { if (device.unsavedRecovery) device.savedRecovery = device.unsavedRecovery.code; device.unsavedRecovery = null },
    finishRecovered() { device.recovered = false; device.savedRecovery = null },
    refreshDirectory: async () => {}, disconnect() {}, dismissRotateHint() {},
    dismissPendingRecovery() { device.pendingRecovery = null },
    revoke: record('revoke'), vetoRecovery: record('veto'), approveRecovery: record('approve'), replaceRecoveryFile: async (input: unknown) => { calls.push(['replace', input]); device.rotation = { ...device.rotation, done: true } }, beginRecovery: async (input: unknown) => { calls.push(['begin', input]) },
  }
  return { device, calls }
}

/** A device whose one node goes offline when `goOffline` pushes a change. */
export function liveNodesDevice() {
  const { device } = governanceDevice()
  let online = true, push = (_: { type: string }) => {}
  device.ready.rpc = async () => ({ nodes: [{ device_id: spare, name: '书房电脑', local: false, online, revoked: false, max_seq: 1, head_hash: '' }] })
  device.ready.subscribe = (listener: typeof push) => { push = listener; return () => {} }
  const settle = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms))
  return { device, settle, goOffline: async () => { online = false; push({ type: 'invalidate' }); await settle(400) } }
}

export function governanceScreen(root: string, file: string, device: Record<string, any>, options: {
  live: string[]; props?: Record<string, unknown>; modules?: Record<string, Record<string, unknown>>; globals?: Record<string, unknown>; name?: string
}) {
  const source = resolve(root, 'src')
  const harnesses = new Map<string, ReturnType<typeof hookHarness>>()
  let active = hookHarness(true)
  const react = new Proxy({}, { get: (_, name) => (active.react as Record<string | symbol, unknown>)[name] })
  const toasts: string[] = []
  const toast = (text: string) => { toasts.push(text) }
  const load = moduleLoader(createContext({ setTimeout, clearTimeout, setInterval, clearInterval, TextEncoder, TextDecoder, Uint8Array, URL, URLSearchParams, ...options.globals }), (specifier, filename) => {
    if (specifier === 'react') return react
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' }
    if (specifier === '@vibeface/client/identity/context.tsx') return { useDevice: () => device, useRecoveryCode: () => 'ABCDEF12' }
    const known = options.modules?.[specifier]
    if (known) return stubs({ toast, ...known })
    if (specifier.startsWith('@vibeface/client/')) return load(resolve(clientRoot, specifier.slice(17)))
    if (specifier.endsWith('device-icon')) return { deviceIcon: () => 'DeviceIcon' }
    const local = specifier.startsWith('@/') ? resolve(source, specifier.slice(2)) : specifier.startsWith('.') ? resolve(dirname(filename), specifier) : null
    if (local && (local.startsWith(clientRoot) || options.live.some(path => local.endsWith(path)))) {
      const found = extname(local) ? local : ['.ts', '.tsx'].map(ext => local + ext).find(existsSync)
      assert.ok(found, specifier)
      return load(found)
    }
    return stubs({ toast })
  })
  const module = load(resolve(root, file)) as Record<string, any>
  const Root = options.name ? module[options.name] : module.Route?.component ?? module.default

  function expand(node: unknown, path: string): unknown {
    if (Array.isArray(node)) return node.map((child, index) => expand(child, `${path}.${index}`))
    if (!node || typeof node !== 'object' || !('props' in node)) return node
    const { type, props, key } = node as Element
    const here = `${path}/${key ?? ''}`
    if (typeof type === 'function') {
      const id = `${here}:${type.name}`
      const harness = harnesses.get(id) ?? hookHarness(true)
      harnesses.set(id, harness)
      active = harness
      harness.reset()
      return expand(type(props), id)
    }
    const next = { ...props }
    for (const slot of slots) if (slot in next) next[slot] = expand(next[slot], `${here}:${slot}`)
    return { type, props: next }
  }
  const all = (node: unknown): Element[] => Array.isArray(node) ? node.flatMap(all)
    : node && typeof node === 'object' && 'props' in node ? [node as Element, ...slots.flatMap(slot => all((node as Element).props[slot]))] : []
  const text = (node: unknown): string => Array.isArray(node) ? node.map(text).join('')
    : typeof node === 'string' || typeof node === 'number' ? String(node)
    : node && typeof node === 'object' && 'props' in node ? ['title', 'label', 'description', 'meta', ...slots].map(slot => text((node as Element).props[slot])).join('') : ''

  let tree: unknown
  const render = () => {
    tree = expand(jsx(Root, options.props ?? {}), 'root')
    for (const harness of harnesses.values()) harness.afterRender.splice(0).forEach(run => run())
    tree = expand(jsx(Root, options.props ?? {}), 'root')
  }
  render()
  const find = (type: string, label?: string) => all(tree).find(item => item.type === type
    && (label === undefined || text(item) === label || item.props['aria-label'] === label || item.props.accessibilityLabel === label || item.props.label === label))
  const get = (type: string, label?: string) => {
    const found = find(type, label)
    assert.ok(found, `${type} ${label ?? ''} is not on ${file}`)
    return found.props
  }
  return {
    render, find, get, text, toasts, page: () => text(tree), all: () => all(tree),
    async press(type: string, label?: string) {
      const props = get(type, label)
      assert.ok(!props.disabled, `${label} is disabled`)
      await (props.onClick ?? props.onPress)()
      await new Promise(setImmediate)
      render()
    },
  }
}
