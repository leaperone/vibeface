import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, extname, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { MAX_LOCATE_PAGES } from '@vibeface/client/chat/use-history-location.ts'
import { completeHistory } from '@vibeface/client/workspace/history-fixture.ts'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { hookHarness, moduleLoader } from '../../lib/test-harness.ts'

const appRoot = fileURLToPath(new URL('../../', import.meta.url))
const clientRoot = fileURLToPath(new URL('../../../../../packages/client/src/', import.meta.url))
const settle = () => new Promise((done) => setImmediate(done))

type Node = { type: unknown; props: Record<string, any> }

function walk(tree: unknown, out: Node[] = []): Node[] {
  if (Array.isArray(tree)) { for (const child of tree) walk(child, out); return out }
  if (!tree || typeof tree !== 'object') return out
  const node = tree as { type?: unknown; props?: Record<string, any> }
  if ('type' in node && node.props) {
    out.push({ type: node.type, props: node.props })
    walk(node.props.children, out)
    if (node.props.actions) walk(node.props.actions, out)
  }
  return out
}

function loadComponent(relativePath: string, stubs: Record<string, unknown> = {}, globals: Record<string, unknown> = {}) {
  const hooks = hookHarness(true)
  const jsx = (type: unknown, props: Record<string, unknown>) => ({ type, props })
  const react = { ...hooks.react, useLayoutEffect: hooks.react.useEffect }
  const sandbox = createContext({
    URL, URLSearchParams, TextEncoder, TextDecoder, Uint8Array, Error, JSON, Promise,
    crypto: globalThis.crypto,
    setTimeout, clearTimeout, setInterval: () => 0, clearInterval: () => {},
    requestAnimationFrame: (fn: () => void) => { fn(); return 0 },
    ...globals,
  })
  const load = moduleLoader(sandbox, (specifier, filename) => {
    if (specifier === 'react') return react
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' }
    if (specifier in stubs) return stubs[specifier]
    if (specifier.startsWith('@vibeface/client/')) return load(resolve(clientRoot, specifier.slice(17)))
    if (specifier.startsWith('@vibeface/uiarc/')) return new Proxy({}, { get: (_target, key) => String(key) })
    if (specifier.endsWith('.module.css')) return { default: new Proxy({}, { get: (_target, key) => String(key) }) }
    if (!specifier.startsWith('.') && !specifier.startsWith('@/')) return createRequire(filename)(specifier)
    const base = specifier.startsWith('@/') ? resolve(appRoot, specifier.slice(2)) : resolve(dirname(filename), specifier)
    const file = extname(base) ? base : [`${base}.ts`, `${base}.tsx`].find((candidate) => { try { readFileSync(candidate); return true } catch { return false } })!
    return load(file)
  })
  const mod = load(resolve(appRoot, relativePath))
  return {
    mod,
    render(exportName: string, props: Record<string, unknown>) {
      hooks.reset()
      const output = (mod[exportName] as (p: Record<string, unknown>) => unknown)(props)
      for (const run of hooks.afterRender.splice(0)) run()
      return output
    },
    close() {
      hooks.remount()
    },
  }
}

test('useHistoryLocation caps auto-pagination at MAX_LOCATE_PAGES and allows explicit retry for another batch', async () => {
  let reads = 0
  let cursor = 'cursor-0'
  const shared = {
    generation: 1,
    conversationId: 'chat',
    dataOrigin: 'network' as const,
    connectionOnline: true,
    historyLoading: new Set<string>(),
    isCurrent: () => true,
    data: {
      history_authority: 'authority',
      history: { ...completeHistory(), messages: { next_cursor: cursor, complete: false } },
    },
    loadHistory: async () => {
      reads += 1
      cursor = `cursor-${reads}`
      shared.data = {
        ...shared.data,
        history: { ...shared.data.history, messages: { next_cursor: cursor, complete: false } },
      }
    },
  }
  const harness = loadComponent('../../../packages/client/src/chat/use-history-location.ts', { '../lib/node.ts': { messageOf } })
  try {
    let result: Record<string, any> = {}
    for (let step = 0; step < MAX_LOCATE_PAGES + 4; step += 1) {
      result = harness.render('useHistoryLocation', { workspace: shared, active: true, focus: 'm-missing', found: false }) as Record<string, any>
      await settle()
    }
    assert.equal(reads, MAX_LOCATE_PAGES, 'auto-pagination stops after MAX_LOCATE_PAGES')
    assert.equal(result.kind, 'failed')
    assert.equal(typeof result.retry, 'function')

    result.retry()
    await settle()
    for (let step = 0; step < MAX_LOCATE_PAGES + 2; step += 1) {
      result = harness.render('useHistoryLocation', { workspace: shared, active: true, focus: 'm-missing', found: false }) as Record<string, any>
      await settle()
    }
    assert.equal(reads, MAX_LOCATE_PAGES * 2, 'explicit retry runs one more bounded batch')
    assert.equal(result.kind, 'failed')
  } finally { harness.close() }
})

test('Web JoinRequests prunes started join IDs when requests leave and on approve/reject', async () => {
  const startedCalls: string[] = []
  let joins: Record<string, any>[] = [
    { join_id: 'j-1', invite_id: 'inv-1', device_id: 'dev-1', kind: 'client', name: 'Phone', status: 'pending', code: null, admin_id: null },
  ]
  const device = {
    ready: { principal: { can_manage: true } },
    identity: { deviceId: 'admin-1' },
    joins: () => joins,
    refreshDirectory: async () => {},
    startApproval: async (id: string) => { startedCalls.push(id) },
    approveJoin: async () => {},
    rejectJoin: async () => {},
  }
  const listHooks = hookHarness(true)
  const cardHooks = hookHarness(true)
  let activeHooks = listHooks
  const react = {
    createContext: (value: unknown) => ({ value }),
    useContext: (context: { value: unknown }) => context.value,
    useState: (initial: unknown) => activeHooks.react.useState(initial),
    useRef: (initial: unknown) => activeHooks.react.useRef(initial),
    useMemo: (read: () => unknown, deps?: readonly unknown[]) => activeHooks.react.useMemo(read, deps),
    useCallback: (cb: unknown, deps?: readonly unknown[]) => activeHooks.react.useCallback(cb, deps),
    useEffect: (run: () => (() => void) | void, deps?: readonly unknown[]) => activeHooks.react.useEffect(run, deps),
    useLayoutEffect: (run: () => (() => void) | void, deps?: readonly unknown[]) => activeHooks.react.useEffect(run, deps),
  }
  const jsx = (type: unknown, props: Record<string, unknown>) => ({ type, props })
  const sandbox = createContext({
    URL, URLSearchParams, TextEncoder, TextDecoder, Uint8Array, Error, JSON, Promise,
    crypto: globalThis.crypto, setTimeout, clearTimeout, setInterval: () => 0, clearInterval: () => {},
  })
  const stubs: Record<string, unknown> = {
    '@vibeface/client/identity/context.tsx': { useDevice: () => device },
    '@vibeface/client/workspace/inbox.ts': { openJoins: () => joins },
    '@/components/arc/product-kit': new Proxy({
      toast: () => {},
      claimFocus: () => {},
      useAction: () => ({ busy: null, error: null, run: async (_name: string, fn: () => Promise<void>) => fn() }),
    }, { get: (target, key) => key in target ? (target as Record<string | symbol, unknown>)[key] : String(key) }),
    './device-icon': { deviceIcon: () => 'Icon' },
    'lucide-react': { CircleX: 'CircleX' },
  }
  const load = moduleLoader(sandbox, (specifier, filename) => {
    if (specifier === 'react') return react
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx, Fragment: 'Fragment' }
    if (specifier in stubs) return stubs[specifier]
    if (specifier.startsWith('@vibeface/client/')) return load(resolve(clientRoot, specifier.slice(17)))
    if (specifier.startsWith('@vibeface/uiarc/')) return new Proxy({}, { get: (_target, key) => String(key) })
    if (!specifier.startsWith('.') && !specifier.startsWith('@/')) return createRequire(filename)(specifier)
    const base = specifier.startsWith('@/') ? resolve(appRoot, specifier.slice(2)) : resolve(dirname(filename), specifier)
    const file = extname(base) ? base : [`${base}.ts`, `${base}.tsx`].find((candidate) => { try { readFileSync(candidate); return true } catch { return false } })!
    return load(file)
  })
  const mod = load(resolve(appRoot, 'features/devices/join.tsx'))
  const renderList = (props: Record<string, unknown>) => {
    activeHooks = listHooks
    listHooks.reset()
    const out = (mod.JoinRequests as (p: Record<string, unknown>) => unknown)(props)
    for (const run of listHooks.afterRender.splice(0)) run()
    return out
  }
  const renderCard = (props: Record<string, unknown>) => {
    activeHooks = cardHooks
    cardHooks.reset()
    const out = (mod.JoinCard as (p: Record<string, unknown>) => unknown)(props)
    for (const run of cardHooks.afterRender.splice(0)) run()
    return out
  }
  try {
    // Auto-start j-1 once
    const listTree = renderList({ inviteId: 'inv-1' })
    const cardProps = walk(listTree).find((node) => typeof node.type === 'function' && (node.type as Function).name === 'JoinCard')?.props
    assert.ok(cardProps)
    renderCard(cardProps)
    await settle()
    assert.deepEqual(startedCalls, ['j-1'])

    // Remounting JoinCard while j-1 is still active in joins does NOT re-start because `started` retains it
    cardHooks.remount()
    renderCard(cardProps)
    await settle()
    assert.deepEqual(startedCalls, ['j-1'])

    // Removing j-1 from active joins prunes it from `started`
    joins = []
    renderList({ inviteId: 'inv-1' })
    await settle()

    // Remounting JoinCard for j-1 after it was pruned starts it again (proving it was pruned)
    joins = [{ join_id: 'j-1', invite_id: 'inv-1', device_id: 'dev-1', kind: 'client', name: 'Phone', status: 'pending', code: null, admin_id: null }]
    renderList({ inviteId: 'inv-1' })
    cardHooks.remount()
    const reseenCard = renderCard(cardProps)
    await settle()
    assert.deepEqual(startedCalls, ['j-1', 'j-1'])

    // Clicking reject removes j-1 from `started` as well
    const rejectBtn = walk(reseenCard).find((node) => node.type === 'Button' && node.props.children === '拒绝')
    assert.ok(rejectBtn)
    await rejectBtn.props.onClick()
    await settle()
    cardHooks.remount()
    renderCard(cardProps)
    await settle()
    assert.deepEqual(startedCalls, ['j-1', 'j-1', 'j-1'])
  } finally { listHooks.remount(); cardHooks.remount() }
})

test('Web Chat prunes entered animation keys under reduced motion and caps retained keys', () => {
  let reducedMotion = true
  const harness = loadComponent('components/arc/conversation-thread.tsx', {
    '@/features/chat/elements/message': { Message: 'Message' },
    'lucide-react': { ArrowDown: 'ArrowDown' },
  }, {
    matchMedia: () => ({ matches: reducedMotion }),
    ResizeObserver: class { observe() {} disconnect() {} },
  })
  const sending = (id: string) => ({
    key: id,
    message: { message_id: id, role: 'user', text: id, state: 'sending', created_at_ms: 1 },
  })
  try {
    // Under prefers-reduced-motion: reduce, newly sending messages never get message-enter
    harness.render('Chat', { entries: [sending('m-init')], empty: null })
    const reducedTree = harness.render('Chat', { entries: [sending('m-init'), sending('m-new')], empty: null })
    const reducedEntered = walk(reducedTree).filter((node) => typeof node.props.className === 'string' && node.props.className.includes('message-enter'))
    assert.equal(reducedEntered.length, 0)

    // Without reduced motion, entered is capped at 64 and prunes removed entries
    reducedMotion = false
    const many = [sending('m-init'), ...Array.from({ length: 80 }, (_, index) => sending(`m-${index}`))]
    const fullTree = harness.render('Chat', { entries: many, empty: null })
    const enteredNodes = walk(fullTree).filter((node) => typeof node.props.className === 'string' && node.props.className.includes('message-enter'))
    assert.equal(enteredNodes.length, 64, 'entered set is bounded at 64 entries')
    assert.equal(enteredNodes.some((node) => node.props['data-history-key'] === 'm-0'), false, 'oldest entered keys are evicted')
    assert.equal(enteredNodes.some((node) => node.props['data-history-key'] === 'm-79'), true, 'newest entered keys are retained')

    // Removing entries prunes them from entered so re-appearing keys are not stale
    const shrunkTree = harness.render('Chat', { entries: [sending('m-init')], empty: null })
    const afterPrune = walk(shrunkTree).filter((node) => typeof node.props.className === 'string' && node.props.className.includes('message-enter'))
    assert.equal(afterPrune.length, 0)
  } finally { harness.close() }
})
