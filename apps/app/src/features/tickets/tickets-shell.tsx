import { Link, useRouterState } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { ListChecks, MessageSquare, MonitorSmartphone, Settings } from 'lucide-react'
import type { ReactNode } from 'react'

const navItems = [
  { to: '/' as const, label: '工单', icon: ListChecks },
  { to: '/chat' as const, label: '助手', icon: MessageSquare },
  { to: '/devices' as const, label: '设备与节点', icon: MonitorSmartphone },
  { to: '/settings' as const, label: '设置', icon: Settings },
]

export function TicketsShell({ children }: { children: ReactNode }) {
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const { ready, disconnect } = useDevice()

  return (
    <div className="flex min-h-dvh w-full bg-[var(--arc-bg,#f8f8f7)] text-[var(--arc-fg,#111)]">
      <aside className="hidden w-56 shrink-0 flex-col border-r border-[var(--arc-border,#e5e5e3)] bg-[var(--arc-surface,#fff)] p-3 md:flex">
        <div className="mb-4 flex items-center justify-between px-2 py-1">
          <span className="text-sm font-medium">Vibeface</span>
          <Badge tone={ready ? 'success' : 'neutral'} size="sm" dot>
            {ready ? '在线' : '离线'}
          </Badge>
        </div>
        <nav className="flex flex-1 flex-col gap-1" aria-label="主导航">
          {navItems.map(({ to, label, icon: Icon }) => {
            const active = to === '/' ? pathname === '/' || pathname.startsWith('/tickets') : pathname.startsWith(to)
            return (
              <Link
                key={to}
                to={to}
                className="flex items-center gap-2 px-3 py-2 text-sm font-medium transition-colors"
                style={{
                  borderRadius: 'var(--arc-radius-control, 10px)',
                  background: active ? 'var(--arc-surface-muted, #f0f0ee)' : 'transparent',
                }}
              >
                <Icon className="h-4 w-4 shrink-0" />
                <span>{label}</span>
              </Link>
            )
          })}
        </nav>
        <Button variant="ghost" size="sm" onClick={disconnect}>
          断开连接
        </Button>
      </aside>

      <div className="flex min-w-0 flex-1 flex-col">
        <main className="mx-auto w-full max-w-5xl flex-1 p-4 md:p-6">{children}</main>
        <nav
          className="sticky bottom-0 flex items-center justify-around border-t border-[var(--arc-border,#e5e5e3)] bg-[var(--arc-surface,#fff)] p-2 md:hidden"
          aria-label="移动端导航"
        >
          {navItems.map(({ to, label, icon: Icon }) => {
            const active = to === '/' ? pathname === '/' || pathname.startsWith('/tickets') : pathname.startsWith(to)
            return (
              <Link
                key={to}
                to={to}
                className="flex flex-col items-center gap-1 px-3 py-1 text-xs font-medium"
                style={{ opacity: active ? 1 : 0.65 }}
              >
                <Icon className="h-4 w-4" />
                <span>{label}</span>
              </Link>
            )
          })}
        </nav>
      </div>
    </div>
  )
}
