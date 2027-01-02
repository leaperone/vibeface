import { useDevice } from '@vibeface/client/identity/context.tsx'
import { addDeviceCopy, deviceCopy, removable } from '@vibeface/client/identity/copy.ts'
import { Alert, View } from 'react-native'
import { ErrorText } from '@/components/action'
import { Button } from '@/components/arc/button'
import { Text } from '@/components/arc/text'
import { SettingsGroup, SettingsRow, toast } from '@/components/kit'
import { deviceIcon } from '@/features/devices/device-icon'
import { useRun } from '@/lib/use-run'
import { self } from '@/platform'

/** Every device in the network, phones and browsers included; a manager removes one after confirming. */
export function DeviceMembers() {
  const device = useDevice()
  const { ready, directory, identity } = device
  const { busy, error, run } = useRun()
  if (!ready?.principal.can_manage || !directory) return null
  const ask = (id: string, name: string) => Alert.alert(deviceCopy.removeAsk(name), deviceCopy.removeNotice, [
    { text: '取消', style: 'cancel' },
    { text: deviceCopy.remove, style: 'destructive', onPress: () => void run(id, async ({ current }) => {
      await device.revoke(id)
      if (current()) toast(deviceCopy.removed(name), 'success')
    }) },
  ])
  return <View className="gap-2">
    <SettingsGroup title={deviceCopy.members}>
      {directory.members.map((member, index) => {
        const id = member.device_id
        const name = member.name || deviceCopy.unnamed(index)
        const current = id === identity?.deviceId
        const tags = [
          member.kind === 'node' ? addDeviceCopy.node : addDeviceCopy.client,
          member.manage ? deviceCopy.manager : null,
          current ? self : id === ready.entry.device_id ? deviceCopy.connected : null,
        ].filter(Boolean).join(' · ')
        return <SettingsRow key={id} icon={deviceIcon({ kind: member.kind, name: member.name, current })} label={name} description={tags}>
          {removable(id, identity?.deviceId, ready.entry.device_id) ? <Button variant="ghost" size="sm" accessibilityLabel={deviceCopy.removeNamed(name)}
            disabled={busy !== null} onPress={() => ask(id, name)}><Text>{busy === id ? '处理中' : deviceCopy.remove}</Text></Button> : null}
        </SettingsRow>
      })}
    </SettingsGroup>
    <ErrorText error={error} />
  </View>
}
