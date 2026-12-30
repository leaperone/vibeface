import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'
import { checkAssistantConnection, loadAssistantKey, removeAssistantKey, saveAssistantKey } from '@/platform/assistant-key'
import { usePhoneBots } from '@/features/bots/phone-context'
import { router, useLocalSearchParams } from 'expo-router'
import { useEffect, useRef, useState } from 'react'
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

  const [saved, setSaved] = useState<{ apiBaseUrl: string; apiModel: string } | null>(null)
  const [checking, setChecking] = useState(false)
  const [result, setResult] = useState('')
  const [reload, setReload] = useState(0)
  const running = useRef(false)
  const sameUrl = saved?.apiBaseUrl === apiBaseUrl.trim()
  const changed = saved && (!sameUrl || apiModel.trim() !== saved.apiModel)
  const complete = Boolean(apiBaseUrl.trim() && apiModel.trim() && (apiKey.trim() || sameUrl))
  const linked = phone?.history.bots.filter(item => phone.history.view(item.bot_id).model) ?? []
  const input = { apiBaseUrl, apiModel, apiKey }

  function resetFeedback() {
    setResult('')
    setError('')
  }

  async function check() {
    if (running.current || !complete) return
    running.current = true
    setChecking(true)
    resetFeedback()
    try {
      const outcome = await checkAssistantConnection(input, sameUrl)
      if (outcome === 'listed') setResult('已连接，服务列出了这个模型。')
      else if (outcome === 'unlisted') setError('已连接，但模型列表中没有这个名称。')
      else if (outcome === 'denied') setError('服务拒绝了访问，请检查密钥和权限。')
      else setError('无法获取模型列表，请检查地址或确认服务支持查询模型。')
    } catch {
      setError('连接失败，请检查网络、HTTPS 地址和密钥。')
    } finally {
      running.current = false
      setChecking(false)
    }
  }

  useEffect(() => {
    let current = true
    void loadAssistantKey().then(value => {
      if (!current) return
      if (value) {
        setSaved({ apiBaseUrl: value.apiBaseUrl, apiModel: value.apiModel })
        setUrl(value.apiBaseUrl)
        setModel(value.apiModel)
      }
      setState(value ? 'saved' : 'edit')
    }).catch(() => { if (current) setState('unreadable') })
    return () => { current = false }
  }, [reload])

  function confirmSave() {
    if (changed && linked.length) {
      Alert.alert('更换回复服务或模型？', '保存后，请为使用手机 API 的 Bot 重新选择回复方式。聊天记录会保留。', [
        { text: '取消', style: 'cancel' }, { text: '确认更换', onPress: () => void save() },
      ])
    } else void save()
  }

  async function save() {
    if (state !== 'edit' || running.current || !complete) return
    running.current = true
    resetFeedback()
    setState('loading')
    try {
      const model = await saveAssistantKey(input, sameUrl)
      if (changed) phone?.history.clearModels()
      setSaved(model)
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
    } finally {
      running.current = false
    }
  }

  async function remove() {
    setState('loading')
    setError('')
    try {
      await removeAssistantKey()
      setSaved(null)
      resetFeedback()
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
          {bot ? `${mode === 'auto' ? '节点无法回复时，' : ''}${bot.name} 会把名称、指令、记忆、项目背景和最近对话发给此服务。重连后同步问答。`
            : '在对话顶部点 Bot 名字，选择哪些 Bot 可以使用手机 API。密钥只保存在这台设备上。'}
        </Text>
        {state === 'loading' ? <Text role="status">正在处理配置…</Text> : state === 'edit' ? (
          <>
            <View className="gap-2">
              <Text className="font-medium">服务地址</Text>
              <Input accessibilityLabel="服务地址" placeholder="https://…/v1" editable={!checking} value={apiBaseUrl} keyboardType="url"
                autoCorrect={false} autoCapitalize="none" onChangeText={url => { resetFeedback(); setUrl(url); setKey('') }} />
            </View>
            <View className="gap-2">
              <Text className="font-medium">模型</Text>
              <Input accessibilityLabel="模型" placeholder="模型名称" editable={!checking} value={apiModel} onChangeText={text => { resetFeedback(); setModel(text) }} autoCorrect={false} autoCapitalize="none" />
            </View>
            <View className="gap-2">
              <Text className="font-medium">API Key</Text>
              <Input accessibilityLabel="API Key" placeholder={sameUrl ? '留空继续使用已保存的密钥' : '粘贴密钥'} editable={!checking}
                secureTextEntry value={apiKey} onChangeText={text => { resetFeedback(); setKey(text) }}
                autoCorrect={false} autoCapitalize="none" />
            </View>
            <Button onPress={confirmSave} disabled={checking || !complete}>
              <Text>{bot ? mode === 'phone' ? '保存并使用手机 API' : '保存并允许自动切换' : '保存到本机'}</Text>
            </Button>
            {saved ? <Button variant="ghost" disabled={checking} onPress={() => {
              resetFeedback()
              setKey('')
              setModel(saved.apiModel)
              setUrl(saved.apiBaseUrl)
              setState('saved')
            }}><Text>取消编辑</Text></Button> : null}
          </>
        ) : (
          <>
            {state === 'unreadable' ? <Text role="alert">无法读取本机配置，请解锁设备后重试。</Text> : (
              <View className="gap-2">
                <Text className="font-medium">{apiModel}</Text>
                <Text className="text-sm text-secondary">{apiBaseUrl}</Text>
                <Text className="text-sm text-secondary">{linked.length ? '已启用 · ' + linked.map(item => item.name).join('、') : '还没有 Bot 使用此配置'}</Text>
                <Button disabled={checking} onPress={() => { resetFeedback(); setState('edit') }}><Text>编辑配置</Text></Button>
              </View>
            )}
          </>
        )}
        {state === 'saved' || state === 'edit' ? (
          <View className="gap-2">
            <Button variant="secondary" disabled={!complete || checking} onPress={() => void check()}>
              <Text>{checking ? '正在连接…' : '测试连接'}</Text>
            </Button>
            <Text className="text-xs text-secondary">只查询模型列表，不发送对话。</Text>
          </View>
        ) : null}
        {state === 'unreadable' ? <Button variant="secondary" onPress={() => {
          resetFeedback()
          setState('loading')
          setReload(value => value + 1)
        }}><Text>重新读取</Text></Button> : null}
        {result ? <Text role="status" className="text-sm text-success">{result}</Text> : null}
        {error ? <Text role="alert" className="text-sm text-danger">{error}</Text> : null}
        {state === 'saved' ? (
          <Button variant="danger" disabled={checking} onPress={() => Alert.alert('移除手机 API？', '本机的 Bot 将改用节点回复。聊天记录会保留。', [
              { text: '取消', style: 'cancel' }, { text: '移除', style: 'destructive', onPress: () => void remove() },
            ])}><Text>移除本机配置</Text></Button>
        ) : null}
      </KeyboardAwareScrollView>
    </SafeAreaView>
  )
}
