import { webPlatform } from '@/lib/platform'
import { sendAssistantMessage, type ChatMessage } from '@vibeface/client/assistant-chat.ts'
import {
  PhoneHistory,
  type PhoneLink,
  type PhoneModel,
} from '@vibeface/client/bot-history.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react'
import {
  directApiStore,
  scopeKeyFor,
  type DirectApiCredentials,
  type DirectApiModel,
} from './direct-api'

export interface DirectBotsValue {
  history: PhoneHistory
  link?: PhoneLink
  scopeKey: string
  apiModel: DirectApiModel | null
  hasKeyFor: (model: PhoneModel | null | undefined) => boolean
  setApiKey: (input: DirectApiCredentials) => DirectApiModel
  clearApiKey: () => void
  askDirect: (
    model: PhoneModel,
    messages: ChatMessage[],
    current: () => boolean,
  ) => Promise<string>
}

const Context = createContext<DirectBotsValue | null>(null)
const inactive = () => () => {}
const zero = () => 0

const BLOCKED_PHASES = new Set([
  'removed',
  'blocked',
  'key_lost',
  'erasing',
  'erase_failed',
  'unpaired',
  'disconnected',
])

// One tab owns drafts, pending receipts and the right to pin a sync destination.
// A waiting tab reads fresh storage only after the previous owner releases the lock.
function useHistoryOwner(network?: string, device?: string) {
  const [owner, setOwner] = useState<{ key: string; history: PhoneHistory } | null>(null)
  const key = network && device ? scopeKeyFor(network, device) : null
  useEffect(() => {
    if (!key || !network || !device || !navigator.locks) return
    const stop = new AbortController()
    const { signal } = stop
    void navigator.locks.request('vibeface-bot-history:' + key, { signal }, async () => {
      if (signal.aborted) return
      const history = new PhoneHistory(webPlatform.storage, network, device)
      setOwner({ key, history })
      await new Promise<void>(resolve => signal.addEventListener('abort', () => resolve(), { once: true }))
      history.dispose()
      directApiStore.clear(key)
    }).catch(() => { if (!signal.aborted) setOwner(null) })
    return () => {
      stop.abort()
      setOwner(null)
    }
  }, [key, network, device])
  return owner && key === owner.key ? owner.history : null
}

export function DirectBotsProvider({ children }: { children: ReactNode }) {
  const device = useDevice()
  const { state, store } = useBots()
  const { ready } = device

  const scope = useMemo(() => {
    if (ready) {
      return {
        networkId: ready.principal.network_id,
        deviceId: ready.principal.device_id,
      }
    }
    if (
      device.displayScope &&
      !device.joining &&
      !device.recovery &&
      !device.recovered &&
      device.identity?.deviceId === device.displayScope.device_id &&
      !BLOCKED_PHASES.has(device.phase)
    ) {
      return {
        networkId: device.displayScope.network_id,
        deviceId: device.displayScope.device_id,
      }
    }
    return null
  }, [
    ready,
    device.displayScope,
    device.joining,
    device.recovery,
    device.recovered,
    device.identity,
    device.phase,
  ])

  const scopeKey = scope ? scopeKeyFor(scope.networkId, scope.deviceId) : null
  const history = useHistoryOwner(scope?.networkId, scope?.deviceId)

  const revision = useSyncExternalStore(
    history?.subscribe ?? inactive,
    history?.version ?? zero,
    zero,
  )
  const apiRevision = useSyncExternalStore(
    directApiStore.subscribe,
    directApiStore.version,
    zero,
  )

  const link = useMemo<PhoneLink | undefined>(() => {
    if (
      !history ||
      !ready ||
      !state.connected ||
      !scope ||
      state.networkId !== scope.networkId ||
      ready.principal.network_id !== scope.networkId ||
      ready.principal.device_id !== scope.deviceId
    ) {
      return undefined
    }
    return {
      node: ready.entry.device_id,
      current: () =>
        ready.isCurrent() &&
        store.getState().connected &&
        store.getState().networkId === scope.networkId,
      rpc: (method, params) => ready.rpc(method, params),
      refresh: async (id, reference) => {
        if (!(await store.refreshThread(id, { background: true }))) {
          throw Error('未刷新对话')
        }
        const updated = store.getState()
        const thread = updated.threads[id]?.thread
        if (
          !ready.isCurrent() ||
          updated.networkId !== scope.networkId ||
          !thread?.messages.some((m) => m.call_ref === reference)
        ) {
          throw Error('等待节点同步')
        }
        history.remember(updated.bots, thread)
      },
    }
  }, [history, ready, state.connected, state.networkId, scope, store])

  useEffect(() => {
    if (history && link) {
      history.remember(
        state.bots,
        state.selectedBotId ? state.threads[state.selectedBotId]?.thread : null,
      )
    }
  }, [history, link, state.bots, state.selectedBotId, state.threads])

  useEffect(() => {
    if (!link || !history) return
    const syncAll = () => {
      for (const bot of history.bots) {
        void history.sync(bot.bot_id, link)
      }
    }
    syncAll()
    const onVisible = () => {
      if (typeof document === 'undefined' || document.visibilityState === 'visible') {
        syncAll()
      }
    }
    window.addEventListener('focus', onVisible)
    window.addEventListener('online', syncAll)
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      window.removeEventListener('focus', onVisible)
      window.removeEventListener('online', syncAll)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [history, link])

  useEffect(() => {
    if (!history || !link) return
    for (const bot of history.bots) {
      if (history.needsSync(bot.bot_id)) {
        void history.sync(bot.bot_id, link)
      }
    }
  }, [history, link, revision])

  const setApiKey = useCallback(
    (input: DirectApiCredentials) => {
      if (!scopeKey) throw new Error('当前没有可用的会话范围。')
      return directApiStore.set(scopeKey, input)
    },
    [scopeKey],
  )

  const clearApiKey = useCallback(() => {
    if (!scopeKey) return
    directApiStore.clear(scopeKey)
  }, [scopeKey])

  const hasKeyFor = useCallback(
    (model: PhoneModel | null | undefined) =>
      Boolean(scopeKey && directApiStore.hasMatchingKey(scopeKey, model)),
    [scopeKey, apiRevision],
  )

  const askDirect = useCallback(
    (model: PhoneModel, messages: ChatMessage[], current: () => boolean) => {
      if (!scopeKey) return Promise.reject(new Error('当前没有可用的会话范围。'))
      return directApiStore.ask(scopeKey, model, messages, current, sendAssistantMessage)
    },
    [scopeKey],
  )

  const apiModel = useMemo(
    () => (scopeKey ? directApiStore.model(scopeKey) : null),
    [scopeKey, apiRevision],
  )

  const value = useMemo<DirectBotsValue | null>(
    () =>
      history && scopeKey
        ? {
            history,
            link,
            scopeKey,
            apiModel,
            hasKeyFor,
            setApiKey,
            clearApiKey,
            askDirect,
          }
        : null,
    [history, link, scopeKey, apiModel, hasKeyFor, setApiKey, clearApiKey, askDirect],
  )

  return <Context.Provider value={value}>{children}</Context.Provider>
}

export function useDirectBots(): DirectBotsValue | null {
  const ctx = useContext(Context)
  useSyncExternalStore(ctx?.history.subscribe ?? inactive, ctx?.history.version ?? zero, zero)
  useSyncExternalStore(directApiStore.subscribe, directApiStore.version, zero)
  return ctx
}
