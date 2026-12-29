import { Button } from '@/components/arc/button'
import { AlertPanel, Card, SettingsSection } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { router } from 'expo-router'
import { ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function SettingsScreen() {
  const { ready, disconnect } = useDevice()
  return (
    <SafeAreaView edges={['left', 'right']} style={{ flex: 1 }}>
      <ScrollView contentInsetAdjustmentBehavior="automatic" className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        <View className="gap-1">
          <Text role="heading" className="text-2xl font-medium text-foreground">
            设置
          </Text>
          <Text className="text-sm text-secondary">管理当前个人网络和可执行设备。</Text>
        </View>

        <SettingsSection title="网络">
          <Card>
            <View className="flex-row items-center justify-between gap-3">
              <View className="min-w-0 flex-1 gap-1">
                <Text className="text-sm font-medium text-foreground">当前个人网络</Text>
                <Text className="text-xs text-secondary">
                  {ready ? `网络 ID · ${ready.principal.network_id.slice(0, 12)}…` : '尚未连接到网络'}
                </Text>
              </View>
              <Text className={`text-xs font-medium ${ready ? 'text-success' : 'text-warning'}`}>
                {ready ? '已连接' : '未连接'}
              </Text>
            </View>
            {ready ? (
              <Text className="text-xs text-muted">
                {ready.principal.can_manage ? '你可以添加设备并处理入网请求。' : '你可以查看已加入的设备。'}
              </Text>
            ) : (
              <AlertPanel>
                <Text className="text-xs text-secondary">连接恢复后，Bot、工单和设备会自动重新加载。</Text>
              </AlertPanel>
            )}
            <Button variant="secondary" onPress={() => router.push('/devices')}>
              <Text>{ready?.principal.can_manage ? '管理设备和入网请求' : '查看设备'}</Text>
            </Button>
          </Card>
        </SettingsSection>

        <SettingsSection title="连接">
          <Card>
            <Text className="text-sm text-secondary">断开后，本机将停止访问当前网络，数据不会被删除。</Text>
            <Button variant="danger" onPress={disconnect} disabled={!ready}>
              <Text>断开当前网络</Text>
            </Button>
          </Card>
        </SettingsSection>
      </ScrollView>
    </SafeAreaView>
  )
}
