import { useCallback, useEffect, useRef, useState } from 'react'
import { messageOf, type MembershipView, type ReadyConnection } from './lib/node.ts'
import { checkProviders, nodeSettingsCopy as copy, readNodeSettings, saveNodeRoots, setProviderEnabled, settingsWriteError, type NodeSettings } from './node-settings.ts'
import type { RpcCaller } from './tickets.ts'

type Section = 'roots' | 'providers'
type Outcome = { error: string; notice: string }
const none: Outcome = { error: '', notice: '' }
const cleared: Record<Section, Outcome> = { roots: none, providers: none }

/** The node settings page of the web and the phone. Mount it once per Node. */
export function useNodeSettings(ready: ReadyConnection | null, directory: MembershipView | null, deviceId: string) {
  const [settings, setSettings] = useState<NodeSettings | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  // Each section keeps its own outcome, so acting in one never moves the controls of the other.
  const [outcomes, setOutcomes] = useState(cleared)
  const [section, setSection] = useState<Section>('providers')
  const settle = useCallback((at: Section, outcome: Outcome) => setOutcomes(current => ({ ...current, [at]: outcome })), [])
  const [draft, setDraft] = useState('')
  const running = useRef<ReadyConnection | null>(null)

  const run = useCallback(async (action: string, work: (rpc: RpcCaller) => Promise<string>) => {
    if (!ready || running.current === ready) return
    running.current = ready
    const at: Section = action === 'roots' ? 'roots' : 'providers'
    setBusy(action); setSection(at)
    if (action === 'load') setOutcomes(cleared)
    else settle(at, none)
    const rpc: RpcCaller = (method, params) => ready.rpc(method, params)
    try {
      const done = await work(rpc)
      if (running.current === ready) settle(at, { error: '', notice: done })
    } catch (cause) {
      if (running.current === ready) settle(at, { error: messageOf(cause, action === 'probe' ? '检查执行代理' : '读取节点设置'), notice: '' })
    } finally {
      if (running.current === ready) { running.current = null; setBusy(null) }
    }
  }, [ready, settle])

  const refresh = useCallback(() => run('load', async rpc => {
    setSettings(await readNodeSettings(rpc, deviceId))
    return ''
  }), [run, deviceId])
  useEffect(() => { void refresh() }, [refresh])

  // A write whose outcome is unknown is read back, never sent again.
  const write = (action: string, change: (rpc: RpcCaller) => Promise<NodeSettings>, saved?: () => void) => run(action, async rpc => {
    try {
      setSettings(await change(rpc))
    } catch (cause) {
      const failure = settingsWriteError(cause)
      if (failure.unknown) setSettings(await readNodeSettings(rpc, deviceId).catch(() => null))
      throw new Error(failure.message)
    }
    saved?.()
    return copy.saved
  })
  const roots = settings?.roots ?? []

  return {
    name: directory?.members.find(member => member.device_id === deviceId)?.name || copy.fallbackName,
    settings, busy, outcomes, latest: section, draft, setDraft, refresh,
    loading: !settings && !outcomes[section].error && Boolean(ready),
    dismiss: (at: Section) => settle(at, none),
    shown: (path: string) => settings?.displayPaths[path] ?? path,
    addRoot: (path: string) => write('roots', rpc => saveNodeRoots(rpc, deviceId, [...roots, path.trim()]), () => setDraft('')),
    removeRoot: (path: string) => write('roots', rpc => saveNodeRoots(rpc, deviceId, roots.filter(root => root !== path))),
    setEnabled: (provider: string, enabled: boolean) => write(provider, rpc => setProviderEnabled(rpc, deviceId, provider, enabled)),
    probe: () => run('probe', async rpc => {
      const providers = await checkProviders(rpc, deviceId)
      setSettings(current => current && { ...current, providers })
      return copy.probed
    }),
  }
}
