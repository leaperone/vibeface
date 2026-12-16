import { OutboxCorruptError, type OutboxItem, type OutboxStore } from '../lib/outbox.ts'
import type { SecureApi } from '../secure-api.ts'
import { decodeOutbox, pruneVerifiedUploads, verifyOutbox } from './outbox-codec.ts'

export class OutboxChangedError extends Error {}
export type RawOutboxEntry = { key: unknown; value: unknown; raw?: never } | { key: string; raw: string }
export type OutboxLifecycle = {
  run<T>(operation: (current: () => boolean) => Promise<T>): Promise<T>
  lease(): () => boolean
}
/** Latch shared by all workspaces using this physical ledger. Reading never repairs storage. */
export function validatedOutbox(raw: {
  read(): Promise<RawOutboxEntry[]>
  commit(snapshot: RawOutboxEntry[], mutation: { put: OutboxItem } | { delete: string }, guard: () => void): Promise<string | void>
}, secure: Pick<SecureApi, 'verify' | 'attestationPayload'>, lifecycle?: OutboxLifecycle): OutboxStore & { reset(): void } {
  let corrupt = false
  const listeners = new Set<() => void>()
  const verifiedByKey = new Map<string, { raw: string; item: OutboxItem }>()
  let revision = 0
  const clearCache = () => {
    revision += 1
    verifiedByKey.clear()
    pruneVerifiedUploads([])
  }
  const guard = () => { if (corrupt) throw new OutboxCorruptError() }
  const stop = (): never => { corrupt = true; clearCache(); for (const listener of listeners) listener(); throw new OutboxCorruptError() }
  const lease = () => {
    const current = lifecycle?.lease() ?? (() => true)
    return () => { if (!current()) throw new Error('应用内数据已切换，请重新打开工作区。'); guard() }
  }
  const run = <T,>(operation: (guard: () => void) => Promise<T>): Promise<T> => {
    const check = lease()
    const work = async (current: () => boolean) => {
      const valid = () => { if (!current()) throw new Error('应用内数据已切换，请重新打开工作区。'); check() }
      valid()
      try { return await operation(valid) }
      catch (cause) { valid(); if (cause instanceof OutboxCorruptError) stop(); throw cause }
    }
    return lifecycle ? lifecycle.run(work) : work(() => true)
  }
  const batch = async (check: () => void) => {
    try {
      // A slow read must not repopulate caches after a newer read, commit or reset.
      const version = ++revision
      const cache = { ledger: raw, current: () => version === revision }
      const entries = await raw.read(); check()
      const items: OutboxItem[] = new Array(entries.length)
      const unverified: { raw?: string; item: OutboxItem }[] = []
      const seenKeys = new Set<string>()
      for (let i = 0; i < entries.length; i += 1) {
        const entry = entries[i]
        if (typeof entry.key === 'string' && typeof entry.raw === 'string') {
          const cached = verifiedByKey.get(entry.key)
          if (cached !== undefined && cached.raw === entry.raw) {
            if (seenKeys.has(cached.item.key)) throw new OutboxCorruptError()
            seenKeys.add(cached.item.key)
            items[i] = cached.item
            continue
          }
        }
        const decoded = decodeOutbox(typeof entry.raw === 'string' ? JSON.parse(entry.raw) : entry.value, entry.key, raw)
        if (seenKeys.has(decoded.key)) throw new OutboxCorruptError()
        seenKeys.add(decoded.key)
        items[i] = decoded
        unverified.push({ raw: entry.raw, item: decoded })
      }
      if (unverified.length > 0) {
        await verifyOutbox(unverified.map(u => u.item), secure, cache); check()
      }
      if (cache.current()) {
        for (let i = 0; i < unverified.length; i += 1) {
          const entry = unverified[i]
          if (typeof entry.raw === 'string') verifiedByKey.set(entry.item.key, { raw: entry.raw, item: entry.item })
        }
        if (verifiedByKey.size > seenKeys.size) {
          for (const key of verifiedByKey.keys()) {
            if (!seenKeys.has(key)) verifiedByKey.delete(key)
          }
        }
        pruneVerifiedUploads(items)
      }
      return { entries, items, cache }
    } catch { check(); return stop() }
  }
  return {
    guard, lease, corrupt: stop,
    watch(listener) { listeners.add(listener); return () => listeners.delete(listener) },
    reset() { corrupt = false; clearCache(); for (const listener of listeners) listener() },
    all: () => run(async check => (await batch(check)).items),
    put: item => run(async check => {
      for (;;) {
        const { entries, items, cache } = await batch(check)
        let validated: OutboxItem
        try {
          validated = decodeOutbox(item, item.key, raw); await verifyOutbox([validated], secure, cache)
          const previous = items.find(entry => entry.key === item.key)
          if (previous && (previous.created_at_ms !== item.created_at_ms || previous.method !== item.method || previous.scope_id !== item.scope_id || JSON.stringify(previous.params) !== JSON.stringify(item.params))) throw new OutboxCorruptError()
        } catch { check(); return stop() }
        check()
        let encoded: string | void
        try { encoded = await raw.commit(entries, { put: validated }, check) }
        catch (cause) {
          pruneVerifiedUploads(items)
          if (cause instanceof OutboxChangedError) continue
          throw cause
        }
        revision += 1
        // Keep the new string reference on identical writes to avoid repeated large text comparisons.
        const cached = verifiedByKey.get(validated.key)
        if (cached && cached.raw === encoded) cached.raw = encoded
        else verifiedByKey.delete(validated.key)
        pruneVerifiedUploads(items, validated.key, validated)
        check()
        return
      }
    }),
    delete: key => run(async check => {
      for (;;) {
        const { entries, items } = await batch(check)
        check()
        try { await raw.commit(entries, { delete: key }, check) }
        catch (cause) { if (cause instanceof OutboxChangedError) continue; throw cause }
        revision += 1
        verifiedByKey.delete(key)
        pruneVerifiedUploads(items, key)
        check()
        return
      }
    }),
  }
}
