import { base64ToBytes, bytesToBase64, sha256Hex } from '../lib/byte-codec.ts'
import { formatByteSize as sizeLabel } from '../lib/byte-size.ts'
import { array, boolean, record, same, text, type Member } from '../lib/node.ts'
import type { DeliveryBudget, DeliveryDeadlines, DeliveryDraft, DeliveryEvidence, DeliveryMode, DeliveryOrder, DeliveryPayment, DeliveryPhase, DeliveryProvider, DeliveryStatus, PendingIntent, PaymentState, ReceivedFile } from './types.ts'

const maxAmount = (1n << 256n) - 1n
const protocolMaxBytes = 16 * 65_536
function member<const T extends string>(value: unknown, values: readonly T[]): T {
  const found = values.find(candidate => candidate === value)
  if (!found) throw new Error('文件传输状态无法识别，请先刷新，勿重复付款。')
  return found
}
function integer(value: unknown, max = Number.MAX_SAFE_INTEGER): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0 || value > max) throw new Error('文件传输的大小或编号无效。')
  return value
}
export function peer(value: unknown): string {
  if (typeof value !== 'string' || !/^[a-f0-9]{64}$/.test(value)) throw new Error('设备连接 ID 无效。填入 64 位小写 a-f 和数字 0-9。')
  return value
}
function address(value: unknown): string {
  if (typeof value !== 'string' || !/^0x[a-fA-F0-9]{40}$/.test(value)) throw new Error('订单的钱包或资产地址无效。')
  return value
}
function nullable<T>(value: unknown, parse: (input: unknown) => T): T | null { return value === null ? null : parse(value) }
export function amount(value: unknown): string {
  if (typeof value !== 'string' || !/^(0|[1-9][0-9]{0,77})$/.test(value) || BigInt(value) > maxAmount) throw new Error('金额须为代币最小单位的非负整数，不能带小数。')
  return value
}
export function fileName(value: unknown): string {
  const name = text(value, '文件名')
  if (name !== name.trim() || name === '.' || name === '..' || /[\\/:\u0000-\u001f\u007f]/.test(name) || new TextEncoder().encode(name).length > 128) throw new Error('文件名须为 1 至 128 字节，不能包含路径或控制字符。')
  return name
}
export function intentId(value: unknown): string {
  if (typeof value !== 'string' || !/^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/.test(value)) throw new Error('付款编号无效。')
  return value
}
export function parseStatus(value: unknown): DeliveryStatus {
  const v = record(value), wallet = record(v.wallet)
  const state = member(wallet.state, ['absent', 'locked', 'unlocked', 'unavailable'])
  const receiving = v.receiver_key === null ? null : record(v.receiver_key)
  if ((state === 'absent' || state === 'unavailable') && wallet.address !== null) throw new Error('未创建或不可用的钱包不能带地址。')
  return {
    enabled: boolean(v.enabled), charity_enabled: boolean(v.charity_enabled), paid_enabled: boolean(v.paid_enabled),
    node_peer: peer(v.node_peer), wallet: state === 'absent' ? { state, address: null } : state === 'unavailable' ? { state, address: null, reason: text(wallet.reason) } : { state, address: address(wallet.address) },
    max_file_bytes: integer(v.max_file_bytes, protocolMaxBytes),
    receiver_key: receiving ? { key_id: peer(receiving.key_id), serial: integer(receiving.serial), public_key: peer(receiving.public_key) } : null,
  }
}
function payment(value: unknown): DeliveryPayment {
  const v = record(value)
  const settlement = v.settlement === null ? null : record(v.settlement)
  const publication = settlement?.publication === null || settlement === null ? null : record(settlement.publication)
  const result: DeliveryPayment = {
    state: member(v.state, ['free', 'prepared', 'confirmed', 'earned', 'withdrawn', 'refunded', 'unknown', 'failed']),
    chain_id: nullable(v.chain_id, amount), asset: nullable(v.asset, address), payer: nullable(v.payer, address), provider_wallet: nullable(v.provider_wallet, address),
    delivery_fee: amount(v.delivery_fee), reservation_fee: amount(v.reservation_fee), priority_fee: amount(v.priority_fee), total: amount(v.total), gas_cap: amount(v.gas_cap),
    earned: amount(v.earned), withdrawn: amount(v.withdrawn), refunded: amount(v.refunded),
    budget_id: nullable(v.budget_id, peer),
    settlement: settlement ? { earned: amount(settlement.earned), withdrawn: amount(settlement.withdrawn), refunded: amount(settlement.refunded),
      publication: publication ? { state: member(publication.state, ['private_ready', 'disclosed_outstanding', 'final_earned', 'final_settled', 'expired_unrevealed']), total_amount: amount(publication.total_amount),
        economic_cutoff: integer(publication.economic_cutoff), availability_risk: nullable(publication.availability_risk, text) } : null } : null,
    tx_hash: nullable(v.tx_hash, value => {
      const hash = text(value)
      if (!/^0x[a-fA-F0-9]{64}$/.test(hash)) throw new Error('交易摘要无效。')
      return hash
    }),
  }
  if (BigInt(result.delivery_fee) + BigInt(result.reservation_fee) + BigInt(result.priority_fee) !== BigInt(result.total)
    || BigInt(result.withdrawn) > BigInt(result.earned) || BigInt(result.earned) + BigInt(result.refunded) > BigInt(result.total)) throw new Error('订单金额对不上，已暂停付款。')
  if (result.settlement && BigInt(result.settlement.withdrawn) > BigInt(result.settlement.earned)) throw new Error('预算提款超过已赚取金额。')
  return result
}
export function parseBudgets(value: unknown): DeliveryBudget[] {
  const rows = array(record(value).budgets)
  if (rows.length > 128) throw new Error('预算列表超过设备上限。')
  const budgets = rows.map(item => {
    const b = record(item)
    const budget: DeliveryBudget = { budget_id: peer(b.budget_id), payer: address(b.payer), payee: address(b.payee), provider_peer: peer(b.provider_peer), asset: address(b.asset),
      deposit: amount(b.deposit), free: amount(b.free), locked: amount(b.locked), earned: amount(b.earned), withdrawn: amount(b.withdrawn), refunded: amount(b.refunded),
      state: member(b.state, ['open', 'closing', 'closed']), gas_cap: amount(b.gas_cap),
      ready_windows: array(b.ready_windows).map(item => { const window = record(item); return { order_id: peer(window.order_id), index: integer(window.index, 1) } }) }
    if (BigInt(budget.free) + BigInt(budget.locked) + BigInt(budget.earned) + BigInt(budget.refunded) !== BigInt(budget.deposit)
      || BigInt(budget.withdrawn) > BigInt(budget.earned) || budget.payer.toLowerCase() === budget.payee.toLowerCase()) throw new Error('预算账目或固定收付款人对不上。')
    if (budget.ready_windows.length > 256 || new Set(budget.ready_windows.map(window => `${window.order_id}:${window.index}`)).size !== budget.ready_windows.length) throw new Error('待结算文件片段重复或超过设备容量。')
    return budget
  })
  if (new Set(budgets.map(b => b.budget_id)).size !== budgets.length) throw new Error('预算列表包含重复记录。')
  return budgets
}
function deadlines(value: unknown): DeliveryDeadlines | null {
  if (value === null) return null
  const v = record(value)
  return { quote_expires_at: integer(v.quote_expires_at, 8_640_000_000_000), hold_deadline: integer(v.hold_deadline, 8_640_000_000_000), key_deadline: integer(v.key_deadline, 8_640_000_000_000), open_deadline: integer(v.open_deadline, 8_640_000_000_000), retain_until: integer(v.retain_until, 8_640_000_000_000), priority_deadline: integer(v.priority_deadline, 8_640_000_000_000) }
}
export function parseOrder(value: unknown): DeliveryOrder {
  const v = record(value)
  const windows = array(v.windows)
  if (windows.length > 16) throw new Error('订单分段数超过上限。')
  const order: DeliveryOrder = {
    order_id: peer(v.order_id), intent_id: intentId(v.intent_id), role: member(v.role, ['sender', 'receiver', 'provider']), mode: member(v.mode, ['charity', 'paid']), acceptance: member(v.acceptance, ['recoverable']),
    source_peer: peer(v.source_peer), receiver_peer: peer(v.receiver_peer), provider_peer: peer(v.provider_peer), name: nullable(v.name, fileName), bytes: integer(v.bytes, protocolMaxBytes), sha256: nullable(v.sha256, peer),
    phase: member(v.phase, ['prepared', 'funding_pending', 'proving', 'funded', 'transferring', 'cipher_held', 'key_published', 'recoverable', 'paid', 'partial', 'refunded', 'reconciling', 'key_unavailable', 'failed']),
    evidence: member(v.evidence, ['none', 'charity_receipt', 'ciphertext_held', 'recoverable', 'decryption_proven']), payment: payment(v.payment), deadlines: deadlines(v.deadlines),
    windows: windows.map((item, index) => {
      const w = record(item), bytes = integer(w.bytes, 65_536)
      if (integer(w.index, 15) !== index) throw new Error('订单分段不连续。')
      return { index, bytes, committed_bytes: integer(w.committed_bytes, bytes + 68), state: member(w.state, ['pending', 'stored', 'held', 'key_published', 'earned', 'refunded']), decryption_proven: boolean(w.decryption_proven) }
    }),
    created_at_ms: integer(v.created_at_ms), updated_at_ms: integer(v.updated_at_ms), error: nullable(v.error, text),
  }
  if (order.mode === 'charity') {
    const p = order.payment
    if (p.state !== 'free' || [p.delivery_fee, p.reservation_fee, p.priority_fee, p.total, p.gas_cap, p.earned, p.withdrawn, p.refunded].some(value => value !== '0')
      || [p.chain_id, p.asset, p.payer, p.provider_wallet, p.tx_hash, p.budget_id, p.settlement].some(value => value !== null)
      || !['none', 'charity_receipt'].includes(order.evidence) || order.windows.some(window => window.decryption_proven)) throw new Error('免费订单不能带付款或付款条件。')
  } else if (order.payment.state === 'free' || order.payment.chain_id === null || order.payment.asset === null || order.payment.payer === null || order.payment.provider_wallet === null || order.payment.budget_id === null) throw new Error('受保护订单需要固定预付预算，只支持可恢复验收。')
  if (order.mode === 'paid') {
    const d = order.deadlines
    if (!d || d.quote_expires_at === 0 || d.quote_expires_at > d.hold_deadline || d.hold_deadline >= d.key_deadline || d.key_deadline > d.open_deadline || d.open_deadline > d.retain_until
      || d.priority_deadline <= d.quote_expires_at || d.priority_deadline > d.key_deadline) throw new Error('订单的报价、交付或时效截止对不上，已暂停付款。')
  }
  if (order.role === 'provider' && (order.name !== null || order.sha256 !== null)) throw new Error('服务商视图不能包含明文文件信息。')
  return order
}
export function parseOrders(value: unknown): DeliveryOrder[] {
  const rows = array(record(value).orders)
  if (rows.length > 1024) throw new Error('订单列表过大。')
  const orders = rows.map(parseOrder)
  if (new Set(orders.map(order => order.order_id)).size !== orders.length) throw new Error('订单列表包含重复记录。')
  return orders
}

type DeliveryIdentity = Partial<Pick<DeliveryOrder, 'order_id' | 'intent_id' | 'role' | 'source_peer'>>

/** The identity facts that a response must preserve for a request about one order. */
export function bindOrderIdentity(order: DeliveryOrder, expected: DeliveryIdentity, message = '传输响应不属于原订单或当前来源设备。'): DeliveryOrder {
  if (expected.order_id !== undefined && order.order_id !== expected.order_id
    || expected.intent_id !== undefined && order.intent_id !== expected.intent_id
    || expected.role !== undefined && order.role !== expected.role
    || expected.source_peer !== undefined && order.source_peer !== expected.source_peer) throw new Error(message)
  return order
}

/** Intent lookup has no order ID before the lookup, but still has its sender binding. */
export function bindIntentIdentity(order: DeliveryOrder, expectedIntentId: string, sourcePeer: string): DeliveryOrder {
  return bindOrderIdentity(order, { intent_id: expectedIntentId, role: 'sender', source_peer: sourcePeer }, '查询结果不属于原来那次发送。')
}

/**
 * Fixed delivery terms shared by every response for one order. Phase, evidence,
 * window state and payment accounting are deliberately excluded: those are the
 * values an accept/confirm/reconcile response is allowed to advance.
 */
export function authorization(order: DeliveryOrder) {
  const p = order.payment
  return {
    order_id: order.order_id,
    intent_id: order.intent_id,
    role: order.role,
    mode: order.mode,
    acceptance: order.acceptance,
    source_peer: order.source_peer,
    receiver_peer: order.receiver_peer,
    provider_peer: order.provider_peer,
    name: order.name,
    bytes: order.bytes,
    sha256: order.sha256,
    deadlines: order.deadlines,
    windows: order.windows.map(window => ({ index: window.index, bytes: window.bytes })),
    payment: {
      chain_id: p.chain_id,
      asset: p.asset,
      payer: p.payer,
      provider_wallet: p.provider_wallet,
      delivery_fee: p.delivery_fee,
      reservation_fee: p.reservation_fee,
      priority_fee: p.priority_fee,
      total: p.total,
      gas_cap: p.gas_cap,
      budget_id: p.budget_id,
    },
  }
}

type AuthorizationPolicy = 'exact' | 'receiver_metadata'

/** Parse and bind one mutating/reconciling response to its original request. */
export function parseExpectedOrder(value: unknown, expected: DeliveryOrder, policy: AuthorizationPolicy = 'exact'): DeliveryOrder {
  const order = bindOrderIdentity(parseOrder(value), expected)
  assertAuthorization(order, expected, '传输响应修改了原订单的固定条款，请先查询原订单。', policy)
  return order
}

/** A generic get has only the requested order ID available to bind. */
export function parseExpectedOrderId(value: unknown, expectedOrderId: string): DeliveryOrder {
  const order = parseOrder(value)
  if (order.order_id !== expectedOrderId) throw new Error('查询结果不属于请求的订单。')
  return order
}

/** Parse a batch response and require every requested order exactly once. */
export function parseExpectedOrders(value: unknown, expected: readonly DeliveryOrder[]): DeliveryOrder[] {
  const orders = parseOrders(value)
  if (orders.length !== expected.length) throw new Error('传输批次没有返回全部原订单。')
  const expectedById = new Map(expected.map(order => [order.order_id, order]))
  if (expectedById.size !== expected.length) throw new Error('请求批次包含重复订单。')
  for (const order of orders) {
    const original = expectedById.get(order.order_id)
    if (!original) throw new Error('传输批次返回了无关订单。')
    bindOrderIdentity(order, original)
    assertAuthorization(order, original, '传输批次修改了原订单的固定条款，请先查询原订单。')
  }
  return orders
}

function assertAuthorization(actual: DeliveryOrder, expected: DeliveryOrder, message: string, policy: AuthorizationPolicy = 'exact'): void {
  const actualFixed = authorization(actual), expectedFixed = authorization(expected)
  if (policy === 'receiver_metadata' && expected.role === 'receiver' && expected.name === null && expected.sha256 === null) {
    const actualHasName = actual.name !== null, actualHasSha256 = actual.sha256 !== null
    if (actualHasName !== actualHasSha256) throw new Error(message)
    if (actualHasName) {
      // The executor writes the recovered name and digest together. Compare all
      // other fixed terms exactly while allowing this one documented enrichment.
      actualFixed.name = null
      actualFixed.sha256 = null
    }
  }
  if (!same(actualFixed, expectedFixed)) throw new Error(message)
}
export function parseReceived(value: unknown, limit: number): ReceivedFile {
  const v = record(value)
  if (typeof v.content_base64 !== 'string') throw new Error('文件内容缺失。')
  const content = v.content_base64
  if (content.length > 4 * Math.ceil(limit / 3)) throw new Error('取回文件超过当前设备上限。')
  return { name: fileName(v.name), content_base64: content, sha256: peer(v.sha256), bytes: integer(v.bytes, limit) }
}
export function fromBase64(value: string): Uint8Array {
  if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value)) throw new Error('文件编码无效。')
  const bytes = base64ToBytes(value)
  if (bytesToBase64(bytes) !== value) throw new Error('文件编码不是规范格式。')
  return bytes
}
export async function checkedFile(file: ReceivedFile, order: DeliveryOrder): Promise<Uint8Array> {
  const bytes = fromBase64(file.content_base64)
  if (bytes.length !== file.bytes || file.bytes !== order.bytes || order.name !== null && file.name !== order.name || order.sha256 !== null && file.sha256 !== order.sha256 || await sha256Hex(bytes) !== file.sha256) throw new Error('文件摘要、名称或大小与订单不一致，未保存。')
  return bytes
}
export function parsePending(value: unknown): PendingIntent {
  const v = record(value)
  return { intent_id: intentId(v.intent_id), fingerprint: peer(v.fingerprint) }
}
/** What gets sent: without 实验功能 only free delivery, since paid runs on a test chain. */
export const draftFor = (draft: DeliveryDraft, experiments: boolean): DeliveryDraft => experiments ? draft : { ...draft, mode: 'charity' }
export function canRestart(order: DeliveryOrder): boolean {
  if (order.role !== 'sender') return false
  if (order.mode === 'charity') return order.phase === 'recoverable' && order.evidence === 'charity_receipt' && order.windows.length > 0
    && order.windows.every(window => ['held', 'key_published', 'earned'].includes(window.state))
  return order.phase === 'paid' && ['earned', 'withdrawn', 'confirmed'].includes(order.payment.state) && order.windows.length > 0 && order.windows.every(window => window.state === 'earned')
    || order.phase === 'refunded' && order.payment.state === 'refunded' && order.payment.refunded === order.payment.total
}
export function walletNotice(wallet: DeliveryStatus['wallet']): string {
  switch (wallet.state) {
    case 'absent': return '未创建钱包。免费传输仍可使用。'
    case 'locked': return '钱包已锁定。订单仍可查看，付款需在发送设备本机解锁。'
    case 'unlocked': return '钱包已在本机解锁。每笔付款仍需单独确认。'
    case 'unavailable': return '钱包暂不可用。请在发送设备本机检查，从独立钱包备份恢复后重启。免费传输和订单查看仍可使用。'
  }
}

const phaseLabels: Record<DeliveryPhase, string> = {
  prepared: '待确认', funding_pending: '正在分配预算', proving: '正在确认付款条件', funded: '预算已占用', transferring: '传输中', cipher_held: '文件已收到，等待批次解锁', key_published: '正在解锁',
  recoverable: '已送达', paid: '已完成', partial: '部分完成', refunded: '已退款', reconciling: '正在确认付款结果', key_unavailable: '暂时打不开', failed: '未完成',
}
export const evidenceLabels: Record<DeliveryEvidence, string> = { none: '还没送达', charity_receipt: '对方已收到', ciphertext_held: '对方已收到，还没解锁', recoverable: '对方可以打开', decryption_proven: '对方已打开' }
const paymentLabels: Record<PaymentState, string> = {
  free: '免费', prepared: '预算待分配', confirmed: '预算已分配', earned: '服务费已赚取', withdrawn: '预算费用已提取', refunded: '款已退回', unknown: '付款结果未知', failed: '付款失败',
}
function settlementUncertain(order: DeliveryOrder): boolean {
  return order.payment.state === 'unknown' || order.payment.state === 'failed' || order.phase === 'reconciling' || order.phase === 'failed'
}
export function settlementAmountsLabel(order: DeliveryOrder, scope: 'order' | 'budget'): string {
  if (scope === 'order') return settlementUncertain(order) ? '本单上次记录（赚取 / 退款，当前待确认）' : '本单已赚取 / 已退款'
  return settlementUncertain(order) ? '预算上次记录（赚取 / 提款 / 退款，到账待确认）' : '预算累计赚取 / 提款 / 退款'
}
export function publicationLabel(order: DeliveryOrder): string {
  if (settlementUncertain(order)) return '批次状态待确认，请检查原交易'
  const publication = order.payment.settlement?.publication
  if (!publication) {
    if (BigInt(order.payment.earned) > 0n) return '本单费用已赚取'
    if (BigInt(order.payment.refunded) > 0n) return '本单费用已退款'
    return '等待中转设备结算已就绪批次'
  }
  switch (publication.state) {
    case 'private_ready': return '恢复材料仍私密'
    case 'disclosed_outstanding': return '恢复材料可能已公开，正在确认收入'
    case 'final_earned': return '本批约定费用已赚取'
    case 'final_settled': return '本批款项已赚取或退款，恢复材料可能已公开'
    case 'expired_unrevealed': return '已过期，尚未公开恢复材料'
  }
}
export function canRead(order: DeliveryOrder): boolean {
  return order.mode === 'charity' && order.role === 'sender'
    || order.role === 'receiver' && (order.evidence === 'charity_receipt' || order.evidence === 'recoverable' || order.evidence === 'decryption_proven')
}
export function needsRefresh(order: DeliveryOrder): boolean {
  return !['prepared', 'paid', 'refunded', 'failed', 'key_unavailable'].includes(order.phase) || order.payment.state === 'unknown'
}
export function deadlineRows(order: DeliveryOrder): Array<[string, string]> {
  const d = order.deadlines
  if (order.mode !== 'paid' || !d) return []
  const rows: Array<[string, number]> = [
    ['报价确认截止', d.quote_expires_at], ['时效优先费截止', d.priority_deadline],
    ['交付结算硬截止', d.key_deadline],
    ['对方收到文件截止', d.hold_deadline], ['密钥包发布截止', d.key_deadline], ['保留义务截止', d.retain_until],
  ]
  return rows.map(([label, seconds]) => [label, new Date(seconds * 1000).toLocaleString(undefined, { timeZoneName: 'short' })])
}

/** Where a file can go without pasting an ID: my other computers, since a Node is what receives. */
export const receiverChoices = (members: readonly Member[], self: string): Member[] => members.filter(item => item.kind === 'node' && item.device_id !== self)
/** Devices that announce they relay deliveries; one whose record does not read right is left out, not the list. */
export function parseProviders(value: unknown): DeliveryProvider[] {
  return array(record(value).providers).flatMap((item): DeliveryProvider[] => {
    try {
      const v = record(item), offer = v.offer === null ? null : record(v.offer), settlement = offer && record(offer.settlement)
      return [{ device_id: peer(v.device_id), paid: boolean(v.paid), last_seen_ms: integer(v.last_seen_ms),
        offer: offer && settlement && { settlement: { chain_id: integer(settlement.chain_id), escrow: text(settlement.escrow), asset: text(settlement.asset) }, price: amount(offer.price) } }]
    } catch { return [] }
  })
}
/** Paid delivery offers only providers that quote a price; free delivery any of them. */
export const providerChoices = (providers: readonly DeliveryProvider[], mode: DeliveryMode): DeliveryProvider[] => mode === 'paid' ? providers.filter(item => item.paid && item.offer) : [...providers]

export const modeOptions: Array<{ value: DeliveryMode; label: string }> = [{ value: 'charity', label: '免费传输' }, { value: 'paid', label: '付费传输' }]

export { sizeLabel }
export function orderTitle(order: DeliveryOrder): string {
  if (order.name) return order.name
  return order.role === 'provider' ? '代为转发的文件' : '待接收的文件'
}
/** One line under a transfer record: 免费 · 48 KB · 已送达. */
export function orderSummary(order: DeliveryOrder): string {
  return `${order.mode === 'charity' ? '免费' : '付费'} · ${sizeLabel(order.bytes)} · ${phaseLabels[order.phase]}`
}
export function orderStatus(order: DeliveryOrder): string {
  return order.mode === 'paid' ? `${phaseLabels[order.phase]} · ${paymentLabels[order.payment.state]}` : phaseLabels[order.phase]
}
export function orderHeading(order: DeliveryOrder): string {
  return order.role === 'sender' && order.phase === 'prepared' ? '确认发送' : '传输详情'
}
/** What this device can do with a transfer now; a file is saved only after the send is confirmed. */
export function orderActions(order: DeliveryOrder) {
  return {
    confirm: order.role === 'sender' && order.phase === 'prepared',
    accept: order.role === 'receiver' && !canRead(order) && order.phase !== 'refunded' && order.phase !== 'failed',
    save: canRead(order) && order.phase !== 'prepared',
  }
}
export function receivingBatches(orders: readonly DeliveryOrder[]): Array<[string, DeliveryOrder[]]> {
  const batches = new Map<string, DeliveryOrder[]>()
  for (const order of orders) {
    const id = order.payment.budget_id
    if (order.role !== 'receiver' || order.mode !== 'paid' || !id || !orderActions(order).accept) continue
    const batch = batches.get(id) ?? []
    batch.push(order)
    batches.set(id, batch)
  }
  return [...batches].filter(([, batch]) => batch.length === 2 && batch.every(order => order.windows.length === 1))
}
export const transferCopy = {
  offline: '重新连接后可查看传输记录，不会重复付款。',
  loading: '正在读取传输设置。',
  off: '打开后可以加密收发文件',
  adminOnly: '只有管理设备能更改设置和发送',
  free: '全程加密 · 免费',
  connectionId: '连接 ID · 收文件时发给对方',
  charity: '免费传输',
  paid: '受保护付费传输',
  sendTo: '发给',
  pickDevice: '选一台设备',
  otherDevice: '发给别人的设备',
  receiver: '接收方的连接 ID',
  provider: '中转设备的连接 ID',
  providers: '可选的中转设备',
  providerHint: '只经手加密后的文件，不会加入你的设备',
  noRecords: '还没有传输记录',
  serviceCap: '服务费上限',
  gasCap: '预算累计链费上限',
  serviceTotal: '服务费合计',
  units: '金额按测试代币和测试链原生币的最小单位计。',
  protected: '文件全程加密。发送前会不可撤销地占用预算。接收设备完成文件完整性检查后，中转设备按批次解锁文件并赚取费用，发送设备无需再次确认。可恢复不表示真人已读。',
  walletFirst: '先在发送设备本机创建或解锁钱包，再刷新。',
  unknownPayment: '付款结果还没确定。点“检查进度”会查询原来那笔，不会重复付款。',
  walletDetails: '钱包的创建、解锁和备份通过本机命令行完成。个人恢复文件不包含钱包和订单解密密钥。',
  prepareDetails: '下一步会把文件交给当前连接的可信设备加密，还不付款。同一文件和条款不会重复发送。原订单完成后，选择相同文件和条款，点“作为新订单再次发送”才会另建一笔。',
  prepare: (mode: DeliveryMode) => mode === 'paid' ? '查看费用' : '下一步',
  confirm: (mode: DeliveryMode) => mode === 'paid' ? '确认并分配预算' : '确认发送',
  /** Two-order paid batch. Do not merge into `confirm`. */
  confirmBatchBudget: '确认这两笔并同批分配预算',
  maxSize: (bytes: number) => `最大 ${sizeLabel(bytes, { rounding: 'floor' })}`,
  tooLarge: (bytes: number) => `文件超过 ${sizeLabel(bytes, { rounding: 'floor' })}，换一个小点的`,
  enable: '启用文件传输',
  settings: '传输设置',
  sendHeading: '发送文件',
  records: '传输记录',
  acceptFile: '接收文件',
  /** Two-order receive. Do not merge into `acceptFile`. */
  acceptBoth: '同时接收这两份文件',
  saveFile: '保存文件',
  checkProgress: '检查进度',
  mode: '传输方式',
  file: '文件',
  budget: '预付预算',
  order: '订单',
  intent: '付款意图',
  sourceDevice: '发送设备',
  receiverDevice: '接收设备',
  providerDevice: '中转设备',
  acceptance: '验收条件',
  paidAcceptance: '完整密文持有证明与正确密钥包可取后结算',
  charityReceipt: '公益收据',
  chainId: '测试链 ID',
  asset: '测试资产合约',
  payerWallet: '付款钱包',
  providerWallet: '固定收款钱包',
  deliveryFee: '传输费',
  reservationFee: '暂存预留费',
  priorityFee: '时效优先费',
  batchEarn: '本批目标赚取金额',
  batchCutoff: '本批完整金额截止',
  sha256: '原文件 SHA-256',
  deviceWallet: '设备钱包',
  receiverKeyId: '当前接收密钥 ID',
  receiverKeySerial: '当前接收密钥序号',
  batchStatus: '批次状态',
  freeAllocated: '可分配 / 已占用',
  pendingWindows: '已收到待结算的文件片段',
  originalTx: '原交易',
  earnedWithdrawnRefunded: '累计赚取 / 提款 / 退款',
  resendAsNew: '作为新订单再次发送',
  priorityFeeNote: '时效优先费只有在其截止前完成整单才赚取。过了时效截止，仍可在结算硬截止前完成交付。暂存费支付容量预留，不代表持续存储证明。',
  freeOrder: '本订单免费，不调用钱包或链上付款。',
  evidenceNote: (evidence: DeliveryEvidence) => `${evidenceLabels[evidence]}。交付确认不表示真人已阅读。`,
  windowLine: (index: number, committed: number, total: number, proven: boolean) =>
    `窗口 ${index + 1} · 密文已落盘 ${committed} / ${total} 字节${proven ? ' · 已证明解密' : ''}`,
} as const
