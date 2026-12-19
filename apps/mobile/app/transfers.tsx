import { selectionCleanupFailureLog, selectionOwner } from '@vibeface/client/lib/selection.ts'
import { Card } from '@/components/arc/surface'
import { SelectionItem } from '@/components/arc/selection'
import { ArrowDownLeft, ArrowDownToLine, ArrowRightLeft, ArrowUpRight, Check, CircleCheck, Copy, Crown, File, FlaskConical, Laptop, LoaderCircle, RefreshCw, ShieldCheck, type LucideIcon } from 'lucide-react-native'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { useDelivery } from '@vibeface/client/delivery/client.ts'
import { canRestart, deadlineRows, draftFor, modeOptions, orderActions, orderHeading, orderStatus, orderSummary, orderTitle, publicationLabel, receiverChoices, receivingBatches, settlementAmountsLabel, sizeLabel, transferCopy, walletNotice } from '@vibeface/client/delivery/model.ts'
import { type DeliveryDraft, type DeliveryOrder, type DeliverySettings, type TransferFile } from '@vibeface/client/delivery/types.ts'
import { useExperiments } from '@vibeface/client/lib/experiments.ts'
import { ErrorText } from '@/components/action'
import { Details, EmptyState } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { Switch } from '@/components/arc/switch'
import { Text } from '@/components/arc/text'
import { useRun } from '@/lib/use-run'
import { useClipboardAction } from '@/lib/use-clipboard'
import { cn } from '@/lib/utils'
import { mobilePlatform } from '@/platform'

const roleIcons = { sender: ArrowUpRight, receiver: ArrowDownLeft, provider: ArrowRightLeft } as const

export default function TransfersScreen() {
  const { ready } = useDevice()
  return ready ? <Transfers key={`${ready.generation}:${ready.entry.device_id}`} connection={ready} /> : <EmptyState icon={ArrowRightLeft} title={`设备暂时离线。${transferCopy.offline}`} className="flex-1 justify-center" />
}

function Transfers({ connection }: { connection: NonNullable<ReturnType<typeof useDevice>['ready']> }) {
  const delivery = useDelivery(connection, mobilePlatform)
  const { directory } = useDevice()
  // Paid delivery and its test chain stay out of sight unless 实验功能 is on in settings.
  const [experiments] = useExperiments(mobilePlatform.storage)
  const [draft, setDraft] = useState<DeliveryDraft>({ receiver_peer: '', provider_peer: '', mode: 'charity', acceptance: 'recoverable', max_service_amount: '0', max_gas_amount: '0', budget_id: null })
  const [file, setFile] = useState<TransferFile | null>(null)
  const [cleanupError, setCleanupError] = useState('')
  const selection = useRef<ReturnType<typeof selectionOwner<TransferFile>> | null>(null)
  useEffect(() => {
    let active = true
    const owner = selectionOwner<TransferFile>((error) => { if (active) setCleanupError(error.message); else console.error(selectionCleanupFailureLog, error) })
    selection.current = owner
    return () => { active = false; owner.close() }
  }, [])
  // Feedback shows next to the control that caused it, not at the top of a long page.
  const [origin, setOrigin] = useState<'page' | 'form' | 'order'>('page')
  const picker = useRun()
  const status = delivery.status, selected = delivery.selected
  const working = delivery.busy !== null || picker.busy !== null
  const change = (patch: Partial<DeliverySettings>) => {
    setOrigin('page')
    if (status) void delivery.configure({ enabled: status.enabled, charity_enabled: status.charity_enabled, paid_enabled: status.paid_enabled, ...patch })
  }
  const feedback = (where: typeof origin) => origin === where ? <Feedback error={delivery.error} notice={delivery.notice} /> : null
  // Paid already on at this Node stays visible, so it can be seen and turned off.
  const paid = experiments || !!status?.paid_enabled
  const sending = draftFor(draft, paid)
  const availableBudgets = delivery.budgets.filter(budget => budget.state === 'open' && budget.payer.toLowerCase() === status?.wallet.address?.toLowerCase())
  const preparedBatch = delivery.orders.filter(order => order.role === 'sender' && order.mode === 'paid' && order.phase === 'prepared' && order.payment.budget_id === draft.budget_id)
  const canConfirmBatch = preparedBatch.length === 2 && preparedBatch.every(order => order.windows.length === 1)
  const mine = receiverChoices(directory?.members ?? [], status?.node_peer ?? '')
  const picked = mine.some(item => item.device_id === draft.receiver_peer)
  const receiverId = <InputField label={transferCopy.receiver} value={picked ? '' : draft.receiver_peer} disabled={working} onChange={receiver_peer => setDraft({ ...draft, receiver_peer })} peer />
  const unusable = working || !file || !draft.receiver_peer || status?.max_file_bytes === 0 || sending.mode === 'charity' && !status?.charity_enabled || sending.mode === 'paid' && (!status?.paid_enabled || !sending.budget_id)
  const prepare = (restart?: string) => {
    if (!file || unusable) return
    setOrigin('form')
    const owner = selection.current!
    void owner.use(([selected]) => delivery.prepare(sending, selected, restart)).then(success => {
      if (success && connection.isCurrent() && owner.clearSingle(file)) setFile(null)
    }).catch(cause => { if (connection.isCurrent()) setCleanupError(String(cause)) })
  }
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12">
    {feedback('page')}
    {!status ? <Text role="status" className="text-sm text-muted">{transferCopy.loading}</Text> : <>
      <Card className="gap-3">
        <Text role="heading" className="text-lg font-medium">{transferCopy.settings}</Text>
        <Toggle label={transferCopy.enable} checked={status.enabled} disabled={!delivery.canManage || working} change={enabled => change({ enabled })} />
        {status.enabled ? <>
          <Toggle label={transferCopy.charity} checked={status.charity_enabled} disabled={!delivery.canManage || working} change={charity_enabled => change({ charity_enabled })} />
          {paid ? <Toggle label={transferCopy.paid} icon={FlaskConical} checked={status.paid_enabled} disabled={!delivery.canManage || working} change={paid_enabled => change({ paid_enabled })} /> : null}
          <View className="gap-1"><Text className="text-sm text-muted">{transferCopy.connectionId}</Text><CopyConnectionId value={status.node_peer} /></View>
        </> : <Text className="text-sm text-muted">{transferCopy.off}</Text>}
        {!delivery.canManage ? <IconLine icon={Crown} text={transferCopy.adminOnly} /> : null}
        {paid ? <>
          {status.paid_enabled || status.wallet.state !== 'absent' ? <Text className="text-sm text-muted">{walletNotice(status.wallet)}</Text> : null}
          {status.wallet.state === 'unavailable' ? <Text role="alert" className="text-sm text-warning">{status.wallet.reason}</Text> : null}
          <Details>
            {status.wallet.address ? <Info label={transferCopy.deviceWallet} value={status.wallet.address} /> : null}
            {status.receiver_key ? <><Info label={transferCopy.receiverKeyId} value={status.receiver_key.key_id} /><Info label={transferCopy.receiverKeySerial} value={status.receiver_key.serial.toString()} /></> : null}
            <Text className="text-sm text-muted">{transferCopy.walletDetails}</Text>
          </Details>
        </> : null}
      </Card>
      {status.enabled && delivery.canManage ? <Card className="gap-4">
        <Text role="heading" className="text-lg font-medium">{transferCopy.sendHeading}</Text>
        {mine.length ? <View className="gap-2">
          <Text className="text-sm font-medium">{transferCopy.sendTo}</Text>
          <View className="overflow-hidden rounded-control border border-border">{mine.map((item, index) => <SelectionItem key={item.device_id} accessibilityRole="radio" accessibilityState={{ checked: draft.receiver_peer === item.device_id, disabled: working }} disabled={working}
            className={cn('min-h-11 flex-row items-center gap-3 px-3 active:bg-surface-muted', index > 0 && 'border-t border-border')} onPress={() => setDraft({ ...draft, receiver_peer: item.device_id })}>
            <Icon as={Laptop} className="size-4 text-muted" />
            <Text numberOfLines={1} className="min-w-0 flex-1">{item.name}</Text>
            {draft.receiver_peer === item.device_id ? <Icon as={Check} className="size-4 text-foreground" /> : null}
          </SelectionItem>)}</View>
          <Details label={transferCopy.otherDevice} open={!picked && Boolean(draft.receiver_peer)}>{receiverId}</Details>
        </View> : receiverId}
        <InputField label={transferCopy.provider} hint={transferCopy.providerHint} value={draft.provider_peer} disabled={working} onChange={provider_peer => setDraft({ ...draft, provider_peer })} peer />
        {paid ? <Segmented options={modeOptions} value={draft.mode} disabled={working} onChange={mode => setDraft({ ...draft, mode })} /> : null}
        {sending.mode === 'paid' ? <>
          <Text className="text-sm text-muted">{transferCopy.protected}</Text>
          <Text className="text-sm font-medium">{transferCopy.budget}</Text>
          {availableBudgets.map(budget => <SelectionItem key={budget.budget_id} accessibilityRole="radio" accessibilityState={{ checked: draft.budget_id === budget.budget_id, disabled: working }} disabled={working}
            className="min-h-11 flex-row items-center gap-3 rounded-control border border-border px-3" onPress={() => setDraft({ ...draft, budget_id: budget.budget_id, provider_peer: budget.provider_peer, max_gas_amount: budget.gas_cap })}>
            <Text className="min-w-0 flex-1">{budget.budget_id.slice(0, 12)} · 可分配 {budget.free}</Text>
            {draft.budget_id === budget.budget_id ? <Icon as={Check} className="size-4 text-foreground" /> : null}
          </SelectionItem>)}
          {!availableBudgets.length ? <Text className="text-sm text-muted">先在发送设备本机建立预付预算，再刷新。</Text> : null}
          <InputField label={transferCopy.serviceCap} value={draft.max_service_amount} disabled={working} onChange={max_service_amount => setDraft({ ...draft, max_service_amount })} numeric />
          <Info label={transferCopy.gasCap} value={draft.max_gas_amount} />
        </> : <IconLine icon={ShieldCheck} tone="text-success" text={transferCopy.free} />}
        <View className="flex-row flex-wrap items-center gap-x-3 gap-y-2">
          <Button variant="secondary" disabled={working} onPress={() => void picker.run('pick', async () => { const owner = selection.current!; const picked = await mobilePlatform.files?.pick(); if (picked && owner.replace([picked])) setFile(picked) })}><Icon as={picker.busy === 'pick' ? LoaderCircle : File} /><Text>选择文件</Text></Button>
          <Text className="min-w-0 shrink text-sm text-muted">{file ? <><Text className="text-sm text-foreground">{file.name}</Text> · {sizeLabel(file.size)}</> : transferCopy.maxSize(status.max_file_bytes)}</Text>
        </View>
        <ErrorText error={picker.error || cleanupError} />
        {file && file.size > status.max_file_bytes ? <ErrorText error={transferCopy.tooLarge(status.max_file_bytes)} /> : null}
        {feedback('form')}
        <View className="flex-row flex-wrap gap-2">
          <Button disabled={unusable} onPress={() => prepare()}>{delivery.busy === 'prepare' ? <Icon as={LoaderCircle} /> : null}<Text>{transferCopy.prepare(sending.mode)}</Text></Button>
          {selected && canRestart(selected) && (paid || selected.mode === 'charity') ? <Button variant="secondary" disabled={unusable} onPress={() => prepare(selected.intent_id)}><Text>{transferCopy.resendAsNew}</Text></Button> : null}
        </View>
        <Details>
          <Text className="text-sm text-muted">{transferCopy.prepareDetails}</Text>
          {sending.mode === 'paid' ? <Text className="text-sm text-muted">{transferCopy.units}</Text> : null}
        </Details>
      </Card> : null}
    </>}
    {paid && delivery.budgets.length ? <Card className="gap-3">
      <Text role="heading" className="text-lg font-medium">{transferCopy.budget}</Text>
      {delivery.budgets.map(budget => <View key={budget.budget_id} className="gap-2">
        <Info label="预算" value={budget.budget_id} />
        <Info label={transferCopy.freeAllocated} value={`${budget.free} / ${budget.locked}`} />
        <Info label={transferCopy.pendingWindows} value={budget.ready_windows.length.toString()} />
        <Info label={transferCopy.earnedWithdrawnRefunded} value={`${budget.earned} / ${budget.withdrawn} / ${budget.refunded}`} />
        {budget.payee.toLowerCase() === status?.wallet.address?.toLowerCase() ? <Button variant="secondary" disabled={working || budget.ready_windows.length === 0 || !delivery.canManage || !status?.enabled || !status.paid_enabled || status.wallet.state !== 'unlocked'} onPress={() => { setOrigin('page'); void delivery.flushBudget(budget.budget_id) }}><Text>结算已就绪批次（最多两窗）</Text></Button> : null}
      </View>)}
      {canConfirmBatch ? <View className="gap-2">
        {preparedBatch.map(order => <Text key={order.order_id} className="text-sm">{order.name} · 服务费 {order.payment.total}</Text>)}
        <Button disabled={working || !delivery.canManage || !status?.enabled || !status.paid_enabled || status.wallet.state !== 'unlocked'} onPress={() => { setOrigin('page'); void delivery.confirmBatch(preparedBatch) }}><Text>{transferCopy.confirmBatchBudget}</Text></Button>
      </View> : null}
    </Card> : null}
    <View className="gap-3">
      <View className="flex-row items-center justify-between gap-3">
        <Text role="heading" className="text-lg font-medium">{transferCopy.records}</Text>
        <Button variant="ghost" disabled={working} onPress={() => { setOrigin('page'); void delivery.refresh() }}><Icon as={delivery.busy === 'refresh' ? LoaderCircle : RefreshCw} /><Text>刷新</Text></Button>
      </View>
      {receivingBatches(delivery.orders).map(([budgetId, batch]) => <Card key={budgetId} className="gap-2">
        {batch.map(order => <Text key={order.order_id} className="text-sm">{orderTitle(order)}</Text>)}
        <Button disabled={working || !delivery.canManage || !status?.enabled || !status.paid_enabled} onPress={() => { setOrigin('page'); void delivery.acceptBatch(batch) }}><Text>{transferCopy.acceptBoth}</Text></Button>
      </Card>)}
      {delivery.orders.length ? <View className="overflow-hidden rounded-panel border border-border bg-surface  ">{delivery.orders.map((order, index) => <Button variant="ghost" key={order.order_id} accessibilityRole="button" accessibilityState={{ selected: selected?.order_id === order.order_id }}
        className={cn('min-h-16 flex-row items-center gap-3 px-4 py-3 active:bg-surface-muted', index > 0 && 'border-t border-border', selected?.order_id === order.order_id && 'bg-surface-muted/60')} onPress={() => delivery.select(order.order_id)}>
        <Icon as={roleIcons[order.role]} className="size-4 text-muted" />
        <View className="min-w-0 flex-1 gap-0.5">
          <Text numberOfLines={1} className="font-medium">{orderTitle(order)}</Text>
          <Text className="text-sm text-muted">{orderSummary(order)}</Text>
        </View>
      </Button>)}</View> : <EmptyState icon={ArrowRightLeft} title={transferCopy.noRecords} />}
    </View>
    {selected ? <OrderDetails key={selected.order_id} order={selected} busy={working} canManage={delivery.canManage} walletReady={status?.wallet.state === 'unlocked'} feedback={feedback('order')}
      confirm={() => { setOrigin('order'); void delivery.confirm(selected) }} accept={() => { setOrigin('order'); void delivery.accept(selected) }}
      reconcile={() => { setOrigin('order'); void delivery.reconcile(selected) }} save={() => { setOrigin('order'); void delivery.save(selected) }} /> : null}
  </KeyboardAwareScrollView>
}

function OrderDetails({ order, busy, canManage, walletReady, feedback, confirm, accept, reconcile, save }: { order: DeliveryOrder; busy: boolean; canManage: boolean; walletReady: boolean; feedback: ReactNode; confirm(): void; accept(): void; reconcile(): void; save(): void }) {
  const paid = order.mode === 'paid'
  const can = orderActions(order)
  return <Card className="gap-4">
    <Text role="heading" className="text-lg font-medium">{orderHeading(order)}</Text>
    <Text>{orderStatus(order)}</Text>
    {order.name ? <Info label={transferCopy.file} value={`${order.name} · ${sizeLabel(order.bytes)}`} /> : null}
    {paid ? <>
      <Info label={transferCopy.mode} value={transferCopy.paid} />
      <Info label={transferCopy.budget} value={order.payment.budget_id ?? ''} />
      <Info label={transferCopy.serviceTotal} value={order.payment.total} />
      <Info label={transferCopy.gasCap} value={order.payment.gas_cap} />
    </> : <IconLine icon={ShieldCheck} tone="text-success" text={transferCopy.charity} />}
    <ErrorText error={order.error ?? ''} />
    {feedback}
    <View className="flex-row flex-wrap gap-2">
      {can.confirm ? <Button disabled={busy || !canManage || paid && !walletReady} onPress={confirm}><Text>{transferCopy.confirm(order.mode)}</Text></Button> : null}
      {can.accept ? <Button disabled={busy || !canManage} onPress={accept}><Text>{transferCopy.acceptFile}</Text></Button> : null}
      {can.save ? <Button variant={order.role === 'receiver' ? 'primary' : 'secondary'} disabled={busy} onPress={save}><Icon as={ArrowDownToLine} /><Text>{transferCopy.saveFile}</Text></Button> : null}
      <Button variant="secondary" disabled={busy || !canManage} onPress={reconcile}><Text>{transferCopy.checkProgress}</Text></Button>
    </View>
    {paid && order.phase === 'prepared' && !walletReady ? <Text className="text-sm text-warning">{transferCopy.walletFirst}</Text> : null}
    {order.payment.state === 'unknown' || order.phase === 'reconciling' ? <Text className="text-sm text-warning">{transferCopy.unknownPayment}</Text> : null}
    <Details>
      <Text className="text-sm text-muted">{transferCopy.evidenceNote(order.evidence)}</Text>
      <Info label={transferCopy.order} value={order.order_id} /><Info label={transferCopy.intent} value={order.intent_id} />
      <Info label={transferCopy.sourceDevice} value={order.source_peer} /><Info label={transferCopy.receiverDevice} value={order.receiver_peer} /><Info label={transferCopy.providerDevice} value={order.provider_peer} />
      <Info label={transferCopy.acceptance} value={paid ? transferCopy.paidAcceptance : transferCopy.charityReceipt} />
      {paid ? <>
        <Info label={transferCopy.chainId} value={order.payment.chain_id ?? ''} /><Info label={transferCopy.asset} value={order.payment.asset ?? ''} /><Info label={transferCopy.payerWallet} value={order.payment.payer ?? ''} /><Info label={transferCopy.providerWallet} value={order.payment.provider_wallet ?? ''} />
        <Info label={transferCopy.deliveryFee} value={order.payment.delivery_fee} /><Info label={transferCopy.reservationFee} value={order.payment.reservation_fee} /><Info label={transferCopy.priorityFee} value={order.payment.priority_fee} />
        <Info label={settlementAmountsLabel(order, 'order')} value={`${order.payment.earned} / ${order.payment.refunded}`} />
        {order.payment.settlement ? <>
          <Info label={settlementAmountsLabel(order, 'budget')} value={`${order.payment.settlement.earned} / ${order.payment.settlement.withdrawn} / ${order.payment.settlement.refunded}`} />
          <Info label={transferCopy.batchStatus} value={publicationLabel(order)} />
          {order.payment.settlement.publication ? <>
            <Info label={transferCopy.batchEarn} value={order.payment.settlement.publication.total_amount} />
            <Info label={transferCopy.batchCutoff} value={new Date(order.payment.settlement.publication.economic_cutoff * 1000).toLocaleString()} />
            {order.payment.settlement.publication.availability_risk ? <Text role="status" className="text-sm text-warning">{order.payment.settlement.publication.availability_risk}</Text> : null}
          </> : null}
        </> : null}
        {deadlineRows(order).map(([label, value]) => <Info key={label} label={label} value={value} />)}
        <Text className="text-sm text-muted">{transferCopy.priorityFeeNote}</Text>
        {order.payment.tx_hash ? <Info label={transferCopy.originalTx} value={order.payment.tx_hash} /> : null}
      </> : <Text className="text-sm text-muted">{transferCopy.freeOrder}</Text>}
      {order.windows.map(window => <Text key={window.index} className="text-sm text-muted">{transferCopy.windowLine(window.index, window.committed_bytes, window.bytes + 68, window.decryption_proven)}</Text>)}
      {order.sha256 ? <Info label={transferCopy.sha256} value={order.sha256} /> : null}
    </Details>
  </Card>
}

function Feedback({ error, notice }: { error: string; notice: string }) {
  if (error) return <ErrorText error={error} />
  if (notice) return <View role="status"><IconLine icon={CircleCheck} tone="text-success" text={notice} /></View>
  return null
}
function IconLine({ icon, text, tone }: { icon: typeof ShieldCheck; text: string; tone?: string }) {
  return <View className="flex-row items-center gap-1.5"><Icon as={icon} className={cn('size-4', tone ?? 'text-muted')} /><Text className={cn('shrink text-sm', tone ?? 'text-muted')}>{text}</Text></View>
}
function Info({ label, value }: { label: string; value: string }) { return <View className="gap-1"><Text className="text-sm text-muted">{label}</Text><Text selectable className="text-sm">{value}</Text></View> }
function Toggle({ label, icon, checked, disabled, change }: { label: string; icon?: LucideIcon; checked: boolean; disabled: boolean; change(value: boolean): void }) {
  return <View className="min-h-11 flex-row items-center justify-between gap-3">
    <View className="min-w-0 flex-1 flex-row items-center gap-1.5"><Text className="shrink text-sm">{label}</Text>{icon ? <Icon as={icon} className="size-4 text-muted" /> : null}</View>
    <Switch accessibilityLabel={label} value={checked} disabled={disabled} onValueChange={change} />
  </View>
}
function InputField({ label, hint, value, disabled, onChange, peer, numeric }: { label: string; hint?: string; value: string; disabled: boolean; onChange(value: string): void; peer?: boolean; numeric?: boolean }) {
  return <View className="gap-2">
    <Text className="text-sm font-medium">{label}</Text>
    <Input accessibilityLabel={label} value={value} editable={!disabled} onChangeText={onChange} autoCapitalize="none" autoCorrect={false} maxLength={peer ? 64 : 78} keyboardType={numeric ? 'number-pad' : 'default'} className="font-mono" />
    {hint ? <Text className="text-sm text-muted">{hint}</Text> : null}
  </View>
}

/** The 64-character ID stays unseen; this copies it to send to whoever sends a file. */
function CopyConnectionId({ value }: { value: string }) {
  const { busy, copied, error, copy } = useClipboardAction(value)
  return <View className="gap-1"><Button variant="secondary" className="self-start" disabled={busy} onPress={() => void copy(value)}>
    <Icon as={copied ? Check : Copy} className={copied ? 'text-success' : undefined} /><Text>{copied ? '已复制' : '复制连接 ID'}</Text>
  </Button><ErrorText error={error} /></View>
}
