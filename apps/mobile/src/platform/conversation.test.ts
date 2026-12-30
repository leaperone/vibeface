import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { hookHarness, moduleLoader } from '../../../app/src/lib/test-harness.ts'
import { DEFAULT_ASSISTANT_CONFIG, type ChatMessage } from '../../../../packages/client/src/assistant-chat.ts'

type Element = { type: string; props: Record<string, any> }
const jsx = (type: string, props: Element['props']): Element => ({ type, props })
const ui = new Proxy({}, { get: (_, name) => String(name) })
function tree(node: any): Element[] {
  if (Array.isArray(node)) return node.flatMap(tree)
  return node?.props ? [node, ...tree(node.props.children)] : []
}
const tick = () => new Promise(resolve => setImmediate(resolve))

function local() {
  const hooks = hookHarness(true)
  let data = { messages: [], pending: null, draft: '', error: null, destination: null }
  const calls: ChatMessage[][] = []
  const modes: string[] = []
  const load = moduleLoader(createContext({}), name => {
    if (name === 'react') return hooks.react
    if (name === 'react/jsx-runtime') return { jsx, jsxs: jsx }
    if (name === 'react-native') return { ...ui, Keyboard: { dismiss() {} }, ScrollView: 'ScrollView', View: 'View' }
    if (name === 'expo-router') return { Stack: { Screen: 'Screen' } }
    if (name === '@/features/chat/local-session') return {
      useLocalSession: () => [data, (fn: (prev: typeof data) => typeof data) => { data = fn(data) }],
    }
    if (name === '@/lib/utils') return { cn: () => '' }
    if (name === '@/lib/time') return { listTime: () => '' }
    if (name === '@vibeface/client/identity/context.tsx') return { useDevice: () => ({ ready: {} }) }
    if (name === '@/platform/assistant-key') return {
      loadAssistantKey: async () => ({ apiBaseUrl: 'https://example.com', apiModel: 'test' }),
      assistantRequest: async ({ mode }: { mode: string }) => { modes.push(mode); return {} },
    }
    if (name === '@vibeface/client/assistant-chat.ts') return {
      DEFAULT_ASSISTANT_CONFIG,
      async sendAssistantMessage(_: unknown, messages: ChatMessage[]) {
        calls.push(messages)
        if (messages.at(-1)?.content === 'fail') throw new Error('private detail')
        return 'reply'
      },
    }
    return ui
  })
  const Screen = load(fileURLToPath(new URL('../../app/chat.tsx', import.meta.url))).default as () => Element
  function render() {
    hooks.reset()
    const nodes = tree(Screen())
    hooks.afterRender.splice(0).forEach(fn => fn())
    return nodes
  }
  function composer() { return render().find(item => item.type === 'ChatComposer')!.props }
  function settings() { render().find(item => item.type === 'Screen')!.props.options.headerRight().props.onPress() }
  render()
  function switchToNode() {
    settings()
    render().find(item => item.type === 'Segmented')!.props.onChange('node_agent')
    settings()
  }
  async function reopen() { hooks.remount(); render(); await tick() }
  return { render, composer, settings, calls, modes, session: () => data, switchToNode, reopen }
}

test('a configured assistant opens in chat, guards double taps, and sends only message text and roles', async () => {
  const app = local()
  await tick()
  assert.ok(!app.render().some(item => item.type === 'Segmented'))
  app.composer().onChangeText('hello')
  const send = app.composer().onSend
  send()
  send()
  assert.equal(app.composer().sending, true)
  await tick()
  assert.equal(app.calls.length, 1)
  assert.equal(JSON.stringify(app.calls[0]), '[{"role":"user","content":"hello"}]')
  assert.equal(app.session().messages.length, 2)
  assert.equal(app.composer().value, '')
  app.switchToNode()
  app.composer().onChangeText('another question')
  assert.equal(app.composer().canSend, false)
  app.composer().onSend()
  await tick()
  assert.equal(app.calls.length, 1)
})

test('a failed local reply restores the exact draft, without committing a turn or displaying remote details', async () => {
  const app = local()
  await tick()
  app.composer().onChangeText(' fail ')
  app.composer().onSend()
  await tick()
  assert.equal(app.session().messages.length, 0)
  assert.equal(app.composer().value, ' fail ')
  assert.ok(app.session().error)
  assert.doesNotMatch(String(app.session().error), /private detail/)
})

test('a local draft survives navigation but a late reply cannot cross a network change or restore a previous session', () => {
  const hooks = hookHarness(true)
  const workspace = { networkId: 'a', deviceId: 'mobile', session: { phase: 'ready' } }
  const load = moduleLoader(createContext({}), name => {
    if (name === 'react') return hooks.react
    if (name === 'react/jsx-runtime') return { jsx, jsxs: jsx }
    if (name === '@/data/context') return { useWorkspace: () => workspace }
    return ui
  })
  const Provider = load(fileURLToPath(new URL('../features/chat/local-session.tsx', import.meta.url))).LocalSessionProvider as (props: object) => Element
  function render() {
    hooks.reset()
    return Provider({}).props.value
  }
  const update = render()[1]
  update((prev: object) => ({ ...prev, draft: 'private draft' }))
  assert.equal(render()[0].draft, 'private draft')
  workspace.networkId = 'b'
  assert.equal(render()[0].draft, '')
  workspace.networkId = 'a'
  render()
  update((prev: object) => ({ ...prev, draft: 'late reply' }))
  assert.equal(render()[0].draft, '')
})

test('a node draft keeps its destination across switching away, including after the first request fails', async () => {
  const app = local()
  await tick()
  app.switchToNode()
  app.composer().onChangeText('fail')
  await app.reopen()
  assert.equal(app.composer().value, 'fail')
  app.composer().onSend()
  await tick()
  await app.reopen()
  assert.equal(app.composer().value, 'fail')
  app.composer().onSend()
  await tick()
  assert.deepEqual(app.modes, ['node_agent', 'node_agent'])
})

test('changing the destination of an unsent draft requires confirmation', async () => {
  const app = local()
  await tick()
  app.composer().onChangeText('private')
  app.switchToNode()
  assert.equal(app.composer().canSend, false)
  app.composer().onSend()
  await tick()
  assert.equal(app.calls.length, 0)
})

test('the node message limit stops the next request and leaves the draft available', async () => {
  const app = local()
  await tick()
  app.switchToNode()
  for (let i = 0; i < 32; i++) {
    app.composer().onChangeText('hello')
    app.composer().onSend()
    await tick()
  }
  app.composer().onChangeText('keep this')
  assert.equal(app.composer().canSend, false)
  app.composer().onSend()
  await tick()
  assert.equal(app.calls.length, 32)
  assert.equal(app.composer().value, 'keep this')
})
