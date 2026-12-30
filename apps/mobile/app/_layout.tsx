import '@/platform/polyfills'
import '@/lib/log-buffer'
import '@/lib/error-reporting'
import '../global.css'

import { useLinkingURL } from 'expo-linking'
import { Stack, usePathname, useRouter } from 'expo-router'
import { MessageSquare, Settings, ShieldAlert, X } from 'lucide-react-native'
import * as SystemUI from 'expo-system-ui'
import { StatusBar } from 'expo-status-bar'
import { useEffect } from 'react'
import { AppState, Platform, View } from 'react-native'
import { GestureHandlerRootView } from 'react-native-gesture-handler'
import { KeyboardProvider } from 'react-native-keyboard-controller'
import { useCSSVariable } from 'uniwind'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { BotsProvider, useBotsStore } from '@vibeface/client/bots-context.tsx'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { recoveryCopy } from '@vibeface/client/identity/copy.ts'
import { factoryReset } from '@/lib/factory-reset'
import { NavigationTabs } from '@/components/arc/navigation'
import { Badge, Toaster } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { LiveWorkspace, useSettingsAttention } from '@/data/live'
import { PhoneBotsProvider } from '@/features/bots/phone-context'
import { IncomingShareEntry } from '@/features/share/incoming'
import { openedLink } from '@/lib/join-link'

// The join address last answered here, so a remount or a return to the app does not ask again.
let answered: string | null = null

const tabs = [
  ['/', '消息', MessageSquare],
  ['/settings', '设置', Settings],
] as const
// A tab bar press swaps its screen in at once; only a push from inside a screen slides.
const viaTab = ({ route }: { route: { params?: object } }) =>
  route.params && 'tab' in route.params ? { animation: 'none' as const } : {}

function MobileBotsForegroundSync() {
  const store = useBotsStore()
  useEffect(() => {
    const subscription = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        store.onForegroundReturn()
      }
    })
    return () => subscription.remove()
  }, [store])
  return null
}

export default function RootLayout() {
  return (
    <GestureHandlerRootView style={{ flex: 1 }}>
      <KeyboardProvider>
        <LiveWorkspace>
          <BotsProvider>
            <MobileBotsForegroundSync />
            <PhoneBotsProvider>
              <Screens />
            </PhoneBotsProvider>
          </BotsProvider>
        </LiveWorkspace>
      </KeyboardProvider>
    </GestureHandlerRootView>
  )
}

function Screens() {
  const router = useRouter()
  const workspace = useWorkspace()
  const [background, foreground] = useCSSVariable(['--background', '--foreground']) as [string, string]
  // Mid-rotation, UIKit can show the window behind a view that has not resized yet; paint it the page colour, not white.
  useEffect(() => {
    void SystemUI.setBackgroundColorAsync(background)
  }, [background])
  const ready = workspace.session.phase === 'ready'
  const device = useDevice()
  const url = useLinkingURL()
  // The join page is closed to a phone in a network, even one it cannot reach; a link of another network asks to switch.
  useEffect(() => {
    const link = openedLink(url)
    if (!ready || !link || url === answered) return
    answered = url
    if (device.linkTarget(link) === 'other') router.push({ pathname: '/switch-network', params: { link } })
    // Reset to home alone: navigate would stack home on the focused join page, which the protected group cannot drop, and any screen left below keeps a back button.
    else {
      if (router.canDismiss()) router.dismissAll()
      router.replace('/')
    }
  }, [url, ready, router])
  const pathname = usePathname()
  const insets = useSafeAreaInsets()
  const settingsAttention = useSettingsAttention()
  const tabbed = ready && tabs.some(([href]) => href === pathname)
  if (device.phase === 'erasing' || device.phase === 'erase_failed')
    return (
      <View className="flex-1 justify-center gap-4 p-6">
        <Text role="heading" className="text-lg font-medium">
          {device.phase === 'erasing' ? '正在清除应用内数据' : '应用内数据尚未清除完成'}
        </Text>
        <Text>{device.error || '等待文件选择、分享和保存结束后继续清除。'}</Text>
        <Button disabled={device.phase === 'erasing'} onPress={() => void factoryReset(device).catch(() => {})}>
          <Text>继续清除</Text>
        </Button>
      </View>
    )
  return (
    <>
      <StatusBar style="auto" />
      <IncomingShareEntry />
      <View className="flex-1 bg-background">
        <Stack
          screenOptions={{
            headerShadowVisible: false,
            // iOS draws its glass bar with a soft scroll edge; Android's bar is a plain surface in the page colour.
            ...(Platform.OS === 'android' ? { headerStyle: { backgroundColor: background } } : {}),
            headerBackButtonDisplayMode: 'minimal',
            headerTintColor: foreground,
            headerTitleStyle: { fontFamily: 'Inter', fontWeight: '500', fontSize: 18, color: foreground },
            // The native large title takes no letter spacing, so it stays at the font's own.
            headerLargeTitleStyle: { fontFamily: 'Geist', fontWeight: '500', color: foreground },
            contentStyle: { backgroundColor: background },
          }}
        >
          <Stack.Screen name="share" options={{ title: '分享给 Bot', presentation: 'modal' }} />
          <Stack.Protected guard={!ready}>
            <Stack.Screen name="join" options={{ headerShown: false }} />
          </Stack.Protected>
          <Stack.Protected guard={ready}>
            <Stack.Screen name="index" options={(props) => ({ title: '消息', headerLargeTitle: true, ...viaTab(props) })} />
            <Stack.Screen name="new-bot" options={{ title: '新 Bot' }} />
            <Stack.Screen name="bot/[botId]" options={{ title: 'Bot 对话', headerStyle: { backgroundColor: background } }} />
            <Stack.Screen name="tickets" options={{ title: '工单' }} />
            <Stack.Screen name="devices" options={{ title: '设备' }} />
            <Stack.Screen name="phone-api" options={{ title: '手机 API 设置', headerStyle: { backgroundColor: background } }} />
            <Stack.Screen name="ticket/[ticketId]" options={{ title: '工单详情' }} />
            <Stack.Screen name="settings" options={(props) => ({ title: '设置', ...viaTab(props) })} />
            <Stack.Screen name="logs" options={{ title: '日志' }} />
            <Stack.Screen name="device/[deviceId]" options={{ title: '' }} />
            <Stack.Screen name="add-device" options={{ title: '添加设备', presentation: 'modal', headerLeft: () => <Close /> }} />
            <Stack.Screen name="recovery" options={{ title: recoveryCopy.rotate }} />
            <Stack.Screen
              name="switch-network"
              options={{
                headerShown: false,
                presentation: 'formSheet',
                sheetAllowedDetents: 'fitToContents',
                sheetGrabberVisible: true,
              }}
            />
          </Stack.Protected>
        </Stack>
        {tabbed ? (
          <NavigationTabs
            bottom={insets.bottom}
            left={insets.left}
            right={insets.right}
            items={tabs.map(([href, label, icon]) => ({
              href: { pathname: href, params: { tab: '1' } },
              label,
              icon,
              selected: pathname === href,
              accessibilityLabel:
                href !== '/settings'
                  ? label
                  : settingsAttention.recovery
                    ? `${label}，${recoveryCopy.pending}`
                    : settingsAttention.count
                      ? `${label}，${settingsAttention.count} 项待处理`
                      : label,
              notice:
                href !== '/settings'
                  ? null
                  : settingsAttention.recovery
                    ? <Icon as={ShieldAlert} className="size-4 text-danger" />
                    : <Badge count={settingsAttention.count} />,
            }))}
          />
        ) : null}
        <Toaster bottom={(tabbed ? 68 : 88) + insets.bottom} />
      </View>
    </>
  )
}

/** A sheet's own way out, beside the swipe down that not everyone knows. */
function Close() {
  const router = useRouter()
  return (
    <Button variant="ghost" iconOnly className="rounded-pill" accessibilityLabel="关闭" onPress={() => router.back()}>
      <Icon as={X} className="size-5" />
    </Button>
  )
}
