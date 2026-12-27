import { Link, createFileRoute } from '@tanstack/react-router'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { ArrowLeft } from 'lucide-react'

export const Route = createFileRoute('/_app/settings_/logs')({ component: LogsPage })

function LogsPage() {
  return (
    <div className="flex flex-col gap-4">
      <Link to="/settings" className="inline-flex items-center gap-1 text-sm font-medium opacity-75">
        <ArrowLeft className="h-4 w-4" />
        返回设置
      </Link>
      <Card title="节点日志" description="请通过 CLI (`vibeface logs`) 或 MCP (`vibeface_read_logs`) 拉取结构化日志。">
        <Link to="/">
          <Button variant="secondary" size="sm">
            返回工单台
          </Button>
        </Link>
      </Card>
    </div>
  )
}
