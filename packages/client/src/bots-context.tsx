// Shared React context binding BotsStore to the active DeviceProvider ReadyConnection.
import { createContext, useContext, useEffect, useMemo, useRef, useSyncExternalStore, type ReactNode } from 'react'
import { createBotsStore, type BotsState, type BotsStore, type BotsTransport } from './bots-store.ts'
import { useDevice } from './identity/context.tsx'

const BotsContext = createContext<BotsStore | null>(null)

export function BotsProvider({ children }: { children: ReactNode }) {
  const { ready, link } = useDevice()
  const online = link.kind === 'online'
  const storeRef = useRef<BotsStore | null>(null)
  if (!storeRef.current) {
    storeRef.current = createBotsStore()
  }
  const store = storeRef.current

  useEffect(() => {
    if (!ready || !online) {
      store.setTransport(null)
      return
    }
    const transport: BotsTransport = {
      networkId: ready.principal.network_id,
      nodeId: ready.entry.device_id,
      generation: ready.generation,
      isCurrent: () => ready.isCurrent(),
      rpc: (method, params) => ready.rpc(method, params),
      subscribe: (listener) => ready.subscribe(listener),
    }
    store.setTransport(transport)
  }, [ready, online, store])

  useEffect(() => {
    return () => {
      store.dispose()
    }
  }, [store])

  return <BotsContext.Provider value={store}>{children}</BotsContext.Provider>
}

export function useBotsStore(): BotsStore {
  const store = useContext(BotsContext)
  if (!store) throw new Error('useBotsStore must be used inside BotsProvider')
  return store
}

export function useBotsState(): BotsState {
  const store = useBotsStore()
  return useSyncExternalStore(
    (listener) => store.subscribe(listener),
    () => store.getState(),
    () => store.getState(),
  )
}

export function useBots() {
  const store = useBotsStore()
  const state = useBotsState()
  return useMemo(() => ({ state, store }), [state, store])
}
