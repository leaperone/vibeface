import { StatusPill } from '@/components/arc/product-kit'
import taskStyles from "@/components/arc/task-compositions.module.css"
import { Link } from '@tanstack/react-router'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import type { WorkspaceTask } from '@vibeface/client/workspace/types.ts'
import { workspaceTaskStateDescriptor } from '@vibeface/client/workspace/presentation.ts'
import { ChevronRight } from 'lucide-react'

export function WorkspaceTaskPill({ task }: { task: WorkspaceTask }) {
  return <StatusPill tone={task.state === 'completed' ? 'success' : task.state === 'running' ? 'info' : ['needs_reconciliation', 'waiting_user', 'stop_pending'].includes(task.state) ? 'warning' : 'neutral'}>{workspaceTaskStateDescriptor[task.state].label}</StatusPill>
}

export function WorkspaceTaskLink({ task }: { task: WorkspaceTask }) {
  const workspace = useWorkspace()
  const bot = workspace.bots.find((item) => item.bot_id === task.owner_bot)
  return <Link to="/tasks/$taskId" params={{ taskId: task.task_id }} className={`${taskStyles.record} [overflow-wrap:anywhere]`}>
    <span className="flex min-w-0 flex-wrap items-start gap-2"><span className="min-w-0 flex-1 [overflow-wrap:anywhere] font-medium">{task.title}</span><WorkspaceTaskPill task={task} /><ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" /></span>
    <span className="text-sm text-secondary">{bot?.name ?? '所属 Bot 未加载'} · 第 {task.revision} 版{task.channel_id ? ' · 频道任务' : ''}</span>
    {task.waiting_reason ? <span className="text-sm text-warning">{task.waiting_reason}</span> : null}
  </Link>
}
