import { Link } from 'expo-router'
import { Pressable, View } from 'react-native'
import { buildTaskDag, taskDagNodeSubtitle, taskDagProgressSummary, workspaceTaskStateDescriptor, type WorkspaceTaskDagNode } from '@vibeface/client/workspace/presentation.ts'
import type { WorkspaceTask } from '@vibeface/client/workspace/types.ts'
import { Progress } from '@/components/arc/progress'
import { Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { useLive } from '@/data/live'

function DagItemRow({ node, activeTaskId }: { node: WorkspaceTaskDagNode; activeTaskId?: string }) {
  const shared = useLive()
  const bot = shared?.bots.find((item) => item.bot_id === node.task.owner_bot)
  const device = node.assignment
    ? shared?.nodes.find((item) => item.device_id === node.assignment?.execution_node)
    : undefined
  const active = activeTaskId === node.task.task_id
  const indent = Math.min(node.depth, 3) * 12
  return <Link href={`/task/${node.task.task_id}`} asChild>
    <Pressable
      accessibilityRole="button"
      style={indent > 0 ? { marginStart: indent } : undefined}
      className={`gap-1 rounded-control border px-3 py-2 ${active ? 'border-info-border bg-info-subtle' : 'border-border bg-surface'}`}
    >
      <View className="flex-row items-center justify-between gap-2">
        <Text className="flex-1 text-sm font-medium text-foreground">{node.task.title}</Text>
        <Text className="text-xs text-secondary">{workspaceTaskStateDescriptor[node.task.state].label}</Text>
      </View>
      <Text className="text-xs text-muted">
        {taskDagNodeSubtitle({ botName: bot?.name, deviceName: device?.name, provider: node.task.provider })}
      </Text>
      {node.dependencyTitles.length > 0 ? (
        <Text className="text-xs text-muted">依赖：{node.dependencyTitles.join('、')}</Text>
      ) : null}
      {node.task.waiting_reason ? (
        <Text className="text-xs text-warning">{node.task.waiting_reason}</Text>
      ) : null}
    </Pressable>
  </Link>
}

export function TaskDagSummary({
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
  const shared = useLive()
  const dag = buildTaskDag(tasks, shared?.workspaceState?.assignments ?? [], rootTaskId)
  if (!dag.total) return null
  return <Card className="gap-3">
    <View className="gap-1">
      <Progress value={dag.completed} max={dag.total} label={title} showValue />
      <Text className="text-xs text-muted">{taskDagProgressSummary(dag)}</Text>
    </View>
    <View className="gap-2">
      {dag.flat.map((node) => (
        <DagItemRow key={node.task.task_id} node={node} activeTaskId={activeTaskId} />
      ))}
    </View>
  </Card>
}
