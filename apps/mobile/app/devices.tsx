import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { AlertPanel, Card, Empty } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { DeviceMembers } from '@/features/devices/device-members'
import { RecoveryBanner } from '@/features/recovery/recovery'
import { botErrorMessage } from '@vibeface/client/bots.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, watchNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import { router, useFocusEffect } from 'expo-router'
import { JoinRequests } from '@/features/devices/join-requests'
import { MonitorSmartphone } from 'lucide-react-native'
import { useCallback, useEffect, useState } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function DevicesScreen() {
  const { ready, directory } = useDevice()
  const canManage = ready?.principal.can_manage === true || ready?.principal.source === 'local_session'
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const refresh = useCallback(async () => {
    if (!ready) return
    setLoading(true)
    setError(null)
    try {
      setNodes(await listNodes(rpc))
    } catch (err) {
      setError(botErrorMessage(err, '读取设备列表'))
    } finally {
      setLoading(false)
    }
  }, [ready, rpc])

  useEffect(() => {
    setNodes([])
    if (ready) void refresh()
  }, [ready, refresh])

  useEffect(() => (ready ? watchNodes(ready, setNodes) : undefined), [ready])

  useFocusEffect(
    useCallback(() => {
      if (ready) void refresh()
    }, [ready, refresh]),
  )

  return (
    <SafeAreaView edges={['left', 'right']} style={{ flex: 1 }}>
      <ScrollView contentInsetAdjustmentBehavior="automatic" className="flex-1 px-4" contentContainerClassName="gap-4 pb-10 pt-3">
        <RecoveryBanner />
        <View className="flex-row items-center justify-between gap-2">
          <Text className="min-w-0 flex-1 text-xs text-secondary">
            {canManage ? '查看当前设备组中的节点，管理允许的目录与执行代理' : '可以查看节点状态。请在管理设备上修改设置。'}
          </Text>
          <Button variant="ghost" size="sm" onPress={() => void refresh()} disabled={loading}>
            <Text>刷新</Text>
          </Button>
        </View>

        <JoinRequests />
        {ready?.principal.can_manage ? (
          <Button variant="secondary" onPress={() => router.push('/add-device')}>
            <Text>添加设备与审批入网</Text>
          </Button>
        ) : null}
        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{error}</Text>
          </AlertPanel>
        ) : null}

        {loading && nodes.length === 0 ? (
          <Skeleton className="h-20 rounded-panel" />
        ) : nodes.length === 0 ? (
          <Empty title="暂无已连接节点" glyph={<MonitorSmartphone size={22} />} />
        ) : (
          nodes.filter((node) => !directory?.revoked.some((item) => item.device_id === node.device_id)).map((node) => (
            <Pressable
              key={node.device_id}
              disabled={!canManage}
              onPress={() => router.push(`/device/${node.device_id}` as never)}
            >
              <Card>
                <View className="flex-row items-center justify-between gap-2">
                  <Text className="min-w-0 flex-1 text-base font-medium text-foreground">
                    {node.name || node.device_id.slice(0, 12)}
                  </Text>
                  <Text className={`text-xs font-medium ${node.online ? 'text-success' : 'text-muted'}`}>
                    {node.online ? '在线' : '离线'}
                  </Text>
                </View>
                <Text className="text-xs text-muted">
                  {node.device_id.slice(0, 14)}… · seq {node.max_seq}
                </Text>
              </Card>
            </Pressable>
          ))
        )}
        <DeviceMembers />
      </ScrollView>
    </SafeAreaView>
  )
}
