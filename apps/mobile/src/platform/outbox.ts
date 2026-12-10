import type { SecureApi } from '@vibeface/client/secure-api.ts'
import { OutboxCorruptError } from '@vibeface/client/lib/outbox.ts'
import { validatedOutbox, OutboxChangedError, type OutboxLifecycle, type RawOutboxEntry } from '@vibeface/client/workspace/outbox-store.ts'

type MMKVOutbox = { getAllKeys(): string[]; getString(key: string): string | undefined; set(key: string, value: string): void; remove(key: string): void }
/** Production MMKV boundary. Keep raw strings untouched even if the last item is damaged. */
export function mobileOutbox(store: MMKVOutbox, secure: Pick<SecureApi, 'verify' | 'attestationPayload'>, lifecycle?: OutboxLifecycle) {
  const prefix = 'outbox:'
  const parsedByKey = new Map<string, { raw: string; value: unknown }>()
  const readRaw = () => {
    const keys = store.getAllKeys()
    const rawEntries: { key: string; raw: string }[] = []
    for (let i = 0; i < keys.length; i += 1) {
      const key = keys[i]
      if (!key.startsWith(prefix)) continue
      const raw = store.getString(key)
      if (typeof raw !== 'string') throw new OutboxCorruptError()
      rawEntries.push({ key: key.slice(prefix.length), raw })
    }
    return rawEntries
  }
  const snapshots = new WeakMap<RawOutboxEntry[], Map<string, string>>()
  return validatedOutbox({
    async read() {
      const raw = readRaw()
      const snapshot = new Map<string, string>()
      const entries: RawOutboxEntry[] = new Array(raw.length)
      for (let i = 0; i < raw.length; i += 1) {
        const { key, raw: text } = raw[i]
        snapshot.set(key, text)
        const cached = parsedByKey.get(key)
        let value: unknown
        if (cached !== undefined && cached.raw === text) {
          value = cached.value
        } else {
          value = JSON.parse(text) as unknown
          parsedByKey.set(key, { raw: text, value })
        }
        entries[i] = { key, value, raw: text }
      }
      if (parsedByKey.size > snapshot.size) {
        for (const cachedKey of parsedByKey.keys()) {
          if (!snapshot.has(cachedKey)) parsedByKey.delete(cachedKey)
        }
      }
      snapshots.set(entries, snapshot)
      return entries
    },
    async commit(entries, mutation, guard) {
      guard()
      const before = snapshots.get(entries), now = readRaw()
      if (!before || before.size !== now.length) throw new OutboxChangedError()
      for (let i = 0; i < now.length; i += 1) {
        if (before.get(now[i].key) !== now[i].raw) throw new OutboxChangedError()
      }
      guard()
      if ('put' in mutation) {
        const encoded = JSON.stringify(mutation.put)
        store.set(prefix + mutation.put.key, encoded)
        parsedByKey.set(mutation.put.key, { raw: encoded, value: mutation.put })
      } else {
        store.remove(prefix + mutation.delete)
        parsedByKey.delete(mutation.delete)
      }
      snapshots.delete(entries)
    },
  }, secure, lifecycle)
}
