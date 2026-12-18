import { Stack, useLocalSearchParams, useRouter } from 'expo-router'
import { ArrowRightLeft, Bot, Check, Crown, Laptop, MonitorSmartphone, Pencil, Sparkles, Trash2, X } from 'lucide-react-native'
import { useState } from 'react'
import { Alert, ScrollView, View } from 'react-native'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy } from '@vibeface/client/identity/copy.ts'
import { throughEntry } from '@vibeface/client/lib/node.ts'
import { ErrorText } from '@/components/action'
import { CopyableId, Details, EmptyState, Online, SettingsGroup, SettingsRow } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Switch } from '@/components/arc/switch'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { deviceIcon } from '@/features/devices/device-icon'
import { NodeConnection, NodeStatus, useNodeScreen } from '@/features/devices/node-connection'
import { self } from '@/platform'
import { useRun } from '@/lib/use-run'

const tag = 'flex-row items-center gap-1 rounded-control bg-surface-muted px-1.5'

export default function DeviceDetail() {
  const router = useRouter()
  const { deviceId } = useLocalSearchParams<{ deviceId: string }>()
  const device = useDevice()
  const { members } = useWorkspace()
  const member = members.find((item) => item.device_id === deviceId)
  const nodeScreen = useNodeScreen(member?.kind === 'node')
  const { busy, error, run, clear } = useRun()
  const switching = useRun()
  const [removing, setRemoving] = useState(false)
  if (!member) return <EmptyState icon={MonitorSmartphone} title={deviceCopy.notFound} className="flex-1 justify-center" />
  const diagnostics = member.kind === 'node' ? nodeScreen.describe(member) : null
  const manageable = device.ready?.principal.can_manage === true && member.kind === 'client' && !member.current
  const removable = device.ready?.principal.can_manage === true && !member.admin && !member.current && !member.entry
  const entryName = members.find((item) => item.entry)?.name
  const target = device.entries.find((item) => item.device_id === member.device_id) ?? (device.ready ? throughEntry(device.ready.entry, member.device_id) : undefined)
  return <ScrollView contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12">
    <Stack.Screen options={{ title: '' }} />
    <View className="flex-row items-center gap-4">
      <Icon as={deviceIcon(member)} className="size-6 text-secondary" />
      <View className="min-w-0 flex-1 gap-1">
        <DeviceTitle deviceId={member.device_id} name={member.name} editable={device.ready?.principal.can_manage === true} />
        <View className="flex-row flex-wrap items-center gap-2">
          <View className={tag}><Text className="text-sm text-muted">{member.kind === 'node' ? '节点' : '客户端'}</Text></View>
          {diagnostics ? <NodeStatus status={diagnostics.status} /> : member.online !== undefined ? <Online online={member.online} /> : null}
          {member.current || member.entry ? <View className={tag}><Text className="text-sm text-muted">{member.current ? self : '当前连接'}</Text></View> : null}
          {member.current && entryName ? <View className={tag} accessibilityLabel={deviceCopy.connectedTo(entryName)}><Icon as={Laptop} className="size-3.5 text-muted" /><Text className="text-sm text-muted">{entryName}</Text></View> : null}
          {member.admin ? <View className={tag}><Icon as={Crown} className="size-3.5 text-muted" /><Text className="text-sm text-muted">管理</Text></View> : null}
        </View>
        {member.kind === 'client' && member.online === false ? <Text className="text-sm text-muted">{deviceCopy.offline}</Text> : null}
      </View>
    </View>
    {diagnostics ? <NodeConnection member={member} diagnostics={diagnostics} checks={nodeScreen.checks} connected={nodeScreen.connected}
      reconnect={device.link.kind === 'offline' ? device.retryNow : undefined} /> : null}
    {/* The AI page sets up the computer this phone connects through; any other computer shows how its bot stands, as on the web. */}
    {member.kind === 'node' ? <SettingsGroup title="节点设置">
      {member.entry && (device.ready?.principal.can_manage || device.ready?.principal.source === 'local_session')
        ? <SettingsRow href="/ai" icon={Sparkles} label="Bot 与任务" description={deviceCopy.botStatus[deviceCopy.botState(member.bot, member.online)]} />
        : <SettingsRow icon={Bot} label={deviceCopy.botStatus[deviceCopy.botState(member.bot, member.online)]} />}
      {!member.entry && device.ready?.principal.can_manage && target ? <SettingsRow icon={ArrowRightLeft} label={deviceCopy.switchToIt} disabled={switching.busy !== null} onPress={() => void switching.run('switch', ({ rebind }) => device.connect(target, rebind))}>
        {switching.error ? <View className="basis-full ps-11"><ErrorText error={switching.error} /></View> : null}
      </SettingsRow> : null}
    </SettingsGroup> : null}
    {manageable ? <SettingsGroup title="权限">
      <SettingsRow icon={Crown} label="管理设备" description={deviceCopy.manageHint}>
        <Switch accessibilityLabel="管理设备" value={member.admin} disabled={busy !== null || member.admin && !members.some((item) => item.admin && item.device_id !== member.device_id)}
          onValueChange={(manage) => {
            if (manage) return void run('manage', () => device.setManage(member.device_id, true))
            // Taking management away asks first, and says how many are left; giving it does not.
            Alert.alert(deviceCopy.unmanageAsk(member.name), deviceCopy.unmanageNote(members.filter((item) => item.admin && item.device_id !== member.device_id).length), [
              { text: '取消', style: 'cancel' },
              { text: deviceCopy.unmanage, style: 'destructive', onPress: () => void run('manage', () => device.setManage(member.device_id, false)) },
            ])
          }} />
        {error && busy === null && !removing ? <View className="basis-full ps-11"><ErrorText error={error} /></View> : null}
      </SettingsRow>
    </SettingsGroup> : null}
    {member.kind === 'client' ? <Details>
      <Text className="text-sm text-muted">设备编号</Text>
      <CopyableId value={member.device_id} label="设备编号" />
    </Details> : null}
    {removable ? <SettingsGroup>
      <SettingsRow icon={Trash2} tone="danger" label="移除设备" onPress={removing ? undefined : () => { clear(); setRemoving(true) }}>
        {removing ? <View className="basis-full gap-3 ps-11">
          <Text>{deviceCopy.removeNotice(member.bot !== null)}</Text>
          <ErrorText error={error} />
          <View className="flex-row flex-wrap justify-end gap-2">
            <Button variant="ghost" onPress={() => { clear(); setRemoving(false) }}><Text>取消</Text></Button>
            <Button variant="danger" disabled={busy !== null} onPress={() => void run('remove', async () => { await device.revoke(member.device_id); router.back() })}>
              <Icon as={Trash2} /><Text>{busy ? '移除中' : '移除'}</Text>
            </Button>
          </View>
        </View> : null}
      </SettingsRow>
    </SettingsGroup> : null}
  </ScrollView>
}

/** The name heads the device page; a management device taps it to rename the device in place, as on the web. */
function DeviceTitle({ deviceId, name, editable }: { deviceId: string; name: string; editable: boolean }) {
  const device = useDevice()
  const { busy, error, run } = useRun()
  const [draft, setDraft] = useState<string | null>(null)
  if (draft === null) return editable
    ? <Button variant="ghost" accessibilityRole="button" accessibilityLabel={`改名 ${name}`} onPress={() => setDraft(name)} className="min-h-11 flex-row items-center gap-2">
      <Text role="heading" className="shrink text-xl font-medium">{name}</Text>
      <Icon as={Pencil} className="size-4 text-muted" />
    </Button>
    : <Text role="heading" className="text-xl font-medium">{name}</Text>
  const save = () => {
    const next = draft.trim()
    if (next === name) return setDraft(null)
    void run('rename', async () => { await device.renameDevice(deviceId, next); setDraft(null) })
  }
  return <View className="gap-1">
    <View className="flex-row items-center gap-1">
      <Input accessibilityLabel="设备名称" autoFocus maxLength={128} className="min-w-0 flex-1" value={draft} editable={busy === null}
        onChangeText={setDraft} onSubmitEditing={save} returnKeyType="done" />
      <Button variant="ghost" iconOnly accessibilityLabel="保存" disabled={busy !== null || !draft.trim()} onPress={save}><Icon as={Check} /></Button>
      <Button variant="ghost" iconOnly accessibilityLabel="取消" disabled={busy !== null} onPress={() => setDraft(null)}><Icon as={X} /></Button>
    </View>
    <ErrorText error={error} />
  </View>
}
