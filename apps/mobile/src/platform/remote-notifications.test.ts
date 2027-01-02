import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { moduleLoader } from '../../../app/src/lib/test-harness.ts'

const preferences = { enabled: true, sound: false, badge: false, mutedConversations: [] }
function fixture() {
  const load = moduleLoader(createContext({}), (specifier) => {
    if (specifier === 'expo-constants') return { __esModule: true, default: { expoConfig: { extra: { eas: { projectId: '11111111-1111-4111-8111-111111111111' } } } } }
    if (specifier === 'expo-notifications') return {
      getPermissionsAsync: async () => ({ status: 'granted' }),
      getExpoPushTokenAsync: async () => ({ data: 'ExpoPushToken[controlled-test]' }),
    }
    throw new Error(`Unexpected dependency: ${specifier}`)
  })
  const remote = load(fileURLToPath(new URL('./remote-notifications.ts', import.meta.url))).remoteNotifications
  assert(remote && typeof remote === 'object' && 'sync' in remote && typeof remote.sync === 'function' && 'reset' in remote && typeof remote.reset === 'function' && 'state' in remote && typeof remote.state === 'function')
  const syncMethod = remote.sync, resetMethod = remote.reset, stateMethod = remote.state
  const connection = {
    principal: { network_id: 'network', device_id: 'phone' }, entry: { device_id: 'node' }, isCurrent: () => true,
    async rpc(method: string) { return { registered: method === 'register_push' } },
  }
  return {
    sync: (conn = connection) => Promise.resolve(Reflect.apply(syncMethod, remote, [conn, preferences])),
    reset: () => Reflect.apply(resetMethod, remote, []),
    state: (conn = connection) => Reflect.apply(stateMethod, remote, [conn]),
    connection,
  }
}

test('reset clears tracked states, and states map evicts oldest entries beyond cap', async () => {
  const f = fixture()
  await f.sync()
  assert.equal((f.state() as { kind: string }).kind, 'registered')
  f.reset()
  assert.equal((f.state() as { kind: string }).kind, 'off')
  await f.sync()
  assert.equal((f.state() as { kind: string }).kind, 'registered')

  // Populate > 64 distinct keys and confirm oldest is evicted
  const firstConn = { ...f.connection, principal: { network_id: 'net-0', device_id: 'phone' } }
  await f.sync(firstConn)
  assert.equal((f.state(firstConn) as { kind: string }).kind, 'registered')
  for (let i = 1; i <= 70; i++) {
    await f.sync({ ...f.connection, principal: { network_id: `net-${i}`, device_id: 'phone' } })
  }
  assert.equal((f.state(firstConn) as { kind: string }).kind, 'off')
})
