import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Input } from '@/components/arc/input'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Switch } from '@/components/arc/switch'
import { Text } from '@/components/arc/text'
import { toneText } from '@/components/kit'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { nodeSettingsCopy as copy } from '@vibeface/client/node-settings.ts'
import { useNodeSettings } from '@vibeface/client/use-node-settings.ts'
import { useLocalSearchParams } from 'expo-router'
import { Keyboard, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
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
  const { ready, directory } = useDevice()
  const page = useNodeSettings(ready, directory, deviceId)
  const { settings, busy } = page
  const locked = busy !== null
  const outcome = (section: typeof page.latest) => {
    const { error, notice } = page.outcomes[section]
    return <>
      {error ? (
        <AlertPanel accessibilityLiveRegion="polite">
          <Text className="text-sm text-danger">{error}</Text>
        </AlertPanel>
      ) : null}
      {notice ? <Text role="status" accessibilityLiveRegion="polite" className="text-sm text-secondary">{notice}</Text> : null}
    </>
  }
  // The keyboard would cover the outcome below the add button.
  const addRoot = (path: string) => { Keyboard.dismiss(); void page.addRoot(path) }

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="gap-4 px-4 pb-8 pt-3">
        <View className="flex-row items-center justify-between gap-2">
          <Text role="heading" className="min-w-0 flex-1 text-lg font-medium">{page.name}</Text>
          <Button variant="ghost" size="sm" disabled={locked} onPress={() => void page.refresh()}><Text>{copy.refresh}</Text></Button>
        </View>

        {settings ? null : outcome(page.latest)}
        {page.loading ? <View accessible accessibilityLabel={copy.loading} className="gap-4">
          <Text className="text-sm text-secondary">{copy.loading}</Text>
          <Skeleton className="h-32 rounded-panel" />
          <Skeleton className="h-48 rounded-panel" />
        </View> : null}

        {settings ? <>
          <Card>
            <View className="gap-1">
              <Text role="heading" className="text-sm font-medium">{copy.roots}</Text>
              <Text className="text-xs text-secondary">{copy.rootsHint}</Text>
            </View>
            <View className="gap-2">
              <Input accessibilityLabel={copy.rootInput} value={page.draft} onChangeText={page.setDraft} placeholder={copy.rootPlaceholder} autoCapitalize="none" autoCorrect={false} />
              <Button className="self-end" disabled={locked || !page.draft.trim()} onPress={() => addRoot(page.draft)}>
                <Text>{busy === 'roots' ? '正在保存…' : copy.add}</Text>
              </Button>
            </View>
            {outcome('roots')}
            {settings.roots.length ? <View>
              {settings.roots.map(root => <View key={root} className="flex-row items-center justify-between gap-2">
                <Text selectable className="min-w-0 flex-1 font-mono text-sm">{page.shown(root)}</Text>
                <Button variant="ghost" size="sm" accessibilityLabel={`${copy.remove} ${page.shown(root)}`} disabled={locked} onPress={() => { Keyboard.dismiss(); void page.removeRoot(root) }}><Text>{copy.remove}</Text></Button>
              </View>)}
            </View> : <Text className="text-sm text-secondary">{copy.noRoots}</Text>}
            {settings.suggested.length ? <View className="gap-2">
              <Text className="text-xs text-secondary">{copy.suggested}</Text>
              <View className="flex-row flex-wrap gap-2">
                {settings.suggested.map(root => <Button key={root} variant="secondary" size="sm" disabled={locked} onPress={() => addRoot(root)}><Text>{page.shown(root)}</Text></Button>)}
              </View>
            </View> : null}
          </Card>

          <Card>
            <View className="gap-1">
              <Text role="heading" className="text-sm font-medium">{copy.providers}</Text>
              <Text className="text-xs text-secondary">{copy.providersHint}</Text>
            </View>
            <View>
              {settings.providers.map((item, index) => <View key={item.provider} className={`flex-row items-center justify-between gap-3 py-2 ${index ? 'border-t border-border' : ''}`}>
                <View className="min-w-0 flex-1 gap-1">
                  <View className="flex-row flex-wrap items-center gap-2">
                    <Text className="text-sm font-medium">{item.label}</Text>
                    <Text className={`text-xs ${toneText[item.tone]}`}>{busy === item.provider ? '正在保存…' : item.status}</Text>
                  </View>
                  {item.detail ? <Text className="text-xs text-secondary">{item.detail}</Text> : null}
                  {item.model ? <Text className="text-xs text-secondary">模型：{item.model}</Text> : null}
                </View>
                <Switch accessibilityLabel={`启用 ${item.label}`} value={item.enabled} disabled={locked} onValueChange={next => void page.setEnabled(item.provider, next)} />
              </View>)}
            </View>
            <Button variant="secondary" className="self-end" disabled={locked} onPress={() => void page.probe()}>
              <Text>{busy === 'probe' ? copy.probing : copy.probe}</Text>
            </Button>
            {outcome('providers')}
          </Card>
        </> : null}
      </KeyboardAwareScrollView>
    </SafeAreaView>
  )
}
