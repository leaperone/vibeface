import { useMemo, useState, type ReactNode } from 'react'
import { BotsProvider } from '@vibeface/client/bots-context.tsx'
import { accessOf } from '@vibeface/client/identity/access.ts'
import { DeviceProvider, useDevice } from '@vibeface/client/identity/context.tsx'
import { entryAddress } from '@vibeface/client/lib/node.ts'
import { connectionPath } from '@vibeface/client/lib/entrances.ts'
import { warmReconnect } from '@vibeface/client/lib/link.ts'
import { openJoins } from '@vibeface/client/workspace/inbox.ts'
import { addressName, entryLabel } from '@vibeface/client/workspace/labels.ts'
import { mobilePlatform } from '@/platform'
import { WorkspaceProvider } from './context'
import type { Connection, Session, Workspace, WorkspaceActions } from './types'

/** 设置页待处理的全局安全与设备事项：待生效恢复、更换恢复密码提示、新设备加入请求。 */
export function useSettingsAttention(): { recovery: boolean; count: number } {
  const device = useDevice()
  const recovery = Boolean(device.pendingRecovery)
  const count = openJoins(device).length + Number(recovery) + Number(device.rotateHint)
  return { recovery, count }
}

/** The real network behind the screens: the shared device and Bot providers, with the connection reshaped for `useWorkspace`. */
export function LiveWorkspace({ children }: { children: ReactNode }) {
  // A factory reset remounts everything below, back to the welcome page.
  const [run, setRun] = useState(0)
  return (
    <DeviceProvider key={run} platform={mobilePlatform} restart={() => setRun((count) => count + 1)}>
      <BotSession>{children}</BotSession>
    </DeviceProvider>
  )
}

// Keep pending receipts through a transport loss, but never across device identities.
function BotSession({ children }: { children: ReactNode }) {
  const { identity } = useDevice()
  return <BotsProvider key={identity?.deviceId}><Device>{children}</Device></BotsProvider>
}

function useConnection(): { session: Session; connection: Connection } {
  const device = useDevice()
  const access = accessOf({ ready: Boolean(device.ready), phase: device.phase, joining: Boolean(device.joining), savedEntries: device.entries.length, invitation: false, offlineRetryMs: null })
  // A recovery still waiting, or one whose new file is not confirmed as saved yet, holds the phone on the join screen.
  const sessionPhase: Session['phase'] = device.recovery || device.ready && device.recovered ? 'unjoined'
    : access.kind === 'member' || access.kind === 'resuming' || access.kind === 'loading' && device.entries.length ? 'ready'
    : device.joining ? 'joining'
    : 'unjoined'
  const joiningCode = sessionPhase === 'joining' ? device.joining?.code ?? null : null
  const joiningAdmin = sessionPhase === 'joining' ? device.joining?.admin ?? '' : ''
  const session = useMemo<Session>(() => sessionPhase === 'joining'
    ? { phase: 'joining', code: joiningCode, admin: joiningAdmin }
    : { phase: sessionPhase }, [sessionPhase, joiningCode, joiningAdmin])
  const { link } = device
  const entry = device.ready?.entry ?? device.entry
  const name = device.ready ? entryLabel({ joined: device.ready.principal.source === 'membership', directory: device.directory, entryId: device.ready.entry.device_id, ownName: device.ready.info.name, address: entryAddress(device.ready.entry) })
    : entry ? device.entryName(entry) || addressName(entryAddress(entry)) : ''
  const recovering = warmReconnect(device)
  const state: Connection['state'] = recovering ? 'reconnecting' : name === null ? 'connecting' : link.kind === 'online' ? (link.catchingUp ? 'syncing' : 'online') : link.kind === 'offline' ? 'offline' : 'connecting'
  const entryName = name ?? ''
  const path = device.ready ? connectionPath(device.ready.entry, device.entrances) : null
  const connection = useMemo<Connection>(() => ({ state, entry: entryName, path, retryAt: device.retryAt }), [state, entryName, path, device.retryAt])
  return { session, connection }
}

function Device({ children }: { children: ReactNode }) {
  const { ready, displayScope, join, cancelJoin } = useDevice()
  const { session, connection } = useConnection()
  const scope = ready?.principal ?? displayScope
  const networkId = scope?.network_id ?? null, deviceId = scope?.device_id ?? null
  const actions = useMemo<WorkspaceActions>(() => ({ join, cancelJoin }), [join, cancelJoin])
  const value = useMemo<Workspace>(() => ({ networkId, deviceId, session, connection, actions }), [networkId, deviceId, session, connection, actions])
  return <WorkspaceProvider key={scope ? `${networkId}:${deviceId}` : null} value={value}>{children}</WorkspaceProvider>
}
