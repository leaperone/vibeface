import { useWorkspace } from '@/data/context'
import { createContext, useContext, useMemo, useState, type Dispatch, type SetStateAction, type ReactNode } from 'react'

type Turn = { role: 'user' | 'assistant'; content: string; at: number }
type Session = {
  messages: Turn[]
  draft: string
  pending: Turn | null
  error: string | null
  destination: string | null
  draftTarget?: string
  node?: { targetNode?: string; nodeAgent?: string }
}
const empty: Session = { messages: [], draft: '', pending: null, error: null, destination: null }
const LocalSession = createContext<[Session, Dispatch<SetStateAction<Session>>] | null>(null)

// This provider is scoped to a device in a network. Neither the draft nor the transcript goes to storage.
export function LocalSessionProvider({ children }: { children: ReactNode }) {
  const { networkId, deviceId, session } = useWorkspace()
  const scope = useMemo(() => ({ networkId, deviceId, ready: session.phase === 'ready' }), [networkId, deviceId, session.phase])
  const [current, setCurrent] = useState({ scope, data: empty })
  if (scope !== current.scope) setCurrent({ scope, data: empty })
  const update: Dispatch<SetStateAction<Session>> = action => {
    setCurrent(prev => prev.scope !== scope ? prev : {
      scope, data: typeof action === 'function' ? action(prev.data) : action,
    })
  }
  return <LocalSession.Provider value={[current.scope === scope ? current.data : empty, update]}>{children}</LocalSession.Provider>
}

export function useLocalSession() {
  const value = useContext(LocalSession)
  if (!value) throw new Error('Local assistant outside LocalSessionProvider')
  return value
}
