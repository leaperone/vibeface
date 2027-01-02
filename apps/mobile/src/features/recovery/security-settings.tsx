import { useDevice, useRecoveryCode } from '@vibeface/client/identity/context.tsx'
import { recoveryCopy, securityCopy } from '@vibeface/client/identity/copy.ts'
import { FileKey, KeyRound, ShieldAlert, ShieldCheck } from 'lucide-react-native'
import { useState } from 'react'
import { Text } from '@/components/arc/text'
import { SettingsGroup, SettingsRow } from '@/components/kit'
import { RecoveryPendingCard, RotateHintCard } from '@/features/recovery/recovery'

/** Settings → 安全 for a manager: the waiting recovery, the reminder after stopping one, and the recovery password. */
export function SecuritySettings() {
  const { ready, directory, pendingRecovery, nodeClockOffset, recoverySince, unsavedRecovery, rotation } = useDevice()
  const code = useRecoveryCode(directory?.recovery_key)
  const [reopened, setReopened] = useState<string | null>(null)
  if (!ready?.principal.can_manage) return null
  const pending = directory?.pending
  const again = pending && !pendingRecovery && reopened === pending.checkpoint ? pending : undefined
  const shown = pendingRecovery ?? again
  return <>
    {shown ? <RecoveryPendingCard key={shown.checkpoint} reopened={again} /> : null}
    <RotateHintCard />
    <SettingsGroup title={securityCopy.title}>
      {pending ? <SettingsRow icon={ShieldAlert} tone="danger" label={securityCopy.recovery}
        description={shown ? undefined : securityCopy.reopen} onPress={shown ? undefined : () => setReopened(pending.checkpoint)}>
        <Text className="text-sm text-danger">{securityCopy.recoveryIn(pending.effective_at_ms - nodeClockOffset)}</Text>
      </SettingsRow> : directory ? <SettingsRow icon={ShieldCheck} label={securityCopy.recovery}>
        <Text className="text-sm text-muted">{securityCopy.noRecovery}</Text>
      </SettingsRow> : null}
      {code ? <SettingsRow icon={FileKey} label={recoveryCopy.file} description={`${recoveryCopy.codeLabel} ${code}`} /> : null}
      <SettingsRow icon={KeyRound} label={securityCopy.password} href="/recovery"
        description={rotation.pending ? recoveryCopy.rotatePending : unsavedRecovery ? recoveryCopy.saveNew : recoverySince ? securityCopy.changedOn(recoverySince) : recoveryCopy.rotate} />
    </SettingsGroup>
  </>
}
