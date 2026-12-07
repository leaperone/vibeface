import { Check, CircleAlert, CircleX, Copy, RefreshCw, ScrollText } from 'lucide-react-native'
import { memo, useEffect, useMemo, useRef, useState } from 'react'
import { ScrollView, View } from 'react-native'
import type { LogFilter, LogLevel, LogRecord, LogSource } from '@vibeface/client/lib/web-log.ts'
import { nodeName } from '@vibeface/client/workspace/labels.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { ErrorText } from '@/components/action'
import { Details, EmptyState, Skeleton } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useClipboardAction } from '@/lib/use-clipboard'
import { useRun } from '@/lib/use-run'
import { useLive } from '@/data/live'

const sourceLabels: Record<LogSource, string> = { node: '设备', web: '网页', agent: 'Bot', cli: '命令行', codex: 'Codex', desktop: '桌面端', mobile: '手机' }
const levelLabels: Record<LogLevel, string> = { trace: '跟踪', debug: '调试', info: '信息', warn: '有问题', error: '错误' }
const external = (record: LogRecord) => record.source === 'codex'
const eventTitles: Record<string, string> = {
  'agent.turn.started': 'Bot 开始回复',
  'agent.turn.finished': 'Bot 回复结束',
  'agent.turn.fenced': '对话交给了其他设备',
  'app_server.start_failed': 'Codex 没能启动',
  'app_server.exited': 'Codex 已退出',
  'input.accepted': '收到一条消息',
  'input.admitted': '消息已排队',
  'input.delivered': '另一个节点转来消息或任务结果',
  'input.rejected': '消息没有收下',
  'join.local_failed': '设备没能加入',
  'mesh.neighbor_down': '一个全网邻居断开了',
  'mesh.neighbor_up': '连上一个全网邻居',
  'net.accept_failed': '一个连进来的连接出错断开',
  'network.removed': '设备已被移出网络',
  'node.started': '节点已启动',
  'node.start_failed': '节点没能启动',
  'node.stopping': '节点正在停止',
  'node.stopped': '节点已停止',
  'peer.online': '和另一个节点同步上了',
  'peer.offline': '和另一个节点同步不上',
  'question.asked': '向你提了一个问题',
  'question.answered': '问题已回答',
  'schedule.fired': '定时任务到点，已排队',
  'sync.write_state': '写入状态已变化',
  'sync.forked': '设备副本发生冲突',
  'triage.concluded': 'Bot 看过会话动态',
  'triage.queued': '收到一条会话动态',
  'update.applied': '已更新',
  'update.checked': '检查了更新',
  'update.deferred': '节点正忙，更新推迟',
  'update.failed': '更新失败',
  'web.action_failed': '操作失败',
  'web.rpc_failed': '网页请求失败',
  'mobile.uncaught': '手机应用出错',
  'mobile.unhandled_rejection': '手机应用出错',
  'work.start_failed': '任务没能开始',
  'work.state': '任务状态变化',
}

const textField = (fields: Record<string, unknown> | undefined, keys: string[]) =>
  keys.map((key) => fields?.[key]).find((value): value is string => typeof value === 'string' && value.length > 0)

function titleOf(record: LogRecord) {
  if (Object.prototype.hasOwnProperty.call(eventTitles, record.event)) return eventTitles[record.event]
  return /[一-鿿]/.test(record.message) ? record.message.split(/\r?\n/)[0] || '设备日志' : '收到一条设备日志'
}

const LOG_TIME_FORMATTER = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
function timeOf(ms: number) {
  return LOG_TIME_FORMATTER.format(ms)
}

export default function Logs() {
  const device = useDevice()
  const shared = useLive()
  const allowed = device.ready?.principal.can_manage === true || device.ready?.principal.source === 'local_session'
  const [records, setRecords] = useState<LogRecord[] | null>(null)
  const { busy, error, run } = useRun()
  const read = useRef(shared?.logs)
  read.current = shared?.logs
  const readLogs = (filter: LogFilter) => {
    const logs = read.current
    if (!logs) throw new Error('设备暂时离线。')
    return logs(filter)
  }
  useEffect(() => {
    if (!allowed || !shared) return
    void run('load', async () => setRecords((await readLogs({ limit: 100 })).reverse()))
  }, [allowed, shared?.generation])
  const botByConv = useMemo(() => new Map((shared?.bots ?? []).map((item) => [item.conversation_id, item.name])), [shared?.bots])
  const workById = useMemo(() => {
    const map = new Map<string, string>()
    for (const item of shared?.openWorks ?? []) map.set(item.work_id, item.title)
    for (const item of shared?.data?.works ?? []) if (!map.has(item.work_id)) map.set(item.work_id, item.title)
    return map
  }, [shared?.openWorks, shared?.data?.works])
  if (!shared) return <EmptyState icon={ScrollText} title="设备暂时离线" className="flex-1 justify-center" />
  if (!allowed) return <EmptyState icon={ScrollText} title="只有管理设备能看日志" className="flex-1 justify-center" />
  return <ScrollView contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-3 p-4 pb-10">
    <View className="flex-row items-center justify-between gap-3">
      <Text className="text-sm text-muted">只读显示最近 100 条</Text>
      <Button variant="ghost" iconOnly accessibilityLabel="刷新日志" disabled={busy !== null} onPress={() => void run('load', async () => setRecords((await readLogs({ limit: 100 })).reverse()))}>
        <Icon as={RefreshCw} className={busy === 'load' ? 'animate-spin' : undefined} />
      </Button>
    </View>
    {error ? <ErrorText error={error} /> : null}
    {records === null ? error ? null : <View className="gap-2"><Skeleton className="h-16 rounded-panel" /><Skeleton className="h-16 rounded-panel" /><Skeleton className="h-16 rounded-panel" /></View>
      : records.length ? records.map((record, index) => {
        const bot = record.conversation_id ? botByConv.get(record.conversation_id) : undefined
        const work = record.work_id ? workById.get(record.work_id) : undefined
        const target = textField(record.fields, ['target', 'target_node', 'device_id'])
        const computer = target ? nodeName(target, { nodes: shared.nodes, directory: device.directory }) : undefined
        return <LogRow key={`${record.ts_ms}:${index}`} record={record} bot={bot} work={work} computer={computer} />
      }) : <EmptyState icon={ScrollText} title="还没有日志" />}
  </ScrollView>
}

function LogFields({ fields }: { fields: Record<string, unknown> }) {
  const formatted = useMemo(() => JSON.stringify(fields, null, 2), [fields])
  return <Text selectable className="max-h-64 rounded-control bg-surface-muted p-3 font-mono text-sm">{formatted}</Text>
}

const LogRow = memo(function LogRow({ record, bot, work, computer }: { record: LogRecord; bot?: string; work?: string; computer?: string }) {
  const title = titleOf(record)
  const quiet = external(record)
  const message = record.message !== title && /[一-鿿]/.test(record.message) ? record.message : undefined
  const hasFields = Boolean(record.fields && Object.keys(record.fields).length)
  const { busy, copied, copy } = useClipboardAction(record)
  return <View className="rounded-panel border border-border bg-surface  ">
    <View className="flex-row items-start">
      <View accessible accessibilityLabel={`${title}，${sourceLabels[record.source]}`} className="min-h-16 min-w-0 flex-1 flex-row items-start gap-3 py-3 ps-4">
        <Icon as={quiet ? ScrollText : record.level === 'error' ? CircleX : record.level === 'warn' ? CircleAlert : ScrollText} className={quiet ? 'mt-0.5 size-4 text-muted' : record.level === 'error' ? 'mt-0.5 size-4 text-danger' : record.level === 'warn' ? 'mt-0.5 size-4 text-warning' : 'mt-0.5 size-4 text-muted'} />
        <View className="min-w-0 flex-1 gap-1">
          <Text className="font-medium">{title}</Text>
          {message ? <Text numberOfLines={2} className="text-sm text-muted">{message}</Text> : null}
          <View className="flex-row flex-wrap gap-x-2 gap-y-0.5">
            <Text className="text-sm text-muted">{timeOf(record.ts_ms)}</Text>
            <Text className="text-sm text-muted">{sourceLabels[record.source]}</Text>
            {typeof record.fields?.repeated === 'number' ? <Text className="text-sm text-muted">又出现 {record.fields.repeated} 次</Text> : null}
            {bot ? <Text numberOfLines={1} className="max-w-[40%] text-sm text-muted">Bot · {bot}</Text> : null}
            {work ? <Text numberOfLines={1} className="max-w-[40%] text-sm text-muted">任务 · {work}</Text> : null}
            {computer ? <Text numberOfLines={1} className="max-w-[40%] text-sm text-muted">设备 · {computer}</Text> : null}
          </View>
        </View>
      </View>
      <Button variant="ghost" iconOnly className="m-1.5" accessibilityLabel="复制这条记录" disabled={busy} onPress={() => void copy(JSON.stringify(record))}>
        <Icon as={copied ? Check : Copy} className={copied ? 'size-4 text-success' : 'size-4'} />
      </Button>
    </View>
    <Details label="技术详情">
      <View className="gap-1 px-4 pb-4">
        <Text className="text-sm text-muted">级别 · {quiet ? '外部输出' : levelLabels[record.level]}</Text>
        <Text selectable className="font-mono text-sm text-muted">事件 · {record.event}</Text>
        {record.message !== title ? <Text selectable className="font-mono text-sm text-muted">原文 · {record.message}</Text> : null}
        {record.conversation_id ? <Text selectable className="font-mono text-sm text-muted">对话 · {record.conversation_id}</Text> : null}
        {record.work_id ? <Text selectable className="font-mono text-sm text-muted">任务 · {record.work_id}</Text> : null}
        {record.thread_id ? <Text selectable className="font-mono text-sm text-muted">会话 · {record.thread_id}</Text> : null}
        {hasFields && record.fields ? <LogFields fields={record.fields} /> : null}
      </View>
    </Details>
  </View>
})
