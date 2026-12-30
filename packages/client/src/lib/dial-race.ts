import { entryKey, type ConnectionEntry } from './node.ts'
import { parseHttpOrigin } from './origin.ts'
import { isPublicUrl, type Entrance, type Gateway } from './entrances.ts'

/** How long the head way gets alone before the next tier starts dialing too. */
export const RACE_HEAD_START_MS = 250
/** How long before broader fallback entrances and relays join the race. */
export const RACE_FALLBACK_DELAY_MS = 750
/** Cap concurrent dials per race batch so large networks do not flood sockets. */
export const MAX_CONCURRENT_RACE = 6

export type ScheduledWay = { entry: ConnectionEntry; delayMs: number }

/**
 * Appends fallback gateway relays for the target Node and other member Nodes so an offline
 * last-used Node can still fail over to another reachable member Node.
 */
export function withFallbackRelays(
  list: readonly ConnectionEntry[],
  options: {
    entrances: readonly Entrance[]
    targetDeviceId: string
    gateways: readonly Gateway[]
    accessGateway: string
  },
): ConnectionEntry[] {
  const result: ConnectionEntry[] = []
  const seen = new Set<string>()
  const add = (entry: ConnectionEntry) => {
    const key = entryKey(entry)
    if (seen.has(key)) return
    seen.add(key)
    result.push(entry)
  }
  for (const item of list) add(item)
  add({ kind: 'gateway', address: options.accessGateway, device_id: options.targetDeviceId })
  const relayOrigins = [...new Set([...options.gateways.map(item => item.url), options.accessGateway])]
  const otherMembers = [...options.entrances]
    .filter(item => item.device_id !== options.targetDeviceId)
    .sort((a, b) => b.last_ok_ms - a.last_ok_ms)
  for (const member of otherMembers) {
    for (const origin of relayOrigins) add({ kind: 'gateway', address: origin, device_id: member.device_id })
  }
  return result
}

function isPublicMemberEntrance(way: ConnectionEntry, entrances: readonly Entrance[]): boolean {
  if (way.kind !== 'gateway') return false
  const origin = parseHttpOrigin(way.address)?.origin
  if (!origin) return false
  return entrances.some(item => item.device_id === way.device_id && item.public && parseHttpOrigin(item.gateway_url)?.origin === origin)
}

/**
 * Schedules a bounded staggered Happy Eyeballs batch from `remaining`:
 * - 0ms: head way (preferred LAN/native or last-used entrance)
 * - 250ms: head Node's first gateway (if head is LAN/native) plus up to 2 fast cross-node
 *   member ways (other LAN-seen Nodes or public member Nodes, ordered by recency)
 * - 750ms: remaining distinct-node entrances and relay fallbacks up to `maxConcurrent`
 */
export function takeDialBatch(
  remaining: readonly ConnectionEntry[],
  entrances: readonly Entrance[],
  maxConcurrent = MAX_CONCURRENT_RACE,
): { batch: ScheduledWay[]; rest: ConnectionEntry[] } {
  if (remaining.length <= 1 || maxConcurrent <= 1) {
    return {
      batch: remaining.length ? [{ entry: remaining[0], delayMs: 0 }] : [],
      rest: remaining.slice(1),
    }
  }
  const head = remaining[0]
  const batch: ScheduledWay[] = [{ entry: head, delayMs: 0 }]
  const chosen = new Set<number>([0])
  const pick = (index: number, delayMs: number) => {
    if (index < 0 || chosen.has(index) || batch.length >= maxConcurrent) return false
    chosen.add(index)
    batch.push({ entry: remaining[index], delayMs })
    return true
  }

  // Keep the head Node's fallback path racing right behind a LAN/native dial, a private-network web address,
  // or a relay when a stored LAN address for the same Node is available.
  if (head.kind === 'lan') {
    const partnerIndex = remaining.findIndex((way, index) => !chosen.has(index) && way.kind === 'gateway' && way.device_id === head.device_id)
    if (partnerIndex >= 0) pick(partnerIndex, RACE_HEAD_START_MS)
  } else if (head.kind === 'gateway' && !isPublicUrl(head.address)) {
    const partnerIndex = remaining.findIndex((way, index) => !chosen.has(index) && way.kind === 'gateway' && way.device_id === head.device_id && isPublicUrl(way.address))
    if (partnerIndex >= 0) pick(partnerIndex, RACE_HEAD_START_MS)
  } else if (head.kind === 'gateway' && !isPublicMemberEntrance(head, entrances)) {
    const partnerIndex = remaining.findIndex((way, index) => !chosen.has(index) && way.kind === 'lan' && way.device_id === head.device_id)
    if (partnerIndex >= 0) pick(partnerIndex, RACE_HEAD_START_MS)
  }

  // Race up to 2 fast distinct-node alternatives (other LAN-seen Nodes or public member Nodes) at 250ms.
  const fastDevices = new Set<string>([head.device_id])
  let fastCount = 0
  for (let index = 1; index < remaining.length && fastCount < 2 && batch.length < maxConcurrent; index += 1) {
    if (chosen.has(index)) continue
    const way = remaining[index]
    if (fastDevices.has(way.device_id)) continue
    if (way.kind === 'lan' || isPublicMemberEntrance(way, entrances)) {
      if (pick(index, RACE_HEAD_START_MS)) {
        fastDevices.add(way.device_id)
        fastCount += 1
      }
    }
  }

  // Fill tier 2 (750ms) preferring distinct Nodes not yet represented, then remaining fallbacks.
  const represented = new Set(batch.map(item => item.entry.device_id))
  for (let index = 1; index < remaining.length && batch.length < maxConcurrent; index += 1) {
    if (chosen.has(index)) continue
    const way = remaining[index]
    if (!represented.has(way.device_id) && pick(index, RACE_FALLBACK_DELAY_MS)) {
      represented.add(way.device_id)
    }
  }
  for (let index = 1; index < remaining.length && batch.length < maxConcurrent; index += 1) {
    if (chosen.has(index)) continue
    pick(index, RACE_FALLBACK_DELAY_MS)
  }

  const rest = remaining.filter((_, index) => !chosen.has(index))
  return { batch, rest }
}

/**
 * Dials every way, each after its own delay or as soon as all earlier ones failed. The first channel to open wins; the
 * rest are aborted, and one that still opens afterwards is closed, so only the winner is ever used. Aborting `signal`
 * aborts every dial, the winner's included.
 */
export function firstOpen<Way, Channel extends { close(): void }>(
  ways: readonly { way: Way; delayMs: number }[],
  dial: (way: Way, signal: AbortSignal) => Promise<Channel>,
  signal?: AbortSignal,
): Promise<{ way: Way; channel: Channel }> {
  return new Promise((resolve, reject) => {
    const controllers = ways.map(() => new AbortController())
    const timers = new Map<number, ReturnType<typeof setTimeout>>()
    const started = new Set<number>()
    let settled = false, failed = 0
    signal?.addEventListener('abort', () => {
      for (const controller of controllers) controller.abort()
      if (settled) return
      settled = true
      for (const timer of timers.values()) clearTimeout(timer)
      timers.clear()
      reject(new Error('设备连接已取消。'))
    }, { once: true })
    const start = (index: number) => {
      clearTimeout(timers.get(index)); timers.delete(index)
      if (settled || signal?.aborted || started.has(index)) return
      started.add(index)
      dial(ways[index].way, controllers[index].signal).then(channel => {
        if (settled || signal?.aborted) { channel.close(); return }
        settled = true
        for (const timer of timers.values()) clearTimeout(timer)
        timers.clear()
        controllers.forEach((controller, other) => { if (other !== index) controller.abort() })
        resolve({ way: ways[index].way, channel })
      }, error => {
        if (settled || signal?.aborted) return
        if (++failed === ways.length) { settled = true; reject(error); return }
        // Nothing left in flight: start every unstarted way at the earliest remaining delay tier.
        if (failed === started.size) {
          let nextDelay = Infinity
          for (let index = 0; index < ways.length; index += 1) {
            if (!started.has(index) && ways[index].delayMs < nextDelay) nextDelay = ways[index].delayMs
          }
          if (Number.isFinite(nextDelay)) {
            for (let index = 0; index < ways.length; index += 1) {
              if (!started.has(index) && ways[index].delayMs <= nextDelay) start(index)
            }
          }
        }
      })
    }
    if (!ways.length) { reject(new Error('没有可用的访问地址。')); return }
    if (signal?.aborted) { reject(new Error('设备连接已取消。')); return }
    ways.forEach(({ delayMs }, index) => {
      if (delayMs <= 0) start(index)
      else timers.set(index, setTimeout(() => start(index), delayMs))
    })
  })
}
