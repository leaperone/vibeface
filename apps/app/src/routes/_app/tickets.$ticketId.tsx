import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import {
  cancelTicket,
  getTicket,
  getTicketLogs,
  type TicketDetail,
  type TicketLogsResponse,
} from '@vibeface/client/tickets.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { ArrowLeft, ScrollText, Square } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/tickets/$ticketId')({ component: TicketDetailPage })

function TicketDetailPage() {
  const { ticketId } = Route.useParams()
  const { ready } = useDevice()
  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const load = useCallback(async () => {
    if (!ready) return
    setError(null)
    try {
      setDetail(await getTicket(rpc, ticketId))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [ready, rpc, ticketId])

  useEffect(() => {
    void load()
  }, [load])

  async function onLoadLogs() {
    setBusy(true)
    setError(null)
    try {
      setLogs(await getTicketLogs(rpc, ticketId, { tail: true }))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function onCancel() {
    setBusy(true)
    setError(null)
    try {
      setDetail(await cancelTicket(rpc, ticketId, 'cancelled from web'))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  const tone =
    detail?.state === 'open' ? 'info' : detail?.outcome === 'completed' ? 'success' : 'danger'

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center justify-between gap-2">
        <Link to="/" className="inline-flex items-center gap-1 text-sm font-medium opacity-75">
          <ArrowLeft className="h-4 w-4" />
          返回工单列表
        </Link>
        <div className="flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => void onLoadLogs()} disabled={busy}>
            <ScrollText className="h-4 w-4" />
            拉取日志
          </Button>
          {detail?.state === 'open' ? (
            <Button variant="danger" size="sm" onClick={() => void onCancel()} disabled={busy}>
              <Square className="h-4 w-4" />
              取消工单
            </Button>
          ) : null}
        </div>
      </div>

      {error ? (
        <Alert tone="danger" title="错误" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      {detail ? (
        <>
          <Card
            title={detail.title}
            description={`${detail.agent} · ${detail.target_node} · ${detail.cwd}`}
            action={<Badge tone={tone}>{detail.outcome ?? detail.state}</Badge>}
          >
            <div className="flex flex-col gap-3 text-sm">
              <div>
                <p className="mb-1 text-xs opacity-65">任务提示词</p>
                <pre className="overflow-x-auto whitespace-pre-wrap font-mono text-xs">{detail.prompt}</pre>
              </div>
              {detail.result_text ? (
                <div>
                  <p className="mb-1 text-xs opacity-65">执行结果</p>
                  <pre className="overflow-x-auto whitespace-pre-wrap font-mono text-xs">{detail.result_text}</pre>
                </div>
              ) : null}
              {detail.failure_reason ? (
                <Alert tone="danger" title="失败原因">
                  {detail.failure_reason}
                </Alert>
              ) : null}
            </div>
          </Card>

          {logs ? (
            <Card title="本地脱敏日志" description={`共 ${logs.total_bytes} 字节${logs.truncated ? '（已截断）' : ''}`}>
              <pre className="max-h-96 overflow-auto whitespace-pre-wrap font-mono text-xs">
                {logs.lines.length === 0
                  ? '(暂无日志输出)'
                  : logs.lines.map((line) => `[${line.stream}] ${line.text}`).join('\n')}
              </pre>
            </Card>
          ) : null}
        </>
      ) : null}
    </div>
  )
}
