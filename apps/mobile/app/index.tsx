import { Button } from '@/components/arc/button'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card, Empty } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Input } from '@/components/arc/input'
import { Textarea } from '@/components/arc/textarea'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import { createTicket, listTickets, type TicketState, type TicketSummary } from '@vibeface/client/tickets.ts'
import { router } from 'expo-router'
import { ListChecks } from 'lucide-react-native'
import { useCallback, useEffect, useState } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

type Tab = 'tickets' | 'chat' | 'devices'
const TABS = [
  { value: 'tickets' as const, label: '工单' },
  { value: 'chat' as const, label: '助手' },
  { value: 'devices' as const, label: '设备' },
]
const FILTERS = [
  { value: 'all', label: '全部' },
  { value: 'open', label: '进行中' },
  { value: 'finished', label: '已完成' },
]

export default function HomeScreen() {
  const { ready } = useDevice()
  const [tab, setTab] = useState<Tab>('tickets')
  const [filter, setFilter] = useState<'all' | TicketState>('all')
  const [tickets, setTickets] = useState<TicketSummary[]>([])
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [error, setError] = useState<string | null>(null)
  const [showCreate, setShowCreate] = useState(false)
  const [title, setTitle] = useState('')
  const [prompt, setPrompt] = useState('')
  const [cwd, setCwd] = useState('')
  const [agent, setAgent] = useState('codex')

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const refresh = useCallback(async () => {
    if (!ready) return
    setError(null)
    try {
      const [tList, nList] = await Promise.all([
        listTickets(rpc, { state: filter === 'all' ? undefined : filter, limit: 100 }),
        listNodes(rpc),
      ])
      setTickets(tList)
      setNodes(nList)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [ready, rpc, filter])

  useEffect(() => {
    void refresh()
  }, [refresh])

  async function onCreate() {
    if (!title.trim() || !prompt.trim() || !cwd.trim()) return
    setError(null)
    try {
      const created = await createTicket(rpc, {
        title: title.trim(),
        prompt: prompt.trim(),
        cwd: cwd.trim(),
        agent: agent.trim() || undefined,
      })
      setTitle('')
      setPrompt('')
      setShowCreate(false)
      await refresh()
      router.push(`/ticket/${created.ticket_id}` as never)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  return (
    <SafeAreaView className="flex-1 bg-background">
      <ScrollView className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        <View className="flex-row items-center justify-between">
          <Text role="heading" className="text-lg font-medium">
            Vibeface
          </Text>
          <Button variant="ghost" size="sm" onPress={() => router.push('/settings')}>
            <Text>设置</Text>
          </Button>
        </View>

        <Segmented
          options={TABS}
          value={tab}
          onChange={(next) => {
            if (next === 'chat') {
              router.push('/chat' as never)
              return
            }
            setTab(next)
          }}
        />

        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{error}</Text>
          </AlertPanel>
        ) : null}

        {tab === 'tickets' ? (
          <View className="gap-3">
            <View className="flex-row items-center justify-between gap-2">
              <Segmented
                options={FILTERS}
                value={filter}
                onChange={(v) => setFilter(v as 'all' | TicketState)}
              />
              <Button size="sm" onPress={() => setShowCreate((v) => !v)}>
                <Text>{showCreate ? '收起' : '新建'}</Text>
              </Button>
            </View>

            {showCreate ? (
              <Card>
                <Input placeholder="工单标题" value={title} onChangeText={setTitle} />
                <Input placeholder="代理 (codex / antigravity / claude)" value={agent} onChangeText={setAgent} />
                <Input placeholder="工作目录（绝对路径）" value={cwd} onChangeText={setCwd} />
                <Textarea placeholder="任务提示词" value={prompt} onChangeText={setPrompt} />
                <Button onPress={() => void onCreate()}>
                  <Text>创建并派发</Text>
                </Button>
              </Card>
            ) : null}

            {tickets.length === 0 ? (
              <Empty title="暂无工单" glyph={<ListChecks size={22} />} />
            ) : (
              tickets.map((ticket) => (
                <Pressable
                  key={ticket.ticket_id}
                  onPress={() => router.push(`/ticket/${ticket.ticket_id}` as never)}
                >
                  <Card>
                    <View className="flex-row items-center justify-between gap-2">
                      <Text className="flex-1 text-base font-medium">{ticket.title}</Text>
                      <Text className="text-xs text-secondary">{ticket.outcome ?? ticket.state}</Text>
                    </View>
                    <Text className="text-xs text-muted">
                      {ticket.agent} · {ticket.target_node.slice(0, 10)}
                    </Text>
                  </Card>
                </Pressable>
              ))
            )}
          </View>
        ) : (
          <View className="gap-3">
            {nodes.map((node) => (
              <Pressable
                key={node.device_id}
                onPress={() => router.push(`/device/${node.device_id}` as never)}
              >
                <Card>
                  <View className="flex-row items-center justify-between">
                    <Text className="text-base font-medium">{node.name || node.device_id.slice(0, 12)}</Text>
                    <Text className="text-xs text-secondary">{node.online ? '在线' : '离线'}</Text>
                  </View>
                  <Text className="text-xs text-muted">seq {node.max_seq}</Text>
                </Card>
              </Pressable>
            ))}
          </View>
        )}
      </ScrollView>
    </SafeAreaView>
  )
}
