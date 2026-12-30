import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'
import { loadAssistantKey, removeAssistantKey, saveAssistantKey } from '@/platform/assistant-key'
import { usePhoneBots } from '@/features/bots/phone-context'
import { router, useLocalSearchParams } from 'expo-router'
import { useEffect, useState } from 'react'
import { Alert, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function PhoneApiSettings() {
  const phone = usePhoneBots()
  const { botId, mode } = useLocalSearchParams<{ botId?: string; mode?: string }>()
  const bot = mode === 'phone' || mode === 'auto' ? phone?.history.bots.find(b => b.bot_id === botId) : undefined
  const [apiBaseUrl, setUrl] = useState('')
  const [apiModel, setModel] = useState('')
  const [apiKey, setKey] = useState('')
  const [state, setState] = useState<'loading' | 'saved' | 'edit' | 'unreadable'>('loading')
  const [error, setError] = useState('')

  useEffect(() => {
    let current = true
    void loadAssistantKey().then(value => {
      if (!current) return
      if (value) {
        setUrl(value.apiBaseUrl)
        setModel(value.apiModel)
      }
      setState(value ? 'saved' : 'edit')
    }).catch(() => { if (current) setState('unreadable') })
    return () => { current = false }
  }, [])

  async function save() {
    if (state !== 'edit') return
    setState('loading')
    setError('')
    try {
      const model = await saveAssistantKey({ apiBaseUrl, apiModel, apiKey })
      setKey('')
      setUrl(model.apiBaseUrl)
      setModel(model.apiModel)
      setState('saved')
      if (bot && phone) {
        if (!phone.history.choose(bot.bot_id, model, mode === 'phone' ? 'phone' : 'auto')) setError('API 已保存，请返回对话重新选择回复方式。')
        else if (router.canGoBack()) router.back()
      }
    } catch {
      setState('edit')
      setError('保存失败，请检查 HTTPS 地址、模型和密钥。')
    }
  }

  async function remove() {
    setState('loading')
    setError('')
    try {
      await removeAssistantKey()
      phone?.history.clearModels()
      setKey('')
      setState('edit')
    } catch {
      setState('unreadable')
      setError('移除失败，请稍后重试。')
    }
  }

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <KeyboardAwareScrollView contentInsetAdjustmentBehavior="automatic" keyboardShouldPersistTaps="handled"
        bottomOffset={24} contentContainerClassName="w-full max-w-3xl self-center gap-5 px-5 py-4">
        <Text className="text-sm leading-5 text-secondary">
          {bot ? `${mode === 'auto' ? '节点离线时，' : ''}${bot.name} 会把名称、指令、记忆、项目背景和最近对话发给此服务。重连后同步问答。`
            : '在对话顶部点 Bot 名字，选择哪些 Bot 可以使用手机 API。密钥只保存在这台设备上。'}
        </Text>
        {state === 'loading' ? <Text role="status">正在读取配置…</Text> : state === 'edit' ? (
          <>
            <View className="gap-2">
              <Text className="font-medium">服务地址</Text>
              <Input accessibilityLabel="服务地址" placeholder="https://…/v1" value={apiBaseUrl} keyboardType="url"
                autoCorrect={false} autoCapitalize="none" onChangeText={url => { setUrl(url); setKey('') }} />
            </View>
            <View className="gap-2">
              <Text className="font-medium">模型</Text>
              <Input accessibilityLabel="模型" placeholder="模型名称" value={apiModel} onChangeText={setModel} autoCorrect={false} autoCapitalize="none" />
            </View>
            <View className="gap-2">
              <Text className="font-medium">API Key</Text>
              <Input accessibilityLabel="API Key" placeholder="粘贴密钥" secureTextEntry value={apiKey} onChangeText={setKey}
                autoCorrect={false} autoCapitalize="none" />
            </View>
            <Button onPress={() => void save()} disabled={!apiBaseUrl.trim() || !apiModel.trim() || !apiKey.trim()}>
              <Text>{bot ? mode === 'phone' ? '保存并使用手机 API' : '保存并允许自动切换' : '保存到本机'}</Text>
            </Button>
          </>
        ) : (
          <>
            {state === 'unreadable' ? <Text role="alert">无法读取本机配置，请解锁设备后重试。</Text> : (
              <View className="gap-2">
                <Text className="font-medium">{apiModel}</Text>
                <Text className="text-sm text-secondary">{apiBaseUrl}</Text>
                <Text className="text-sm text-secondary">API Key 已保存在本机。</Text>
              </View>
            )}
            <Button variant="danger" onPress={() => Alert.alert('移除手机 API？', '本机的 Bot 将改用节点回复。聊天记录会保留。', [
              { text: '取消', style: 'cancel' }, { text: '移除', style: 'destructive', onPress: () => void remove() },
            ])}><Text>移除本机配置</Text></Button>
          </>
        )}
        {error ? <Text role="alert" className="text-sm text-danger">{error}</Text> : null}
      </KeyboardAwareScrollView>
    </SafeAreaView>
  )
}
