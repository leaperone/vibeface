import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import {
  configureNodeRoots,
  configureProvider,
  getNodeSettings,
  probeProviders,
} from '@vibeface/client/nodes.ts'
import { useLocalSearchParams } from 'expo-router'
import { useCallback, useEffect, useState } from 'react'
import { ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function DeviceDetailScreen() {
  const { deviceId } = useLocalSearchParams<{ deviceId: string }>()
  const { ready } = useDevice()
  const canManage = ready?.principal.can_manage === true || ready?.principal.source === 'local_session'
  if (!canManage) {
    return <View className="flex-1 justify-center px-4">
      <Text className="text-center text-secondary">{ready ? '请在管理设备上修改节点设置。' : '设备暂时离线。'}</Text>
    </View>
  }
  return <NodeSettings key={JSON.stringify([ready.principal.network_id, deviceId])} deviceId={deviceId} />
}

function NodeSettings({ deviceId }: { deviceId: string }) {
  const { ready } = useDevice()
  const [settings, setSettings] = useState<Record<string, unknown> | null>(null)
  const [probes, setProbes] = useState<Record<string, unknown> | null>(null)
  const [rootsInput, setRootsInput] = useState('')
  const [providerName, setProviderName] = useState('codex')
  const [error, setError] = useState<string | null>(null)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const load = useCallback(async () => {
    if (!ready || !deviceId) return
    try {
      const data = await getNodeSettings(rpc, deviceId)
      setSettings(data)
      const nestedRoots = (data.settings as { roots?: unknown } | undefined)?.roots
      const rawRoots = Array.isArray(nestedRoots) ? nestedRoots : data.roots
      setRootsInput(Array.isArray(rawRoots) ? rawRoots.join(', ') : '')
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [ready, rpc, deviceId])

  useEffect(() => {
    void load()
  }, [load])

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <ScrollView contentInsetAdjustmentBehavior="automatic" className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        <Text role="heading" className="text-lg font-medium">
          节点 {deviceId?.slice(0, 12)}
        </Text>

        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{error}</Text>
          </AlertPanel>
        ) : null}

        <Card>
          <Text className="text-sm font-medium">允许的工作根目录</Text>
          <Input value={rootsInput} onChangeText={setRootsInput} placeholder="/home/harry/projects" />
          <View className="flex-row gap-2">
            <Button
              size="sm"
              onPress={() =>
                void configureNodeRoots(
                  rpc,
                  rootsInput.split(',').map((s) => s.trim()).filter(Boolean),
                  deviceId,
                ).then(setSettings)
              }
            >
              <Text>保存根目录</Text>
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onPress={() => void probeProviders(rpc, { target_node: deviceId }).then(setProbes)}
            >
              <Text>探测代理</Text>
            </Button>
          </View>
        </Card>

        <Card>
          <Text className="text-sm font-medium">执行代理</Text>
          <Input value={providerName} onChangeText={setProviderName} placeholder="codex" />
          <View className="flex-row gap-2">
            <Button
              size="sm"
              onPress={() =>
                void configureProvider(rpc, {
                  provider: providerName,
                  target_node: deviceId,
                  execution: true,
                }).then(setSettings)
              }
            >
              <Text>启用</Text>
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onPress={() =>
                void configureProvider(rpc, {
                  provider: providerName,
                  target_node: deviceId,
                  execution: false,
                }).then(setSettings)
              }
            >
              <Text>禁用</Text>
            </Button>
          </View>
        </Card>

        {settings ? (
          <Card>
            <Text className="text-xs font-mono text-secondary">{JSON.stringify(settings, null, 2)}</Text>
          </Card>
        ) : null}
        {probes ? (
          <Card>
            <Text className="text-xs font-mono text-secondary">{JSON.stringify(probes, null, 2)}</Text>
          </Card>
        ) : null}
      </ScrollView>
    </SafeAreaView>
  )
}
