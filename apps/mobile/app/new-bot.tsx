import { MobileBotForm, type MobileBotFormValues } from '@/features/bots/bot-form'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { router, useNavigation } from 'expo-router'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function NewBotScreen() {
  const { state, store } = useBots()
  const navigation = useNavigation()
  const create = state.createState

  async function submit(values: MobileBotFormValues) {
    const bot = await store.createBot({ ...values, model: values.model || null })
    if (bot && navigation.isFocused() && store.getState().networkId === state.networkId) {
      router.replace({ pathname: '/bot/[botId]', params: { botId: bot.bot_id } })
    }
  }

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <KeyboardAwareScrollView bottomOffset={24} contentInsetAdjustmentBehavior="automatic"
        keyboardShouldPersistTaps="handled" contentContainerClassName="w-full max-w-3xl self-center p-4 pb-10">
        <MobileBotForm
          key={state.networkId ?? 'offline'}
          mode="create"
          nodes={state.nodes}
          pendingRequest={create.pendingRequest}
          busy={create.busy}
          error={create.error}
          uncertain={create.uncertain}
          onSubmit={submit}
          onCancel={() => { if (navigation.isFocused()) router.back() }}
        />
      </KeyboardAwareScrollView>
    </SafeAreaView>
  )
}
