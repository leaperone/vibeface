import { Link, createFileRoute } from '@tanstack/react-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { nodeSettingsCopy as copy } from '@vibeface/client/node-settings.ts'
import { useNodeSettings } from '@vibeface/client/use-node-settings.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Skeleton } from '@vibeface/uiarc/skeleton/skeleton.tsx'
import { Switch } from '@vibeface/uiarc/switch/switch.tsx'
import { ArrowLeft, RefreshCw } from 'lucide-react'

export const Route = createFileRoute('/_app/devices/$deviceId')({ component: DeviceDetailPage })

function DeviceDetailPage() {
  const { deviceId } = Route.useParams()
  return <NodeSettingsPage key={deviceId} deviceId={deviceId} />
}

function NodeSettingsPage({ deviceId }: { deviceId: string }) {
  const { ready, directory } = useDevice()
  const page = useNodeSettings(ready, directory, deviceId)
  const { settings, busy } = page
  const locked = busy !== null || !ready
  const outcome = (section: typeof page.latest) => {
    const { error, notice } = page.outcomes[section]
    return <>
      {error ? (
        <Alert tone="danger" title="操作没有完成" onDismiss={settings ? () => page.dismiss(section) : undefined}>
          {error}
        </Alert>
      ) : null}
      {notice ? <p role="status" className="text-sm text-secondary">{notice}</p> : null}
    </>
  }

  return (
    <div className="flex flex-col gap-4">
      <Link to="/devices" className="inline-flex w-fit items-center gap-1 text-sm font-medium opacity-75">
        <ArrowLeft className="h-4 w-4" />
        返回节点列表
      </Link>
      <div className="flex items-center justify-between gap-2">
        <h1 className="min-w-0 truncate text-xl font-medium">{page.name}</h1>
        <Button variant="secondary" size="sm" onClick={() => void page.refresh()} disabled={locked} loading={busy === 'load'}>
          <RefreshCw className="h-4 w-4" />
          {copy.refresh}
        </Button>
      </div>

      {settings ? null : outcome(page.latest)}
      {!ready && !settings ? <p className="text-sm text-secondary">连接恢复后会读取节点设置。</p> : null}
      {page.loading ? <Skeleton label={copy.loading} lines={5} /> : null}

      {settings ? <>
        <Card title={copy.roots} description={copy.rootsHint}>
          <div className="flex flex-col gap-3">
            <form className="flex flex-wrap items-end gap-2" onSubmit={event => { event.preventDefault(); if (page.draft.trim()) void page.addRoot(page.draft) }}>
              <div className="min-w-48 flex-1">
                <Input label={copy.rootInput} placeholder={copy.rootPlaceholder} value={page.draft} spellCheck={false} autoComplete="off" onChange={event => page.setDraft(event.target.value)} />
              </div>
              <Button type="submit" disabled={locked || !page.draft.trim()} loading={busy === 'roots'}>{copy.add}</Button>
            </form>
            {outcome('roots')}
            {settings.roots.length ? <ul className="flex flex-col gap-1">
              {settings.roots.map(root => <li key={root} className="flex items-center justify-between gap-2">
                <span className="min-w-0 break-all font-mono text-sm">{page.shown(root)}</span>
                <Button variant="ghost" size="sm" aria-label={`${copy.remove} ${page.shown(root)}`} disabled={locked} onClick={() => void page.removeRoot(root)}>{copy.remove}</Button>
              </li>)}
            </ul> : <p className="text-sm text-secondary">{copy.noRoots}</p>}
            {settings.suggested.length ? <div className="flex flex-wrap items-center gap-2">
              <span className="text-sm text-secondary">{copy.suggested}</span>
              {settings.suggested.map(root => <Button key={root} variant="secondary" size="sm" disabled={locked} onClick={() => void page.addRoot(root)}>{page.shown(root)}</Button>)}
            </div> : null}
          </div>
        </Card>

        <Card title={copy.providers} description={copy.providersHint}>
          <div className="flex flex-col gap-3">
            <ul className="flex flex-col divide-y divide-border">
              {settings.providers.map(item => <li key={item.provider} className="flex items-center justify-between gap-3 py-3">
                <div className="flex min-w-0 flex-col gap-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-medium">{item.label}</span>
                    <Badge tone={item.tone} size="sm">{item.status}</Badge>
                  </div>
                  {item.detail ? <span className="text-xs text-secondary">{item.detail}</span> : null}
                  {item.model ? <span className="break-all text-xs text-secondary">模型：{item.model}</span> : null}
                </div>
                <Switch aria-label={`启用 ${item.label}`} checked={item.enabled} disabled={locked} onCheckedChange={next => void page.setEnabled(item.provider, next)} />
              </li>)}
            </ul>
            <div className="flex justify-end">
              <Button variant="secondary" size="sm" onClick={() => void page.probe()} disabled={locked} loading={busy === 'probe'}>
                {busy === 'probe' ? copy.probing : copy.probe}
              </Button>
            </div>
            {outcome('providers')}
          </div>
        </Card>
      </> : null}
    </div>
  )
}
