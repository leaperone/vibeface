import Constants from 'expo-constants'
import * as Notifications from 'expo-notifications'
import type { ReadyConnection } from '@vibeface/client/lib/node.ts'
import type { NotificationPreferences } from '@vibeface/client/workspace/system-notifications.ts'

export type RemoteNotificationState =
  | { kind: 'off' }
  | { kind: 'unconfigured' }
  | { kind: 'registered' }
  | { kind: 'error'; message: string }

const MAX_TRACKED_KEYS = 64
const states = new Map<string, RemoteNotificationState>()
const listeners = new Set<() => void>()
const work = new Map<string, Promise<RemoteNotificationState>>()
const keyOf = (connection: ReadyConnection) => JSON.stringify([connection.principal.network_id, connection.principal.device_id, connection.entry.device_id])
function publish(key: string, value: RemoteNotificationState) {
  states.delete(key)
  if (states.size >= MAX_TRACKED_KEYS) {
    const oldest = states.keys().next().value
    if (oldest !== undefined) states.delete(oldest)
  }
  states.set(key, value)
  for (const listener of listeners) listener()
  return value
}
function projectId(): string | null {
  const value: unknown = Constants.expoConfig?.extra?.eas?.projectId ?? Constants.easConfig?.projectId
  return typeof value === 'string' && /^[a-f\d]{8}-[a-f\d]{4}-[a-f\d]{4}-[a-f\d]{4}-[a-f\d]{12}$/i.test(value) ? value : null
}

export const remoteNotifications = {
  state(connection: ReadyConnection): RemoteNotificationState { return states.get(keyOf(connection)) ?? { kind: 'off' } },
  watch(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener) } },
  sync(connection: ReadyConnection, preferences: NotificationPreferences) {
    const key = keyOf(connection)
    const previous = work.get(key) ?? Promise.resolve<RemoteNotificationState>({ kind: 'off' })
    const next = previous.catch(() => ({ kind: 'off' as const })).then(async (): Promise<RemoteNotificationState> => {
      if (!connection.isCurrent()) return { kind: 'off' }
      try {
        if (!preferences.enabled || (await Notifications.getPermissionsAsync()).status !== 'granted') {
          await connection.rpc('unregister_push')
          return publish(key, { kind: 'off' })
        }
        const project = projectId()
        if (!project) return publish(key, { kind: 'unconfigured' })
        const token = await Notifications.getExpoPushTokenAsync({ projectId: project })
        if (!connection.isCurrent()) return { kind: 'off' }
        await connection.rpc('register_push', { token: token.data, sound: preferences.sound, badge: preferences.badge, muted_conversations: preferences.mutedConversations })
        return publish(key, { kind: 'registered' })
      } catch {
        return publish(key, { kind: 'error', message: '后台提醒还没连上。检查网络后重试。' })
      }
    })
    work.set(key, next)
    void next.finally(() => { if (work.get(key) === next) work.delete(key) })
    return next
  },
  reset() {
    const hadState = states.size > 0
    states.clear()
    if (hadState) for (const listener of listeners) listener()
  },
}
