import type { useDevice } from '@vibeface/client/identity/context.tsx'
import type { ConnectionPath } from '@vibeface/client/lib/entrances.ts'

/**
 * How this phone reaches its network right now. `entry`: the device it goes through, as the person named it; `path`: on
 * the LAN, straight across networks or through a Gateway, null with no session; `retryAt`: when the next reconnect starts.
 */
export type Connection = { state: 'connecting' | 'reconnecting' | 'online' | 'syncing' | 'offline'; entry: string; path: ConnectionPath | null; retryAt: number | null }

/**
 * Where this phone stands with the network. `joining`: the invitation went out and an admin must allow it;
 * `code` is the safety code both screens show, null until the admin starts the comparison.
 */
export type Session =
  | { phase: 'unjoined' }
  | { phase: 'joining'; code: string | null; admin?: string }
  | { phase: 'ready' }

export type WorkspaceActions = {
  join: ReturnType<typeof useDevice>['join']
  cancelJoin(): void
}

export type Workspace = {
  networkId: string | null
  deviceId: string | null
  session: Session
  connection: Connection
  actions: WorkspaceActions
}
