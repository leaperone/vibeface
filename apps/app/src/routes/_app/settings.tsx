import { SecuritySettings } from '@/features/identity/security-settings'
import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { ScrollText } from 'lucide-react'

export const Route = createFileRoute('/_app/settings')({ component: SettingsPage })

function SettingsPage() {
  const { ready, disconnect } = useDevice()
  return (
    <div className="flex flex-col gap-4">
      <h1 className="text-xl font-medium">设置</h1>

      <SecuritySettings />

      <Card title="设备与网络">
        <div className="flex flex-wrap gap-3">
          <Link to="/devices" className="text-sm font-medium underline underline-offset-4">
            {ready?.principal.can_manage ? '添加设备和处理加入请求' : '查看设备'}
          </Link>
          <Link to="/settings/logs" className="flex items-center gap-1 text-sm">
            <ScrollText className="size-4" />节点日志
          </Link>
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
