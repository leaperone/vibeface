import { Stack, useLocalSearchParams, useRouter } from 'expo-router'
import { useEffect } from 'react'
import { useHeaderHeight } from 'expo-router/react-navigation'
import { MessageSquare } from 'lucide-react-native'
import { useSafeAreaFrame, useSafeAreaInsets } from 'react-native-safe-area-context'
import { ConnectionMenu } from '@/components/connection-pill'
import { ScreenFaces } from '@/components/bot-face'
import { EmptyState } from '@/components/kit'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { useWorkspace } from '@/data/context'
import { useInbox } from '@/data/live'
import { HomeList, NewBotButton } from '@/features/home/list'
import { PendingSection } from '@/features/home/pending'
import { useWide } from '@/lib/layout'

/** The phone's home; on a wide window the list lives in the sidebar and this pane shows 待处理, or waits for a choice. */
export default function Home() {
  const router = useRouter()
  const wide = useWide()
  const workspace = useWorkspace()
  const { conversation, work, routine, message, notification } = useLocalSearchParams<{ conversation?: string; work?: string; routine?: string; message?: string; notification?: string }>()
  const bot = workspace.bots.find((item) => item.conversation_id === conversation)
  useEffect(() => {
    if (!bot || !conversation) return
    if (work) router.replace({ pathname: '/b/[botId]/work/[workId]', params: { botId: bot.bot_id, workId: work, ...(message ? { message } : {}), ...(notification ? { notification } : {}) } })
    else router.replace({ pathname: '/b/[botId]', params: { botId: bot.bot_id, ...(routine ? { routine } : {}), ...(message ? { message } : {}), ...(notification ? { notification } : {}) } })
  }, [conversation, work, routine, message, notification, bot?.bot_id, router])
  const bar = useHeaderHeight()
  const frame = useSafeAreaFrame()
  const insets = useSafeAreaInsets()
  const pending = useInbox().length > 0
  if (wide) return <>
    <Stack.Screen options={{ headerShown: false }} />
    {pending ? <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentContainerClassName="w-full max-w-3xl self-center p-6 pb-12" contentContainerStyle={{ paddingTop: insets.top + 24 }}>
      <PendingSection />
    </KeyboardAwareScrollView> : <EmptyState icon={MessageSquare} title="选一个 Bot 开始聊天" className="flex-1 justify-center" />}
  </>
  return <>
    <Stack.Screen options={{
      headerShown: true,
      headerLeft: () => <ConnectionMenu connection={workspace.connection} />,
      headerRight: () => <NewBotButton />,
    }} />
    <ScreenFaces><HomeList minHeight={Math.max(0, frame.height - bar - insets.bottom)} /></ScreenFaces>
  </>
}
