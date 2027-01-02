import { DeviceMembers } from '@/features/devices/device-members'
import { NetworkAccess } from '@/features/devices/network-access'
import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, watchNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/devices/')({ component: DevicesPage })

function DevicesPage() {
  const { ready, directory, refreshDirectory } = useDevice()
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const refresh = useCallback(async () => {
    if (!ready) return
    setBusy(true)
    setError(null)
    try {
      const [items] = await Promise.all([listNodes(rpc), refreshDirectory()])
      if (ready.isCurrent()) setNodes(items)
    } catch (err) {
      if (ready.isCurrent()) setError(err instanceof Error ? err.message : String(err))
    } finally {
      if (ready.isCurrent()) setBusy(false)
    }
  }, [ready, rpc])

  useEffect(() => {
    void refresh()
  }, [refresh])

  useEffect(() => (ready ? watchNodes(ready, setNodes) : undefined), [ready])

  return (
    <div className="flex flex-col gap-4">
      <header className="flex items-center justify-between gap-2">
        <div>
          <h1 className="text-xl font-medium">设备与节点</h1>
          <p className="text-sm opacity-70">添加设备，设置可用目录，检查每台电脑上的 Agent。</p>
        </div>
        <Button variant="secondary" size="sm" onClick={() => void refresh()} disabled={busy}>
          <RefreshCw className="h-4 w-4" />
          刷新
        </Button>
      </header>

      {error ? (
        <Alert tone="danger" title="加载失败" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      {ready && <NetworkAccess key={ready.generation} onJoined={() => void refresh()} />}
      <div className="flex flex-col gap-3">
        {nodes.filter((node) => !directory?.revoked.some((item) => item.device_id === node.device_id)).map((node) => (
          <Link
            key={node.device_id}
            to="/devices/$deviceId"
            params={{ deviceId: node.device_id }}
            className="block"
          >
            <Card
              title={node.name || node.device_id}
              description={`ID ${node.device_id.slice(0, 16)} · seq ${node.max_seq}`}
              action={<Badge tone={node.online ? 'success' : 'neutral'} dot>{node.online ? '在线' : '离线'}</Badge>}
            />
          </Link>
        ))}
      </div>
      <DeviceMembers />
    </div>
  )
}
