import { Link, useRouterState } from '@tanstack/react-router'
import { useBotsStore } from '@vibeface/client/bots-context.tsx'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { KeyRound, ListChecks, MessageSquare, MonitorSmartphone, Settings } from 'lucide-react'
import { useEffect, type ReactNode } from 'react'

const primaryNav = [
  { to: '/' as const, label: 'Bot 对话', icon: MessageSquare },
  { to: '/tickets' as const, label: '工单', icon: ListChecks },
  { to: '/devices' as const, label: '设备与节点', icon: MonitorSmartphone },
  { to: '/settings' as const, label: '设置', icon: Settings },
]

function BotsForegroundSync() {
  const store = useBotsStore()
  useEffect(() => {
    const onVisible = () => {
      if (typeof document === 'undefined' || document.visibilityState === 'visible') {
        store.onForegroundReturn()
      }
    }
    window.addEventListener('focus', onVisible)
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      window.removeEventListener('focus', onVisible)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [store])
  return null
}

function isNavActive(to: (typeof primaryNav)[number]['to'], pathname: string): boolean {
  if (to === '/') return pathname === '/'
  return pathname === to || pathname.startsWith(`${to}/`)
}

export function TicketsShell({ children }: { children: ReactNode }) {
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const { ready, link, disconnect } = useDevice()
  const online = ready && link.kind === 'online'
  const isHome = pathname === '/'

  return (
    <>
      <BotsForegroundSync />
      <div className="flex h-dvh min-h-0 w-full overflow-hidden bg-background text-foreground">
        <aside className="hidden w-56 shrink-0 flex-col border-r border-border bg-surface p-3 md:flex">
          <div className="mb-4 flex items-center justify-between px-2 py-1">
            <span className="text-sm font-medium text-foreground">Vibeface</span>
            <Badge tone={online ? 'success' : 'neutral'} size="sm" dot>
              {online ? '在线' : '离线'}
            </Badge>
          </div>
          <nav className="flex flex-1 flex-col gap-1" aria-label="主导航">
            {primaryNav.map(({ to, label, icon: Icon }) => {
              const active = isNavActive(to, pathname)
              return (
                <Link
                  key={to}
                  to={to}
                  className={`flex items-center gap-2 rounded-control px-3 py-2 text-sm font-medium transition-colors ${
                    active
                      ? 'bg-surface-muted text-foreground'
                      : 'text-secondary hover:bg-surface-muted hover:text-foreground'
                  }`}
                >
                  <Icon className="h-4 w-4 shrink-0" />
                  <span>{label}</span>
                </Link>
              )
            })}
            <div className="mt-4 border-t border-subtle pt-3">
              <Link
                to="/chat"
                className={`flex items-center justify-between gap-2 rounded-control px-3 py-2 text-xs font-medium transition-colors ${
                  pathname.startsWith('/chat')
                    ? 'bg-surface-muted text-foreground'
                    : 'text-secondary hover:bg-surface-muted hover:text-foreground'
                }`}
              >
                <span className="inline-flex items-center gap-2">
                  <KeyRound className="h-3.5 w-3.5 shrink-0" />
                  本地助手
                </span>
                <Badge tone="neutral" size="sm">
                  仅本机
                </Badge>
              </Link>
            </div>
          </nav>
          <Button variant="ghost" size="sm" onClick={disconnect}>
            断开连接
          </Button>
        </aside>

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <main
            className={`mx-auto w-full flex-1 ${
              isHome ? 'min-h-0 max-w-6xl overflow-hidden p-3 md:p-5' : 'min-h-0 max-w-5xl overflow-y-auto p-4 md:p-6'
            }`}
          >
            {children}
          </main>
          <nav
            className="flex shrink-0 items-center justify-around border-t border-border bg-surface p-2 md:hidden"
            aria-label="移动端导航"
          >
            {primaryNav.map(({ to, label, icon: Icon }) => {
              const active = isNavActive(to, pathname)
              return (
                <Link
                  key={to}
                  to={to}
                  className={`flex flex-col items-center gap-1 rounded-control px-3 py-1 text-xs font-medium ${
                    active ? 'text-foreground' : 'text-secondary'
                  }`}
                >
                  <Icon className="h-4 w-4" />
                  <span>{label}</span>
                </Link>
              )
            })}
          </nav>
        </div>
      </div>
    </>
  )
}
