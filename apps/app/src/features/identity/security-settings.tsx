import { SettingsGroup, SettingsRow } from '@/components/arc/product-kit'
import { CurrentRecoveryFile, PhoneRecovery, RecoveredStep, RecoveryControls, RecoveryPendingCard, RotateHintCard } from '@/features/identity/recovery-controls'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { securityCopy } from '@vibeface/client/identity/copy.ts'
import { ChevronRight, ShieldAlert, ShieldCheck } from 'lucide-react'
import { useState } from 'react'

/** Settings → 安全 for a manager: the waiting recovery, the reminder after stopping one, and the recovery password. */
export function SecuritySettings() {
  const { ready, directory, pendingRecovery, nodeClockOffset, recovered } = useDevice()
  const [reopened, setReopened] = useState<string | null>(null)
  const [asked, setAsked] = useState(0)
  if (!ready?.principal.can_manage) return null
  const pending = directory?.pending
  const again = pending && !pendingRecovery && reopened === pending.checkpoint ? pending : undefined
  const shown = pendingRecovery ?? again
  const due = pending ? <span className="text-danger tabular-nums">{securityCopy.recoveryIn(pending.effective_at_ms - nodeClockOffset)}</span> : null
  return (
    <>
      {shown ? <RecoveryPendingCard key={shown.checkpoint} reopened={again} /> : null}
      {recovered ? <RecoveredStep /> : <RotateHintCard onRotate={() => setAsked((count) => count + 1)} />}
      <SettingsGroup title={securityCopy.title}>
        {pending ? (
          <SettingsRow icon={ShieldAlert} tone="danger" label={securityCopy.recovery}
            description={shown ? undefined : securityCopy.reopen} onClick={shown ? undefined : () => setReopened(pending.checkpoint)}>
            {due}{shown ? null : <ChevronRight aria-hidden="true" className="size-4" />}
          </SettingsRow>
        ) : directory ? <SettingsRow icon={ShieldCheck} label={securityCopy.recovery}>{securityCopy.noRecovery}</SettingsRow> : null}
        {recovered ? null : <><CurrentRecoveryFile /><PhoneRecovery /><RecoveryControls asked={asked} /></>}
      </SettingsGroup>
    </>
  )
}
