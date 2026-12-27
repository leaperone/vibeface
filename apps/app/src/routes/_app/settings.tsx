import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listPendingJoins } from '@vibeface/client/nodes.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { ScrollText } from 'lucide-react'
import { useCallback, useState } from 'react'

export const Route = createFileRoute('/_app/settings')({ component: SettingsPage })

function SettingsPage() {
  const { ready, disconnect } = useDevice()
  const [joins, setJoins] = useState<unknown[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  async function onLoadJoins() {
    setError(null)
    try {
      setJoins(await listPendingJoins(rpc))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <h1 className="text-xl font-medium">设置</h1>

      {error ? (
        <Alert tone="danger" title="操作失败" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      <Card title="入网请求" description="查看等待审批的新设备。">
        <div className="flex flex-col gap-3">
          <div className="flex gap-2">
            <Button variant="secondary" size="sm" onClick={() => void onLoadJoins()}>
              加载待审批请求
            </Button>
            <Link to="/settings/logs">
              <Button variant="ghost" size="sm">
                <ScrollText className="h-4 w-4" />
                节点日志
              </Button>
            </Link>
          </div>
          {joins ? (
            <pre className="max-h-60 overflow-auto font-mono text-xs">{JSON.stringify(joins, null, 2)}</pre>
          ) : null}
        </div>
      </Card>

      <Card title="本机连接">
        <div className="flex items-center justify-between gap-2 text-sm">
          <span className="opacity-75">
            {ready ? `网络 ${ready.principal.network_id.slice(0, 12)}` : '未连接'}
          </span>
          <Button variant="danger" size="sm" onClick={disconnect}>
            断开连接
          </Button>
        </div>
      </Card>
    </div>
  )
}
