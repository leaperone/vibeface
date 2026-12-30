import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { hookHarness, moduleLoader } from '../../../app/src/lib/test-harness.ts'
import { listTime, showMessageTime } from '../lib/time.ts'

type Element = { type: string; props: Record<string, any> }
const jsx = (type: string, props: Element['props']): Element => ({ type, props })
const ui = new Proxy({}, { get: (_, name) => String(name) })
function elements(node: unknown): Element[] {
  if (Array.isArray(node)) return node.flatMap(elements)
  if (!node || typeof node !== 'object' || !('props' in node)) return []
  const item = node as Element
  return [item, ...elements(item.props.children)]
}

function inbox(overrides: Record<string, unknown> = {}) {
  const hooks = hookHarness(true)
  const paths: unknown[] = []
  const state = { connected: true, bots: [], threads: {}, composers: {}, ...overrides }
  const load = moduleLoader(createContext({}), name => {
    if (name === 'react') return hooks.react
    if (name === 'react/jsx-runtime') return { jsx, jsxs: jsx }
    if (name === 'expo-router') return { Stack: { Screen: 'Screen' }, useFocusEffect() {}, router: { push: (path: unknown) => paths.push(path) } }
    if (name === '@/data/context') return { useWorkspace: () => ({ connection: {} }) }
    if (name === '@vibeface/client/bot-history.ts') return { phoneReplies: () => false }
    if (name === '@/features/bots/phone-context') return { usePhoneBots: () => overrides.phone ?? null }
    if (name === '@/lib/time') return { listTime }
    if (name === '@vibeface/client/bots-context.tsx') return { useBots: () => ({ state, store: { resetCreateError() {} } }) }
    return ui
  })
  const Home = load(fileURLToPath(new URL('../../app/index.tsx', import.meta.url))).default as () => Element
  const root = Home()
  const all = elements(root)
  const list = all.find(item => item.type === 'FlatList')!
  const header = all.find(item => item.type === 'Screen')!
  return { root, paths, list: list.props, plus: header.props.options.headerRight() }
}

test('the inbox keeps native height, opens a conversation directly and preserves the new Bot action', () => {
  const bot = { bot_id: 'b', name: '林间', updated_at_ms: 100 }
  const threads = { b: { thread: { messages: [{ role: 'assistant', content: '最新回复', created_at_ms: 100 }] } } }
  const { root, paths, list, plus } = inbox({ bots: [bot], threads })
  assert.equal(root.props.style.flex, 1)
  assert.equal(list.contentInsetAdjustmentBehavior, 'automatic')
  const row = list.renderItem({ item: list.data[0] })
  assert.ok(elements(row).some(item => item.props.children === '最新回复'))
  row.props.onPress()
  plus.props.onPress()
  assert.equal(JSON.stringify(paths), JSON.stringify([{ pathname: '/bot/[botId]', params: { botId: 'b' } }, '/new-bot']))
})

test('an unreadable or disconnected list does not tell the user they have no Bots', () => {
  const failed = inbox({ listError: '读取失败' }).list
  assert.ok(elements(failed.ListHeaderComponent).some(item => item.props.children === '读取失败'))
  assert.ok(!failed.ListEmptyComponent)
  assert.ok(!inbox({ connected: false }).list.ListEmptyComponent)
  const empty = inbox({ connected: false, phone: { history: { list: () => [] } } }).list
  assert.ok(elements(empty.ListEmptyComponent).some(item => String(item.props.children).includes('连上节点后会自动同步')))
  assert.ok(elements(inbox().list.ListEmptyComponent).some(item => item.props.children === '还没有 Bot'))
})

test('draft and pending delivery previews take precedence over the last reply', () => {
  const bot = { bot_id: 'b', name: '林间', updated_at_ms: 100 }
  const threads = { b: { thread: { messages: [{ role: 'assistant', content: '旧消息', created_at_ms: 100 }] } } }
  for (const [draft, expected] of [
    [{ text: '未发送' }, '草稿：未发送'],
    [{ text: '未发送', sending: true }, '正在发送…'],
    [{ text: '未发送', uncertain: true }, '发送结果待确认'],
  ] as const) {
    const { list } = inbox({ bots: [bot], threads, composers: { b: draft } })
    const row = elements(list.renderItem({ item: bot }))
    assert.ok(row.some(item => item.props.children === expected))
    assert.ok(!row.some(item => item.props.children === '旧消息'))
  }
})

test('an outdated conversation does not show an old reply or an unverified live status', () => {
  const bot = { bot_id: 'a', name: '林间', updated_at_ms: 300 }
  const threads = { a: { thread: { bot: { updated_at_ms: 100 }, pending: 'turn', messages: [
    { role: 'user', content: '旧消息', created_at_ms: 200 },
  ] } } }
  const { list } = inbox({ bots: [bot], threads, selectedBotId: 'b' })
  const row = elements(list.renderItem({ item: bot }))
  assert.ok(row.some(item => item.props.children === '轻点查看最新对话'))
  assert.ok(!row.some(item => item.props.children === '正在思考…'))
})

test('a conversation continued on the phone rises to the top and shows its pending status', () => {
  const bots = [{ bot_id: 'b', name: 'Bot B', updated_at_ms: 200 }, { bot_id: 'a', name: 'Bot A', updated_at_ms: 100 }]
  const phone = { history: {
    list: () => bots,
    lastActivity: (id: string) => id === 'a' ? 300 : 0,
    view: (id: string) => id === 'a' ? {
      messages: [{ role: 'assistant', created_at_ms: 300, content: '最新回复' }], pending: 1, draft: '',
    } : undefined,
  } }
  const { list } = inbox({ bots, phone, connected: false })
  assert.equal(list.data[0].bot_id, 'a')
  assert.equal(bots[0].bot_id, 'b')
  const row = elements(list.renderItem({ item: list.data[0] }))
  assert.ok(row.some(item => item.props.children === '待同步'))
  assert.ok(row.some(item => item.props.children === '最新回复'))
})

test('a short exchange has one timestamp, with gaps and errors still visible', () => {
  const base = new Date(2026, 5, 1, 10, 0).getTime()
  const messages = [0, 1, 9, 10].map((minutes, i) => ({
    created_at_ms: base + minutes * 60_000, role: i === 2 ? 'error' : 'assistant',
  }))
  assert.deepEqual(messages.map((_, i) => showMessageTime(messages, i)), [false, true, true, true])
})

test('home focus effect avoids duplicate startup refresh on connect and still refreshes when returning to the screen', () => {
  const hooks = hookHarness(true)
  let focusCallback = () => {}
  const refreshCalls: Array<{ background?: boolean } | undefined> = []
  const state: Record<string, unknown> = { connected: false, bots: [], threads: {}, composers: {} }
  const store = {
    resetCreateError() {},
    getState: () => state,
    refreshAll(opts?: { background?: boolean }) {
      refreshCalls.push(opts)
      return Promise.resolve()
    },
  }
  const load = moduleLoader(createContext({}), name => {
    if (name === 'react') return hooks.react
    if (name === 'react/jsx-runtime') return { jsx, jsxs: jsx }
    if (name === 'expo-router') return {
      Stack: { Screen: 'Screen' },
      useFocusEffect(cb: () => void) {
        if (cb !== focusCallback) {
          focusCallback = cb
          cb()
        }
      },
      router: { push() {} },
    }
    if (name === '@/data/context') return { useWorkspace: () => ({ connection: {} }) }
    if (name === '@/features/bots/phone-context') return { usePhoneBots: () => null }
    if (name === '@/lib/time') return { listTime }
    if (name === '@vibeface/client/bots-context.tsx') return { useBots: () => ({ state, store }) }
    return ui
  })
  const Home = load(fileURLToPath(new URL('../../app/index.tsx', import.meta.url))).default as () => Element

  // Initial mount while offline: no refresh.
  hooks.reset()
  Home()
  assert.equal(refreshCalls.length, 0)

  // Transport connects while Home stays focused: useFocusEffect callback identity stays stable -> no duplicate refresh.
  state.connected = true
  state.bots = [{ bot_id: 'b', name: '林间', updated_at_ms: 100 }]
  hooks.reset()
  Home()
  assert.equal(refreshCalls.length, 0, 'connecting while already focused must not duplicate setTransport refresh')

  // Returning to Home after leaving triggers a background refresh via the focus callback.
  focusCallback()
  assert.equal(refreshCalls.length, 1)
  assert.equal(refreshCalls[0]?.background, true)
})
