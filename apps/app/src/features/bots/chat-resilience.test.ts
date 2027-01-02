import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import * as mood from '@vibeface/client/avatar/mood.ts'
import * as phoneHistory from '@vibeface/client/bot-history.ts'
import * as work from '@vibeface/client/bot-work.ts'
import * as bots from '@vibeface/client/bots.ts'
import * as botsStore from '@vibeface/client/bots-store.ts'
import * as execution from '@vibeface/client/execution-target.ts'
import * as nodes from '@vibeface/client/nodes.ts'
import * as submission from '@vibeface/client/ticket-submission.ts'
import * as tickets from '@vibeface/client/tickets.ts'
import { hookHarness, moduleLoader } from '../../lib/test-harness.ts'
import * as settings from '../../../../mobile/src/features/bots/bot-settings-state.ts'
import * as pins from '../../../../mobile/src/features/chat/bot-im-pins.ts'
import * as time from '../../../../mobile/src/lib/time.ts'

type Element = { type: any; key?: string; props: Record<string, any> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const ui = new Proxy({}, { get: (_, name) => name === '__esModule' ? false : String(name) })
function elements(node: unknown): Element[] {
  if (Array.isArray(node)) return node.flatMap(elements)
  if (!node || typeof node !== 'object' || !('props' in node)) return []
  return [node as Element, ...elements((node as Element).props.children)]
}
function text(node: unknown): string {
  if (Array.isArray(node)) return node.map(text).join('')
  if (node && typeof node === 'object' && 'props' in node) return text((node as Element).props.children)
  return typeof node === 'string' || typeof node === 'number' ? String(node) : ''
}
const file = (path: string) => fileURLToPath(new URL(path, import.meta.url))
const tick = () => new Promise(resolve => setImmediate(resolve))

const bot: bots.BotProfile = { bot_id: 'b', name: '林间', agent: 'codex', revision: 'r', revision_order: '1', instructions: '', project: '', memory: '', cwd: '', call_ref: 'c', updated_at_ms: 1 }
const draft = { title: '整理日志', prompt: '看看日志', cwd: '/work', agent: 'codex', target_node: 'n1', model: null }
const ticket: tickets.TicketDetail = { ...draft, ticket_id: `tkt-${'a'.repeat(64)}`, call_ref: 't', dispatcher: 'n1', state: 'open', created_at_ms: 1, updated_at_ms: 1, result_text: '' }
const pending: bots.BotProposal = { proposal_id: 'p1', draft, state: 'pending', decision_ref: null, ticket_id: null, ticket: null }
const { prompt: _prompt, result_text: _result, ...summary } = ticket
const linked: bots.BotProposal = { proposal_id: 'p2', draft, state: 'linked', decision_ref: 'd', ticket_id: ticket.ticket_id, ticket: { ...summary, outcome: null, failure_reason: null, cancel_reason: null, finished_at_ms: null } }
const threadOf = (...proposals: bots.BotProposal[]): bots.BotThread => ({ bot, messages: [{ message_id: 'm', role: 'assistant', content: '好的', created_at_ms: 1, proposals }] })

function harness(os = 'android', modules: Record<string, unknown> = {}) {
  const hooks = hookHarness(true)
  const timers: (() => void)[] = []
  const clock = { now: 1_000_000 }
  const values = new Map<string, string>()
  const storage = { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value) } }
  const app = {
    ready: { principal: { network_id: 'net', device_id: 'phone' }, entry: { device_id: 'n1' }, generation: 1, isCurrent: () => true, subscribe: () => () => {}, rpc: async (_method: string, _params: unknown): Promise<unknown> => ({}) } as any,
    state: { connected: true, networkId: 'net', bots: [bot], nodes: [], threads: {}, composers: {}, proposalDecisions: {}, updateStateByBot: {} } as any,
  }
  const store = { getState: () => app.state, selectBot: async () => {}, refreshThread: async () => true, refreshNodes: async () => true }
  const react = { ...hooks.react, useReducer: () => [0, () => {}], useSyncExternalStore: (_: unknown, read: () => unknown) => read() }
  const known: Record<string, unknown> = {
    react,
    'react/jsx-runtime': { jsx, jsxs: jsx, Fragment: 'Fragment' },
    'react-native': new Proxy({ Platform: { OS: os } } as Record<string, unknown>, { get: (target, name: string) => target[name] ?? name }),
    'react-native-safe-area-context': { SafeAreaView: 'SafeAreaView', useSafeAreaInsets: () => ({ bottom: 0 }) },
    'react-native-reanimated': { useReducedMotion: () => true },
    'expo-router': { Stack: { Screen: 'Screen' }, router: { push() {} }, useRouter: () => ({ push() {} }), useLocalSearchParams: () => ({ botId: 'b', ticketId: ticket.ticket_id }), useFocusEffect() {}, usePreventRemove() {} },
    '@tanstack/react-router': { Link: 'Link', createFileRoute: () => (options: object) => ({ ...options, useParams: () => ({ ticketId: ticket.ticket_id }) }) },
    '@vibeface/client/avatar/mood.ts': mood,
    '@vibeface/client/bot-history.ts': phoneHistory,
    '@vibeface/client/bot-work.ts': work,
    '@vibeface/client/bots.ts': bots,
    './bots.ts': bots,
    '@vibeface/client/bots-store.ts': botsStore,
    '@vibeface/client/execution-target.ts': execution,
    '@vibeface/client/nodes.ts': nodes,
    '@vibeface/client/ticket-submission.ts': submission,
    '@vibeface/client/tickets.ts': tickets,
    './tickets.ts': tickets,
    '@vibeface/client/identity/context.tsx': { useDevice: () => ({ ready: app.ready, displayScope: { network_id: 'net' } }) },
    '@vibeface/client/bots-context.tsx': { useBots: () => ({ state: app.state, store }) },
    './bots-context.tsx': { useBotsState: () => app.state },
    '@/lib/utils': { cn: (...parts: unknown[]) => parts.filter(Boolean).join(' ') },
    './bot-settings-state': settings,
    '@/platform/storage': { storage },
    ...modules,
  }
  const load = moduleLoader(createContext({
    Date: class extends Date { static now() { return clock.now } },
    setTimeout: (run: () => void) => timers.push(run), clearTimeout() {},
  }), name => name === '@vibeface/client/proposal-card-state.ts' ? load(file('../../../../../packages/client/src/proposal-card-state.ts')) : known[name] ?? ui)
  const render = (component: unknown, props: object = {}) => {
    hooks.reset()
    const tree = (component as (props: object) => Element)(props)
    for (const effect of hooks.afterRender.splice(0)) effect()
    return tree
  }
  return { app, hooks, timers, clock, storage, load, render }
}

test('ticket cards survive a disconnect and the Android list keeps its scroll view across reconnects', () => {
  const h = harness('android', {
    '@/data/context': { useWorkspace: () => ({ networkId: 'net', deviceId: 'phone' }) },
    '@/features/bots/phone-context': { usePhoneBots: () => phone },
    '@/features/bots/bot-settings-state': settings,
    '@/features/chat/bot-im-pins': pins,
    '@/features/chat/use-bot-timeline': { useBotTimeline: () => ({ controls: {}, scrollProps: {} }) },
    '@/lib/time': time,
    '@/lib/use-clipboard': { useClipboardAction: () => ({}) },
  })
  const history = new phoneHistory.PhoneHistory(h.storage, 'net', 'phone')
  const phone = { history, settings: new Map(), proposals: new Map() }
  const thread = threadOf(pending, linked)
  history.remember([bot], thread)
  assert.deepEqual(new phoneHistory.PhoneHistory(h.storage, 'net', 'phone').view('b').messages[0].proposals, [pending, linked])

  const Screen = h.load(file('../../../../mobile/app/bot/[botId].tsx')).default as () => Element
  const { type, props } = Screen()
  const read = () => {
    const all = elements(h.render(type, props))
    return { refresh: all.find(item => item.type === 'ScrollView')!.props.refreshControl, cards: all.filter(item => item.type === 'MobileProposalCard').length }
  }
  h.app.state.threads = { b: { thread } }
  assert.equal(read().refresh.props.enabled, true)
  h.app.ready = null
  h.app.state = { ...h.app.state, connected: false, networkId: null, bots: [], threads: {} }
  const offline = read()
  assert.equal(offline.cards, 2)
  assert.equal(offline.refresh.type, 'RefreshControl')
  assert.equal(offline.refresh.props.enabled, false)
})

const cards = [
  ['mobile', '../../../../mobile/src/features/bots/proposal-card.tsx', 'MobileProposalCard'],
  ['web', './proposal-card.tsx', 'ProposalCard'],
] as const

function card(path: string, name: string, proposal: bots.BotProposal) {
  const h = harness()
  h.app.state.threads = { b: { thread: threadOf(proposal) } }
  const component = h.load(file(path))[name]
  const props = { proposal, editKey: 'k', nodes: [], decisionState: botsStore.emptyProposalDecisionState(), rpc: async () => ({}), onDispatch: async () => {}, onDismiss: async () => {}, onRefresh() {}, onClearError() {} }
  return { ...h, props, show: () => h.render(component, props) }
}
const enabledButtons = (tree: Element) => elements(tree).filter(item => item.type === 'Button' && !item.props.disabled)

for (const [client, path, name] of cards) {
  test(`${client}: a just-dispatched card waits for sync before offering recovery`, () => {
    const c = card(path, name, { ...pending, state: 'dispatching', decision_ref: 'd', ticket_id: ticket.ticket_id })
    assert.match(text(c.show()), /派发中/)
    assert.equal(elements(c.show()).some(item => item.type === 'Button'), false)
    c.props.decisionState = { ...c.props.decisionState, uncertain: true, error: '结果未知' }
    assert.match(text(c.show()), /检查并继续派发/)
    c.props.decisionState = botsStore.emptyProposalDecisionState()
    c.clock.now += tickets.TICKET_SYNC_GRACE_MS
    c.timers.shift()!()
    assert.match(text(c.show()), /检查并继续派发/)
    c.hooks.remount()
    assert.match(text(c.show()), /检查并继续派发/, 'reopening does not restart the wait')
  })

  test(`${client}: saved cards are read-only until the live thread has them`, () => {
    for (const proposal of [pending, linked, { ...pending, state: 'dispatching' as const, decision_ref: 'd' }]) {
      const c = card(path, name, proposal)
      // A warm reconnect keeps the connection object while the Bot store is offline.
      c.app.state = { ...c.app.state, connected: false, threads: {} }
      const tree = c.show()
      assert.match(text(tree), /整理日志/)
      assert.deepEqual(enabledButtons(tree).map(text), [])
      c.app.state = { ...c.app.state, connected: true, threads: { b: { thread: threadOf() } } }
      assert.deepEqual(enabledButtons(c.show()).map(text), [])
      if (proposal.state !== 'dispatching') {
        c.app.state = { ...c.app.state, threads: { b: { thread: threadOf(proposal) } } }
        assert.ok(enabledButtons(c.show()).length > 0)
      }
    }
  })
}

for (const [client, path] of [['mobile', '../../../../mobile/app/ticket/[ticketId].tsx'], ['web', '../../routes/_app/tickets.$ticketId.tsx']]) {
  test(`${client}: opening a ticket that has not synced yet waits instead of failing`, async () => {
    let release = () => {}
    const h = harness('android', { '@vibeface/client/tickets.ts': { ...tickets, awaitTicket: (rpc: tickets.RpcCaller, id: string, wait: Parameters<typeof tickets.awaitTicket>[2]) =>
      tickets.awaitTicket(async (method, params) => { await new Promise<void>(resolve => { release = resolve }); return rpc(method, params) }, id, { ...wait, intervalMs: 0 }) } })
    await bots.decideBotProposal(async () => threadOf(linked), { bot_id: 'b', proposal_id: 'p2', call_ref: 'd', decision: 'dispatch', draft })
    let reads = 0
    h.app.ready.rpc = async (method: string) => {
      if (method === 'nodes') return { nodes: [] }
      if (++reads === 1) throw new Error('ticket not found')
      return ticket
    }
    const loaded = h.load(file(path)) as any
    const Screen = loaded.default ?? loaded.Route.component
    h.render(Screen)
    release()
    await tick()
    assert.match(text(h.render(Screen)), /正在同步这张工单/)
    await new Promise(resolve => setTimeout(resolve, 5))
    release()
    await tick()
    const shown = h.render(Screen)
    assert.doesNotMatch(text(shown), /正在同步这张工单|找不到/)
    assert.ok(text(shown).includes('整理日志') || elements(shown).some(item => item.props.title === '整理日志'))
  })
}
