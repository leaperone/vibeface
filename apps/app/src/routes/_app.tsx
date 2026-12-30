import { canUseOfflineBotHome } from '@/features/bots/offline-access'
import { TicketsShell } from '@/features/tickets/tickets-shell'
import { createFileRoute, Navigate, Outlet, useRouterState } from '@tanstack/react-router'
import { accessOf } from '@vibeface/client/identity/access.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { EmptyState } from '@vibeface/uiarc/empty-state/empty-state.tsx'
import { Loader2 } from 'lucide-react'

export const Route = createFileRoute('/_app')({ component: AppLayout })

function AppLayout() {
  const {
    ready,
    phase,
    entries,
    initialInvitation,
    joining,
    recovery,
    recovered,
    identity,
    displayScope,
    link,
    disconnect,
    retryNow,
  } = useDevice()
  const { pathname, returnTo } = useRouterState({
    select: (state) => ({
      pathname: state.location.pathname,
      returnTo: state.location.pathname === '/connect' ? null : state.location.href,
    }),
  })
  const access = accessOf({
    ready: Boolean(ready),
    phase,
    joining: Boolean(joining),
    savedEntries: entries.length,
    invitation: Boolean(initialInvitation),
    offlineRetryMs: link.kind === 'offline' ? link.retryInMs : null,
  })

  if (access.kind === 'auth') {
    if (returnTo === null) return null
    return <Navigate to="/connect" search={returnTo === '/' ? {} : { redirect: returnTo }} replace />
  }

  const allowOfflineHome = canUseOfflineBotHome({
    pathname,
    ready: Boolean(ready),
    accessKind: access.kind,
    phase,
    savedEntries: entries.length,
    joining: Boolean(joining),
    recovery: Boolean(recovery),
    recovered: Boolean(recovered),
    identityDeviceId: identity?.deviceId ?? null,
    displayScope,
  })

  if (!ready && !allowOfflineHome) {
    return (
      <div className="flex min-h-dvh items-center justify-center p-6">
        <EmptyState
          title={access.kind === 'resuming' ? `正在重连 (${access.retryInSeconds}s)` : '正在连接设备'}
          description="请稍候，正在建立加密会话。"
          icon={<Loader2 className="h-5 w-5 animate-spin" />}
          action={
            access.kind === 'resuming' ? (
              <div className="flex gap-2">
                <Button onClick={retryNow}>立即重试</Button>
                <Button variant="secondary" onClick={disconnect}>
                  退出
                </Button>
              </div>
            ) : undefined
          }
        />
      </div>
    )
  }

  return (
    <TicketsShell>
      <Outlet />
    </TicketsShell>
  )
}
