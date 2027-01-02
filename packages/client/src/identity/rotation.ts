import { useEffect, useRef, useState } from 'react'
import { base64ToBytes, bytesToBase64 } from '../lib/byte-codec.ts'
import { array, isRecord, messageOf, nodeNow, record, same, text } from '../lib/node.ts'
import type { MembershipView, ReadyConnection } from '../lib/node.ts'
import type { Platform } from '../lib/platform.ts'
import { recoveryCopy } from './copy.ts'

/** How a password change stands, kept by the provider so a reconnect or a remounted form still shows it. */
export type RotationStatus = {
  busy: boolean
  /** Sent, and its outcome is not known yet: only this same change may go on. */
  pending: boolean
  done: boolean
  error: string
}
export type RotationControls = {
  rotation: RotationStatus
  /** Reads how the pending change stands, and sends that same change again only when it never arrived. */
  resumeRotation(): Promise<void>
  clearRotationError(): void
}

/** The change a kept file belongs to. `pending` holds the exact signed request until the directory settles it. */
export type Rotation = {
  networkId: string; key: string; epoch: number
  pending?: { genesis: unknown; checkpoints: unknown[]; previous?: string }
}
export type UnsavedRecovery = { name: string; code: string; attempted: boolean }
export type KeptRecovery = UnsavedRecovery & { bytes: Uint8Array; rotation?: Rotation }

const UNSAVED_KEY = 'vibeface.unsaved-recovery'
const ROTATED_KEY = 'vibeface.rotated-recovery'
/** How long a lost answer waits for the reconnect before it is reported as unknown. */
export const ROTATION_WAIT_MS = 8000

/** This tab's session storage, where it exists: a reload keeps the sealed file, closing the tab drops it. */
function tabStorage(): Storage | null { try { return globalThis.sessionStorage ?? null } catch { return null } }

function parseRotation(value: unknown): Rotation | null {
  if (!isRecord(value) || typeof value.networkId !== 'string' || typeof value.key !== 'string' || typeof value.epoch !== 'number') return null
  const { networkId, key, epoch, pending } = value
  if (pending === undefined) return { networkId, key, epoch }
  if (!isRecord(pending) || !Array.isArray(pending.checkpoints) || !pending.checkpoints.length) return null
  return { networkId, key, epoch, pending: { genesis: pending.genesis, checkpoints: pending.checkpoints, ...typeof pending.previous === 'string' ? { previous: pending.previous } : {} } }
}
const serialize = (file: KeptRecovery) => JSON.stringify({ name: file.name, code: file.code, attempted: file.attempted, data: bytesToBase64(file.bytes), ...file.rotation ? { rotation: file.rotation } : {} })
function parse(raw: string | null | undefined): KeptRecovery | null {
  try {
    const value: unknown = JSON.parse(raw || 'null')
    if (!isRecord(value)) return null
    const { name, code, attempted, data } = value
    if (typeof name !== 'string' || /[\\/]/.test(name) || typeof code !== 'string' || !/^[A-F0-9]{8}$/.test(code) || !name.startsWith(`vibeface-recovery-${code}`) || typeof data !== 'string') return null
    const rotation = value.rotation === undefined ? undefined : parseRotation(value.rotation)
    if (rotation === null) return null
    return { name, code, attempted: attempted === true, bytes: base64ToBytes(data), ...rotation ? { rotation } : {} }
  } catch { return null }
}

/**
 * A password change takes effect before its file is handed out, so until confirmed that sealed file outlives a closed
 * tab in this device's storage. A recovery's file, saved before it is sent, stays in the tab.
 */
export function keptStorage(platform: Platform) {
  return {
    load(): KeptRecovery | null {
      try { return platform.recoveryStorage ? parse(platform.recoveryStorage.read()) : parse(platform.storage.getItem(ROTATED_KEY)) ?? parse(tabStorage()?.getItem(UNSAVED_KEY)) } catch { return null }
    },
    save(next: KeptRecovery | null) {
      const serialized = next && serialize(next)
      if (platform.recoveryStorage) { platform.recoveryStorage.write(serialized); return }
      const tab = tabStorage()
      if (next?.rotation) {
        const value = serialize(next)
        try { platform.storage.setItem(ROTATED_KEY, value); if (platform.storage.getItem(ROTATED_KEY) !== value) throw new Error() }
        catch { throw new Error(`${platform.self}无法保存新的恢复文件。允许保存本地数据后重试。`) }
        tab?.removeItem(UNSAVED_KEY)
        return
      }
      if (serialized) tab?.setItem(UNSAVED_KEY, serialized); else tab?.removeItem(UNSAVED_KEY)
      let rotated: string | null = null
      try { rotated = platform.storage.getItem(ROTATED_KEY) } catch {}
      if (rotated) platform.storage.setItem(ROTATED_KEY, '')
    },
  }
}

type Standing = 'applied' | 'open' | 'dead' | 'behind'
/** What a verified directory says of a change. Each checkpoint takes the next epoch, so one taken by another is final. */
export function standing(rotation: Rotation, checkpoints: unknown[], view: MembershipView): Standing {
  if (view.recovery_key === rotation.key) return 'applied'
  if (!rotation.pending) return view.epoch >= rotation.epoch ? 'dead' : 'behind'
  const last = checkpoints.length ? Number(record(checkpoints.at(-1)).epoch) : 1
  if (last >= rotation.epoch) return 'dead'
  return last === rotation.epoch - 1 && rotation.pending.checkpoints.slice(0, -1).every((item, index) => same(item, checkpoints[index])) ? 'open' : 'behind'
}

type Link = { nodeId: string; request(method: string, params?: Record<string, unknown>): Promise<unknown> }
type Host = {
  ready: ReadyConnection | null
  directory: MembershipView | null
  kept: { current: KeptRecovery | null }
  setKept(next: KeptRecovery | null): void
  reload(): KeptRecovery | null
  /** The authenticated connection to `networkId` right now, whichever replaced the one a change began on. */
  link(networkId: string): Link | null
  verifiedView(state: unknown, networkId: string, now?: number): MembershipView
  applied(view: MembershipView, answer: Record<string, unknown>): void
  handOver(): Promise<void>
}

const refused = (cause: unknown) => cause instanceof Error && 'responded' in cause && cause.responded === true && (cause as { code?: unknown }).code !== 'outcome_unknown'
export type PreparedRotation = { code: string; name: string; bytes: Uint8Array; networkId: string; genesis: unknown; checkpoints: unknown[]; events: unknown }

export function useRotation(host: Host) {
  const latest = useRef(host)
  latest.current = host
  const running = useRef(false)
  const wake = useRef<(() => void) | null>(null)
  const [status, setStatus] = useState({ busy: false, done: false, error: '' })
  const held = () => latest.current.kept.current
  const holds = (rotation: Rotation) => held()?.rotation?.key === rotation.key && !!held()?.rotation?.pending

  function judge(rotation: Rotation, value: unknown) {
    const answer = record(value)
    const view = latest.current.verifiedView(answer.state, rotation.networkId, nodeNow(answer))
    return { answer, view, standing: standing(rotation, array(record(answer.state).checkpoints), view) }
  }
  async function read(rotation: Rotation) {
    const link = latest.current.link(rotation.networkId)
    if (!link) throw new Error(recoveryCopy.rotateUnknown)
    return { link, ...judge(rotation, await link.request('directory')) }
  }
  function settle(rotation: Rotation, view: MembershipView, answer: Record<string, unknown>) {
    const file = held()
    if (!file || !holds(rotation)) return
    const { networkId, key, epoch } = rotation
    // If this write fails the pending record stays, and the next read settles it again.
    latest.current.setKept({ ...file, rotation: { networkId, key, epoch } })
    latest.current.applied(view, answer)
    setStatus(now => ({ ...now, done: true, error: '' }))
  }
  function drop(rotation: Rotation) {
    if (holds(rotation)) latest.current.setKept(parse(rotation.pending?.previous))
  }
  /** Settles a final answer; false while the change is still undecided. */
  function conclude(rotation: Rotation, seen: ReturnType<typeof judge>) {
    if (seen.standing === 'applied') { settle(rotation, seen.view, seen.answer); return true }
    if (seen.standing === 'dead') { drop(rotation); throw new Error(recoveryCopy.rotateConflict) }
    return false
  }
  function reconnected(networkId: string) {
    if (latest.current.link(networkId)) return Promise.resolve()
    return new Promise<void>(resolve => {
      const finish = () => { clearTimeout(timer); wake.current = null; resolve() }
      const timer = setTimeout(finish, ROTATION_WAIT_MS)
      wake.current = () => { if (latest.current.link(networkId)) finish() }
    })
  }
  async function send(rotation: Rotation, link: Link, events: unknown) {
    if (!rotation.pending) return
    const { genesis, checkpoints } = rotation.pending
    let failure: { cause: unknown } | null = null, receipt: ReturnType<typeof judge> | null = null
    try {
      const reply = await link.request('recover', { genesis, checkpoints, events })
      if (isRecord(reply) && isRecord(reply.state)) receipt = judge(rotation, reply)
    } catch (cause) { failure = { cause } }
    if (receipt && conclude(rotation, receipt)) return
    await reconnected(rotation.networkId)
    const seen = await read(rotation).catch(() => null)
    if (!seen) throw new Error(recoveryCopy.rotateUnknown)
    if (conclude(rotation, seen)) return
    // The device that refused this request does not hold it, so nothing changed.
    if (failure && refused(failure.cause) && seen.standing === 'open' && seen.link.nodeId === link.nodeId) {
      drop(rotation)
      throw new Error(`${recoveryCopy.rotateFailed}${messageOf(failure.cause, '换密码')}`)
    }
    throw new Error(seen.standing === 'open' ? recoveryCopy.rotateMissing : recoveryCopy.rotateUnknown)
  }
  async function run(work: () => Promise<void>) {
    if (running.current) throw new Error(recoveryCopy.rotateBusy)
    running.current = true
    setStatus({ busy: true, done: false, error: '' })
    try {
      await work()
      setStatus({ busy: false, done: true, error: '' })
    } catch (cause) {
      setStatus({ busy: false, done: false, error: messageOf(cause, '换密码') })
      throw cause
    } finally { running.current = false }
    await latest.current.handOver().catch(() => {})
  }

  const start = (prepare: () => Promise<PreparedRotation>) => run(async () => {
    // Another tab may have begun a change since this one looked.
    const stored = latest.current.reload()
    if (stored?.rotation && stored.rotation.key !== held()?.rotation?.key) latest.current.setKept(stored)
    const before = held()
    const network = latest.current.ready?.principal.network_id
    if (before?.rotation?.pending && (!network || before.rotation.networkId === network)) throw new Error(recoveryCopy.rotateUnfinished)
    const { code, name, bytes, networkId, genesis, checkpoints, events } = await prepare()
    const last = record(checkpoints.at(-1))
    const link = latest.current.link(networkId)
    if (!link) { bytes.fill(0); throw new Error(recoveryCopy.rotateNotSent) }
    const previous = before?.rotation && !before.rotation.pending && before.rotation.networkId === networkId ? serialize(before) : undefined
    const rotation: Rotation = { networkId, key: text(last.recovery_key), epoch: Number(last.epoch), pending: { genesis, checkpoints, ...previous ? { previous } : {} } }
    try { latest.current.setKept({ name, code, attempted: false, bytes, rotation }) } catch (cause) { bytes.fill(0); throw cause }
    await send(rotation, link, events)
  })
  const resumeRotation = () => run(async () => {
    const rotation = held()?.rotation
    if (!rotation) throw new Error(recoveryCopy.rotateGone)
    if (!rotation.pending) return
    if (!latest.current.link(rotation.networkId)) throw new Error(recoveryCopy.rotateOffline)
    const seen = await read(rotation)
    if (conclude(rotation, seen)) return
    if (seen.standing !== 'open') throw new Error(recoveryCopy.rotateUnknown)
    await send(rotation, seen.link, record(seen.answer.state).events)
  })

  // Every connection and directory change reads how a pending change stands; nothing is sent from here.
  useEffect(() => {
    wake.current?.()
    const rotation = held()?.rotation
    const { ready, directory } = latest.current
    if (!rotation || running.current || !ready?.isCurrent() || ready.principal.network_id !== rotation.networkId) return
    if (!rotation.pending) {
      if (directory?.network_id === rotation.networkId && standing(rotation, [], directory) === 'dead') {
        try { latest.current.setKept(null); setStatus({ busy: false, done: false, error: recoveryCopy.rotateOutdated }) } catch {}
      }
      return
    }
    void read(rotation).then(seen => {
      if (running.current || !holds(rotation)) return
      try {
        if (!conclude(rotation, seen) && seen.standing === 'open') setStatus({ busy: false, done: false, error: recoveryCopy.rotateMissing })
      } catch (cause) { setStatus({ busy: false, done: false, error: messageOf(cause) }) }
    }, () => {})
  }, [host.ready, host.directory])

  const rotation = held()?.rotation
  const network = host.ready?.principal.network_id
  const mine = rotation && (!network || rotation.networkId === network) ? rotation : undefined
  const pending = !!mine?.pending
  const controls: RotationControls = {
    rotation: { busy: status.busy, pending, done: !pending && (status.done || !!mine), error: status.error || (pending && !status.busy ? recoveryCopy.rotateUnknown : '') },
    resumeRotation,
    clearRotationError() { if (!pending && status.error) setStatus(now => ({ ...now, error: '' })) },
  }
  return { start, controls }
}
