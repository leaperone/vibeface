/** How long the LAN gets alone before the last good Gateway starts dialing too. */
export const RACE_HEAD_START_MS = 250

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
    signal?.addEventListener('abort', () => { for (const controller of controllers) controller.abort() }, { once: true })
    const start = (index: number) => {
      clearTimeout(timers.get(index)); timers.delete(index)
      if (settled || started.has(index)) return
      started.add(index)
      dial(ways[index].way, controllers[index].signal).then(channel => {
        if (settled) { channel.close(); return }
        settled = true
        for (const timer of timers.values()) clearTimeout(timer)
        controllers.forEach((controller, other) => { if (other !== index) controller.abort() })
        resolve({ way: ways[index].way, channel })
      }, error => {
        if (settled) return
        if (++failed === ways.length) { settled = true; reject(error); return }
        // Nothing left in flight: the next way need not wait out its head start.
        if (failed === started.size) start(ways.findIndex((_, next) => !started.has(next)))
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
