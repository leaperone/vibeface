import { ActionCard, InlineError, SafetyCode, useAction } from '@/components/arc/product-kit'
import { encodeQrCode } from '@/lib/qr-code'
import { useClipboard } from '@/lib/use-clipboard'
import { type Invitation, useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy, joinCopy } from '@vibeface/client/identity/copy.ts'
import type { JoinRequest } from '@vibeface/client/lib/node.ts'
import { openJoins } from '@vibeface/client/workspace/inbox.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Checkbox } from '@vibeface/uiarc/checkbox/checkbox.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { Laptop, Plus, Smartphone } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'

function Admission({ request, onJoined }: { request: JoinRequest; onJoined(): void }) {
  const device = useDevice()
  const { run, busy, error } = useAction()
  const [manage, setManage] = useState(false)
  const elsewhere = request.admin_id && request.admin_id !== device.identity?.deviceId
  const pending = request.status === 'pending'
  const name = request.name || '新设备'

  return (
    <ActionCard
      title={`${name} 想加入`}
      icon={request.kind === 'node' ? Laptop : Smartphone}
      tone="info"
      actions={
        <>
          <Button variant="ghost" disabled={!!busy}
            onClick={() => void run('reject', () => device.rejectJoin(request.join_id))}>{joinCopy.reject}</Button>
          {pending ? (
            <Button disabled={!!busy || !!elsewhere}
              onClick={() => void run('compare', () => device.startApproval(request.join_id))}>{joinCopy.showCodeAction}</Button>
          ) : (
            <Button disabled={!!busy || !!elsewhere || !request.code} onClick={() => void run('approve', async () => {
              await device.approveJoin(request.join_id, request.kind === 'client' && manage)
              onJoined()
            }, '已允许加入')}>{joinCopy.allowWhenMatched}</Button>
          )}
        </>
      }
    >
      <p role="status" className="text-sm text-secondary">
        {elsewhere ? joinCopy.elsewhere : pending ? deviceCopy.startCode : request.code ? deviceCopy.compareCode : deviceCopy.waitForCode}
      </p>
      {!elsewhere && request.code ? <SafetyCode code={request.code} /> : null}
      {!elsewhere && request.code && request.kind === 'client' ? (
        <label className="flex min-h-11 items-center gap-2 text-sm">
          <Checkbox aria-label="设为管理设备" checked={manage} disabled={!!busy}
            onCheckedChange={(value) => setManage(value === true)} />
          设为管理设备
        </label>
      ) : null}
      <InlineError error={error} />
    </ActionCard>
  )
}

export function NetworkAccess({ onJoined }: { onJoined(): void }) {
  const device = useDevice()
  const { ready, refreshDirectory } = device
  const requests = openJoins(device)
  const { error, busy, run } = useAction()
  const [invitation, setInvitation] = useState<Invitation | null>(null)
  const used = !!invitation && device.joins.some((j) => j.invite_id === invitation.inviteId)
  const available = invitation && !used && invitation.expiresAt > Date.now() ? invitation : null
  const qr = useMemo(() => encodeQrCode(available?.link ?? ''), [available])
  const clipboard = useClipboard(available, {
    isCurrent: () => !!available && ready?.isCurrent() === true && Date.now() < available.expiresAt,
  })
  const watching = !!available || requests.some((r) => !r.code)
  useEffect(() => {
    if (!invitation) return
    if (used) { setInvitation(null); return }
    const timer = setTimeout(() => setInvitation(null), Math.max(0, invitation.expiresAt - Date.now()))
    return () => clearTimeout(timer)
  }, [invitation, used])
  useEffect(() => {
    if (!watching) return
    const timer = setInterval(() => void refreshDirectory().catch(() => {}), 2500)
    return () => clearInterval(timer)
  }, [watching, ready])
  if (!ready?.principal.can_manage) return null
  return (
    <section className="grid gap-3" aria-label="添加设备">
      {requests.map((request) => <Admission key={request.join_id} request={request} onJoined={onJoined} />)}
      {available ? (
        <div className="flex flex-wrap items-center gap-4 rounded-panel border border-border p-4">
          {qr.kind === 'encoded' && <img className="size-40" alt="在新设备上扫描加入网络" src={qr.image} />}
          <div className="grid min-w-0 flex-1 gap-3">
            <p className="text-sm">在新设备上扫码或粘贴一次性链接。两台设备的安全码一致时，再允许加入。</p>
            <Textarea label="一次性加入链接" readOnly rows={2} value={available.link} onFocus={(e) => e.target.select()} />
            <div className="flex flex-wrap gap-2">
              <Button disabled={clipboard.state.status === 'pending'} onClick={() => void clipboard.copy(available.link)}>
                {clipboard.copied ? '已复制' : '复制加入链接'}
              </Button>
              <Button variant="ghost" onClick={() => setInvitation(null)}>收起</Button>
            </div>
            {clipboard.failed && <p role="alert">复制失败，请选中上面的链接手动复制。</p>}
          </div>
        </div>
      ) : (
        <Button className="justify-self-start" disabled={!!busy} onClick={() => void run('invite', async () => {
          const result = await device.createInvitation()
          if (ready.isCurrent()) setInvitation(result)
        })}><Plus aria-hidden="true" />添加设备</Button>
      )}
      <InlineError error={error} />
    </section>
  )
}
