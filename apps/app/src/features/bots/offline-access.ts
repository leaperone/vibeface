import type { DisplayScope } from '@vibeface/client/identity/context.tsx'

export interface OfflineBotHomeInput {
  pathname: string
  ready: boolean
  accessKind: 'member' | 'loading' | 'resuming' | 'auth'
  phase: string
  savedEntries: number
  joining: boolean
  recovery: boolean
  recovered: boolean
  identityDeviceId: string | null
  displayScope: DisplayScope | null
}

/**
 * Allows offline access to Bot home (`/`)
 * strictly for an existing authenticated cached network whose device key is loaded.
 * Never weakens identity checks or admits unauthenticated, removed, blocked, or key-lost sessions.
 */
export function canUseOfflineBotHome(input: OfflineBotHomeInput): boolean {
  if (input.ready) return false
  if (input.pathname !== '/') return false
  if (input.accessKind === 'auth') return false
  if (input.accessKind === 'loading' && input.savedEntries <= 0) return false
  if (input.joining || input.recovery || input.recovered) return false
  if (input.phase !== 'reconnecting' && input.phase !== 'connecting') return false
  if (!input.displayScope || !input.identityDeviceId) return false
  return input.displayScope.device_id === input.identityDeviceId
}
