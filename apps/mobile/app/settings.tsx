import { Button } from '@/components/arc/button'
import { Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listPendingJoins } from '@vibeface/client/nodes.ts'
import { useCallback, useState } from 'react'
import { ScrollView } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function SettingsScreen() {
  const { ready, disconnect } = useDevice()
  const [joins, setJoins] = useState<unknown[] | null>(null)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  return (
    <SafeAreaView className="flex-1 bg-background">
      <ScrollView className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        <Text role="heading" className="text-lg font-medium">
          设置
        </Text>
        <Card>
          <Button variant="secondary" size="sm" onPress={() => void listPendingJoins(rpc).then(setJoins)}>
            <Text>加载待审批入网请求</Text>
          </Button>
          {joins ? <Text className="font-mono text-xs text-secondary">{JSON.stringify(joins, null, 2)}</Text> : null}
        </Card>
        <Card>
          <Text className="text-sm text-secondary">
            {ready ? `网络 ${ready.principal.network_id.slice(0, 12)}` : '未连接'}
          </Text>
          <Button variant="danger" size="sm" onPress={disconnect}>
            <Text>断开连接</Text>
          </Button>
        </Card>
      </ScrollView>
    </SafeAreaView>
  )
}
