import { Progress } from '@vibeface/uiarc/progress/progress.tsx'
import { Link } from '@tanstack/react-router'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { buildTaskDag, providerDisplayName, type WorkspaceTaskDagNode } from '@vibeface/client/workspace/presentation.ts'
import type { WorkspaceTask } from '@vibeface/client/workspace/types.ts'
import { ChevronRight } from 'lucide-react'
import { WorkspaceTaskPill } from './workspace-tasks.tsx'

function DagNodeRow({ node, activeTaskId }: { node: WorkspaceTaskDagNode; activeTaskId?: string }) {
  const workspace = useWorkspace()
  const bot = workspace.bots.find((item) => item.bot_id === node.task.owner_bot)
  const device = node.assignment
    ? workspace.nodes.find((item) => item.device_id === node.assignment?.execution_node)
    : undefined
  const active = activeTaskId === node.task.task_id
  const indent = Math.min(node.depth, 3)
  return <Link
    to="/tasks/$taskId"
    params={{ taskId: node.task.task_id }}
    style={indent > 0 ? { marginInlineStart: `${indent * 14}px` } : undefined}
    className={`grid gap-1 rounded-control border px-3 py-2 text-sm transition-colors [overflow-wrap:anywhere] ${active ? 'border-info-border bg-info-subtle' : 'border-border bg-surface hover:bg-surface-muted'}`}
  >
    <span className="flex min-w-0 flex-wrap items-center gap-2">
      <span className="min-w-0 flex-1 font-medium text-foreground">{node.task.title}</span>
      <WorkspaceTaskPill task={node.task} />
      <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    </span>
    <span className="text-xs text-secondary">
      {bot?.name ?? '所属 Bot 未加载'}
      {device ? ` · ${device.name}` : ''}
      {node.task.provider ? ` · ${providerDisplayName(node.task.provider)}` : ''}
    </span>
    {node.dependencyTitles.length > 0 ? (
      <span className="text-xs text-muted">依赖：{node.dependencyTitles.join('、')}</span>
    ) : null}
    {node.task.waiting_reason ? (
      <span className="text-xs text-warning">{node.task.waiting_reason}</span>
    ) : null}
  </Link>
}

export function TaskDagPanel({
  tasks,
  rootTaskId,
  activeTaskId,
  title = '任务协作进度',
}: {
  tasks: readonly WorkspaceTask[]
  rootTaskId?: string
  activeTaskId?: string
  title?: string
}) {
  const workspace = useWorkspace()
  const dag = buildTaskDag(tasks, workspace.workspaceState?.assignments ?? [], rootTaskId)
  if (!dag.total) return null
  const summaryParts = [
    `已完成 ${dag.completed}/${dag.total}`,
    dag.running > 0 ? `执行中 ${dag.running}` : null,
    dag.waitingDependencies > 0 ? `等待依赖 ${dag.waitingDependencies}` : null,
    dag.waitingUser > 0 ? `待确认 ${dag.waitingUser}` : null,
  ].filter(Boolean)
  return <section className="grid gap-3 rounded-panel border border-border bg-surface p-3" aria-label={title}>
    <Progress
      value={dag.completed}
      max={dag.total}
      label={`${title} · ${summaryParts.join(' · ')}`}
      showValue
    />
    <div className="grid gap-2">
      {dag.flat.map((node) => (
        <DagNodeRow key={node.task.task_id} node={node} activeTaskId={activeTaskId} />
      ))}
    </div>
  </section>
}
