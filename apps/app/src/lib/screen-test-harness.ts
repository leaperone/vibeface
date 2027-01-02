import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { dirname, extname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { hookHarness, moduleLoader } from './test-harness.ts'

// Renders one real screen against stand-in data; every module not named `live` becomes placeholder elements.
export type Element = { type: unknown; key?: string; props: Record<string, any> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const stubs = (known: Record<string, unknown> = {}) => new Proxy(known, { get: (all, name) => name === '__esModule' ? false : String(name) in all ? all[String(name)] : String(name) })
const clientRoot = fileURLToPath(new URL('../../../../packages/client/src/', import.meta.url))
const slots = ['children', 'actions']
export const settle = () => new Promise(resolve => setImmediate(resolve))

const all = (node: unknown): Element[] => Array.isArray(node) ? node.flatMap(all)
  : node && typeof node === 'object' && 'props' in node ? [node as Element, ...slots.flatMap(slot => all((node as Element).props[slot]))] : []
const text = (node: unknown): string => Array.isArray(node) ? node.map(text).join('')
  : typeof node === 'string' || typeof node === 'number' ? String(node)
  : node && typeof node === 'object' && 'props' in node ? ['title', 'error', ...slots].map(slot => text((node as Element).props[slot])).join('') : ''

export function screen(root: string, file: string, device: Record<string, any>, options: {
  live?: string[]; modules?: Record<string, Record<string, unknown>>; name?: string; props?: Record<string, unknown>
} = {}) {
  const harnesses = new Map<string, ReturnType<typeof hookHarness>>()
  let active = hookHarness(true)
  const react = new Proxy({}, { get: (_, name) => (active.react as Record<string | symbol, unknown>)[name] })
  const load = moduleLoader(createContext({ Error, setTimeout, clearTimeout, setInterval: () => 0, clearInterval() {}, TextEncoder, TextDecoder, Uint8Array, URL, URLSearchParams }), (specifier, filename) => {
    if (specifier === 'react') return react
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' }
    if (specifier === '@vibeface/client/identity/context.tsx') return { useDevice: () => device }
    const known = options.modules?.[specifier]
    if (known) return stubs(known)
    if (specifier.endsWith('device-icon')) return { deviceIcon: () => 'DeviceIcon' }
    const local = specifier.startsWith('@vibeface/client/') ? resolve(clientRoot, specifier.slice(17))
      : specifier.startsWith('@/') ? resolve(root, 'src', specifier.slice(2))
      : specifier.startsWith('.') ? resolve(dirname(filename), specifier) : null
    if (local && (local.startsWith(clientRoot) || options.live?.some(path => local.endsWith(path)))) {
      const found = extname(local) ? local : ['.ts', '.tsx'].map(ext => local + ext).find(existsSync)
      assert.ok(found, specifier)
      return load(found)
    }
    return stubs()
  })
  const module = load(resolve(root, file)) as Record<string, any>
  const Root = options.name ? module[options.name] : module.Route?.component ?? module.default

  function expand(node: unknown, path: string): unknown {
    if (Array.isArray(node)) return node.map((child, index) => expand(child, `${path}.${index}`))
    if (!node || typeof node !== 'object' || !('props' in node)) return node
    const { type, props, key } = node as Element
    if (typeof type === 'function') {
      const id = `${path}/${key ?? ''}:${type.name}`
      active = harnesses.get(id) ?? hookHarness(true)
      harnesses.set(id, active)
      active.reset()
      return expand(type(props), id)
    }
    const next = { ...props }
    for (const slot of slots) if (slot in next) next[slot] = expand(next[slot], `${path}:${slot}`)
    return { type, props: next }
  }
  let tree: unknown
  const render = () => {
    tree = expand(jsx(Root, options.props ?? {}), 'root')
    for (const harness of harnesses.values()) harness.afterRender.splice(0).forEach(run => run())
    tree = expand(jsx(Root, options.props ?? {}), 'root')
  }
  const settled = async () => { await settle(); render(); await settle(); render() }
  const find = (type: string, label?: string) => all(tree).find(item => item.type === type
    && (label === undefined || text(item) === label || [item.props['aria-label'], item.props.accessibilityLabel, item.props.label].includes(label)))
  const get = (type: string, label?: string) => {
    const found = find(type, label)
    assert.ok(found, `${type} ${label ?? ''} is not on ${file}: ${text(tree)}`)
    return found.props
  }
  render()
  return {
    render, settled, find, get, page: () => text(tree),
    async act(run: () => unknown) { await run(); await settled() },
    async press(type: string, label?: string) {
      const props = get(type, label)
      assert.ok(!props.disabled, `${label} is disabled`)
      await (props.onClick ?? props.onPress)()
      await settled()
    },
  }
}

/** A Node answering the settings calls as Core does. */
export function settingsNode(deviceId: string) {
  const calls: [string, Record<string, any>][] = []
  const state = { roots: ['/home/me/work'], enabled: false, probed: false, fail: null as Error | null, hold: null as Promise<void> | null }
  const providers = () => [{
    provider: 'codex', label: 'Codex', execution: state.enabled, execution_model: 'gpt-x', bin: 'codex', env_keys: [], probe: {},
    readiness: state.probed ? { state: 'ready' } : { state: 'unverified', issue: { stage: 'launch', code: 'launch_unverified' } },
  }, {
    provider: 'claude', label: 'Claude', execution: false, execution_model: null, bin: 'claude', env_keys: [], probe: {},
    readiness: { state: 'needs_setup', issue: { stage: 'install', code: 'not_installed' } },
  }]
  const reply = () => ({ settings: { roots: state.roots }, providers: providers(), suggested_roots: ['/srv'], display_paths: { '/home/me/work': '~/work' } })
  const device = {
    directory: { members: [{ device_id: deviceId, kind: 'node', name: '书房电脑', manage: false }] },
    ready: {
      principal: { can_manage: true, network_id: 'network', source: 'membership' },
      async rpc(method: string, params: Record<string, any>) {
        calls.push([method, JSON.parse(JSON.stringify(params))])
        if (state.hold) await state.hold
        if (state.fail) { const failure = state.fail; state.fail = null; throw failure }
        if (method === 'configure_node') state.roots = params.roots
        if (method === 'configure_provider') state.enabled = params.execution
        if (method === 'probe_providers') { state.probed = true; return { providers: providers() } }
        return reply()
      },
    },
  }
  return { device, calls, state }
}
