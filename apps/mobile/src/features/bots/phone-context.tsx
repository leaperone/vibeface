import type { MobileBotFormValues } from './bot-form'
import type { TicketDraft } from '@vibeface/client/bots.ts'
import { useWorkspace } from '@/data/context'
import { assistantRequest, loadAssistantKey } from '@/platform/assistant-key'
import { privateFiles } from '@/platform/files'
import { storage } from '@/platform/storage'
import { sendAssistantMessage, type ChatMessage } from '@vibeface/client/assistant-chat.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { createContext, useContext, useEffect, useMemo, useSyncExternalStore, type ReactNode } from 'react'
import { AppState } from 'react-native'
import { PhoneHistory, type PhoneLink, type PhoneModel } from '@vibeface/client/bot-history.ts'

type PhoneSession = {
  history: PhoneHistory
  settings: Map<string, { values: MobileBotFormValues; revision: string }>
  proposals: Map<string, TicketDraft>
}
const Context = createContext<(PhoneSession & { link?: PhoneLink }) | null>(null)
const inactive = () => () => {}
const zero = () => 0

// Going from a live workspace to the cached workspace can remount the entire navigation tree.
// Keep the in-flight request owned by the scoped history across that change.
let active: (PhoneSession & { key: string }) | undefined
privateFiles.onErase(() => { active?.history.dispose(); active = undefined })

function historyFor(network: string, device: string) {
  const key = JSON.stringify([network, device])
  if (active?.key !== key) {
    active?.history.dispose()
    active = { key, history: new PhoneHistory(storage, network, device), settings: new Map(), proposals: new Map() }
  }
  return active
}

export async function askPhone(model: PhoneModel, messages: ChatMessage[], current: () => boolean) {
  const config = await assistantRequest(model)
  if (!current() || messages.some(message => message.content.includes(config.apiKey))) throw Error('无法发送此消息')
  const reply = await sendAssistantMessage(config, messages)
  if (reply.includes(config.apiKey)) throw Error('无法保存回复')
  return reply
}

export function PhoneBotsProvider({ children }: { children: ReactNode }) {
  const { networkId, deviceId, session } = useWorkspace()
  const device = useDevice()
  const { state, store } = useBots()
  const { ready } = device
  const allowed = session.phase === 'ready' && device.identity?.deviceId === deviceId &&
    !['removed', 'blocked', 'key_lost', 'erasing', 'erase_failed', 'disconnected', 'unpaired'].includes(device.phase)
  const phone = useMemo(() => allowed && networkId && deviceId ? historyFor(networkId, deviceId) : null,
    [allowed, networkId, deviceId])
  const history = phone?.history
  useEffect(() => {
    if (['removed', 'blocked', 'key_lost', 'erasing', 'erase_failed', 'disconnected', 'unpaired'].includes(device.phase)) {
      active?.history.dispose()
      active = undefined
    }
  }, [device.phase])
  useEffect(() => {
    if (!history) return
    let current = true
    // Another network on this phone can replace the single device credential.
    // A locked Keychain is temporary and must not revoke an existing choice.
    void loadAssistantKey().then(saved => {
      if (current) history.clearModels(saved ?? undefined)
    }).catch(() => {})
    return () => { current = false }
  }, [history])
  const revision = useSyncExternalStore(history?.subscribe ?? inactive, history?.version ?? zero)
  const link = useMemo<PhoneLink | undefined>(() => {
    if (!history || !ready || !state.connected || state.networkId !== networkId ||
        ready.principal.network_id !== networkId || ready.principal.device_id !== deviceId) return
    return {
      node: ready.entry.device_id,
      current: () => ready.isCurrent() && store.getState().connected && store.getState().networkId === networkId,
      rpc: (method, params) => ready.rpc(method, params),
      refresh: async (id) => {
        if (!await store.refreshThread(id, { background: true })) throw Error('未刷新对话')
        const updated = store.getState()
        const thread = updated.threads[id]?.thread
        if (!ready.isCurrent() || updated.networkId !== networkId || !thread || thread.bot.bot_id !== id) {
          throw Error('等待节点同步')
        }
        history.remember(updated.bots, thread)
      },
    }
  }, [history, ready, state.connected, state.networkId, networkId, deviceId, store])

  useEffect(() => {
    if (history && link) history.remember(state.bots, state.selectedBotId ? state.threads[state.selectedBotId]?.thread : null)
  }, [history, link, state.bots, state.selectedBotId, state.threads])

  useEffect(() => {
    if (!link || !history) return
    const sync = () => { for (const bot of history.bots) void history.sync(bot.bot_id, link) }
    sync()
    const sub = AppState.addEventListener('change', state => { if (state === 'active') sync() })
    return () => sub.remove()
  }, [history, link])

  useEffect(() => {
    if (!history || !link) return
    for (const bot of history.bots) {
      if (history.needsSync(bot.bot_id)) void history.sync(bot.bot_id, link)
    }
  }, [history, link, revision])

  const value = useMemo(() => phone ? { ...phone, link } : null, [phone, link])
  return <Context.Provider value={value}>{children}</Context.Provider>
}

export function usePhoneBots() {
  const ctx = useContext(Context)
  useSyncExternalStore(ctx?.history.subscribe ?? inactive, ctx?.history.version ?? zero)
  return ctx
}
