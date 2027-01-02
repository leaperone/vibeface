import { BusyIcon, InlineError, SettingsGroup, SettingsRow, toast } from '@/components/arc/product-kit'
import { deviceIcon } from '@/features/devices/device-icon'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { addDeviceCopy, deviceCopy, removable } from '@vibeface/client/identity/copy.ts'
import { useGenerationAction } from '@vibeface/client/lib/use-generation-action.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { useState } from 'react'

/** Every device in the network, phones and browsers included; a manager removes one after confirming. */
export function DeviceMembers() {
  const device = useDevice()
  const { ready, directory, identity } = device
  const { busy, error, run, clear } = useGenerationAction(device.connectionGeneration)
  const [removing, setRemoving] = useState<string | null>(null)
  if (!ready?.principal.can_manage || !directory) return null
  return (
    <SettingsGroup title={deviceCopy.members}>
      {directory.members.map((member, index) => {
        const id = member.device_id
        const name = member.name || deviceCopy.unnamed(index)
        const confirming = removing === id
        const tags = [
          member.kind === 'node' ? addDeviceCopy.node : addDeviceCopy.client,
          member.manage ? deviceCopy.manager : null,
          id === identity?.deviceId ? '这个浏览器' : id === ready.entry.device_id ? deviceCopy.connected : null,
        ].filter(Boolean).join(' · ')
        return (
          <SettingsRow key={id} icon={deviceIcon(member)} label={confirming ? deviceCopy.removeAsk(name) : name}
            tone={confirming ? 'danger' : 'neutral'} description={confirming ? deviceCopy.removeNotice : tags} stacked={confirming}>
            {!removable(id, identity?.deviceId, ready.entry.device_id) ? null : confirming ? (
              <>
                {/* Remounted so focus lands on 取消 and a second press cannot confirm. */}
                <Button key="cancel" type="button" size="sm" variant="ghost" autoFocus disabled={busy !== null}
                  onClick={() => { setRemoving(null); clear() }}>取消</Button>
                <Button key="confirm" type="button" size="sm" variant="danger" disabled={busy !== null} aria-busy={busy === id || undefined}
                  onClick={() => void run(id, async ({ current }) => {
                    await device.revoke(id)
                    if (!current()) return
                    toast(deviceCopy.removed(name), { tone: 'success' })
                    setRemoving(null)
                  })}><BusyIcon busy={busy === id} />{deviceCopy.remove}</Button>
              </>
            ) : (
              <Button key="ask" type="button" size="sm" variant="ghost" aria-label={deviceCopy.removeNamed(name)} disabled={busy !== null}
                onClick={() => { setRemoving(id); clear() }}>{deviceCopy.remove}</Button>
            )}
          </SettingsRow>
        )
      })}
      {error ? <div className="px-4 py-3"><InlineError error={error} /></div> : null}
    </SettingsGroup>
  )
}
