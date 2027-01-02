import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { base64ToBytes, bytesToBase64, bytesToHex, sha256Hex } from '../lib/byte-codec.ts'
import type { ActionTransition } from '../lib/action-owner.ts'
import { joinLink, joinTicket, unreachableText, validEndpoint, validTarget } from '../lib/transport.ts'
import type { DeviceChannel, JoinLink } from '../lib/transport.ts'
import { array, boolean, deviceName, entryJson, entryKey, isRecord, messageOf, nodeNow, parseEntry, parseInfo, parseJoinRequest, parseReplay, parseView, record, same, text } from '../lib/node.ts'
import type { ConnectionEntry, EntryInfo, JoinRequest, LocalSetup, Member, MembershipView, PendingRecovery, PublicIdentity, ReadyConnection, RelayGrant } from '../lib/node.ts'
import { firstOpen, takeDialBatch, withFallbackRelays } from '../lib/dial-race.ts'
import { HEARTBEAT_TICK_MS, heartbeat } from '../lib/heartbeat.ts'
import { absorbPush, behind, catchUpParams, hold, noteNotices, settle } from '../lib/replay.ts'
import type { Notices, Vector } from '../lib/replay.ts'
import { shouldAutoConnect } from './connection-lane.ts'
import { joinCopy, nodeJoinCopy, nodeJoinFailure, onlyManagerText, recoveryCopy } from './copy.ts'
import { linkTarget } from './switch-network.ts'
import { hideRecovery, recoveryHidden } from './recovery-notice.ts'
import { approvalMatches, joinMatches, parseApprovalPins, parsePendingJoin, parseWaitRecord, pendingJoinJson, readIdentityRecord, recoveryCheckpointHash, waitRecordJson } from './persistence.ts'
import type { Joining, PendingJoin, WaitRecord } from './persistence.ts'
import { knownDevice, knownDeviceText, spentInvite, spentInviteText } from '../lib/errors.ts'
import { parseChanged } from '../lib/progress.ts'
import type { ChangedEvent } from '../lib/progress.ts'
import { recoveryCode, recoveryFileName, secureKit } from '../lib/secure.ts'
import type { AuthenticationTrust, RecoveryFile } from '../lib/secure.ts'
import { nextLink } from '../lib/link.ts'
import type { Link, LinkEvent } from '../lib/link.ts'
import { candidates, connectionPath, defaultGateway, gatewaysOf, markReached, mergeEntrances, openEntrances, remainingEntrances, storedEntrances, storedGateway, verifiedEntrances } from '../lib/entrances.ts'
import type { Entrance, Gateway, OpenEntrance } from '../lib/entrances.ts'
import type { KeyValue, LanSighting, LocalLaunch, Platform } from '../lib/platform.ts'
import { connectLogSink, failureFields, logSource, reportLog } from '../lib/web-log.ts'
import { recordFailure, requestConversation } from '../lib/error-ref.ts'
import { storageOf } from '../workspace/storage.ts'
import { renewGrant, type HeldGrant } from './relay-grant.ts'

type Phase = 'initializing' | 'blocked' | 'key_lost' | 'disconnected' | 'connecting' | 'reconnecting' | 'unpaired' | 'removed' | 'restarting' | 'erasing' | 'erase_failed' | 'ready'
type Review = { kind: 'bootstrap'; networkId: string } | { kind: 'recovery'; networkId: string; members: Member[]; newManager: Member; requiredNode: string }
type Sensitive = { cancel(): void; download?: () => Promise<void>; bootstrap?: (saved: boolean) => Promise<void>; recover?: (members: Member[], onGenerationChanged?: GenerationChanged) => Promise<void> }
/**
 * `feed`: pushes for the network being subscribed. Those arriving before the first render of this session's ready
 * connection wait in `backlog` until its listeners have subscribed; null once handed over.
 */
type Feed = { networkId: string; backlog: ChangedEvent[] | null; pending?: { seen: Vector; notices?: Notices } }
type Session = { channel: DeviceChannel; entry: ConnectionEntry; info: EntryInfo; generation: number; networkId?: string; feed?: Feed }
/** A relay grant as cached for one network until it expires. */
type CachedGrant = HeldGrant & { networkId: string }
/** `standIn`: `entry` replaces a removed Node and has not answered for this device yet. */
type Reconnect = { entry: ConnectionEntry; networkId: string; attempt: number; standIn?: true }
type AuthenticatedEntry = Omit<Reconnect, 'attempt'>
type GenerationChanged = (transition: ActionTransition<number>) => void
/** This browser's own recovery as its Node last told: waiting until `effectiveAt` on this browser's clock, or stopped. */
type RecoveryWait = { status: 'waiting'; effectiveAt: number | null } | { status: 'stopped' }
type RecoveryCompletion = { active: Session; clientId: string; wait: WaitRecord; recovered: boolean }
/** This computer's own join, as the Node reports it while the manager approves. */
type NodeJoining = { status: 'waiting' | 'confirming' | 'joined'; code?: string; admin?: string }
/** `open`: 加入 may go ahead; `used` or `expired`: the link's computer would refuse it. */
type InviteState = 'open' | 'used' | 'expired'
const inviteState = (value: unknown): InviteState | null => {
  const state = record(value).invite
  return state === 'open' || state === 'used' || state === 'expired' ? state : null
}
/** A fresh invitation; `link` is `vibeface://join/<ticket>`, which the desktop and phone apps open. */
export type Invitation = { link: string; expiresAt: number; readonly inviteId: string }
/** What tabs of this origin tell each other: the leader's new entrance, an outbox change, or local inbox state. */
type TabMessage = { type: 'entrance'; networkId: string; entry: ConnectionEntry } | { type: 'outbox'; networkId: string } | { type: 'ignored-inbox'; networkId: string }
export type Tabs = { leader(): boolean; post(message: TabMessage): void; listen(listener: (message: TabMessage) => void): () => void }
export type DisplayScope = { network_id: string; device_id: string; entry_device_id: string }
type DeviceContextValue = {
  /** Display isolation only; never an authorization source. */
  displayScope: DisplayScope | null
  connectionGeneration(): number
  link: Link; entrances: OpenEntrance[]; tabs: Tabs
  identity: PublicIdentity | null; ready: ReadyConnection | null; entries: ConnectionEntry[]; phase: Phase; error: string
  localAutoAccess: boolean | null; setLocalAutoAccess(enabled: boolean): Promise<void>
  entry: ConnectionEntry | null; info: EntryInfo | null; directory: MembershipView | null
  /** When the Node first saw the current recovery key, if it knows. */
  recoverySince: number | null
  /** A recovery waiting to replace this directory, unless this manager said it was them since the app or page opened. */
  pendingRecovery: PendingRecovery | null; dismissPendingRecovery(): void
  /** Stops the recovery `checkpoint` names; resolves once it is stopped, also when an earlier try already stopped it. */
  vetoRecovery(checkpoint: string): Promise<void>
  /** Confirms a pending recovery; resolves only after its signed directory proves it took effect. */
  approveRecovery(checkpoint: string): Promise<void>
  /** Left by a stop on this device until the recovery key changes: whoever started it holds the file. */
  rotateHint: boolean; dismissRotateHint(): void
  /** The Node's clock minus this browser's, as of the last directory: times in the directory are on the Node's clock. */
  nodeClockOffset: number
  /** This browser's own recovery while it waits, or once a device stopped it. */
  recovery: RecoveryWait | null; pauseRecovery(): void; dismissRecovery(): void
  /** This browser's recovery took effect; its new file still waits to be confirmed as saved. */
  recovered: boolean; finishRecovered(): void
  /** A new recovery file not yet confirmed as saved; `attempted` once a download was handed to the platform. */
  unsavedRecovery: UnsavedRecovery | null
  /** Hands the kept file to the platform again, from a tap, for when the first download was blocked or lost. */
  downloadUnsavedRecovery(): Promise<void>
  /** Drops the kept file once the person confirmed it is saved, or it no longer matters. */
  forgetUnsavedRecovery(): void
  /** The code of this recovery's new file once confirmed as saved, kept until the recovery is finished. */
  savedRecovery: string | null
  joins: JoinRequest[]; joining: Joining | null; review: Review | null; initialInvitation: string; localSetup: LocalSetup | null
  /** Set on the local page of a removed Node, which alone may start it over. */
  removedLocally: boolean; rejoined: boolean; nodeJoining: NodeJoining | null
  rejoin(onGenerationChanged?: GenerationChanged): Promise<void>; joinThisComputer(link: string, name: string, onGenerationChanged?: GenerationChanged): Promise<'joined' | 'cancelled'>; cancelNodeJoin(): Promise<void>
  connect(entry: ConnectionEntry, onGenerationChanged?: GenerationChanged): Promise<void>
  /** After 断开, goes back to the saved network the way a launch does: through any of its ways in. */
  resume(): void
  /** The name this browser last saw a device listed under, kept past its removal. */
  entryName(entry: ConnectionEntry): string; disconnect(): void; leave(): Promise<void>; factoryReset(): Promise<void>; retryNow(): void; saveEntry(entry: ConnectionEntry): void; removeEntry(entry: ConnectionEntry): void
  replaceLostKey(): Promise<void>; join(link: string, name: string, onGenerationChanged?: GenerationChanged): Promise<void>; checkJoin(): Promise<void>; cancelJoin(): void
  /** Whether the link's computer would still take it, asked before the person names this device; null: no answer, so the form stays. */
  checkInvite(link: string): Promise<InviteState | null>
  /** Whether a join link leads into this device's own network, reachable or not, or another one; null: no join link. */
  linkTarget(link: string): 'current' | 'other' | null
  createLocalNetwork(name: string, password: string, nodeName?: string, onGenerationChanged?: GenerationChanged): Promise<void>; openLocalAccess(onGenerationChanged?: GenerationChanged): Promise<void>
  refreshDirectory(): Promise<void>; createInvitation(): Promise<Invitation>
  startApproval(joinId: string): Promise<void>; approveJoin(joinId: string, manage: boolean): Promise<void>; rejectJoin(joinId: string): Promise<void>; revoke(deviceId: string): Promise<void>; setManage(deviceId: string, manage: boolean): Promise<void>; renameDevice(deviceId: string, name: string): Promise<void>
  /** `entry` null: through the first Node the file lists that answers over the access address. */
  beginRecovery(input: { file: RecoveryFile; password: string; name: string; entry: ConnectionEntry | null }, onGenerationChanged?: GenerationChanged): Promise<void>
  replaceRecoveryFile(input: { file: RecoveryFile; oldPassword: string; password: string }): Promise<void>
  downloadBackup(): Promise<void>; confirmBootstrap(saved: boolean): Promise<void>; confirmRecovery(members: Member[], onGenerationChanged?: GenerationChanged): Promise<void>; cancelSensitive(): void
  /** This connection's place in line at a busy Gateway, 1 next; null when it is not waiting. */
  queued: number | null
  /** When the next reconnect attempt starts, `Date.now()` time; null when none is waiting. */
  retryAt: number | null
  /** Where join links and a last-resort reconnect reach a Node by device ID; `defaultGateway` unless the person chose another. */
  gateway: string; defaultGateway: string
  /** Keeps `address` as the access address on this device; null goes back to the default. */
  setGateway(address: string | null): void
}
const DeviceContext = createContext<DeviceContextValue | null>(null)
type UnsavedRecovery = { name: string; code: string; attempted: boolean }
type KeptRecovery = UnsavedRecovery & { bytes: Uint8Array }
const UNSAVED_KEY = 'vibeface.unsaved-recovery'
/** This tab's session storage, where it exists: a reload keeps the sealed file, closing the tab drops it. */
function tabStorage(): Storage | null { try { return globalThis.sessionStorage ?? null } catch { return null } }
function loadKept(platform: Platform): KeptRecovery | null {
  try {
    const value: unknown = JSON.parse((platform.recoveryStorage ? platform.recoveryStorage.read() : tabStorage()?.getItem(UNSAVED_KEY)) ?? 'null')
    if (!value || typeof value !== 'object') return null
    const { name, code, attempted, data } = record(value)
    return typeof name === 'string' && !/[\\/]/.test(name) && typeof code === 'string' && /^[A-F0-9]{8}$/.test(code) && name.startsWith(`vibeface-recovery-${code}`) && typeof data === 'string' ? { name, code, attempted: attempted === true, bytes: base64ToBytes(data) } : null
  } catch { return null }
}
class AuthenticationError extends Error {
  readonly entry?: ConnectionEntry
  constructor(message: string, entry?: ConnectionEntry) {
    super(message)
    this.entry = entry
  }
}
const sinceOf = (response: Record<string, unknown>) => typeof response.recovery_since_ms === 'number' ? response.recovery_since_ms : null
const INVITE_TTL_MS = 10 * 60 * 1000
/** A Node on the LAN answers at once; one away must not hold up the way through a Gateway. */
const LAN_MS = 2000
const SHORT_BACKGROUND_MS = 30000
const FOREGROUND_GRACE_MS = 1000
const FOREGROUND_PROBE_MS = 5000
/** Pushes held for listeners not subscribed yet; past this the workspace rereads instead. */
const BACKLOG_LIMIT = 256
/** Not an error: the entry buttons below it are the way in. */
export const notJoined = (self: string) => `${self}还没加入`
export const removedText = (self: string) => `${self}已被移除。在管理设备上重新添加`
/** How many times the page asks its computer about a join before saying the answer is lost. */
const NODE_JOIN_TRIES = 5
const changed = () => new Error('设备连接已切换。原操作结果需要确认，不会自动重发。')
const superseded = () => new Error('这个恢复文件已作废。改用最近一次下载的那份。')
const randomHex = () => bytesToHex(crypto.getRandomValues(new Uint8Array(32)))
const joinRecordError = () => new Error('无法确认本地加入记录。请查看原来的加入请求，或取消后再使用新链接。')
const approvalRecordError = () => new Error('无法确认本地审批记录。请打开原来的加入请求查看进度。')
const waitRecordError = () => new Error('无法确认本地找回记录。请保留恢复文件，并连接原来接收找回请求的设备查看进度。')
/** Saved connections, pins and pending joins in this device's storage. */
function deviceStore(storage: KeyValue, self: string) {
  const { readStorage, writeStorage } = storageOf(storage)
  const load = (key: string) => readStorage(key, null)
  function store(key: string, value: unknown) { try { writeStorage(key, value, true) } catch { throw new Error(`${self}无法保存设备记录。允许保存本地数据后重试。`) } }
  function savedEntries(): ConnectionEntry[] {
    const value = load('connections')
    if (!Array.isArray(value)) return []
    const entries = new Map<string, ConnectionEntry>()
    for (const item of value) { try { const entry = parseEntry(item); entries.set(entryKey(entry), entry) } catch {} }
    return [...entries.values()]
  }
  function loadAuthenticated(): AuthenticatedEntry | null {
    try {
      const value = load('last-authenticated')
      if (!value) return null
      const v = record(value)
      return { entry: parseEntry(v.entry), networkId: validTarget(v.networkId), ...v.standIn === true ? { standIn: true } : {} }
    } catch { return null }
  }
  /** The last authenticated target first, then saved ones from most to least recently authenticated. */
  function resumeTargets(): Reconnect[] {
    if (load('stay-disconnected') === true) return []
    const last = loadAuthenticated()
    const targets: Reconnect[] = last && last.entry.kind !== 'local' ? [{ ...last, attempt: 0 }] : []
    for (const entry of savedEntries().reverse()) {
      const networkId = load(`network-for.${entry.device_id}`)
      if (entry.kind === 'local' || typeof networkId !== 'string' || targets.some(item => entryKey(item.entry) === entryKey(entry))) continue
      try { targets.push({ entry, networkId: validTarget(networkId), attempt: 0 }) } catch {}
    }
    return targets
  }
  const loadJoining = () => readIdentityRecord(storage, 'pending-join', parsePendingJoin)
  const loadApprovalPins = () => readIdentityRecord(storage, 'approval-pins', parseApprovalPins)
  const loadEntrances = (networkId: string): Entrance[] => storedEntrances(load(`entrances.${networkId}`))
  const loadGateways = (networkId: string): Gateway[] => gatewaysOf(load(`gateways.${networkId}`))
  return { load, store, savedEntries, loadAuthenticated, resumeTargets, loadJoining, loadApprovalPins, loadEntrances, loadGateways }
}
function publicIdentity({ deviceId }: { deviceId: string }): PublicIdentity { return { deviceId } }
/** Whether an `authenticate` answer says this key is in the Node's network; a local session is not. */
const isMember = (auth: Record<string, unknown>) => isRecord(auth.principal) && auth.principal.source === 'membership'
function isResponseError(error: unknown): error is Error & { responded: true } {
  return error instanceof Error && 'responded' in error && error.responded === true
}

/** `restart` mounts a fresh provider after a factory reset, so the app starts over as on first launch. */
export function DeviceProvider({ platform, children, restart }: { platform: Platform; children: ReactNode; restart?(): void }) {
  const { self, page } = platform
  const { load, store, savedEntries, loadAuthenticated, resumeTargets, loadJoining, loadApprovalPins, loadEntrances, loadGateways } = deviceStore(platform.storage, self)
  const { Identity, createGenesis, governancePayload, inviteSigningPayload, joinCommit, openPackage, sealPackage, shortCode, ticketEncode, verifiedView, verifyAddress, verifyAuthentication, verifyRemoval, verifyState } = secureKit(platform.secure)
  const { connectDevice, initClient, parseJoinLink, replaceClient, signClient } = platform.transport
  /** The computer whose own page this is; a reconnect reads it outside any render. */
  const localComputer = useRef<string | null>(null)
  const discoverLocalSetup = async (signal: AbortSignal) => {
    const setup = page ? await page.discoverLocalSetup(signal) : null
    if (setup) localComputer.current = setup.entry.device_id
    return setup
  }
  const localEntry = async (me: PublicIdentity, launch: LocalLaunch | null) => page ? page.localEntry(me, launch) : null
  /**
   * The manager's short code (design 3.4): only from its own network, its own nonce and the request it saw before
   * sending that nonce, and only once the revealed nonce opens the commitment it saw. A lying entry gets no code.
   */
  function managerCode(request: JoinRequest, networkId: string, me: string): JoinRequest {
    const stored = loadApprovalPins()
    const pin = stored.kind === 'valid' ? stored.value.pins.get(request.join_id) : undefined
    if (!pin || !request.joiner_nonce || request.admin_id !== me || request.admin_nonce !== pin.nonce || !approvalMatches(request, networkId, pin) || joinCommit(pin.device_id, request.joiner_nonce) !== pin.commit) return { ...request, code: undefined }
    return { ...request, code: shortCode(networkId, pin.invite_id, pin.device_id, me, pin.nonce, request.joiner_nonce) }
  }
  const [identity, setIdentity] = useState<PublicIdentity | null>(null)
  const [displayScope, setDisplayScope] = useState<DisplayScope | null>(null)
  const showResume = (target: Reconnect | null) => setDisplayScope(target && identityRef.current ? { network_id: target.networkId, device_id: identityRef.current.deviceId, entry_device_id: target.entry.device_id } : null)
  const [ready, setReady] = useState<ReadyConnection | null>(null)
  const [entries, setEntries] = useState<ConnectionEntry[]>([])
  const [phase, setPhase] = useState<Phase>('initializing')
  const [error, setError] = useState('')
  const [entry, setEntry] = useState<ConnectionEntry | null>(null)
  const [info, setInfo] = useState<EntryInfo | null>(null)
  const [directory, setDirectory] = useState<MembershipView | null>(null)
  const [recoverySince, setRecoverySince] = useState<number | null>(null)
  const [nodeClockOffset, setNodeClockOffset] = useState(0)
  const [recovery, setRecovery] = useState<RecoveryWait | null>(null)
  // Kept so a reload before the new file is confirmed still lands on it; the wait record goes, so a reload resumes as usual.
  const [recovered, setRecovered] = useState(() => load('recovered') === true && readIdentityRecord(platform.storage, 'recovery-wait', record).kind === 'empty')
  const kept = useRef<KeptRecovery | null>(null)
  const [unsavedRecovery, setUnsavedRecovery] = useState<UnsavedRecovery | null>(() => {
    kept.current = loadKept(platform)
    return kept.current && { name: kept.current.name, code: kept.current.code, attempted: kept.current.attempted }
  })
  const [savedRecovery, setSavedRecovery] = useState<string | null>(() => { const code = load('recovery-saved'); return typeof code === 'string' ? code : null })
  const [, setDismissals] = useState(0)
  const [queued, setQueued] = useState<number | null>(null)
  const [retryAt, setRetryAt] = useState<number | null>(null)
  const relayGrant = useRef<CachedGrant | null>(null)
  const grantRenewal = useRef<(() => void) | null>(null)
  const [joins, setJoins] = useState<JoinRequest[]>([])
  const startingApprovals = useRef(new Set<string>())
  const [joining, setJoining] = useState<Joining | null>(null)
  const [review, setReview] = useState<Review | null>(null)
  const [initialInvitation, setInitialInvitation] = useState('')
  // A link is single-use: once a join request went out with it, 取消 or 断开 must not bring it back.
  const spentLinks = useRef(new Set<string>())
  const spend = (link: string) => { spentLinks.current.add(link); setInitialInvitation(current => current === link ? '' : current) }
  const [localSetup, setLocalSetup] = useState<LocalSetup | null>(null)
  const [removedFrom, setRemovedFrom] = useState<ConnectionEntry | null>(null)
  const [rejoined, setRejoined] = useState(false)
  const [nodeJoining, setNodeJoining] = useState<NodeJoining | null>(null)
  const [localAutoAccess, setLocalAutoAccessState] = useState<boolean | null>(null)
  const fallbackGateway = defaultGateway(page?.origin)
  /** Read at each use, so a choice made in another tab of this origin applies too. */
  const currentGateway = () => storedGateway(load('gateway')) ?? fallbackGateway
  const [gateway, setGatewayState] = useState(currentGateway)
  const generation = useRef(0)
  const session = useRef<Session | null>(null)
  const connecting = useRef<AbortController | null>(null)
  const openingConnection = useRef<AbortController | null>(null)
  const sensitive = useRef<Sensitive | null>(null)
  const listeners = useRef(new Set<(event: ChangedEvent) => void>())
  const reconnect = useRef<Reconnect | null>(null)
  /** Older saved targets to try at page load when the newer one is gone, most recent first. */
  const resumeQueue = useRef<Reconnect[]>([])
  const reconnectTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const identityRef = useRef<PublicIdentity | null>(null)
  const joiningRef = useRef<Joining | null>(null)
  const joinSending = useRef<Joining | null>(null)
  const joinOpening = useRef<Promise<Session> | null>(null)
  const recoveryCheck = useRef<Promise<boolean> | null>(null)
  const recoveryAuthenticating = useRef<Session | null>(null)
  const recoveryPaused = useRef(false)
  const recoveryCompletion = useRef<RecoveryCompletion | null>(null)
  const [link, setLinkState] = useState<Link>({ kind: 'booting' })
  const linkRef = useRef<Link>({ kind: 'booting' })
  const [entrances, setEntrances] = useState<OpenEntrance[]>([])
  const watermarks = useRef(new Map<string, Vector>())
  function watermark(networkId: string): Vector {
    let vector = watermarks.current.get(networkId)
    if (!vector) { vector = {}; watermarks.current.set(networkId, vector) }
    return vector
  }
  const notices = useRef(new Map<string, Notices>())
  function subscribeParams(networkId: string) {
    const held = notices.current.get(networkId)
    return { vector: { ...watermark(networkId) }, ...(held ? { notices: held } : {}) }
  }
  function note(networkId: string, value: unknown) {
    const next = noteNotices(notices.current.get(networkId), value)
    if (next) notices.current.set(networkId, next)
  }
  const switching = useRef(false)
  const pendingEntrance = useRef<Reconnect | null>(null)
  /** Nodes advertising on the app's LAN right now. */
  const lanSightings = useRef<LanSighting[]>([])
  /** The direct channel `goDirect` is trying; leaving the network or erasing the phone stops it before it signs. */
  const probing = useRef<AbortController | null>(null)
  const leaderRef = useRef(true)
  const tabChannel = useRef<{ post(message: TabMessage): void; close(): void } | null>(null)
  const tabListeners = useRef(new Set<(message: TabMessage) => void>())

  function step(...events: LinkEvent[]) {
    const next = events.reduce(nextLink, linkRef.current)
    linkRef.current = next; setLinkState(next)
  }
  const tabs: Tabs = {
    leader: () => leaderRef.current,
    post(message) { tabChannel.current?.post(message) },
    listen(listener) { tabListeners.current.add(listener); return () => { tabListeners.current.delete(listener) } },
  }
  const releaseSensitive = useCallback(() => { sensitive.current?.cancel(); sensitive.current = null; setReview(null) }, [])
  const setJoin = useCallback((next: Joining | null) => {
    store('pending-join', next && pendingJoinJson(next))
    if (next) requirePendingJoin(next)
    joiningRef.current = next; setJoining(next)
  }, [])
  function stopJoinCheck(error: Error): never {
    const joining = joiningRef.current
    if (joining?.code) { const next = { ...joining, code: undefined }; joiningRef.current = next; setJoining(next) }
    setError(error.message)
    throw error
  }
  function requirePendingJoin(pending: PendingJoin) {
    const stored = loadJoining()
    if (stored.kind !== 'valid' || !same(pendingJoinJson(stored.value), pendingJoinJson(pending))) stopJoinCheck(joinRecordError())
  }
  function parseWait(value: unknown) {
    return parseWaitRecord(value, {
      deviceId: own().deviceId,
      verifyGenesis: (genesis, networkId) => verifyState({ genesis, checkpoints: [], events: [] }, networkId).free(),
      verify: platform.secure.verify,
    })
  }
  const loadWait = () => readIdentityRecord(platform.storage, 'recovery-wait', parseWait)
  function requireWait(wait: WaitRecord) {
    const stored = loadWait()
    if (stored.kind !== 'valid' || !same(waitRecordJson(stored.value), waitRecordJson(wait))) throw waitRecordError()
  }
  const resetConnection = useCallback((pending: Joining | null = null) => {
    reconnect.current = null
    setDisplayScope(null)
    pendingEntrance.current = null
    resumeQueue.current = []
    if (reconnectTimer.current !== null) clearTimeout(reconnectTimer.current)
    reconnectTimer.current = null; setRetryAt(null)
    relayGrant.current = null
    grantRenewal.current?.(); grantRenewal.current = null
    generation.current += 1
    releaseSensitive()
    connecting.current?.abort(); connecting.current = null
    openingConnection.current = null
    probing.current?.abort(); probing.current = null
    const previous = session.current; session.current = null
    previous?.channel.close()
    listeners.current.clear(); setReady(null); setDirectory(null); setJoins([]); setInfo(null); setEntry(null); setLocalAutoAccessState(null); setNodeJoining(null)
    joiningRef.current = pending; setJoining(pending); setPhase('disconnected'); setError('')
    step({ type: 'left' })
  }, [releaseSensitive])
  const disconnect = useCallback(() => {
    recoveryPaused.current = true; setRecovery(null)
    resetConnection()
    try { store('last-authenticated', null); store('pending-join', null); store('stay-disconnected', true) } catch (cause) { setError(messageOf(cause)) }
  }, [resetConnection])
  const cancelSensitive = disconnect
  const saveEntry = useCallback((candidate: ConnectionEntry) => {
    const next = [...savedEntries().filter(item => entryKey(item) !== entryKey(candidate)), candidate]
    store('connections', next.map(entryJson)); setEntries(next)
  }, [])
  const removeEntry = useCallback((candidate: ConnectionEntry) => {
    const next = savedEntries().filter(item => entryKey(item) !== entryKey(candidate))
    store('connections', next.map(entryJson))
    const previous = loadAuthenticated()
    if (previous && entryKey(previous.entry) === entryKey(candidate)) store('last-authenticated', null)
    setEntries(next)
  }, [])
  function current() { const value = session.current; if (!value) throw new Error('先连接自己的设备。'); return value }
  function own() { const value = identityRef.current; if (!value) throw new Error(`${self}还没准备好。${page ? '刷新页面' : '重新打开'}再试。`); return value }
  async function callSession(active: Session, method: string, params: Record<string, unknown> = {}) {
    if (session.current !== active || active.generation !== generation.current) throw changed()
    let result: unknown
    try { result = await active.channel.request(method, params) } catch (cause) {
      // Codex not installed yet is a setup step for the owner, not a failed request.
      const missing = (cause as { code?: unknown } | null)?.code === 'codex_missing'
      const message = messageOf(cause)
      if (method !== 'log') {
        const conversation = requestConversation(params)
        const ref = missing ? undefined : recordFailure(cause, message, conversation).ref
        reportLog({ level: missing ? 'info' : 'warn', event: missing ? 'web.codex_missing' : 'web.rpc_failed', message, ...(conversation ? { conversation_id: conversation } : {}), fields: { method: method === 'rpc' ? `rpc.${String(params.method)}` : method, origin: page?.origin ?? self, ...(ref ? { ref } : {}), ...failureFields(cause, message) } })
      }
      throw cause
    }
    if (session.current !== active || active.generation !== generation.current) throw changed()
    return result
  }
  function scoped(active = current()) { return (method: string, params: Record<string, unknown> = {}) => callSession(active, method, params) }
  function managing() {
    if (!ready?.isCurrent() || !ready.principal.can_manage || !directory) throw new Error('只有管理设备能做这个操作。')
    return ready
  }
  async function authenticate(authValue: unknown, active = current(), expected: AuthenticationTrust | null = null) {
    const request = scoped(active)
    let verified: ReturnType<typeof verifyAuthentication>
    try {
      const trust: AuthenticationTrust | null = active.entry.kind === 'local' && expected?.kind !== 'root'
        ? { kind: 'local', networkId: expected?.networkId ?? validTarget(record(record(authValue).principal).network_id), nodeId: active.entry.device_id }
        : expected
      verified = verifyAuthentication(authValue, own(), trust)
      const pinnedNetwork = load(`network-for.${active.entry.device_id}`)
      if (pinnedNetwork && pinnedNetwork !== verified.principal.network_id) throw new Error('这个节点属于另一组设备。确认连的是自己的设备。')
    } catch (cause) { throw new AuthenticationError(messageOf(cause)) }
    if (session.current !== active) throw changed()
    const { principal, view } = verified
    // Subscribe after authentication, but keep early pushes private until the Node confirms its identity.
    const pending: NonNullable<Feed['pending']> = { seen: { ...watermark(principal.network_id) } }
    const feed: Feed = { networkId: principal.network_id, backlog: [], pending }
    active.feed = feed
    let replay: ReturnType<typeof parseReplay>
    let lagging: boolean
    try {
      const [rawInfo, rawSubscription] = await Promise.all([
        request('info'),
        request('subscribe', subscribeParams(principal.network_id)),
      ])
      if (session.current !== active || active.generation !== generation.current || active.feed !== feed) throw changed()
      const info = parseInfo(rawInfo)
      if (info.device_id !== active.entry.device_id || info.network_id !== principal.network_id) {
        throw new AuthenticationError('设备授权已改变。重新连接再试。')
      }
      const subscribed = record(rawSubscription)
      replay = parseReplay(subscribed.replay)
      lagging = behind(pending.seen, subscribed.vector)
      settle(pending.seen, replay, subscribed.vector)
      watermarks.current.set(principal.network_id, pending.seen)
      note(principal.network_id, subscribed.notices)
      if (pending.notices) note(principal.network_id, pending.notices)
      delete feed.pending
      active.info = info
      setInfo(info)
    } catch (cause) {
      if (active.feed === feed) delete active.feed
      throw cause
    }
    if (principal.source === 'membership' && active.entry.kind === 'local') active.entry = { kind: 'gateway', address: active.entry.address, device_id: active.entry.device_id }
    setLocalAutoAccessState(typeof verified.auth.local_auto_access === 'boolean' ? verified.auth.local_auto_access : null)
    store(`network-for.${active.entry.device_id}`, principal.network_id)
    store(`name-for.${active.entry.device_id}`, active.info.name)
    resumeQueue.current = []
    saveEntry(active.entry)
    store('last-authenticated', { entry: entryJson(active.entry), networkId: principal.network_id })
    store('stay-disconnected', null)
    active.networkId = principal.network_id
    pendingEntrance.current = null
    reconnect.current = { entry: active.entry, networkId: principal.network_id, attempt: 0 }
    showResume(reconnect.current)
    const connection: ReadyConnection = {
      generation: active.generation, entry: active.entry, principal, info: active.info, replay,
      request: (method, params) => { if (session.current !== active) return Promise.reject(changed()); return request(method, params) },
      rpc: (method, params) => { if (session.current !== active) return Promise.reject(changed()); return request('rpc', { method, ...params }) },
      subscribe(listener) { if (session.current !== active || active.generation !== generation.current) return () => {}; listeners.current.add(listener); return () => { listeners.current.delete(listener) } },
      isCurrent: () => session.current === active && generation.current === active.generation,
      catchingUp: () => linkRef.current.kind === 'online' && linkRef.current.catchingUp,
    }
    setDirectory(view); setRecoverySince(sinceOf(verified.auth)); setNodeClockOffset((nodeNow(verified.auth) ?? Date.now()) - Date.now()); setReady(connection); setPhase('ready'); setError(''); joiningRef.current = null; setJoining(null)
    setLocalSetup(local => local && entryKey(local.entry) === entryKey(active.entry) ? { kind: 'initialized', entry: local.entry, removed: false } : local)
    step({ type: 'ready', joined: true }, { type: 'connect' }, { type: 'connected', behind: lagging })
    if (principal.source === 'membership') { void refreshEntrances(active, view); refreshGrant(active, principal.network_id) }
    return verified
  }
  /**
   * The app's relay grant for later native dials, asked on every session and again while it lasts as it nears expiry:
   * the Node keeps only each member's latest few grants and forgets them when it restarts, so an old one may no longer
   * open its relay.
   */
  function refreshGrant(active: Session, networkId: string) {
    const { native } = platform
    if (!native || !platform.lan) return
    grantRenewal.current?.()
    // No answer leaves the native dial skipped and the Gateways in place until the next ask.
    grantRenewal.current = renewGrant(
      async () => record(await callSession(active, 'relay_grant', { endpoint: await native.endpointId() })),
      () => session.current === active,
      grant => { relayGrant.current = { networkId, ...grant } },
    )
  }
  function grantFor(networkId: string): RelayGrant | undefined {
    const held = relayGrant.current
    return held?.networkId === networkId && held.expiresAt > Date.now() ? { url: held.url, token: held.token } : undefined
  }
  const nodesOf = (view: MembershipView) => view.members.filter(member => member.kind === 'node').map(member => member.device_id).sort().join()
  const entranceNodes = useRef('')
  /**
   * Signed entrance records, checked against the verified directory, merged into this origin's list; the public
   * gateways the Node verified replace the saved ones.
   */
  async function refreshEntrances(active: Session, view: MembershipView) {
    entranceNodes.current = nodesOf(view)
    try {
      const result = record(await callSession(active, 'entrances'))
      const fresh = verifiedEntrances(result.entrances, view, verifyAddress)
      const merged = markReached(mergeEntrances(loadEntrances(view.network_id), fresh, view), active.entry)
      store(`entrances.${view.network_id}`, merged); store(`gateways.${view.network_id}`, gatewaysOf(result.gateways)); setEntrances(openEntrances(merged))
    } catch { /* the saved list stays usable; the next connection refreshes it */ }
  }
  /** While the entry catches up with what this page already showed, ask again until it has. */
  async function checkCaughtUp(active: Session) {
    if (!active.networkId) return
    const seen = watermark(active.networkId)
    const subscribed = record(await callSession(active, 'subscribe', catchUpParams(seen)))
    if (!behind(seen, subscribed.vector)) { settle(seen, parseReplay(subscribed.replay), subscribed.vector); step({ type: 'caught-up' }) }
  }
  /** Tries the entry that dropped, then the other entrances by last success; backs off when all fail. */
  function scheduleReconnect(immediate = false) {
    const target = reconnect.current
    if (!target || reconnectTimer.current !== null || switching.current) return
    // ±30% jitter so clients dropped together by a Gateway restart do not return together.
    const delay = immediate ? 0 : (linkRef.current.kind === 'offline' ? linkRef.current.retryInMs : 1000) * (0.7 + Math.random() * 0.6)
    setRetryAt(delay ? Date.now() + delay : null)
    reconnectTimer.current = setTimeout(async () => {
      reconnectTimer.current = null; setRetryAt(null)
      if (reconnect.current !== target) return
      switching.current = true
      step({ type: 'connect' })
      let done: boolean | 'next' = false
      try { done = await reconnectThrough(target) } finally { switching.current = false }
      const pending = pendingEntrance.current
      pendingEntrance.current = null
      if (pending && reconnect.current === pending && !session.current?.networkId) { scheduleReconnect(true); return }
      if (done === 'next') { scheduleReconnect(true); return }
      if (done || reconnect.current !== target) return
      step({ type: 'lost', reason: target.entry.kind === 'local' ? unreachableText : '所有访问地址都连不上。' })
      setPhase('reconnecting'); scheduleReconnect()
    }, delay)
  }
  function resume() {
    if (reconnect.current || joiningRef.current) return
    try {
      store('stay-disconnected', null)
      const [first, ...rest] = resumeTargets()
      if (!first) { setError(`${self}没有保存可重新连接的网络。用加入链接连接。`); return }
      resetConnection()
      reconnect.current = first; showResume(first); resumeQueue.current = rest
      pendingEntrance.current = switching.current ? first : null
      step({ type: 'ready', joined: true }); setPhase('reconnecting'); scheduleReconnect(true)
    } catch (cause) { setError(messageOf(cause)) }
  }
  /** Skips the wait before the next reconnect attempt. */
  function retryNow() {
    if (reconnectTimer.current === null) return
    clearTimeout(reconnectTimer.current); reconnectTimer.current = null; setRetryAt(null)
    scheduleReconnect(true)
  }
  const lanTagCache = useRef<{ hour: number; entries: Map<string, boolean> }>({ hour: -1, entries: new Map() })
  /** Which of `nodes`, members of `networkId`, advertise in `sightings` and where they listen; none without a LAN. */
  function lanSeen(networkId: string, nodes: string[], sightings = lanSightings.current): Map<string, string[]> | undefined {
    const { lan } = platform
    if (!lan) return undefined
    const hour = Math.floor(Date.now() / 3_600_000)
    if (lanTagCache.current.hour !== hour) lanTagCache.current = { hour, entries: new Map() }
    const cache = lanTagCache.current.entries
    const uniqueNodes = nodes.length > 1 ? [...new Set(nodes)] : nodes
    const seen = new Map<string, string[]>()
    for (const { tag, addrs } of sightings) {
      let matched: string | undefined
      for (const id of uniqueNodes) {
        const key = `${networkId}\0${id}\0${tag}`
        let ok = cache.get(key)
        if (ok === undefined) {
          ok = lan.names(tag, networkId, id)
          if (cache.size >= 256) cache.clear()
          cache.set(key, ok)
        }
        if (ok) { matched = id; break }
      }
      if (matched) seen.set(matched, [...seen.get(matched) ?? [], ...addrs])
    }
    return seen
  }
  /**
   * On a Gateway while a new LAN advert names the same Node: once a direct channel to it opens, this one is dropped and
   * the reconnect, LAN first, takes over. One that does not open leaves this channel alone, and so does one that never
   * goes idle: dropping a request in flight would leave its outcome unknown.
   */
  async function goDirect(fresh: LanSighting[]) {
    const active = session.current
    if (!active?.networkId || active.entry.kind !== 'gateway' || !platform.foreground()) return
    const addrs = lanSeen(active.networkId, [active.entry.device_id], fresh)?.get(active.entry.device_id)
    if (!addrs) return
    probing.current?.abort()
    const probe = probing.current = new AbortController()
    try {
      try { (await connectDevice({ kind: 'lan', addrs, device_id: active.entry.device_id }, { timeoutMs: LAN_MS, signal: probe.signal })).close() } catch { return }
      for (let waited = 0; !active.channel.idle(); waited += 500) {
        if (waited >= 30000 || session.current !== active || probe.signal.aborted) return
        await new Promise(resolve => setTimeout(resolve, 500))
      }
      if (probe.signal.aborted || !platform.foreground() || session.current !== active || !reconnect.current || switching.current || reconnectTimer.current !== null || sensitive.current) return
      generation.current += 1; session.current = null; listeners.current.clear()
      active.channel.close()
      step({ type: 'lost', reason: '正在改用局域网直连。' })
      setPhase('reconnecting'); scheduleReconnect(true)
    } finally { if (probing.current === probe) probing.current = null }
  }
  async function reconnectThrough(target: Reconnect): Promise<boolean | 'next'> {
    if (target.entry.kind === 'local') {
      // A computer that does not answer is offline like any other address; only one that answers without this session ends it.
      let local: ConnectionEntry | null
      try { local = identityRef.current && await localEntry(identityRef.current, null) }
      catch { return reconnect.current !== target }
      if (reconnect.current !== target) return true
      if (!local || entryKey(local) !== entryKey(target.entry)) {
        resetConnection(); setPhase('unpaired'); setError(`${self}需要重新加入。`)
        return true
      }
    }
    const entrances = loadEntrances(target.networkId)
    const gateways = loadGateways(target.networkId)
    const baseList = target.entry.kind === 'local'
      ? [target.entry]
      : candidates(entrances, target.entry, lanSeen(target.networkId, [target.entry.device_id, ...entrances.map(item => item.device_id)]), gateways, platform.native ? grantFor(target.networkId) : undefined)
    // Added fallback relays must not shorten a lone entrance's longer timeout.
    const ways = baseList.length
    let queue = target.entry.kind === 'local'
      ? baseList
      : withFallbackRelays(baseList, { entrances, targetDeviceId: target.entry.device_id, gateways, accessGateway: currentGateway() })
    const timeoutFor = (way: ConnectionEntry) => ways <= 1 ? 10000 : way.kind === 'lan' && !way.relay ? LAN_MS : 5000
    while (queue.length) {
      const { batch, rest } = takeDialBatch(queue, entrances)
      queue = rest
      const head = batch[0].entry
      const race = batch.slice(1).map(item => ({ entry: item.entry, timeoutMs: timeoutFor(item.entry), delayMs: item.delayMs }))
      let active: Session | null = null
      let openedWay: ConnectionEntry | undefined
      const started = Date.now()
      try {
        active = await open(head, {
          resuming: true,
          timeoutMs: timeoutFor(head),
          race: race.length ? race : undefined,
          onOpened: (way) => { openedWay = way },
        })
        const way = active.entry
        // The Node it was on answers for this device whichever way it is reached; another may not have synced yet.
        const chosen = way.device_id === target.entry.device_id
        const own = chosen && !target.standIn
        if (own && active.info.network_id && active.info.network_id !== target.networkId) throw new AuthenticationError('这个节点已属于另一组设备。', way)
        const auth = record(await callSession(active, 'authenticate', { network_id: target.networkId }))
        if (chosen && removed(auth, active, target.networkId)) return reconnect.current ? 'next' : true
        if (auth.principal === null && (auth.revoked === true || own)) throw new AuthenticationError(auth.revoked === true ? removedText(self) : `${self}已不在我的设备里。`, way)
        if (auth.principal === null) throw new Error(`这个访问地址还没同步到${self}。`)
        const verified = await authenticate(auth, active, { kind: 'network', networkId: target.networkId })
        resumeRecoveryCompletion(active, verified)
        if (way !== target.entry) tabs.post({ type: 'entrance', networkId: target.networkId, entry: way })
        return true
      } catch (cause) {
        const failedWay = active?.entry ?? openedWay ?? (cause instanceof AuthenticationError ? cause.entry : undefined)
        const reportedWay = failedWay ?? head
        const ownFailure = target.standIn ? active !== null && cause instanceof AuthenticationError && cause.message === removedText(self)
          : failedWay ? failedWay.device_id === target.entry.device_id
          : batch.length === 1 && head.device_id === target.entry.device_id
        // the first three rounds after a drop only, so a long time offline does not push crash records out;
        // a switch the person made is no failure.
        const round = 'attempt' in linkRef.current ? linkRef.current.attempt : 0
        if (round <= 3 && reconnect.current === target) reportLog({ level: 'info', event: 'connection.attempt_failed', message: messageOf(cause).slice(0, 300), fields: {
          path: reportedWay.kind, node: reportedWay.device_id, ...(reportedWay.kind === 'lan' ? { addrs: reportedWay.addrs } : { address: reportedWay.address }),
          ...(batch.length > 1 ? { raced: batch.length } : {}),
          elapsed_ms: Date.now() - started, attempt: round, opened: active !== null, ...failureFields(cause, messageOf(cause)),
        } })
        if (active && session.current === active && !active.networkId) { generation.current += 1; session.current = null; active.channel.close() }
        if (reconnect.current !== target) return true
        // Only a definite answer about this browser's identity ends the resume; a Node error, timeout or drop is retried.
        if (ownFailure && cause instanceof AuthenticationError) {
          const next = resumeQueue.current.shift()
          if (next) {
            // A saved target this browser can no longer use, such as an old device at the same address, is dropped.
            if (active && session.current === active) { generation.current += 1; session.current = null; active.channel.close() }
            removeEntry(target.entry)
            reconnect.current = { ...next, attempt: 0 }; showResume(reconnect.current)
            return 'next'
          }
          resetConnection(); setPhase('unpaired')
          let detail = messageOf(cause)
          try { store('last-authenticated', null) } catch (storageError) { detail += ` ${messageOf(storageError)}` }
          setError(detail)
          return true
        }
        // An entrance that cannot serve this browser yet is skipped; any other raced ways aborted by it still get a turn.
        if (active && session.current === active) { generation.current += 1; session.current = null; active.channel.close() }
        if (failedWay && batch.length > 1) {
          const failedKey = entryKey(failedWay)
          queue = [...batch.filter(item => entryKey(item.entry) !== failedKey).map(item => item.entry), ...queue]
        }
      }
    }
    return false
  }
  function resetForAction(onGenerationChanged?: GenerationChanged, pendingJoin?: Joining) {
    const from = generation.current
    resetConnection(pendingJoin)
    onGenerationChanged?.({ from, to: generation.current })
  }
  function trackConnection(onGenerationChanged?: GenerationChanged) {
    let version = generation.current
    return {
      current: () => generation.current === version,
      rebind(transition: ActionTransition<number>) {
        if (transition.from !== version || transition.to !== generation.current) return
        version = transition.to
        onGenerationChanged?.(transition)
      },
    }
  }
  /** `race`: additional ways dialed alongside `parsed` after their staggered delays; the first to open wins and the rest are closed unused. */
  async function open(parsed: ConnectionEntry, { resuming = false, timeoutMs = 10000, pendingJoin, onGenerationChanged, race, onOpened }: {
    resuming?: boolean; timeoutMs?: number; pendingJoin?: Joining; onGenerationChanged?: GenerationChanged; race?: readonly { entry: ConnectionEntry; timeoutMs: number; delayMs: number }[]; onOpened?: (entry: ConnectionEntry) => void
  } = {}) {
    if (!resuming) { resetForAction(onGenerationChanged, pendingJoin); setPhase('connecting'); setEntry(parsed) }
    const version = generation.current
    const controller = new AbortController(); connecting.current = controller
    openingConnection.current = controller
    let opened: DeviceChannel | null = null
    setQueued(null)
    // Only the way that won speaks for the session: a loser failing or being closed is no drop.
    let winner: ConnectionEntry | null = race?.length ? null : parsed
    const options = (way: ConnectionEntry, signal: AbortSignal, ms: number) => ({
        signal, timeoutMs: ms,
        onQueued(position: number) { if (version === generation.current) setQueued(position || null) },
        onEvent(value: unknown) {
          const active = session.current
          if (version !== generation.current || active?.generation !== version || !active.feed) return
          if (!value || typeof value !== 'object' || Array.isArray(value)) return
          const event = record(value)
          if (event.type !== 'changed' || event.network_id !== undefined && event.network_id !== active.feed.networkId) return
          const { pending, networkId } = active.feed
          absorbPush(pending?.seen ?? watermark(networkId), event.payload)
          if (isRecord(event.payload)) {
            if (pending) pending.notices = noteNotices(pending.notices, event.payload.notices)
            else note(networkId, event.payload.notices)
          }
          const payload = parseChanged(event.payload)
          const { backlog } = active.feed
          if (backlog) hold(backlog, payload, BACKLOG_LIMIT)
          else for (const listener of listeners.current) listener(payload)
        },
        onClose(reason: unknown) {
          if (version !== generation.current || winner !== way) return
          generation.current += 1; session.current = null; releaseSensitive(); listeners.current.clear(); setNodeJoining(null)
          // A transport failure while opening belongs to this attempt. A live channel drop starts a new lifetime.
          if (openingConnection.current === controller) onGenerationChanged?.({ from: version, to: generation.current })
          if (reconnect.current) {
            if (!switching.current) step({ type: 'lost', reason: messageOf(reason) })
            setPhase('reconnecting'); setError('连接已断开，正在重连。没确认的操作会保留，恢复后先确认结果再提交。')
            scheduleReconnect()
          } else {
            setReady(null); setDirectory(null); setJoins([]); setPhase('disconnected'); setError(messageOf(reason))
          }
        },
    })
    try {
      const { way: entry, channel } = await (race?.length
        ? firstOpen<{ entry: ConnectionEntry; timeoutMs: number }, DeviceChannel>(
            [{ way: { entry: parsed, timeoutMs }, delayMs: 0 }, ...race.map(item => ({ way: { entry: item.entry, timeoutMs: item.timeoutMs }, delayMs: item.delayMs }))],
            (item, signal) => connectDevice(item.entry, options(item.entry, signal, item.timeoutMs)),
            controller.signal,
          ).then(won => { winner = won.way.entry; return { way: won.way.entry, channel: won.channel } })
        : connectDevice(parsed, options(parsed, controller.signal, timeoutMs)).then(channel => ({ way: parsed, channel }))
      ).finally(() => { if (version === generation.current) setQueued(null) })
      opened = channel
      onOpened?.(entry)
      if (version !== generation.current) { channel.close(); throw changed() }
      const infoValue = await channel.request('info')
      if (version !== generation.current) { channel.close(); throw changed() }
      let details: EntryInfo
      try {
        details = parseInfo(infoValue)
        if (details.device_id !== entry.device_id || details.device_id !== channel.deviceId) throw new Error('连接的设备和预期的不一致，已断开。')
      } catch (cause) { channel.close(); throw new AuthenticationError(messageOf(cause), entry) }
      const active: Session = { channel, entry, info: details, generation: version }
      session.current = active; setInfo(details); if (!resuming) setPhase('unpaired'); return active
    } catch (cause) {
      if (version === generation.current) {
        if (resuming) {
          generation.current += 1
          const previous = session.current; session.current = null; controller.abort(); previous?.channel.close()
          onGenerationChanged?.({ from: version, to: generation.current })
          setPhase('reconnecting'); scheduleReconnect()
        } else { resetForAction(onGenerationChanged, pendingJoin); setError(messageOf(cause)) }
      }
      opened?.close()
      throw cause
    } finally { if (openingConnection.current === controller) openingConnection.current = null }
  }
  /** Resolves true when the device turned out to be removed. */
  async function connect(candidate: ConnectionEntry, onGenerationChanged?: GenerationChanged) {
    const active = await open(candidate, { onGenerationChanged })
    const pinned = load(`network-for.${active.entry.device_id}`)
    const auth = record(await scoped(active)('authenticate', { network_id: pinned ?? '' }))
    if (removed(auth, active, typeof pinned === 'string' ? pinned : '')) return true
    if (auth.principal === null) {
      setError(auth.revoked === true ? removedText(self) : auth.initialized === false ? '这个节点还没设置。到它的本机页面完成设置。' : notJoined(self))
      return false
    }
    await authenticate(auth, active)
    return false
  }
  /**
   * A device removed from the network, once its signed removal checks out. A client that is still a member moves on
   * to another member Node; with none left, or on that computer's own page where it can rejoin, only the removal shows.
   */
  function removed(auth: unknown, active: Session, networkId: string) {
    let view: MembershipView | null
    try { view = verifyRemoval(auth, active.entry.device_id, networkId) } catch (cause) { throw new AuthenticationError(messageOf(cause)) }
    if (!view) return false
    const from = active.entry
    const saved = loadEntrances(view.network_id)
    const left = from.kind === 'local' || localComputer.current === from.device_id ? [] : remainingEntrances(saved, view, own().deviceId)
    if (!left.length) {
      resetConnection(); setPhase('removed'); setRemovedFrom(from)
      return true
    }
    // The Gateway that forwarded to the removed Node forwards to the others too.
    const relay = from.kind === 'gateway' && connectionPath(from, saved) === 'relay' ? from.address : currentGateway()
    const kept = savedEntries().filter(item => !view.revoked.some(gone => gone.device_id === item.device_id))
    const next: ConnectionEntry = [...kept].reverse().find(item => item.kind !== 'local' && left.some(node => node.device_id === item.device_id))
      ?? openEntrances(left).map((item): ConnectionEntry => ({ kind: 'gateway', address: item.gateway_url, device_id: item.device_id }))[0]
      ?? { kind: 'gateway', address: relay, device_id: left[0].device_id }
    const target: Reconnect = { entry: next, networkId: view.network_id, attempt: 0, standIn: true }
    const resuming = reconnect.current !== null
    const others = resumeQueue.current.filter(item => item.networkId !== view.network_id)
    if (resuming) { generation.current += 1; session.current = null; active.channel.close() }
    else { resetConnection(); step({ type: 'ready', joined: true }) }
    resumeQueue.current = others
    reconnect.current = target; showResume(target)
    setEntries(kept); setPhase('reconnecting'); setError('')
    // Saved now, so a restart goes on to the others even after the removed Node stopped.
    try {
      store(`entrances.${view.network_id}`, left); store('connections', kept.map(entryJson))
      store('last-authenticated', { entry: entryJson(next), networkId: view.network_id, standIn: true }); store('stay-disconnected', null)
    } catch (cause) { setError(messageOf(cause)) }
    scheduleReconnect(true)
    return true
  }
  /** Sets this removed computer's data aside and waits for it to come back fresh, then offers the join. */
  async function rejoin(entry = removedFrom, onGenerationChanged?: GenerationChanged) {
    // Without a local session yet, open one first; the launched page carries on with the rejoin.
    if (entry?.kind !== 'local' && localSetup?.kind === 'initialized' && localSetup.removed) return openLocalAccess(true, onGenerationChanged)
    if (entry?.kind !== 'local') throw new Error('这里不是本机页面。在运行这个节点的电脑或服务器上打开它，再重新加入。')
    // Startup can also launch rejoin, so the provider fences its continuation independently of the UI.
    const owner = trackConnection(onGenerationChanged)
    try { await callSession(await open(entry, { resuming: true, onGenerationChanged: owner.rebind }), 'rejoin') }
    catch (cause) {
      if (!owner.current()) throw changed()
      resetForAction(owner.rebind); setPhase('removed')
      throw cause
    }
    if (!owner.current()) throw changed()
    resetForAction(owner.rebind); setPhase('restarting')
    removeEntry(entry)
    const deadline = Date.now() + 60_000
    let setup: LocalSetup | null = null
    while (setup?.kind !== 'uninitialized' && Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 1000))
      if (!owner.current()) throw changed()
      try { setup = await discoverLocalSetup(new AbortController().signal) } catch { setup = null }
    }
    if (!owner.current()) throw changed()
    if (setup?.kind !== 'uninitialized') { setPhase('removed'); throw new Error('这个节点还没重新开始。刷新页面看看，或用下面的命令。') }
    setLocalSetup(setup); setRejoined(true); setPhase('disconnected')
  }
  /** Joins this computer, not this browser, with an invite; the Node runs the join and shows the short code. */
  async function joinThisComputer(linkText: string, nameValue: string, onGenerationChanged?: GenerationChanged): Promise<'joined' | 'cancelled'> {
    if (localSetup?.kind !== 'uninitialized') throw new Error('这个节点已经设置过。')
    const name = deviceName(nameValue)
    const ticket = joinTicket(linkText)
    if (!ticket) throw new Error('这不是有效的加入链接。')
    const link = joinLink(ticket)
    const { capability, entry } = localSetup
    const active = await open(entry, { onGenerationChanged })
    const current = () => session.current === active && generation.current === active.generation
    if (!current()) throw changed()
    setNodeJoining({ status: 'waiting' })
    // The same link again only reads how far the join got, so an answer lost on the way is asked for again, never resent as a new request.
    const ask = async () => {
      for (let lost = 0; ; lost++) {
        if (!current()) throw changed()
        try { return record(await callSession(active, 'node_join', { capability, link, name })) } catch (cause) {
          if (!current()) throw changed()
          const said = nodeJoinFailure(cause instanceof Error ? cause.message : String(cause))
          if (said !== nodeJoinCopy.failed) throw new Error(said)
          if (lost + 1 >= NODE_JOIN_TRIES) throw new Error(nodeJoinCopy.unreachable)
          await new Promise(resolve => setTimeout(resolve, 1000))
        }
      }
    }
    try {
      for (;;) {
        const reply = await ask()
        if (!current()) throw changed()
        spend(linkText)
        if (reply.status === 'cancelled') return 'cancelled'
        if (reply.status === 'failed') throw new Error(nodeJoinFailure(typeof reply.reason === 'string' ? reply.reason : ''))
        if (reply.status === 'joined') break
        if (reply.status !== 'waiting' && reply.status !== 'confirming') throw new Error('这个节点返回了未知的加入状态。')
        setNodeJoining({ status: reply.status, code: typeof reply.code === 'string' ? reply.code : undefined, admin: typeof reply.admin === 'string' ? reply.admin : undefined })
        await new Promise(resolve => setTimeout(resolve, 2000))
      }
      setNodeJoining({ status: 'joined' })
      const setup = await discoverLocalSetup(new AbortController().signal)
      if (!current()) throw changed()
      if (setup?.kind !== 'initialized' || setup.entry.device_id !== entry.device_id) throw new Error('已加入，但本机页面没变。刷新页面再看。')
      launchLocal(setup)
      return 'joined'
    } finally { if (current()) setNodeJoining(null) }
  }
  /** Stops this computer's join on the Node; the join's own polling then reports how it ended. */
  async function cancelNodeJoin() {
    const active = session.current
    if (!active || localSetup?.kind !== 'uninitialized') return
    await callSession(active, 'node_join_cancel', { capability: localSetup.capability })
  }
  async function refreshDirectory() {
    if (!ready?.isCurrent()) return
    const active = current(), request = scoped(active)
    const response = record(await request('directory'))
    const view = verifiedView(response.state, ready.principal.network_id, nodeNow(response))
    if (!same(response.view, view)) throw new Error('设备列表校验失败，已停止使用。')
    const me = own().deviceId
    const pending = ready.principal.can_manage ? await readJoinRequests(request, ready.principal.network_id, me) : []
    if (session.current !== active || active.generation !== generation.current) throw changed()
    // A Node that joined since this connection opened is somewhere to go when this one is gone.
    if (ready.principal.source === 'membership' && entranceNodes.current !== nodesOf(view)) void refreshEntrances(active, view)
    setDirectory(view); setRecoverySince(sinceOf(response)); setNodeClockOffset((nodeNow(response) ?? Date.now()) - Date.now()); setJoins(pending)
  }
  async function readJoinRequests(request: ReturnType<typeof scoped>, networkId: string, managerId: string) {
    return array(record(await request('join_status')).requests).map(parseJoinRequest).map(item => managerCode(item, networkId, managerId))
  }
  async function setLocalAutoAccess(enabled: boolean) {
    const active = current(), connection = ready
    if (!connection?.isCurrent() || !connection.principal.can_manage && !(connection.principal.source === 'local_session' && !enabled)) throw new Error('此连接不能变更本机自动访问设置。')
    try {
      const response = record(await callSession(active, 'local_access', { enabled }))
      setLocalAutoAccessState(boolean(response.enabled))
    } catch (cause) {
      if (connection.principal.source === 'local_session' && !enabled && !isResponseError(cause)) {
        disconnect(); setError('关闭本机免确认打开的结果还没确认。重新连接看看结果。')
      }
      throw cause
    }
    if (connection.principal.source === 'local_session' && !enabled) disconnect()
  }
  async function createInvitation(): Promise<Invitation> {
    const connection = managing(), request = scoped()
    const secret = crypto.getRandomValues(new Uint8Array(32))
    const inviteHash = await sha256Hex(secret)
    const expiresAt = Date.now() + INVITE_TTL_MS
    const record_ = { network_id: connection.principal.network_id, invite_hash: inviteHash, issuer: own().deviceId, expires_at_ms: expiresAt, signature: '' }
    record_.signature = await signClient('identity-invite', inviteSigningPayload(JSON.stringify(record_)))
    const result = record(await request('invite', { record: record_ }))
    // The ticket carries the entry's node link, so a new device reaches it at its addresses and relay.
    const ticket = ticketEncode(String(result.entry), bytesToHex(secret))
    secret.fill(0)
    const decoded = record(JSON.parse(platform.secure.ticketDecode(ticket)))
    if (validTarget(decoded.entry_id) !== connection.entry.device_id) throw new Error('加入链接指向的设备和当前连接的不一致。')
    return { link: joinLink(ticket), expiresAt, inviteId: text(decoded.invite_id) }
  }
  async function startApproval(joinId: string) {
    const connection = managing(), request = scoped(), networkId = connection.principal.network_id, me = own().deviceId
    const key = `${generation.current}:${joinId}`
    if (startingApprovals.current.has(key)) throw new Error('正在为这条申请显示安全码。稍后再查看。')
    const unavailable = () => new Error('这个加入请求已失效。重新生成加入链接。')
    const stored = loadApprovalPins()
    const seen = joins.find(item => item.join_id === joinId)
    if (!seen || (seen.status !== 'pending' && seen.status !== 'confirming') || seen.join_id !== seen.invite_id || seen.network_id !== networkId) throw unavailable()
    startingApprovals.current.add(key)
    try {
      let pin = stored.kind === 'valid' ? stored.value.pins.get(joinId) : undefined
      if (pin) {
        if (!approvalMatches(seen, networkId, pin) || (seen.status === 'confirming' && (seen.admin_id !== me || seen.admin_nonce !== pin.nonce))) throw approvalRecordError()
        const requests = await readJoinRequests(request, networkId, me)
        if (!connection.isCurrent()) throw changed()
        setJoins(requests)
        const latest = requests.find(item => item.join_id === joinId)
        if (!latest) throw unavailable()
        const persisted = loadApprovalPins()
        if (persisted.kind !== 'valid' || !same(persisted.value.pins.get(joinId), pin) || !approvalMatches(latest, networkId, pin)) throw approvalRecordError()
        if (latest.status === 'confirming') {
          if (latest.admin_id !== me || latest.admin_nonce !== pin.nonce) throw approvalRecordError()
          return
        }
        if (latest.status !== 'pending') throw unavailable()
      } else {
        if (seen.status !== 'pending' || (stored.kind !== 'empty' && (stored.kind !== 'valid' || stored.value.damaged))) throw approvalRecordError()
        pin = { nonce: randomHex(), device_id: seen.device_id, invite_id: seen.invite_id, commit: seen.commit }
        // Persist before sending, and keep earlier nonces while their requests may still be unresolved.
        const pins = stored.kind === 'valid' ? stored.value.pins : new Map()
        pins.set(joinId, pin)
        store('approval-pins', Object.fromEntries(pins))
      }
      const result = parseJoinRequest(await request('approve', { join_id: joinId, admin_nonce: pin.nonce }))
      if (result.join_id !== joinId || result.status !== 'confirming' || result.admin_id !== me || result.admin_nonce !== pin.nonce || !approvalMatches(result, networkId, pin)) throw new Error('设备返回的审批和原请求不一致。请刷新后查看原来的加入请求。')
      await refreshDirectory()
    } finally {
      startingApprovals.current.delete(key)
    }
  }
  async function approveJoin(joinId: string, manage: boolean) {
    const connection = managing(), send = scoped()
    const request = joins.find(item => item.join_id === joinId)
    if (!request?.code || request.status !== 'confirming') throw new Error('新设备还没显示安全码。等它显示后再允许。')
    if (managerCode(request, connection.principal.network_id, own().deviceId).code !== request.code) throw approvalRecordError()
    const response = record(await send('directory'))
    if (managerCode(request, connection.principal.network_id, own().deviceId).code !== request.code) throw approvalRecordError()
    const verified = verifyState(response.state, request.network_id, nodeNow(response))
    let event: Record<string, unknown>
    try { event = JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'grant', member: { device_id: request.device_id, kind: request.kind, name: request.name, manage: manage && request.kind === 'client' } }))) }
    finally { verified.free() }
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    const result = parseJoinRequest(await send('approve', { join_id: joinId, event }))
    if (result.status !== 'joined') throw new Error('加入还没完成。刷新后再看。')
    await refreshDirectory()
  }
  async function rejectJoin(joinId: string) {
    managing()
    await scoped()('approve', { join_id: joinId, reject: true }); await refreshDirectory()
  }
  async function revoke(deviceId: string) {
    const connection = managing(), request = scoped()
    const member = directory?.members.find(item => item.device_id === deviceId)
    if (!member) throw new Error('找不到这个设备。刷新后重试。')
    if (deviceId === own().deviceId || deviceId === connection.entry.device_id) throw new Error(`不能移除${self}或当前连接的节点。`)
    // A Node's log counts up to the head this entry holds, along that branch if it forked.
    let cutoff = 0, cutoffHash: string | null = null
    if (member.kind === 'node') {
      const node = array(record(await connection.rpc('nodes')).nodes).map(item => record(item)).find(item => item.device_id === deviceId)
      if (typeof node?.max_seq === 'number' && node.max_seq > 0) { cutoff = node.max_seq; cutoffHash = text(node.head_hash) }
    }
    const response = record(await request('directory'))
    const verified = verifyState(response.state, connection.principal.network_id, nodeNow(response))
    let event: Record<string, unknown>
    try { event = JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'revoke', device_id: deviceId, cutoff_seq: cutoff, cutoff_hash: cutoffHash }))) }
    finally { verified.free() }
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    try { await request('revoke', { event }) }
    catch (cause) {
      // Whether it landed is unknown; the signed directory tells, and nothing is signed again.
      const after = await request('directory').then(value => { const read = record(value); return verifiedView(read.state, connection.principal.network_id, nodeNow(read)) }).catch(() => null)
      if (!after?.revoked.some(item => item.device_id === deviceId)) throw cause
    }
    await refreshDirectory()
    for (const entry of savedEntries().filter(item => item.device_id === deviceId)) removeEntry(entry)
  }
  /** Takes this device out of its network, then drops its key here: coming back is a join with a new key. */
  async function leave() {
    const connection = ready
    if (connection?.isCurrent() && connection.principal.source === 'local_session') { disconnect(); return }
    if (!connection?.isCurrent()) throw new Error(`连上后才能断开${self}。`)
    const request = scoped(), me = own().deviceId
    const { entry: from, principal: { network_id: networkId } } = connection
    const onlyManager = (cause: unknown) => /at least one management device/i.test(String(cause)) ? new Error(onlyManagerText(self)) : cause
    const response = record(await request('directory'))
    const verified = verifyState(response.state, networkId, nodeNow(response))
    let event: Record<string, unknown>
    try { event = JSON.parse(verified.governanceTemplate(me, JSON.stringify({ type: 'revoke', device_id: me, cutoff_seq: 0, cutoff_hash: null }))) }
    catch (cause) { throw onlyManager(cause) }
    finally { verified.free() }
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    // The Node closes a removed device's channel, which can beat the reply; that close must not reconnect.
    const target = reconnect.current; reconnect.current = null
    try { await request('revoke', { event }) }
    catch (cause) {
      if (connection.isCurrent()) { reconnect.current = target; throw onlyManager(cause) }
      // Whether it landed is unknown: a fresh connection asks the Node, and nothing is signed again.
      const unconfirmed = () => { const failure = new Error(`${self}断开的结果还没确认。连上后再看看。`); setError(failure.message); return failure }
      let active: Session, auth: Record<string, unknown>
      try { active = await open(from); auth = record(await callSession(active, 'authenticate', { network_id: networkId })) }
      catch { throw unconfirmed() }
      if (auth.revoked !== true) {
        if (auth.principal === null) { resetConnection(); throw unconfirmed() }
        await authenticate(auth, active, { kind: 'network', networkId })
        throw cause
      }
    }
    const fresh = publicIdentity(await replaceClient())
    identityRef.current = fresh; setIdentity(fresh)
    disconnect()
  }
  /**
   * Erases everything this device keeps and starts over at the welcome page. A device still in its network first tries
   * leave() once, which neither retries nor re-signs; the erase goes ahead whatever that answers.
   */
  async function factoryReset() {
    const { erase } = platform
    if (!erase || !restart) throw new Error(`${self}不能恢复出厂设置。`)
    store('erase-pending', true)
    if (ready?.isCurrent()) await leave().catch(() => {})
    disconnect()
    setPhase('erasing'); setError('')
    try { await erase(); restart() }
    catch (cause) { setPhase('erase_failed'); setError(messageOf(cause)); throw cause }
  }
  async function setManage(deviceId: string, manage: boolean) {
    const connection = managing(), request = scoped()
    const member = directory?.members.find(item => item.device_id === deviceId && item.kind === 'client')
    if (!member) throw new Error('找不到这个设备。刷新后重试。')
    if (deviceId === own().deviceId) throw new Error(`不能修改${self}自己的管理权限。`)
    const response = record(await request('directory'))
    const verified = verifyState(response.state, connection.principal.network_id, nodeNow(response))
    let event: Record<string, unknown>
    try { event = JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'grant', member: { ...member, manage } }))) }
    finally { verified.free() }
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    await request('grant', { event }); await refreshDirectory()
  }
  /**
   * Renames one of my devices, this one included, with a manager's `grant` that keeps its kind and permission. The directory
   * is read first, and again when the answer is lost, so a name that already landed is not signed again.
   */
  async function renameDevice(deviceId: string, nameValue: string) {
    const connection = managing(), request = scoped()
    const name = deviceName(nameValue)
    const read = async () => {
      const response = record(await request('directory'))
      const verified = verifyState(response.state, connection.principal.network_id, nodeNow(response))
      try {
        const member = parseView(JSON.parse(verified.viewJson())).members.find(item => item.device_id === deviceId)
        if (!member) throw new Error('找不到这个设备。刷新后重试。')
        if (member.name === name) return null
        return JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'grant', member: { ...member, name } }))) as Record<string, unknown>
      } finally { verified.free() }
    }
    const event = await read()
    if (event) {
      event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
      try { await request('grant', { event }) } catch (cause) { if (await read().catch(() => event)) throw cause }
    }
    await refreshDirectory()
  }
  /**
   * Stops the recovery `checkpoint` names. The directory is read first, and again when the answer is lost, so a veto
   * that landed is not signed again and a recovery that got stopped is told apart from one that took effect.
   */
  async function vetoRecovery(checkpoint: string) {
    const connection = managing(), request = scoped()
    // Whoever started it still holds the file: remind this device to retire it until the recovery key changes.
    const remind = () => setRotateHint(connection.principal.network_id, directory?.recovery_key ?? null)
    const read = async () => {
      const response = record(await request('directory'))
      const now = nodeNow(response) ?? Date.now()
      const verified = verifyState(response.state, connection.principal.network_id, now)
      try {
        const view = parseView(JSON.parse(verified.viewJson()))
        const event = view.pending?.checkpoint === checkpoint ? JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'veto', checkpoint, at_ms: now }))) as Record<string, unknown> : null
        return { event, stopped: view.stopped.includes(checkpoint) }
      } finally { verified.free() }
    }
    const done = async (stopped: boolean) => {
      // In effect, the recovery may have removed this device, so the refresh may fail; the outcome is what counts.
      const refreshed = refreshDirectory()
      if (!stopped) { refreshed.catch(() => {}); throw new Error('这次找回已经生效，没能拦下。') }
      remind()
      await refreshed
    }
    const { event, stopped } = await read()
    if (!event) return done(stopped)
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    try { await request('veto', { event }) }
    catch (cause) {
      // Whether it landed is unknown; the directory tells, and only a recovery still waiting keeps the error.
      const after = await read().catch(() => null)
      if (!after || after.event) throw cause
      return done(after.stopped)
    }
    remind()
    await refreshDirectory()
  }
  /**
   * Confirms the recovery `checkpoint` immediately. An unknown write is checked against the
   * same checkpoint chain, without signing another event.
   */
  async function approveRecovery(checkpoint: string) {
    const connection = managing(), request = scoped()
    const before = record(await request('directory')), now = nodeNow(before) ?? Date.now()
    const verified = verifyState(before.state, connection.principal.network_id, now)
    let event: Record<string, unknown>, epoch: number, checkpoints: unknown[]
    try {
      const view = parseView(JSON.parse(verified.viewJson()))
      if (view.pending?.checkpoint !== checkpoint) throw new Error('这次找回已不在等待确认，请刷新设备列表。')
      epoch = view.epoch
      checkpoints = array(record(before.state).checkpoints)
      event = record(JSON.parse(verified.governanceTemplate(own().deviceId, JSON.stringify({ type: 'approve', checkpoint, at_ms: now }))))
    } finally { verified.free() }
    const confirmed = (value: unknown) => {
      const response = record(value)
      const verified = verifyState(response.state, connection.principal.network_id, nodeNow(response))
      try {
        const view = parseView(JSON.parse(verified.viewJson()))
        const chain = array(record(response.state).checkpoints)
        if (view.stopped.includes(checkpoint)) throw new Error('这次找回已被拦下或作废。')
        if (view.epoch <= epoch || view.pending?.checkpoint === checkpoint || !checkpoints.every(item => chain.some(next => same(item, next)))) throw new Error('还无法确认这次找回已生效，请刷新设备列表后检查。')
        return view
      } finally { verified.free() }
    }
    event.signature = await signClient('identity-governance', governancePayload(JSON.stringify(event)))
    let view: MembershipView
    try { view = confirmed(await request('approve_recovery', { event })) }
    catch (cause) {
      const after = await request('directory').then(confirmed).catch(() => null)
      if (!after) throw cause
      view = after
    }
    setDirectory(view)
    // A later refresh failure cannot undo the signed result, even if this manager lost access.
    await refreshDirectory().catch(() => {})
  }
  /**
   * Straight to where the ticket's entry Node listens, for one not reachable from the internet, then any Gateway that
   * forwards to it: the access address. The device key is the check either way.
   */
  function joinWays(link: JoinLink): ConnectionEntry[] {
    const gateway: ConnectionEntry = { kind: 'gateway', address: currentGateway(), device_id: link.entryId }
    return link.entryAddrs.length ? [{ kind: 'lan', addrs: link.entryAddrs, device_id: link.entryId }, gateway] : [gateway]
  }
  /**
   * One question on a channel of its own, so the screen's connection stays as it is. The secret goes only to the
   * computer the link names; asking takes nothing, and the approval and safety code still follow 加入.
   */
  async function checkInvite(linkText: string): Promise<InviteState | null> {
    const ask = async (way: ConnectionEntry, method: string, params: Record<string, unknown>) => {
      const channel = await connectDevice(way, { timeoutMs: way.kind === 'lan' ? LAN_MS : 10000 })
      try {
        if (channel.deviceId !== way.device_id) return null
        return inviteState(await channel.request(method, params))
      } finally { channel.close() }
    }
    try {
      if (localSetup?.kind === 'uninitialized') {
        const ticket = joinTicket(linkText)
        if (!ticket) return null
        return await ask(localSetup.entry, 'node_join_check', { capability: localSetup.capability, link: joinLink(ticket) })
      }
      const link = await parseJoinLink(linkText)
      try {
        for (const way of joinWays(link)) {
          try { return await ask(way, 'join_check', { secret: link.secret }) } catch {}
        }
      } finally { link.secret = '' }
    } catch {}
    return null
  }
  /** Joins through a ticket link: commit, wait for the manager's nonce, reveal, show the short code. */
  async function join(linkText: string, nameValue: string, onGenerationChanged?: GenerationChanged) {
    if (loadJoining().kind !== 'empty') throw joinRecordError()
    const name = deviceName(nameValue)
    const owner = trackConnection(onGenerationChanged)
    const link: JoinLink = await parseJoinLink(linkText)
    let active: Session | null = null
    // The device still reports join errors when the form remounts.
    try {
      const ways = joinWays(link)
      for (const [index, way] of ways.entries()) {
        if (!owner.current()) throw changed()
        const last = index === ways.length - 1
        try { active = await open(way, { timeoutMs: way.kind === 'lan' && !last ? LAN_MS : 10000, onGenerationChanged: owner.rebind }) }
        catch (cause) {
          if (cause instanceof AuthenticationError || last) { link.secret = ''; throw cause }
        }
        if (active) break
      }
      if (!active) throw new Error('连不上这个节点。')
      if (!owner.current()) throw changed()
      // A browser removed from this network joins again as a new device; its old key stays revoked.
      const auth = record(await scoped(active)('authenticate'))
      const revoked = auth.revoked === true
      if (!owner.current() || session.current !== active) throw changed()
      if (loadJoining().kind !== 'empty') throw joinRecordError()
      // Still a member there, as after 断开: the Node would refuse a second join, so this goes straight back in.
      if (isMember(auth)) {
        link.secret = ''
        spend(linkText)
        await authenticate(auth, active)
        return
      }
      if (revoked) {
        const entry = active.entry
        resetForAction(owner.rebind); setPhase('connecting'); setEntry(entry)
        try {
          await replaceClient({
            beforeRemove() { if (!owner.current()) throw changed() },
            onReplaced(replacement) {
              // After deleting the old key, the replacement belongs to this device even if this join was cancelled.
              const fresh = publicIdentity(replacement)
              identityRef.current = fresh; setIdentity(fresh)
            },
          })
        } catch (cause) {
          if (owner.current()) { setPhase('disconnected'); setError(messageOf(cause)) }
          throw cause
        }
        if (!owner.current()) throw changed()
        active = await open(entry, { onGenerationChanged: owner.rebind })
      }
      if (!owner.current() || session.current !== active) throw changed()
      const me = own().deviceId
      if (loadJoining().kind !== 'empty') throw joinRecordError()
      const nonce = randomHex()
      const commit = joinCommit(me, nonce)
      const pending: Joining = { ...parsePendingJoin({ entry: entryJson(active.entry), join_id: link.inviteId, invite_id: link.inviteId, nonce, name }), status: 'checking' }
      setJoin(pending)
      joinSending.current = pending
      try {
        const submitted = scoped(active)('join', { secret: link.secret, public_key: me, kind: 'client', name, commit })
        spend(linkText)
        const response = parseJoinRequest(await submitted.catch((cause: unknown) => {
          const known = isResponseError(cause) && knownDevice.test(cause.message)
          if (!isResponseError(cause) || !known && !spentInvite.test(cause.message)) throw cause
          if (!owner.current() || session.current !== active || joiningRef.current !== pending) throw changed()
          requirePendingJoin(pending)
          setJoin(null)
          throw new Error(known ? knownDeviceText : spentInviteText)
        }))
        if (!owner.current() || session.current !== active) throw changed()
        requirePendingJoin(pending)
        if (!joinMatches(response, pending, me, commit)) stopJoinCheck(new Error('加入结果和这条链接对不上。请查看原来的加入请求。'))
        finishJoinFailure(response)
      } finally {
        if (joinSending.current === pending) joinSending.current = null
        link.secret = ''
      }
      await checkJoin()
    } catch (cause) {
      link.secret = ''
      if (active && (session.current === active || (!session.current && !openingConnection.current && generation.current === active.generation + 1 && joiningRef.current))) setError(messageOf(cause))
      throw cause
    }
  }
  function finishJoinFailure(status: JoinRequest) {
    if (status.status !== 'rejected' && status.status !== 'expired' && status.status !== 'withdrawn') return
    const message = status.reason === 'commitment_mismatch' ? '加入请求校验失败，已作废。重新生成加入链接。'
      : status.status === 'expired' ? spentInviteText
      : status.status === 'withdrawn' ? '这次加入已取消。重新生成加入链接。' : joinCopy.rejected
    setJoin(null); setError(message)
    throw new Error(message)
  }
  async function resumePendingJoin(pending: PendingJoin) {
    const joining: Joining = { ...pending, status: 'checking' }
    if (openingConnection.current || session.current) resetConnection(joining)
    else { joiningRef.current = joining; setJoining(joining) }
    const checking = checkJoin(), version = generation.current
    try { await checking }
    catch (cause) { if (version === generation.current) setError(messageOf(cause)) }
  }
  async function checkJoin() {
    const pending = joiningRef.current
    if (!pending || joinSending.current === pending || joinOpening.current) return
    requirePendingJoin(pending)
    let active = session.current
    if (!active) {
      if (openingConnection.current) return
      const opening = open(pending.entry, { pendingJoin: pending })
      joinOpening.current = opening
      try { active = await opening }
      finally { if (joinOpening.current === opening) joinOpening.current = null }
    }
    const request = scoped(active)
    if (entryKey(active.entry) !== entryKey(pending.entry)) throw changed()
    const me = own().deviceId, commit = joinCommit(me, pending.nonce)
    const checkBinding = (status: JoinRequest, mine: PendingJoin) => {
      if (!joinMatches(status, mine, me, commit)) stopJoinCheck(new Error(`加入状态与${self}不一致。`))
      const pin = mine.pinned
      if (pin && (status.network_id !== pin.network_id || status.admin_id !== pin.admin_id || status.admin_nonce !== pin.admin_nonce)) {
        stopJoinCheck(new Error('连接的设备改动了加入请求，已停止。请查看原来的加入请求。'))
      }
    }
    const answer = await request('join_status', { join_id: pending.join_id }).catch(async (cause: unknown) => {
      // The Node holds no request of this key for the invite (untaken or taken by another device, or gone) and this
      // key is already a member: the intent left over from a refused second join. A join the Node once took stays.
      if (!isResponseError(cause) || !/join request (belongs to another device|not found)/i.test(cause.message)) throw cause
      if (pending.pinned || pending.status !== 'checking') throw cause
      const auth = record(await request('authenticate'))
      if (!isMember(auth)) throw cause
      if (joiningRef.current !== pending) throw changed()
      requirePendingJoin(pending)
      await authenticate(auth, active)
      requirePendingJoin(pending)
      setJoin(null)
      return null
    })
    if (answer === null) return
    let status = parseJoinRequest(answer)
    if (joiningRef.current !== pending) return
    requirePendingJoin(pending)
    checkBinding(status, pending)
    let mine = pending
    if (status.status === 'confirming' && !status.joiner_nonce && status.admin_id && status.admin_nonce) {
      // Fix the manager's nonce before revealing ours, so the entry cannot pick it after seeing our nonce.
      if (!mine.pinned) {
        mine = { ...mine, status: 'confirming', pinned: { network_id: status.network_id, admin_id: status.admin_id, admin_nonce: status.admin_nonce } }
        setJoin(mine)
      }
      status = parseJoinRequest(await request('join_status', { join_id: pending.join_id, reveal: pending.nonce }))
    }
    if (joiningRef.current !== mine) return
    requirePendingJoin(mine)
    checkBinding(status, mine)
    const pin = mine.pinned
    if (status.status === 'joined') {
      if (pin?.network_id !== status.network_id) throw new Error('加入结果和显示安全码时的不一样，已停止。重新生成加入链接。')
      const state = record(await request('join_status', { join_id: pending.join_id })).state
      verifiedView(state, status.network_id).members.find(member => member.device_id === own().deviceId) ?? (() => { throw new Error(`加入结果没有包含${self}。`) })()
      await authenticate(await request('authenticate', { network_id: status.network_id }), active, { kind: 'network', networkId: status.network_id })
      requirePendingJoin(mine)
      setJoin(null)
      return
    }
    finishJoinFailure(status)
    const code = pin && status.joiner_nonce ? shortCode(pin.network_id, pending.invite_id, own().deviceId, pin.admin_id, pin.admin_nonce, pending.nonce) : undefined
    const next = { ...mine, status: status.status, code, admin: status.admin_name }
    joiningRef.current = next; setJoining(next)
    setError('')
  }
  /**
   * Cancelling takes the request back at the entry so the manager's approval card goes away now, not at expiry.
   * One withdraw over the live channel, never retried: a lost reply leaves the request to expire on its own.
   */
  const cancelJoin = useCallback(() => {
    const pending = joiningRef.current, active = session.current
    if (pending && active && entryKey(active.entry) === entryKey(pending.entry)) {
      session.current = null
      void active.channel.request('join_withdraw', { join_id: pending.join_id }).catch(() => {}).finally(() => active.channel.close())
    }
    disconnect()
  }, [disconnect])
  async function createLocalNetwork(nameValue: string, password: string, nodeName?: string, onGenerationChanged?: GenerationChanged) {
    if (localSetup?.kind !== 'uninitialized') throw new Error('这个节点已经设置过。改用加入链接或恢复文件。')
    const name = deviceName(nameValue)
    const { capability } = localSetup
    const active = await open(localSetup.entry, { onGenerationChanged })
    if (active.info.initialized) throw new Error('这个节点已经设置过。改用加入链接或恢复文件。')
    if (!password) throw new Error('还没设置恢复密码。')
    const root = Identity.generate()
    let recovery: Uint8Array, genesis: Record<string, unknown>, networkId: string
    try {
      networkId = root.deviceId()
      genesis = JSON.parse(createGenesis(root, JSON.stringify({ device_id: own().deviceId, kind: 'client', name, manage: true }), JSON.stringify({ device_id: active.info.device_id, kind: 'node', name: nodeName ? deviceName(nodeName) : active.info.name, manage: false })))
      recovery = sealPackage({ networkId, genesis, checkpoints: [], events: [] }, root, password)
    } finally { root.free(); password = '' }
    const code = await recoveryCode(networkId)
    if (session.current !== active) { recovery.fill(0); throw changed() }
    let downloaded = false, cancelled = false
    const flow: Sensitive = {
      cancel() { cancelled = true; recovery.fill(0) },
      async download() { if (cancelled || session.current !== active) throw changed(); await platform.saveRecovery(recovery, recoveryFileName(code)); downloaded = true },
      async bootstrap(saved) {
        if (!saved || !downloaded) throw new Error('恢复文件还没下载。先下载并妥善保存。')
        if (cancelled || session.current !== active) throw changed()
        try {
          const auth = await scoped(active)('recover', { genesis, capability })
          if (cancelled) throw new Error('创建已提交，但这里已取消。重新连接看看结果。')
          await authenticate(auth, active, { kind: 'root', networkId, genesis })
        } finally { if (sensitive.current === flow) releaseSensitive(); else flow.cancel() }
      },
    }
    sensitive.current = flow; setReview({ kind: 'bootstrap', networkId })
  }
  async function openLocalAccess(thenRejoin = false, onGenerationChanged?: GenerationChanged) {
    if (localSetup?.kind !== 'initialized') throw new Error('本机页面还没准备好。在运行这个节点的电脑或服务器上打开它再试。')
    // A member browser reconnects as itself; the launcher would start a separate local session on another origin.
    // A removed browser would only be refused again, so it takes the local session.
    const computer = localSetup.entry
    if (!thenRejoin && error !== removedText(self) && savedEntries().some(item => entryKey(item) === entryKey(computer))) { await connect(computer, onGenerationChanged); return }
    const version = generation.current, controller = new AbortController(); connecting.current = controller
    const setup = await discoverLocalSetup(controller.signal)
    if (version !== generation.current) throw changed()
    if (setup?.kind !== 'initialized' || setup.entry.device_id !== localSetup.entry.device_id) throw new Error('本机页面对应的节点已变化。刷新页面再试。')
    setLocalSetup(setup)
    launchLocal(setup, thenRejoin)
  }
  function launchLocal(setup: Extract<LocalSetup, { kind: 'initialized' }>, thenRejoin = false) {
    if (!setup.local_launch) throw new Error('本机免确认打开已关闭。改用加入链接或恢复文件。')
    const url = new URL(setup.local_launch.url)
    url.hash = new URLSearchParams({ local: setup.local_launch.token, node: setup.local_launch.device_id, ...thenRejoin ? { rejoin: '1' } : {} }).toString()
    if (!page) throw new Error('这里打不开本机页面。到运行这个节点的电脑或服务器上打开。')
    page.open(url.href)
  }
  function setKept(next: KeptRecovery | null) {
    const serialized = next && JSON.stringify({ name: next.name, code: next.code, attempted: next.attempted, data: bytesToBase64(next.bytes) })
    if (platform.recoveryStorage) platform.recoveryStorage.write(serialized)
    else { const storage = tabStorage(); if (serialized) storage?.setItem(UNSAVED_KEY, serialized); else storage?.removeItem(UNSAVED_KEY) }
    if (kept.current && kept.current.bytes !== next?.bytes) kept.current.bytes.fill(0)
    kept.current = next
    setUnsavedRecovery(next && { name: next.name, code: next.code, attempted: next.attempted })
  }
  /** Only a reminder for the step after a recovery; without it that step asks again. */
  function noteSaved(code: string | null) {
    try { if (code !== null || load('recovery-saved') !== null) store('recovery-saved', code) } catch {}
    setSavedRecovery(code)
  }
  /**
   * Keeps a new recovery file until the person confirms it is saved, then tries the download once. A browser may block
   * or drop a download that does not follow a tap, so the page offers it again from the kept copy.
   */
  async function keepRecoveryFile(bytes: Uint8Array, code: string) {
    const file: KeptRecovery = { name: recoveryFileName(code), code, attempted: false, bytes: bytes.slice() }
    try { setKept(file) } catch (cause) { file.bytes.fill(0); throw cause }
    noteSaved(null)
    try { await platform.saveRecovery(file.bytes, file.name); if (kept.current === file) setKept({ ...file, attempted: true }) } catch {}
    return file.bytes
  }
  async function downloadUnsavedRecovery() {
    const file = kept.current
    if (!file) throw new Error('这份恢复文件已清除。')
    await platform.saveRecovery(file.bytes, file.name)
    if (kept.current === file) setKept({ ...file, attempted: true })
  }
  /**
   * Root recovery keeps every current member by default, adds this device as a manager and hands recovery to a new
   * file. It takes effect two days later unless a manager it would replace stops it; this browser keeps a record of it
   * to ask the Node how it stands. The new file is saved before the Node hears of it. After dispatch only reads the
   * original Node's answer for this checkpoint.
   */
  function recoveryRead(opened: Awaited<ReturnType<typeof openPackage>>) {
    const expires = Date.now() + 60_000
    const proof = `{"device_id":"${own().deviceId}","expires_at_ms":${expires},"network_id":"${opened.networkId}"}`
    const signature = opened.root.sign('identity-recovery-read', new TextEncoder().encode(proof))
    return { expires_at_ms: expires, signature, checkpoints: opened.material.checkpoints, events: opened.material.events }
  }
  /** The first Node the file lists that still belongs to its network and answers through the access address. */
  async function findRecoveryEntry(opened: Awaited<ReturnType<typeof openPackage>>): Promise<ConnectionEntry> {
    const { genesis, checkpoints, events } = opened.material
    const lists = (view: MembershipView, id: string) => view.members.some(member => member.device_id === id && member.kind === 'node') && !view.revoked.some(item => item.device_id === id)
    const known = verifiedView({ genesis, checkpoints, events }, opened.networkId)
    const address = currentGateway()
    const ways = known.members.filter(member => lists(known, member.device_id))
      .map(member => ({ way: { kind: 'gateway', address, device_id: member.device_id } as ConnectionEntry, delayMs: 0 }))
    let refusal: unknown
    const probe = async (way: ConnectionEntry, signal: AbortSignal) => {
      const channel = await connectDevice(way, { timeoutMs: 10000, signal })
      try {
        if (channel.deviceId !== way.device_id) throw new Error('连接的设备和预期的不一致，已断开。')
        let read: Record<string, unknown>
        try { read = record(await channel.request('recovery_state', recoveryRead(opened))) }
        catch (cause) {
          if (cause instanceof Error && /another recovery is waiting/i.test(cause.message)) return channel
          if (isResponseError(cause)) refusal ??= cause
          throw cause
        }
        if (!lists(verifiedView(read.state, opened.networkId, nodeNow(read)), way.device_id)) throw new Error('这个节点已被移出。')
        return channel
      } catch (cause) { channel.close(); throw cause }
    }
    const controller = new AbortController()
    try {
      const won = await firstOpen(ways, probe, controller.signal)
      won.channel.close()
      return won.way
    } catch { throw refusal ?? new Error(recoveryCopy.noNode) }
    finally { controller.abort() }
  }
  async function beginRecovery(input: { file: RecoveryFile; password: string; name: string; entry: ConnectionEntry | null }, onGenerationChanged?: GenerationChanged) {
    const existing = loadWait()
    if (existing.kind === 'invalid' || existing.kind === 'unreadable'
      || existing.kind === 'valid' && input.entry && existing.value.entry.device_id !== input.entry.device_id) throw waitRecordError()
    const name = deviceName(input.name)
    if (existing.kind === 'valid') {
      const version = generation.current, password = input.password
      input.password = ''
      const opened = await openPackage(input.file, password)
      try {
        if (version !== generation.current) throw changed()
        const wait = existing.value
        if (opened.networkId !== wait.networkId || opened.root.deviceId() !== wait.rootKey) throw waitRecordError()
        requireWait(wait)
        recoveryPaused.current = false
        if (!recoveryCheck.current) resetForAction(onGenerationChanged)
        setRecovery({ status: 'waiting', effectiveAt: null })
        await checkRecovery(wait, onGenerationChanged)
        return
      } finally { opened.release() }
    }
    recoveryPaused.current = false
    let password = input.password
    let active: Session, opened: Awaited<ReturnType<typeof openPackage>>
    if (input.entry) {
      active = await open(input.entry, { onGenerationChanged })
      input.password = ''
      opened = await openPackage(input.file, password)
    } else {
      const version = generation.current
      input.password = ''
      opened = await openPackage(input.file, password)
      try {
        if (version !== generation.current) throw changed()
        const found = await findRecoveryEntry(opened)
        if (version !== generation.current) throw changed()
        active = await open(found, { onGenerationChanged })
      } catch (cause) { opened.release(); throw cause }
    }
    const request = scoped(active)
    let released = false
    const release = () => { if (released) return; released = true; opened.release(); password = '' }
    try {
      if (session.current !== active) throw changed()
      const me = own().deviceId
      const fresh = !active.info.initialized
      const capability = fresh && localSetup?.kind === 'uninitialized' && entryKey(localSetup.entry) === entryKey(active.entry) ? localSetup.capability : ''
      if (fresh && !capability) throw new Error('恢复到新节点需要在它的本机页面进行。')
      const { genesis } = opened.material
      let state: unknown = { genesis, checkpoints: opened.material.checkpoints, events: opened.material.events }
      let heads: unknown = {}
      // The Node checks the checkpoint's time against its own clock; an empty Node has not told it.
      let offset = 0
      if (!fresh) {
        let read: Record<string, unknown>
        try { read = record(await request('recovery_state', recoveryRead(opened))) }
        catch (cause) {
          if (!(cause instanceof Error && /another recovery is waiting/i.test(cause.message)) || !await resumeWait(active, opened, password, onGenerationChanged)) throw cause
          release(); return
        }
        state = read.state; heads = read.heads; offset = (nodeNow(read) ?? Date.now()) - Date.now()
      }
      if (session.current !== active || active.generation !== generation.current) throw changed()
      if (loadWait().kind !== 'empty') throw waitRecordError()
      const view = verifiedView(state, opened.networkId, Date.now() + offset)
      if (view.recovery_key !== opened.root.deviceId()) throw superseded()
      const chain = array(record(state).checkpoints), events = array(record(state).events)
      const revoked = new Set(view.revoked.map(item => item.device_id))
      const members = view.members.filter(member => !revoked.has(member.device_id) && member.device_id !== me)
      // A computer already in some network must be one of this network's own; a link could name anyone's.
      if (!members.some(member => member.device_id === active.entry.device_id)) {
        if (!fresh) throw new Error('这个节点不在你的网络里。换一个你自己的节点再试。')
        members.push({ device_id: active.entry.device_id, kind: 'node', name: active.info.name, manage: false })
      }
      const newManager: Member = { device_id: me, kind: 'client', name, manage: true }
      const allowed = new Map(members.map(member => [member.device_id, member]))
      let prepared: { checkpoints: unknown[]; wait: WaitRecord; code: string; backup: Uint8Array | null; retained?: Uint8Array } | null = null
      let confirming: Promise<void> | null = null
      const ownsFlow = () => !released && !recoveryPaused.current && sensitive.current === flow && session.current === active && generation.current === active.generation
      const releaseFlow = () => { prepared?.backup?.fill(0); release() }
      const flow: Sensitive = {
        cancel: releaseFlow,
        recover(selectedInput, onGenerationChanged) {
          confirming ??= Promise.resolve().then(() => confirm(selectedInput, onGenerationChanged)).finally(() => { confirming = null })
          return confirming
        },
      }
      async function confirm(selectedInput: Member[], onGenerationChanged?: GenerationChanged) {
        if (!ownsFlow()) throw changed()
        if (!prepared) {
          if (loadWait().kind !== 'empty') throw waitRecordError()
          const selected = selectedInput.map(member => {
            const original = allowed.get(member.device_id)
            if (!original || original.kind !== member.kind || original.name !== member.name || member.kind === 'node' && member.manage) throw new Error('设备列表变了。重新打开恢复文件。')
            return member
          })
          if (!selected.some(member => member.device_id === active.entry.device_id) || new Set(selected.map(member => member.device_id)).size !== selected.length) throw new Error('要保留正在连接的这个节点。')
          selected.push(newManager)
          const next = Identity.generate()
          let verified: ReturnType<typeof verifyState> | null = null
          try {
            const code = await recoveryCode(next.deviceId())
            if (!ownsFlow()) throw changed()
            if (loadWait().kind !== 'empty') throw waitRecordError()
            verified = verifyState(state, opened.networkId, Date.now() + offset)
            const checkpoint: unknown = JSON.parse(verified.createRecoveryCheckpoint(opened.root, next.deviceId(), JSON.stringify(selected), JSON.stringify(heads)))
            const checkpoints = [...chain, checkpoint]
            const wait = parseWait({ entry: entryJson(active.entry), networkId: opened.networkId, genesis, rootKey: view.recovery_key, checkpoint })
            const backup = sealPackage({ networkId: opened.networkId, genesis, checkpoints, events }, next, password)
            prepared = { checkpoints, wait, code, backup }
            password = ''
          } finally { next.free(); verified?.free() }
        }
        const plan = prepared
        if (plan.backup) {
          plan.retained = await keepRecoveryFile(plan.backup, plan.code)
          plan.backup.fill(0); plan.backup = null
        }
        if (!ownsFlow()) throw changed()
        if (plan.retained !== kept.current?.bytes) throw new Error('找回文件已清除，无法提交这次找回。')
        const { wait } = plan
        if (loadWait().kind === 'empty') store('recovery-wait', waitRecordJson(wait))
        requireWait(wait)
        const controller = connecting.current
        try {
          let auth: Record<string, unknown>
          try { auth = record(await request('recover', { genesis, checkpoints: plan.checkpoints, events, ...(fresh ? { capability } : {}) })) }
          catch (cause) {
            const dropped = !session.current && connecting.current === controller && generation.current === active.generation + 1
            if (recoveryPaused.current || (!ownsFlow() && !dropped)) throw cause
            if (session.current === active) resetForAction(onGenerationChanged)
            setRecovery({ status: 'waiting', effectiveAt: null })
            const readback = trackConnection(onGenerationChanged)
            const confirmed = await checkRecovery(wait, readback.rebind).catch(() => false)
            if (confirmed) return
            const message = `${messageOf(cause)} 找回结果尚未确认，正在向原设备查询进度。`
            if (readback.current() && !recoveryPaused.current && !session.current && !openingConnection.current) setError(message)
            throw new Error(message)
          }
          if (!ownsFlow()) throw changed()
          if (auth.principal === null) {
            // A guest channel cannot monitor the wait. Hand it off to fresh read-only probes, even without a receipt.
            resetForAction(onGenerationChanged); setRecovery({ status: 'waiting', effectiveAt: null })
            await noteRecovery(auth, wait)
          } else {
            try { await recoveredAs(auth, active, wait) }
            catch (cause) {
              closeRecoveryGuest(active, cause, onGenerationChanged)
              if (!recoveryPaused.current && !session.current && connecting.current === controller && generation.current === active.generation + 1) setRecovery({ status: 'waiting', effectiveAt: null })
              throw cause
            }
          }
        } finally { if (sensitive.current === flow) releaseSensitive(); else releaseFlow() }
      }
      sensitive.current = flow
      setReview({ kind: 'recovery', networkId: opened.networkId, members, newManager, requiredNode: active.entry.device_id })
    } catch (cause) { release(); throw cause }
  }
  /**
   * Picks up a recovery this browser sent but lost its record of. The Node refused to read for this file's key because
   * a recovery it signed is waiting; when that one names this browser as a manager, this browser goes back to waiting
   * on it. A new file still kept in this tab, under the same password, names the exact recovery.
   */
  async function resumeWait(active: Session, opened: Awaited<ReturnType<typeof openPackage>>, password: string, onGenerationChanged?: GenerationChanged) {
    const auth = record(await scoped(active)('authenticate', { network_id: opened.networkId }))
    if (session.current !== active || auth.principal !== null || !auth.recovery || record(auth.recovery).status !== 'waiting') return false
    if (auth.network_id !== opened.networkId) throw waitRecordError()
    const hash = validTarget(record(auth.recovery).checkpoint_hash)
    const stored = loadWait()
    if (stored.kind === 'invalid' || stored.kind === 'unreadable') throw waitRecordError()
    let wait = stored.kind === 'valid' ? stored.value : parseWait({ entry: entryJson(active.entry), networkId: opened.networkId, genesis: opened.material.genesis, rootKey: opened.root.deviceId() })
    if (wait.networkId !== opened.networkId || wait.rootKey !== opened.root.deviceId() || wait.entry.device_id !== active.entry.device_id) throw waitRecordError()
    const file = kept.current
    if (stored.kind === 'empty' && file) {
      try {
        const next = await openPackage({ size: file.bytes.length, text: async () => new TextDecoder().decode(file.bytes) }, password)
        try {
          const last = array(next.material.checkpoints).at(-1)
          if (next.networkId === opened.networkId && last && record(last).recovery_key === next.root.deviceId()) {
            const candidate = parseWait({ ...waitRecordJson(wait), checkpoint: last })
            if (candidate.checkpoint && await recoveryCheckpointHash(candidate.checkpoint) === hash) wait = candidate
          }
        } finally { next.release() }
      } catch {}
    }
    if (session.current !== active || generation.current !== active.generation || recoveryPaused.current) throw changed()
    if (stored.kind === 'empty') {
      if (loadWait().kind !== 'empty') throw waitRecordError()
      store('recovery-wait', waitRecordJson(wait))
    }
    resetForAction(onGenerationChanged); setRecovery({ status: 'waiting', effectiveAt: null })
    await noteRecovery(auth, wait)
    return true
  }
  /** Where this browser's recovery stands, as a Node that does not count it a member yet answered. */
  async function noteRecovery(auth: Record<string, unknown>, wait: WaitRecord) {
    const version = generation.current
    if (recoveryPaused.current) throw changed()
    if (auth.recovery === null || auth.recovery === undefined) {
      // A missing answer does not resolve a submitted checkpoint. Keep it for reconciliation.
      requireWait(wait)
      setError(waitRecordError().message)
      return false
    }
    const status = record(auth.recovery)
    const hash = validTarget(status.checkpoint_hash)
    if (auth.network_id !== wait.networkId || wait.checkpoint && hash !== await recoveryCheckpointHash(wait.checkpoint)) throw waitRecordError()
    if (version !== generation.current || recoveryPaused.current) throw changed()
    requireWait(wait)
    if (status.status === 'waiting' && typeof status.effective_at_ms === 'number' && Number.isSafeInteger(status.effective_at_ms)) setRecovery({ status: 'waiting', effectiveAt: Date.now() + status.effective_at_ms - (nodeNow(auth) ?? Date.now()) })
    else if (status.status === 'stopped') setRecovery({ status: 'stopped' })
    else throw waitRecordError()
    setError('')
    return true
  }
  async function recoveredAs(auth: unknown, active: Session, wait: WaitRecord) {
    if (recoveryPaused.current) throw changed()
    requireWait(wait)
    recoveryAuthenticating.current = active
    try {
      const { view, principal } = await authenticate(auth, active, { kind: 'root', networkId: wait.networkId, genesis: wait.genesis, checkpoint: wait.checkpoint })
      if (recoveryPaused.current || session.current !== active || active.generation !== generation.current) throw changed()
      // Still a member of the directory in effect, it follows the wait on the card every manager sees.
      const recovered = wait.checkpoint === undefined ? view.recovery_key !== wait.rootKey : view.recovery_key === wait.checkpoint.recovery_key
      if (!finishRecovery({ active, clientId: principal.device_id, wait, recovered })) setRecovery(current => current ?? { status: 'waiting', effectiveAt: null })
    } finally { if (recoveryAuthenticating.current === active) recoveryAuthenticating.current = null }
  }
  function resumeRecoveryCompletion(active: Session, { auth, principal }: ReturnType<typeof verifyAuthentication>) {
    const completion = recoveryCompletion.current
    if (!completion || recoveryPaused.current || principal.source !== 'membership' || principal.device_id !== completion.clientId
      || active.entry.device_id !== completion.wait.entry.device_id || principal.network_id !== completion.wait.networkId) return
    // The reconnect has verified this signed state. Only the original recovery proof can take over its local cleanup.
    const state = auth.state
    const { genesis, checkpoint } = completion.wait
    if (!isRecord(state) || !isRecord(state.genesis) || !same(state.genesis, genesis)
      || checkpoint !== undefined && (!Array.isArray(state.checkpoints) || !state.checkpoints.some(item => same(item, checkpoint)))) return
    finishRecovery({ ...completion, active })
  }
  function finishRecovery(completion: RecoveryCompletion): boolean {
    if (session.current !== completion.active || completion.active.generation !== generation.current || recoveryPaused.current) return false
    recoveryCompletion.current = completion
    try {
      const stored = loadWait()
      if (stored.kind !== 'empty') requireWait(completion.wait)
      if (completion.recovered && load('recovered') !== true) {
        store('recovered', true)
        if (load('recovered') !== true) throw waitRecordError()
      }
      if (stored.kind !== 'empty') {
        store('recovery-wait', null)
        if (loadWait().kind !== 'empty') throw waitRecordError()
      }
    } catch (cause) { setError(messageOf(cause)); return false }
    recoveryCompletion.current = null; setRecovery(null); setError('')
    if (completion.recovered) setRecovered(true)
    return true
  }
  function closeRecoveryGuest(active: Session, cause: unknown, onGenerationChanged?: GenerationChanged) {
    if (session.current !== active || active.networkId) return
    resetForAction(onGenerationChanged)
    if (!recoveryPaused.current) {
      setRecovery({ status: 'waiting', effectiveAt: null }); setError(messageOf(cause))
    }
  }
  /** Asks the Node holding this browser's recovery how it stands; once it took effect, connects as the manager it made. */
  function checkRecovery(wait: WaitRecord, onGenerationChanged?: GenerationChanged): Promise<boolean> {
    if (recoveryPaused.current) return Promise.resolve(false)
    if (recoveryCheck.current) return recoveryCheck.current
    if (session.current || openingConnection.current) return Promise.resolve(false)
    recoveryCheck.current = reconcileRecovery(wait, onGenerationChanged).finally(() => { recoveryCheck.current = null })
    return recoveryCheck.current
  }
  async function reconcileRecovery(wait: WaitRecord, onGenerationChanged?: GenerationChanged) {
    requireWait(wait)
    const version = generation.current
    const channel = await connectDevice(wait.entry, { timeoutMs: 10000 })
    let auth: Record<string, unknown>
    try {
      if (channel.deviceId !== wait.entry.device_id) throw waitRecordError()
      auth = record(await channel.request('authenticate', { network_id: wait.networkId }))
    } finally { channel.close() }
    if (version !== generation.current || recoveryPaused.current || session.current || openingConnection.current) throw changed()
    if (auth.principal === null) return noteRecovery(auth, wait)
    requireWait(wait)
    const active = await open(wait.entry, { onGenerationChanged })
    recoveryAuthenticating.current = active
    try {
      if (recoveryPaused.current) throw changed()
      await recoveredAs(await callSession(active, 'authenticate', { network_id: wait.networkId }), active, wait)
      return true
    } catch (cause) { closeRecoveryGuest(active, cause, onGenerationChanged); throw cause }
    finally { if (recoveryAuthenticating.current === active) recoveryAuthenticating.current = null }
  }
  /** Leaves the waiting card without losing the submitted checkpoint or its saved file. */
  function pauseRecovery() {
    recoveryPaused.current = true
    if (session.current && session.current === recoveryAuthenticating.current && !session.current.networkId) resetConnection()
    if (!session.current && !openingConnection.current) setPhase('disconnected')
    setRecovery(null); setError('')
    const pending = loadJoining()
    if (pending.kind === 'valid' && !joiningRef.current) void resumePendingJoin(pending.value)
  }
  /** Forgets this browser's recovery; with no connection open, the Node it went through stays the one to try again on. */
  function dismissRecovery() {
    const wait = loadWait()
    pauseRecovery(); recoveryCompletion.current = null
    try { store('recovery-wait', null) } catch {}
    noteSaved(null)
    if (wait.kind === 'valid' && !session.current && !joiningRef.current) setEntry(wait.value.entry)
  }
  /** A new recovery file under a new password. Recovery moves to its key, so every older file stops working. */
  async function replaceRecoveryFile(input: { file: RecoveryFile; oldPassword: string; password: string }) {
    const connection = ready
    if (!connection?.isCurrent()) throw new Error('先连接到自己的设备，再换恢复文件。')
    let password = input.password
    input.password = ''
    const opened = await openPackage(input.file, input.oldPassword)
    input.oldPassword = ''
    let verified: ReturnType<typeof verifyState> | null = null
    try {
      if (opened.networkId !== connection.principal.network_id) throw new Error('恢复文件属于另一组设备。')
      const response = record(await connection.request('directory'))
      const state = record(response.state), now = nodeNow(response)
      verified = verifyState(state, opened.networkId, now)
      if (parseView(JSON.parse(verified.viewJson())).recovery_key !== opened.root.deviceId()) throw superseded()
      const next = Identity.generate()
      let checkpoints: unknown[]
      try {
        const code = await recoveryCode(next.deviceId())
        const checkpoint: unknown = JSON.parse(verified.createKeyRotation(opened.root, next.deviceId()))
        checkpoints = [...array(state.checkpoints), checkpoint]
        const bytes = sealPackage({ networkId: opened.networkId, genesis: state.genesis, checkpoints, events: array(state.events) }, next, password)
        try { await keepRecoveryFile(bytes, code) } finally { bytes.fill(0) }
      } finally { next.free(); password = '' }
      if (!connection.isCurrent()) throw changed()
      await connection.request('recover', { genesis: state.genesis, checkpoints, events: state.events })
      // The change is made; a connection lost now reads the directory again when it is back.
      try { await refreshDirectory() } catch (cause) { if (connection.isCurrent()) throw cause }
    } finally { opened.release(); verified?.free() }
  }
  async function replaceLostKey() { const me = publicIdentity(await initClient({ replaceLostKey: true })); identityRef.current = me; setIdentity(me); setPhase('disconnected'); setError('') }
  useEffect(() => page?.watchInvitation(invitation => { if (!spentLinks.current.has(invitation)) { setInitialInvitation(invitation); setError('') } }), [])
  useEffect(() => {
    const stop = platform.lan?.watch(seen => {
      const key = ({ tag, addrs }: LanSighting) => `${tag} ${addrs.join(' ')}`
      const before = new Set(lanSightings.current.map(key))
      lanSightings.current = seen
      const active = session.current
      if (active?.networkId && !lanSeen(active.networkId, [active.entry.device_id])?.size) {
        probing.current?.abort()
        // The Node no longer advertising here usually means this phone left its LAN.
        if (active.entry.kind === 'lan' && !active.entry.relay) probeSession(active)
      }
      const fresh = seen.filter(item => !before.has(key(item)))
      if (fresh.length) {
        if (active?.networkId) void goDirect(fresh)
        else if (reconnect.current && reconnectTimer.current !== null) {
          const target = reconnect.current
          const knownNodes = [target.entry.device_id, ...loadEntrances(target.networkId).map(item => item.device_id)]
          if (lanSeen(target.networkId, knownNodes, fresh)?.size) retryNow()
        }
      }
    })
    return () => { stop?.(); probing.current?.abort() }
  }, [])
  useEffect(() => {
    if (!platform.lan || ready?.entry.kind !== 'gateway') return
    const timer = setInterval(() => {
      if (!probing.current) void goDirect(lanSightings.current)
    }, 60_000)
    return () => clearInterval(timer)
  }, [ready])
  useEffect(() => ready ? connectLogSink((records, source) => ready.request('log', { records, source })) : undefined, [ready])
  // The phone records each change of connection stage, with the way it was trying, to explain transport trouble later.
  const loggedPhase = useRef<Phase | null>(null)
  useEffect(() => {
    const from = loggedPhase.current
    if (from === phase || logSource() !== 'mobile') return
    loggedPhase.current = phase
    const way = entry && (entry.kind === 'lan' ? { addrs: entry.addrs } : { address: entry.address })
    reportLog({ level: 'info', event: 'mobile.connection', message: `${from ?? 'start'} → ${phase}`, fields: {
      from, to: phase, ...(entry ? { path: entry.kind, node: entry.device_id, ...way } : {}), ...(error && phase !== 'ready' ? { reason: error.slice(0, 300) } : {}),
    } })
  }, [phase, entry, error])
  useEffect(() => {
    let mounted = true
    let version = generation.current
    const setupController = new AbortController()
    recoveryPaused.current = false
    if (load('erase-pending') === true) { setPhase('erase_failed'); setError('应用内数据尚未清除完成，请继续清除。'); return }
    setEntries(savedEntries())
    const { invitation, localLaunch } = page?.takeLaunch() ?? { invitation: '', localLaunch: null }
    if (invitation) setInitialInvitation(invitation)
    initClient().then(publicIdentity).then(async me => {
      if (!mounted) return
      identityRef.current = me; setIdentity(me)
      if (version !== generation.current) return
      // The original join stays reachable even when an earlier recovery still needs a receipt.
      const pending = loadJoining()
      if (pending.kind === 'valid') { await resumePendingJoin(pending.value); return }
      const wait = invitation ? null : loadWait()
      // A launch link opens the localhost page; a browser already joined there keeps that identity instead.
      const launch = invitation || resumeTargets().length ? null : localLaunch
      // Only the local launcher's origin serves /api/local/info; a browser learns it is on one from a launch link.
      // After 断开 only a click (a launch link) opens it again, not the remembered local session.
      const stay = load('stay-disconnected') === true
      const localFirst = !invitation && wait?.kind !== 'valid' && (launch !== null || !stay && load('local-origin') === true)
      // A browser that was in its network resumes it, and the local page stays loading while it opens;
      // the join page must not flash in between.
      if (!localFirst) setPhase(!invitation && resumeTargets().length ? 'reconnecting' : 'disconnected')
      if (wait?.kind === 'valid') {
        setRecovery({ status: 'waiting', effectiveAt: null })
        await checkRecovery(wait.value).catch(cause => { if (mounted && generation.current === version) setError(messageOf(cause)) })
        if (!mounted || loadWait().kind !== 'empty' || session.current) return
      } else if (wait?.kind === 'invalid' || wait?.kind === 'unreadable') setError(waitRecordError().message)
      if (!invitation && (launch || !stay && load('local-origin') === true)) {
        const local = await localEntry(me, launch).catch((cause: unknown) => { if (launch) throw cause; return null })
        if (!mounted || version !== generation.current) return
        // Kept while the Node is down, so the next load on this origin still asks it.
        if (local) {
          store('local-origin', true)
          const opening = connect(local); version = generation.current
          if (await opening && launch?.rejoin) {
            let rejoinVersion = generation.current
            await rejoin(local, ({ to }) => { rejoinVersion = to }).catch(cause => {
              if (mounted && rejoinVersion === generation.current) setError(messageOf(cause))
            })
          }
          return
        }
        setPhase(resumeTargets().length ? 'reconnecting' : 'disconnected')
      }
      if (!invitation) {
        if (pending.kind !== 'empty') setError(joinRecordError().message)
        let local: LocalSetup | null = null
        try { local = await discoverLocalSetup(setupController.signal) }
        catch (cause) { if (mounted && version === generation.current) setError(messageOf(cause)) }
        if (!mounted || version !== generation.current) return
        setLocalSetup(local)
        if (launch && local?.kind === 'initialized' && local.local_launch) { launchLocal(local); return }
        if (local?.kind === 'uninitialized') { setPhase('disconnected'); return }
        if (local?.kind === 'initialized' && local.removed) { setPhase('removed'); setRemovedFrom(local.entry); return }
        if (stay) return
        if (local?.kind === 'initialized') {
          const opening = connect(local.entry); version = generation.current
          void opening.catch(cause => { if (mounted && version === generation.current) setError(messageOf(cause)) })
          return
        }
        const [first, ...rest] = resumeTargets()
        if (first) {
          // Resume this browser's network through its entrances, starting with the last one used.
          reconnect.current = first; showResume(first); resumeQueue.current = rest
          step({ type: 'ready', joined: true }); setPhase('reconnecting'); scheduleReconnect(true)
          return
        }
        if (!shouldAutoConnect({ hasInvitation: false, savedCount: savedEntries().length })) return
        const [only] = savedEntries()
        if (only) { const opening = connect(only); version = generation.current; void opening.catch(cause => { if (mounted && version === generation.current) setError(messageOf(cause)) }) }
      }
    }).catch(cause => { if (mounted && version === generation.current) { setPhase(cause instanceof Error && 'code' in cause && cause.code === 'key_lost' ? 'key_lost' : 'blocked'); setError(messageOf(cause)) } })
    return () => { mounted = false; recoveryPaused.current = true; setupController.abort(); generation.current += 1; reconnect.current = null; if (reconnectTimer.current !== null) clearTimeout(reconnectTimer.current); reconnectTimer.current = null; grantRenewal.current?.(); grantRenewal.current = null; sensitive.current?.cancel(); sensitive.current = null; connecting.current?.abort(); const previous = session.current; session.current = null; previous?.channel.close(); listeners.current.clear() }
  }, [])
  type Probe = { generation: number; timer: ReturnType<typeof setTimeout> | null }
  const liveProbe = useRef<Probe | null>(null)
  function cancelProbe() {
    const probe = liveProbe.current
    if (probe && probe.timer !== null) { clearTimeout(probe.timer); probe.timer = null }
    liveProbe.current = null
  }
  /**
   * Asks the session's Node for `info` after `delayMs`; no answer within 5 seconds closes the session and reconnects at
   * once. For a channel that may be dead without having closed: back in the foreground, on another network, off the LAN.
   */
  function probeSession(active: Session, delayMs = 0) {
    if (liveProbe.current?.generation === active.generation) return
    cancelProbe()
    const pending: Probe = { generation: active.generation, timer: null }
    liveProbe.current = pending
    const current = () => liveProbe.current === pending && platform.foreground() && session.current === active && generation.current === active.generation
    const close = () => {
      if (!current()) return
      active.channel.close(); retryNow()
    }
    let resumedTimer = false
    const startTimer = (): void => {
      if (!current()) return
      const dueAt = Date.now() + FOREGROUND_PROBE_MS
      pending.timer = setTimeout(() => {
        if (!current()) return
        // A suspended JS runtime may run this before its queued foreground notification or socket reply.
        if (!resumedTimer && Date.now() - dueAt > FOREGROUND_GRACE_MS) {
          resumedTimer = true
          startTimer()
        } else close()
      }, FOREGROUND_PROBE_MS)
    }
    const start = () => {
      pending.timer = null
      if (!current()) return
      void active.channel.request('info', {}, startTimer).catch(cause => {
        const code = isRecord(cause) ? cause.code : undefined
        const queued = code === 'client_overloaded' || /等待读取超时|排队的读取/.test(messageOf(cause))
        if (!isResponseError(cause) && !queued) close()
      }).finally(() => {
        if (pending.timer !== null) clearTimeout(pending.timer)
        if (liveProbe.current === pending) liveProbe.current = null
      })
    }
    if (delayMs) pending.timer = setTimeout(start, delayMs)
    else start()
  }
  useEffect(() => {
    let backgroundAt: number | null = platform.foreground() ? null : Date.now()
    const stopBackground = platform.onBackground?.(() => {
      backgroundAt ??= Date.now()
      cancelProbe()
    })
    const stop = platform.onForeground(() => {
      if (!platform.foreground()) return
      const brief = backgroundAt !== null && Date.now() - backgroundAt <= SHORT_BACKGROUND_MS
      backgroundAt = null
      const active = session.current
      if (!active?.networkId) { retryNow(); return }
      // Keep the live channel through a brief app switch; probe once the foreground has settled.
      probeSession(active, brief ? FOREGROUND_GRACE_MS : 0)
    })
    return () => { stop(); stopBackground?.(); cancelProbe() }
  }, [])
  useEffect(() => platform.onNetworkChange?.(online => {
    const active = session.current
    // Offline is not closed: QUIC may move the channel to the next network and a loopback session lives on, so ask
    // it now and close only when it does not answer, leaving a write sent on it a known outcome when it does.
    if (active?.networkId) probeSession(active)
    else if (online) retryNow()
  }), [])
  useEffect(() => {
    const active = session.current
    if (!ready || !active?.networkId || active.generation !== ready.generation) return
    const beat = heartbeat(Date.now())
    const timer = setInterval(() => {
      if (session.current !== active || generation.current !== active.generation || !platform.foreground()) return
      const verdict = beat.tick(Date.now(), active.channel.lastFrameAt())
      if (verdict === 'close') { active.channel.close(); retryNow() }
      else if (verdict === 'ping') void active.channel.request('info').catch(() => {}).finally(beat.answered)
    }, HEARTBEAT_TICK_MS)
    return () => clearInterval(timer)
  }, [ready])
  useEffect(() => {
    // One tab per origin settles the outbox; a follower takes the leader's new entrance right away.
    const { joinTabs } = platform
    if (!joinTabs) return
    leaderRef.current = false
    const channel = joinTabs<TabMessage>('vibeface-tabs', {
      lead() { leaderRef.current = true; return () => { leaderRef.current = false } },
      message(message) {
        for (const listener of tabListeners.current) listener(message)
        const target = reconnect.current
        if (message.type !== 'entrance' || !target || session.current?.networkId || target.networkId !== message.networkId) return
        if (reconnectTimer.current !== null) { clearTimeout(reconnectTimer.current); reconnectTimer.current = null }
        reconnect.current = { ...target, entry: message.entry }; showResume(reconnect.current)
        pendingEntrance.current = switching.current ? reconnect.current : null
        scheduleReconnect(true)
      },
    })
    tabChannel.current = channel
    return () => { tabChannel.current = null; leaderRef.current = true; channel.close() }
  }, [])
  useEffect(() => {
    if (link.kind !== 'online' || !link.catchingUp || !ready) return
    const active = session.current
    if (!active) return
    const timer = setInterval(() => { void checkCaughtUp(active).catch(() => {}) }, 2000)
    return () => clearInterval(timer)
  }, [link, ready])
  useEffect(() => {
    if (!joining || joining.status === 'joined') return
    const pending = joining, version = generation.current
    const timer = setInterval(() => { checkJoin().catch(cause => { if (joiningRef.current === pending && version === generation.current) setError(messageOf(cause)) }) }, 2000)
    return () => clearInterval(timer)
  }, [joining])
  useEffect(() => {
    if (recovery?.status !== 'waiting') return
    // A stop on another device shows here within seconds, without a reload.
    const timer = setInterval(() => {
      if (recoveryPaused.current) return
      const completion = recoveryCompletion.current
      if (completion && session.current === completion.active) { finishRecovery(completion); return }
      if (reconnect.current || session.current) return
      const wait = loadWait()
      if (wait.kind === 'valid') void checkRecovery(wait.value).catch(() => {})
      else if (wait.kind === 'invalid' || wait.kind === 'unreadable') { setRecovery(null); setError(waitRecordError().message) }
    }, 10_000)
    return () => clearInterval(timer)
  }, [recovery?.status])
  useEffect(() => {
    if (!ready) return
    // any invalidation refreshes the directory and join list; filter on join events if this gets chatty.
    // Membership, recovery and join changes are pushed, including joins waiting on another member Node.
    const refresh = () => { void refreshDirectory().catch(() => {}) }
    if (ready.principal.can_manage) refresh()
    let timer: ReturnType<typeof setTimeout> | undefined
    const stop = ready.subscribe(event => {
      if (event.type !== 'invalidate') return
      clearTimeout(timer); timer = setTimeout(refresh, 300)
    })
    return () => { clearTimeout(timer); stop() }
  }, [ready])
  useEffect(() => {
    if (!joins.length) return
    // A join expires on the Node's clock without a push; reread once the first one is due.
    const due = Math.min(...joins.map(item => item.expires_at_ms)) - (Date.now() + nodeClockOffset)
    const timer = setTimeout(() => { void refreshDirectory().catch(() => {}) }, Math.max(due + 1000, 5000))
    return () => clearTimeout(timer)
  }, [joins, nodeClockOffset])
  // Last of the effects: the provider's run after its children's, so every listener of this connection has subscribed.
  useEffect(() => {
    const feed = session.current?.generation === ready?.generation ? session.current?.feed : undefined
    if (!feed?.backlog) return
    const held = feed.backlog
    feed.backlog = null
    for (const event of held) for (const listener of listeners.current) listener(event)
  }, [ready])
  function setRotateHint(network: string, recoveryKey: string | null) { try { store(`rotate-hint.${network}`, recoveryKey) } catch {} setDismissals(count => count + 1) }
  const rotateHint = !!ready?.principal.can_manage && !!directory && load(`rotate-hint.${ready.principal.network_id}`) === directory.recovery_key
  const pendingRecovery = ready?.principal.can_manage && directory?.pending && !recoveryHidden(ready.principal.network_id, directory.pending.checkpoint) ? directory.pending : null
  const value: DeviceContextValue = {
    connectionGeneration: () => generation.current, link, entrances, tabs,
    displayScope: identity && !joining && ['ready', 'reconnecting', 'connecting'].includes(phase) && displayScope?.device_id === identity.deviceId ? displayScope : null,
    identity, ready, entries, phase, error, entry, info, directory, recoverySince, joins, joining, review, initialInvitation, localSetup, localAutoAccess, setLocalAutoAccess,
    removedLocally: phase === 'removed' && removedFrom?.kind === 'local', rejoined, nodeJoining, rejoin: onGenerationChanged => rejoin(removedFrom, onGenerationChanged), joinThisComputer, cancelNodeJoin,
    connect: async (item, onGenerationChanged) => { await connect(item, onGenerationChanged) }, entryName: (item) => { const name = load(`name-for.${item.device_id}`); return typeof name === 'string' ? name : '' }, disconnect, leave, factoryReset, retryNow, saveEntry, removeEntry, replaceLostKey, join, checkJoin, cancelJoin, checkInvite, createLocalNetwork, openLocalAccess: onGenerationChanged => openLocalAccess(false, onGenerationChanged), refreshDirectory, createInvitation,
    resume, startApproval, approveJoin, rejectJoin, revoke, setManage, renameDevice, beginRecovery, replaceRecoveryFile,
    linkTarget(link) {
      const networkId = ready?.principal.network_id ?? loadAuthenticated()?.networkId
      const known = [...directory?.members ?? [], ...networkId ? [...savedEntries().filter(item => load(`network-for.${item.device_id}`) === networkId), ...loadEntrances(networkId)] : []]
      return linkTarget(link, ticket => platform.secure.ticketDecode(ticket), known.map(item => item.device_id))
    },
    async downloadBackup() { if (!sensitive.current?.download) throw new Error('当前没有可下载的恢复文件。'); await sensitive.current.download() },
    async confirmBootstrap(saved) { if (!sensitive.current?.bootstrap) throw new Error('这一步已失效。重新开始创建。'); await sensitive.current.bootstrap(saved) },
    async confirmRecovery(members, onGenerationChanged) { if (!sensitive.current?.recover) throw new Error('这一步已失效。重新选择恢复文件。'); await sensitive.current.recover(members, onGenerationChanged) },
    cancelSensitive, queued, retryAt,
    gateway, defaultGateway: fallbackGateway,
    setGateway(address) {
      const chosen = address === null ? null : validEndpoint(address)
      store('gateway', chosen === fallbackGateway ? null : chosen)
      setGatewayState(chosen ?? fallbackGateway)
    },
    pendingRecovery, vetoRecovery, approveRecovery, nodeClockOffset, rotateHint,
    dismissRotateHint() { if (ready) setRotateHint(ready.principal.network_id, null) },
    dismissPendingRecovery() { if (!ready || !pendingRecovery) return; hideRecovery(ready.principal.network_id, pendingRecovery.checkpoint); setDismissals(count => count + 1) },
    recovery, pauseRecovery, dismissRecovery, recovered, unsavedRecovery, downloadUnsavedRecovery,
    savedRecovery,
    forgetUnsavedRecovery() {
      const code = kept.current?.code
      setKept(null)
      if (code && (recovered || loadWait().kind === 'valid')) noteSaved(code)
    },
    finishRecovered() { try { store('recovered', null) } catch {} noteSaved(null); setRecovered(false) },
  }
  return <DeviceContext.Provider value={value}>{children}</DeviceContext.Provider>
}
export function useDevice() { const value = useContext(DeviceContext); if (!value) throw new Error('useDevice must be used inside DeviceProvider'); return value }
/** The code in the name of the recovery file that opens with `key`, once worked out. */
export function useRecoveryCode(key: string | undefined) {
  const [code, setCode] = useState<{ key: string; value: string } | null>(null)
  useEffect(() => {
    if (!key) return
    let live = true
    void recoveryCode(key).then((value) => { if (live) setCode({ key, value }) })
    return () => { live = false }
  }, [key])
  return key && code?.key === key ? code.value : null
}
