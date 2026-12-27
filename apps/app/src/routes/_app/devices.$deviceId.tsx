import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import {
  configureNodeRoots,
  configureProvider,
  getNodeSettings,
  probeProviders,
} from '@vibeface/client/nodes.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { ArrowLeft, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/devices/$deviceId')({ component: DeviceDetailPage })

function DeviceDetailPage() {
  const { deviceId } = Route.useParams()
  const { ready } = useDevice()
  const [settings, setSettings] = useState<Record<string, unknown> | null>(null)
  const [probes, setProbes] = useState<Record<string, unknown> | null>(null)
  const [rootsInput, setRootsInput] = useState('')
  const [providerName, setProviderName] = useState('codex')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const loadSettings = useCallback(async () => {
    if (!ready) return
    setBusy(true)
    setError(null)
    try {
      const data = await getNodeSettings(rpc, deviceId)
      setSettings(data)
      const nestedRoots = (data.settings as { roots?: unknown } | undefined)?.roots
      const rawRoots = Array.isArray(nestedRoots) ? nestedRoots : data.roots
      const roots = Array.isArray(rawRoots) ? rawRoots.join(', ') : ''
      setRootsInput(roots)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }, [ready, rpc, deviceId])

  useEffect(() => {
    void loadSettings()
  }, [loadSettings])

  async function onSaveRoots(event: React.FormEvent) {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const roots = rootsInput
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
      const data = await configureNodeRoots(rpc, roots, deviceId)
      setSettings(data)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function onProbe() {
    setBusy(true)
    setError(null)
    try {
      setProbes(await probeProviders(rpc, { target_node: deviceId }))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function onEnableProvider(enabled: boolean) {
    setBusy(true)
    setError(null)
    try {
      const data = await configureProvider(rpc, {
        provider: providerName,
        target_node: deviceId,
        execution: enabled,
      })
      setSettings(data)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center justify-between gap-2">
        <Link to="/devices" className="inline-flex items-center gap-1 text-sm font-medium opacity-75">
          <ArrowLeft className="h-4 w-4" />
          返回节点列表
        </Link>
        <div className="flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => void loadSettings()} disabled={busy}>
            <RefreshCw className="h-4 w-4" />
            刷新设置
          </Button>
          <Button size="sm" onClick={() => void onProbe()} disabled={busy}>
            探测代理
          </Button>
        </div>
      </div>

      {error ? (
        <Alert tone="danger" title="操作失败" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      <Card title="允许的工作根目录" description={`节点 ${deviceId}`}>
        <form className="flex flex-col gap-3" onSubmit={(e) => void onSaveRoots(e)}>
          <Input
            label="根目录列表（逗号分隔绝对路径）"
            value={rootsInput}
            onChange={(e) => setRootsInput(e.target.value)}
          />
          <div className="flex justify-end">
            <Button type="submit" size="sm" disabled={busy}>
              保存根目录
            </Button>
          </div>
        </form>
      </Card>

      <Card title="执行代理开关" description="环境变量密钥不会回显。">
        <div className="flex flex-wrap items-end gap-2">
          <Input label="代理名称" value={providerName} onChange={(e) => setProviderName(e.target.value)} />
          <Button size="sm" onClick={() => void onEnableProvider(true)} disabled={busy}>
            启用
          </Button>
          <Button variant="secondary" size="sm" onClick={() => void onEnableProvider(false)} disabled={busy}>
            禁用
          </Button>
        </div>
      </Card>

      {settings ? (
        <Card title="节点设置快照">
          <pre className="max-h-72 overflow-auto font-mono text-xs">{JSON.stringify(settings, null, 2)}</pre>
        </Card>
      ) : null}

      {probes ? (
        <Card title="代理探测结果">
          <pre className="max-h-72 overflow-auto font-mono text-xs">{JSON.stringify(probes, null, 2)}</pre>
        </Card>
      ) : null}
    </div>
  )
}
