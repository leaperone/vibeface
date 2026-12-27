import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import { createTicket, listTickets, type TicketState, type TicketSummary } from '@vibeface/client/tickets.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { EmptyState } from '@vibeface/uiarc/empty-state/empty-state.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ListChecks, Plus, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'

export const Route = createFileRoute('/_app/')({ component: TicketsPage })

const FILTER_OPTIONS = [
  { value: 'all', label: '全部' },
  { value: 'open', label: '进行中' },
  { value: 'finished', label: '已完成' },
  { value: 'cancelled', label: '已取消' },
]

function TicketsPage() {
  const { ready } = useDevice()
  const [filter, setFilter] = useState<'all' | TicketState>('all')
  const [tickets, setTickets] = useState<TicketSummary[]>([])
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [showCreate, setShowCreate] = useState(false)

  const [title, setTitle] = useState('')
  const [prompt, setPrompt] = useState('')
  const [cwd, setCwd] = useState('')
  const [targetNode, setTargetNode] = useState('')
  const [agent, setAgent] = useState('codex')
  const [creating, setCreating] = useState(false)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const refresh = useCallback(async () => {
    if (!ready) return
    setLoading(true)
    setError(null)
    try {
      const [list, nodeList] = await Promise.all([
        listTickets(rpc, { state: filter === 'all' ? undefined : filter, limit: 100 }),
        listNodes(rpc),
      ])
      setTickets(list)
      setNodes(nodeList)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setLoading(false)
    }
  }, [ready, rpc, filter])

  useEffect(() => {
    void refresh()
  }, [refresh])

  async function onCreate(event: React.FormEvent) {
    event.preventDefault()
    if (!title.trim() || !prompt.trim() || !cwd.trim()) return
    setCreating(true)
    setError(null)
    try {
      await createTicket(rpc, {
        title: title.trim(),
        prompt: prompt.trim(),
        cwd: cwd.trim(),
        target_node: targetNode.trim() || undefined,
        agent: agent.trim() || undefined,
      })
      setTitle('')
      setPrompt('')
      setShowCreate(false)
      await refresh()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setCreating(false)
    }
  }

  return (
    <div className="flex flex-col gap-5">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-medium">工单台</h1>
          <p className="text-sm opacity-70">跨设备同步工单状态，执行日志仅保存在执行节点本地按需拉取。</p>
        </div>
        <div className="flex items-center gap-2">
          <Button variant="secondary" size="sm" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw className="h-4 w-4" />
            刷新
          </Button>
          <Button size="sm" onClick={() => setShowCreate((v) => !v)}>
            <Plus className="h-4 w-4" />
            新建工单
          </Button>
        </div>
      </header>

      {error ? (
        <Alert tone="danger" title="操作失败" onDismiss={() => setError(null)}>
          {error}
        </Alert>
      ) : null}

      <SegmentedControl
        label="工单筛选"
        options={FILTER_OPTIONS}
        value={filter}
        onValueChange={(v) => setFilter(v as 'all' | TicketState)}
      />

      {showCreate ? (
        <Card title="派发新工单" description="指定目标节点、工作目录与执行代理。">
          <form className="flex flex-col gap-3" onSubmit={(e) => void onCreate(e)}>
            <Input label="标题" value={title} onChange={(e) => setTitle(e.target.value)} required />
            <div className="grid gap-3 md:grid-cols-3">
              <Input
                label="目标节点 ID（留空默认本机）"
                value={targetNode}
                onChange={(e) => setTargetNode(e.target.value)}
                list="vibeface-nodes"
              />
              <datalist id="vibeface-nodes">
                {nodes.map((n) => (
                  <option key={n.device_id} value={n.device_id}>
                    {n.name || n.device_id}
                  </option>
                ))}
              </datalist>
              <Input label="代理（codex / antigravity / claude）" value={agent} onChange={(e) => setAgent(e.target.value)} />
              <Input label="工作目录（绝对路径）" value={cwd} onChange={(e) => setCwd(e.target.value)} required />
            </div>
            <Textarea label="任务提示词" value={prompt} onChange={(e) => setPrompt(e.target.value)} rows={4} required />
            <div className="flex justify-end gap-2">
              <Button type="button" variant="secondary" onClick={() => setShowCreate(false)}>
                取消
              </Button>
              <Button type="submit" disabled={creating}>
                {creating ? '派发中…' : '创建并派发'}
              </Button>
            </div>
          </form>
        </Card>
      ) : null}

      {tickets.length === 0 ? (
        <EmptyState
          title="暂无工单"
          description="点击右上角新建工单，或通过 MCP / CLI 派发任务。"
          icon={<ListChecks className="h-5 w-5" />}
        />
      ) : (
        <div className="flex flex-col gap-3">
          {tickets.map((ticket) => {
            const tone =
              ticket.state === 'open'
                ? 'info'
                : ticket.outcome === 'completed'
                  ? 'success'
                  : 'danger'
            const label = ticket.state === 'finished' ? (ticket.outcome ?? 'finished') : ticket.state
            return (
              <Link
                key={ticket.ticket_id}
                to="/tickets/$ticketId"
                params={{ ticketId: ticket.ticket_id }}
                className="block"
              >
                <Card
                  title={ticket.title}
                  description={`${ticket.agent} · 节点 ${ticket.target_node.slice(0, 10)} · ${ticket.cwd}`}
                  action={<Badge tone={tone}>{label}</Badge>}
                />
              </Link>
            )
          })}
        </div>
      )}
    </div>
  )
}
