import { type MembershipView, type ProviderId } from "../lib/node.ts"
import type { LiveProgress } from "../lib/progress.ts"
import { confirmReason } from "./model.ts"
import type { AgentLane, ConfirmReason, ContextProjection, MemoryEntry, NodeInfo, QueueHoldReason, ResolvedModel, SessionHandoff, SubagentTool, SubagentUsage, WorkCard, WorkRecord } from "./types.ts"
import { isJobState, type JobState } from "./types.ts"

export const subagentToolLabels = { command: '执行命令', file_change: '修改文件', web_search: '检索网页', tool: '调用工具' } satisfies Record<SubagentTool['kind'], string>
export function subagentUsageLabel(usage: SubagentUsage | null): string {
  return `输入 ${usage?.input_tokens ?? '未知'} · 输出 ${usage?.output_tokens ?? '未知'} · 缓存写入 ${usage?.cache_creation_input_tokens ?? '未知'} · 缓存读取 ${usage?.cache_read_input_tokens ?? '未知'} token`
}

export const contextStages = {
  compiled: { label: '已编译', detail: '内容已准备，尚未确认 AI 开始执行。', tone: 'info' },
  started: { label: '已发送', detail: 'AI 已确认开始这一轮。', tone: 'info' },
  completed: { label: '本轮完成', detail: '本轮已结束，共享记录仍会保留。', tone: 'success' },
  failed: { label: '本轮失败', detail: '执行失败，已保存的聊天记录仍会保留。', tone: 'danger' },
  cancelled: { label: '已取消', detail: '本轮已取消，不代表此前的内容未发送。', tone: 'neutral' },
  interrupted: { label: '已中断', detail: '本轮已中断，已保存的聊天记录仍会保留。', tone: 'warning' },
  unknown: { label: '结果未知', detail: '先查明执行结果，请勿直接重试。', tone: 'warning' },
} satisfies Record<ContextProjection['stage'], { label: string; detail: string; tone: 'info' | 'success' | 'danger' | 'neutral' | 'warning' }>

export const contextInvalidation = (reason: string) => reason === 'conversation_owner_changed' ? '负责设备已变化' : reason === 'stable_prompt_changed' ? 'Bot 配置已变化' : reason === 'provider_changed' ? 'AI 产品已切换' : reason === 'runtime_configuration_changed' ? 'AI 运行环境已变化' : '原会话已失效'
/** Round invalidation follow-up. Do not merge the session-generation line: web is stage then provider, mobile is provider then stage. */
export function contextGenerationInvalidated(reason: string): string {
  return `${contextInvalidation(reason)}，本代次使用新的上下文。`
}
export function contextBytesLine(stable: number, dynamic: number): string {
  return `稳定内容 ${stable} 字节 · 本轮内容 ${dynamic} 字节`
}
export function contextStableFingerprintLine(fingerprint: string): string {
  return `稳定指纹 ${fingerprint}`
}
export function contextDynamicFingerprintLine(fingerprint: string): string {
  return `本轮指纹 ${fingerprint}`
}
export function nativeSessionObservation(status: ContextProjection['session_status']) {
  if (!status) return { label: '状态未知', detail: '当前续接状态未知。' }
  if (status.pending_generation) return { label: '下轮重建', detail: '配置从下一轮生效，当前回合继续使用原配置。' }
  return status.resumable
    ? { label: '可尝试续接', detail: '本机保留续接缓存，继续执行时仍需确认。' }
    : { label: '需要重建', detail: '下次执行需要建立会话。' }
}
export const contextCoverageLabels: Record<string, string> = {
  messages_omitted: '消息', works_omitted: '工作', dispatches_omitted: '派发', questions_omitted: '问题',
  attachments_omitted: '附件', memory_omitted: '记忆', checkpoint_omitted: '历史检查点', handoff_omitted: '交接摘要', pending_checks_omitted: '结果待确认',
}

export function triageBudgetUsageLine(budget: { used: number; limit: number }): string {
  return `分诊今日已用 ${budget.used} / ${budget.limit} 次`
}

export function triageBudgetResetLine(budget: { paused_reason: string | null; retry_at_ms: number }): string {
  const when = new Date(budget.retry_at_ms).toLocaleString("zh-CN")
  return budget.paused_reason ? `今日额度已用完，分诊暂停，${when}后恢复。` : `额度重置时间：${when}。`
}

export function triageEventQueueLine(status: { pending_events: number; inflight_events: number; unknown_events: number }): string {
  return `待审阅 ${status.pending_events} · 审阅中 ${status.inflight_events} · 待确认 ${status.unknown_events}`
}

export const triageUnknownEventsNote = "结果待确认的事件不会自动重试。"
export const contextIndexLabels: Record<string, string> = { skills: 'Skill', schedules: '定时任务', memory: '记忆索引', sessions: '外部会话', sent: '发出的消息', bots: 'Bot' }
const memoryOrigins: Record<NonNullable<MemoryEntry['metadata']>['origin'], string> = { agent: 'Bot 记录', user: '你记录' }
/** Memory list, conflict, and save-button copy shared by the web panel and the phone. */
export const memoryControlCopy = {
  resolving: '正在查明结果…',
  save: '保存记忆',
  protected: '由你维护，受保护',
  botUpdatable: 'Bot 可更新',
  essential: '优先带入上下文',
  onDemand: '按需读取',
  edit: '编辑记忆',
  takeOver: '编辑并接管',
  ownerObservation: '待提交和提交冲突来自负责设备最近的观察。Bot 待提交记忆只在本轮成功后保存。由你维护的记忆始终受保护。省略的记忆仍可按需读取。',
  /** Memory editor limit. Do not merge into `memoryPreferenceCopy.note`. */
  editLimit: '最多 500 个字符。保存后由你维护，Bot 不会自动覆盖或恢复已删除的记忆。',
  deleteWarning: '删除后 Bot 不会自动恢复这条记忆。',
  /** Button that starts a new memory draft. Do not merge into `edit` or `essential`. */
  add: '新增记忆',
  /** Button that opens the delete confirm. Do not merge into `confirmDelete`. */
  delete: '删除记忆',
  confirmDelete: '确认删除记忆',
  keep: '保留记忆',
  /** Memory editor cancel. Do not merge into `memoryPreferenceCopy.cancel`. */
  cancel: '取消编辑',
  field: '记忆内容',
  /** Memory-editor unknown-result suffix. Do not merge into `memoryPreferenceCopy.draftKept` (查明 vs 查询). */
  draftKept: '草稿已保留，重试会先查明原操作结果。',
  syncConflictNote: '同步冲突记录共享历史中的其他分支，不代表未保存草稿或本轮待办。',
  noSyncConflicts: '当前入口未发现同步冲突',
  syncConflictCap: '仅显示前 50 项同步冲突',
  versionLabel: '记忆版本',
} as const
/** Preference-card copy. Do not merge `save` into `memoryControlCopy.save`, or `missing` into `memoryMissingCopy`. */
const memoryPreferenceMissing = '已删除或尚无记录'
export const memoryPreferenceCopy = {
  correct: '查看或更正偏好',
  confirmTitle: (name: string) => `确认给 ${name} 的偏好`,
  field: '偏好内容',
  note: '只保存你在这里确认的偏好。引用、转贴和附件不会自动成为记忆。最多 500 个字符，保存后由你维护。',
  missing: memoryPreferenceMissing,
  currentVersion: (text: string | null | undefined) => `当前版本：${text ?? memoryPreferenceMissing}`,
  switched: '连接已切换，草稿仍在。取消后从原消息重新预览。',
  save: '确认保存偏好',
  cancel: '取消编辑',
  draftKept: '草稿已保留，重试会先查询原操作结果。',
} as const
export function memorySavedLabel(count: number): string {
  return `查看已保存记忆 · ${count}`
}
export function memoryConflictCountLabel(count: number): string {
  return `查看记忆冲突 · ${count}`
}
export function memorySyncConflictCountLabel(count: number, hasMore: boolean): string {
  return `查看同步冲突 · ${count}${hasMore ? '+' : ''}`
}
export function openBackgroundWorkLabel(count: number): string {
  return `${count} 项后台工作未结束`
}
export function remoteMemoryConflictLabel(count: number): string {
  return `负责设备的记忆冲突 · ${count}`
}
export function memoryEntryMetaLine(entry: Pick<NonNullable<MemoryEntry['metadata']>, 'origin' | 'user_controlled' | 'essential'>): string {
  return `${memoryOrigins[entry.origin]} · ${entry.user_controlled ? memoryControlCopy.protected : memoryControlCopy.botUpdatable} · ${entry.essential ? memoryControlCopy.essential : memoryControlCopy.onDemand}`
}
export function memoryVersionLine(entry: Pick<NonNullable<MemoryEntry['metadata']>, 'epoch' | 'control_revision' | 'revision'>): string {
  return `数据版本 ${entry.epoch} · 维护版本 ${entry.control_revision} · ${entry.revision}`
}
export function memorySourceEventLine(hash: string): string {
  return `来源事件 ${hash}`
}
export const contextCopy = {
  nativeSession: 'Bot 自身会话',
  roundDetails: '本轮上下文详情',
  backgroundWorkUnprovided: '后台工作状态未提供',
  botIdentity: 'Bot 身份',
  roundSources: '本轮来源和补充归属',
  roundScope: (name: string) => `当前范围为 ${name} 的主聊天。任务、频道与例行任务使用各自的执行上下文。`,
  syncedCiteNote: '已同步的消息和持久记忆，只有进入本轮来源记录才显示为引用。',
  unknownTarget: '目标状态未知，显示最近的上下文记录。',
  compileMissing: '本轮编译与省略记录尚未提供。',
  otherContent: '其他内容',
  otherIndex: '其他索引',
  questionsAndChecks: '问题和检查',
  responsibleDevice: '负责设备',
  /** Section heading. Do not merge into `backgroundWorkUnprovided` or `openBackgroundWorkLabel`. */
  backgroundWork: '后台工作',
  searchLoadedHistory: '搜索这个 Bot 已加载的历史',
  searchPlaceholder: '输入关键词',
  loadedMainMessages: (name: string, count: number) => `范围为 ${name} 当前已加载的 ${count} 条主聊天消息。`,
  /** Round heading. Do not merge into `roundDetails`. */
  roundHeading: '本轮上下文',
  waitingAnswer: '等待回答',
  /** Short status label. Do not merge into `workCopy.unknownRecent` or `recentRecordsNotice`. */
  statusUnknown: '当前状态未知',
} as const
export const collaborationCopy = {
  externalSessions: 'Bot 关注的外部会话',
  botMessages: 'Bot 协作消息',
  backgroundHistory: (count: number) => `后台工作历史 · ${count}`,
  sentOnly: '这里只记录了发出的消息，对方是否收到或回复尚不清楚。',
  unrecordedProject: '未记录项目',
  /** Status-order disclaimer. Do not merge into `backgroundWorkUnprovided`. */
  recentStatusNote: '显示最近状态，不代表实际执行顺序。其他设备可能只显示近期部分记录。',
  otherBotOmitted: (count: number) => `另有 ${count} 条发往其他 Bot 的消息未列出：较早的，或不确定由当前主聊天发出。`,
  /** External-session pill. Do not merge into `botCopy.quietContact`. */
  muted: '已静音',
  watching: '关注中',
} as const
/** Channel list chrome. Do not merge into `新频道` / `频道设置` in mobile `workspace.tsx`. */
export const channelCopy = {
  manage: '管理频道',
  view: '查看频道',
} as const
export const memoryConflictLabel = (reason: string) => reason === 'user_controlled' ? '受用户保护，未自动覆盖' : reason === 'epoch_changed' ? '数据版本已变化，未覆盖现有记忆' : reason === 'revision_changed' ? '记忆已被更新，未覆盖新值' : reason === 'capacity_exceeded' ? '记忆数量已达上限，未提交这条新增记忆' : '提交冲突，未覆盖现有记忆'
export function memoryConflictRevisionLine(conflict: { expected_revision?: string | null; actual_revision?: string | null }): string {
  return `预期 ${conflict.expected_revision || '尚无版本'} · 当前 ${conflict.actual_revision || '已移除'}`
}
export function memoryConflictRecordLine(conflict: { memory_id: string; expected_revision?: string | null; actual_revision?: string | null }): string {
  return `记忆 ${conflict.memory_id} · ${memoryConflictRevisionLine(conflict)}`
}
export function memoryConflictEpochLine(conflict: { memory_id: string; expected_epoch: unknown; actual_epoch: unknown }): string {
  return `记忆 ${conflict.memory_id} · 数据版本 ${conflict.expected_epoch} / ${conflict.actual_epoch}`
}
export function sessionConfigCarryoverCopy(pendingGeneration: boolean): string {
  return pendingGeneration ? '配置已更新，当前回合继续使用原配置，下一轮生效。' : '配置变更从下一轮生效，当前回合按启动时的配置继续。'
}
export const queueHoldLabels: Record<QueueHoldReason, string> = {
  active_turn: '等待当前回合结束', steering_settlement: '等待补充消息结清', provider_serial: '等待 AI 空闲',
  task_limit: '等待 Bot 任务名额', machine_slot: '等待设备运行名额', pending_check: '等待确认上一轮结果',
  backend_config_pending: '等待当前 AI 回合结束后切换配置', budget_exhausted: '等待每日自动回合额度恢复',
  attachment_preparation: '正在准备附件', earlier_input: '等待此目标前面的输入先发送',
  resource_conflict: '等待正在使用的工作目录释放', start_retry: '启动没成功，稍后自动重试',
}
export const agentLaneLabels: Record<AgentLane, string> = { main: '主对话', task: '独立任务', schedule_routine: '定时任务', bot_message: 'Bot 消息' }

const stateNames: Record<string, string> = {
  accepted: "已接收",
  pending_delivery: "等待设备接收",
  queued: "等待处理",
  steering: "补充已登记，等待确认",
  steered: "补充已结算",
  claimed: "正在准备",
  running: "执行中",
  waiting: "需要你同意",
  cancelling: "正在确认是否已取消",
  interrupting: "正在确认是否已停止",
  interrupted: "已中断",
  starting: "正在启动",
  unverified: "待确认",
  stopped: "已停止",
  unknown: "结果未知",
  pending_check: "待确认",
  succeeded: "操作完成",
  failed: "失败",
  rejected: "已拒绝",
  open: "已打开",
  opening: "正在打开",
  working: "处理中",
  needs_review: "待验收",
  idle: "空闲",
  pending: "待处理",
  completed: "已完成",
  awaiting_acceptance: "待验收",
  cancelled: "已取消",
  blocked: "受阻",
  ready: "就绪",
  awaiting_input: "待处理",
  finishing: "收尾中",
}

type NodeNameLookup = {
  nodes?: readonly NodeInfo[]
  directory?: MembershipView | null
}

export function nodeName(
  id: string | undefined,
  lookup?: NodeNameLookup,
  fallback?: string,
) {
  if (!id) return "未知设备"
  const node = lookup?.nodes?.find((item) => item.device_id === id)
  if (node?.name) return node.name
  const member = lookup?.directory?.members.find((item) => item.device_id === id)
  if (member?.name) return member.name
  if (node?.local) return "本机"
  return fallback ?? "另一台设备"
}

export function isLoopback(address: string) {
  try { return ["localhost", "127.0.0.1", "[::1]"].includes(new URL(address).hostname) } catch { return false }
}

/** Short display name for an access address. */
export function addressName(address: string) {
  if (isLoopback(address)) return "这个节点"
  try { return new URL(address).hostname } catch { return address }
}

/**
 * The connected computer's name for the connection capsule. A member reads it from the directory; until the directory
 * lists that computer it is `null`, since the computer's own name may predate its join. Before joining, its own name.
 */
export function entryLabel(input: { joined: boolean; directory: Pick<MembershipView, "members"> | null | undefined; entryId: string | undefined; ownName: string | undefined; address: string }): string | null {
  const member = input.directory?.members.find((item) => item.device_id === input.entryId)?.name
  if (member) return member
  return input.joined ? null : input.ownName || addressName(input.address)
}

/** Joins and members carry only node or client, so a client named like a tablet or a phone counts as one, everywhere it shows. */
export type DeviceForm = "computer" | "tablet" | "phone" | "browser"
export const deviceForm = (kind: "node" | "client", name: string): DeviceForm =>
  kind === "node" ? "computer" : /ipad|tablet|平板/i.test(name) ? "tablet" : /iphone|android|phone|手机/i.test(name) ? "phone" : "browser"
export const formName: Record<DeviceForm, string> = { computer: "节点", tablet: "平板", phone: "手机", browser: "浏览器" }

/**
 * A computer's reachability as the Node reports it; `entry` marks the computer this device connects through, online
 * before that read. Another browser or phone has none: only the Node it happens to be connected to would know; `self`,
 * the device in hand, is online while its connection is. While this device is offline the last report is stale: the
 * computer it lost reads offline, the others unknown.
 */
export const deviceOnline = (kind: "node" | "client", node: Pick<NodeInfo, "online"> | undefined, entry: boolean, connected: boolean, self = false) =>
  kind !== "node" ? (self ? connected : undefined) : !connected ? (entry ? false : undefined) : node?.online ?? entry
export const hostOf = (address: string) => { try { return new URL(address).host } catch { return "" } }

const taskStates: Record<string, string> = {
  pending_delivery: "等待中", queued: "等待中", claimed: "准备中", accepted: "准备中", running: "运行中", waiting: "需要你同意",
  cancelling: "停止中", interrupting: "停止中", completed: "已完成", failed: "失败", cancelled: "已停止", interrupted: "已中断",
  pending_check: "待确认", unknown: "待确认", starting: "准备中", finished: "已完成", unverified: "待确认", awaiting_confirmation: "待确认",
  dispatch_waiting: "等设备接收", dispatch_rejected: "未接收", awaiting_children: "等子任务", dispatch_unverified: "结果未知", accepted_waiting_sync: "等待同步", stop_waiting: "停止中", stop_timed_out: "还在尝试停止",
}
export const taskLabel = (state: string) => taskStates[state] ?? stateNames[state] ?? state
/** A task still running when this device went offline may have moved on since; it reads unknown, not running. */
export const taskStale = (state: string, connected: boolean) => !connected && taskActive(state)
/** Cached records banner when the live snapshot is disconnected or still catching up. */
export function recentRecordsNotice(connectionOnline: boolean, synced: boolean): string | null {
  if (!connectionOnline) return "连接已断开，显示最近记录；当前状态未知。"
  if (!synced) return "当前连接尚未完成首读，显示已知记录。"
  return null
}

/** Shared work-detail status, pause, and composer copy on web and mobile. */
export const workCopy = {
  queryTaskFirst: "尚未读到所属任务，请先查询任务。",
  checkBeforeContinue: "先让 Bot 查结果，再继续。",
  cannotSupplement: "这个工作当前不能接收补充。",
  unknownRecent: "当前状态未知，显示最近记录",
  offlineUnknown: "工作状态未知，连接后再读取",
  reading: "正在读取工作",
  planSummary: (count: number) => `最近步骤摘要 · ${count}`,
  originalPromptLabel: "交代的原文",
  /** Section heading. Do not merge into `originalPromptLabel`. */
  askedHeading: "交代的事",
  /** Section heading. Do not merge into `workStopLabel`. */
  stopTogetherHeading: "会一起停止",
  historySource: "来源：共享历史中的工作记录。完整执行历史未提供。",
  /** Retry control. Do not merge into `reading`. */
  reread: "重新读取工作",
  missingCoordination: "执行设备尚未提供这个任务的协调回合观察。",
  queueNote: "这里显示 Bot 的准备和排队情况，任务结果仍以上面的共享记录为准。",
  coordinationRound: "协调回合",
  existingOutput: "已有输出",
  originalError: "原始错误",
  taskId: "任务编号",
  /** Work-detail subagent section. */
  claudeSubagents: (count: number) => `Claude 子代理 · ${count}`,
  parentCall: (parent: string, attempt: string) => `父调用 ${parent} · 工作尝试 ${attempt}`,
} as const

export function workStopLabel(sharingCount: number): string {
  return sharingCount ? `一起停止 ${sharingCount + 1} 个任务` : "停止任务"
}

export function workComposerCopy(intent: string, title?: string | null): { label: string; send: string } {
  return intent === "continue"
    ? { label: `补充给 ${title || "这个工作"}`, send: "补充这个工作" }
    : { label: "发送为新任务", send: "发送为新任务" }
}

/** Streaming a11y fallback when ReplyPresence is not shown. Do not merge into `workCopy.reading`. */
export const streamingFallbackLabel = "正在回复"
/** Visible delivery badge for an unknown merged outcome. Do not merge into `deliveryMark` labels or `waitingCopy.delivered`. */
export const deliveryUnknownMark = "未确认"

export const conversationCopy = {
  unreadRoundResult: "尚未读取到本轮的结果正文或问题；执行记录不代表结果已验收。",
  draftSavingSwitch: "草稿正在保存，完成后再切换目标。",
  activity: "动态",
  noBots: "还没有 Bot",
  noMessages: "还没有消息",
  routineRecord: "原例行记录",
  /** Status suffix. Do not merge into `routineRecord`. */
  routineExecution: "原例行执行记录",
  relocateRecord: "重新定位原记录",
  /** Failed routine record retry. Do not merge into `relocateRecord` or `workCopy.reread`. */
  rereadRecord: "重新读取原记录",
  backToMain: "改回主聊天",
  /** Failed job row. Do not merge into log `eventTitles`. */
  failedReply: "没能回复",
  recentChanges: "最近改动",
  runtimeInfo: "运行信息",
} as const
export function unreadCountLabel(count: number): string {
  return `${count} 条未读`
}
/** Composer a11y copy shared by the web and the phone. Do not merge `attach` into `queueMainTextCopy.attachments`. */
export const composerCopy = {
  message: "给 Bot 发消息",
  attach: "添加附件",
  attachCount: (count: number) => `添加附件，已选 ${count} 个`,
  remove: (name: string) => `移除 ${name}`,
} as const
export function composerAttachLabel(count: number): string {
  return count ? composerCopy.attachCount(count) : composerCopy.attach
}
export function attachmentCountLabel(count: number): string {
  return `${count} 个附件`
}
export function activityTriggerLabel(attention: number, running: number): string {
  return attention ? `动态，${attention} 项要处理` : running ? `动态，${running} 项进行中` : conversationCopy.activity
}
export function ownerAwayTitle(name: string): string {
  return `${name} 离线，对话在等它`
}

export const reportProblemCopy = {
  what: "遇到了什么问题",
  attachSession: "附带当前会话",
  attachNamedSession: (name: string) => `附带会话「${name}」`,
  sendWhenOnline: "连上后就能发送。",
  /** Prefix. Do not merge into `attachSession`. */
  attachErrorRef: "附带错误编号",
  attachErrorRefLabel: (ref: string) => `附带错误编号 #${ref}`,
} as const

export const activityCopy = {
  reconcilingTitle: "这次回复的结果待确认",
  refresh: "再查一次",
  editDeferred: "编辑稍后输入",
  /** Button while a deferred input is already open. Do not merge into `editDeferred`. */
  editInput: "编辑输入",
  saveEdit: "保存输入修改",
  abandonEdit: "放弃编辑",
  handleNow: "现在处理",
  cancelDeferred: "取消稍后输入",
  supplementNote: "补充说明（可选）",
  confirmStopped: "确认已停止",
  /** Confirm-card unfinished button. Do not merge into the web toast `已记为没做完`. */
  unfinished: "没做完",
  finished: "做完了",
  theyFinishedAsk: "它们做完了吗？",
  itFinishedAsk: "它做完了吗？",
  resultFallback: "任务结果",
  /** Deferred-input reorder. */
  moveUp: "上移",
  moveDown: "下移",
} as const

export const memoryMissingCopy = "当前记忆已删除或这台设备尚无记录。"
export const memoryContinueFromCurrent = "按当前版本继续编辑"
export const contextStageMissing = "当前记录未提供编译或发送状态。"

/** Why a queued `bot_main` text send cannot take attachments, a new task, or another target. */
export const queueMainTextCopy = {
  attachments: '连上并同步后才能发送附件。',
  newTask: '连上并同步后才能创建新任务。',
  otherTarget: '连上并同步后才能发给这个目标。',
  offlinePlaceholder: '离线可发消息，连上后送达',
  syncingPlaceholder: '正在同步，可先发消息',
} as const

/** First matching refusal for a queue-only send; null when plain `bot_main` text is allowed. */
export function queueMainTextRefusal(input: { hasFiles?: boolean; intent?: string; otherTarget?: boolean }): string | null {
  if (input.hasFiles) return queueMainTextCopy.attachments
  if (input.intent && input.intent !== 'continue') return queueMainTextCopy.newTask
  if (input.otherTarget) return queueMainTextCopy.otherTarget
  return null
}

export function queueMainTextPlaceholder(reason: 'offline' | 'syncing'): string {
  return reason === 'offline' ? queueMainTextCopy.offlinePlaceholder : queueMainTextCopy.syncingPlaceholder
}
export const staleTaskLabel = "状态未知"
/** A task that stopped without a cause of its own: stopped by hand, or its device or app went away mid-turn. Nothing redoes it. */
export const interruptedCopy = { reason: "中途停下了，不会自动重做" }
/** A task sent to a device that is offline starts once that device is back. */
export const taskCopy = { away: "离线，上线后开始" }
/** Short reason a work needs the person; the original text stays in the details. */
export function confirmText(check: { reason: ConfirmReason; detail: string }, device: string): string {
  return check.reason === "offline" ? `${device} 离线`
    : check.reason === "disconnected" ? `${device} 上的 Codex 断开`
    : check.detail.startsWith("设备已移除") ? `${device} 已移除`
    : /restart/i.test(check.detail) ? "设备重启了"
    : /stream closed|frame limit|disconnect|connection/i.test(check.detail) ? "连接断了"
    : "结果没法自动确认"
}
/** What the person asks the bot after a task ended badly, in both apps. */
export type FollowUp = "check" | "resume" | "retry"
export const followUpCopy: Record<FollowUp, { action: string; ask: (title: string) => string }> = {
  check: { action: "让 Bot 查结果", ask: (title) => `看看「${title}」做完了没有，先不要重做` },
  resume: { action: "让 Bot 接着做", ask: (title) => `接着做「${title}」` },
  retry: { action: "让 Bot 再试", ask: (title) => `再试一次「${title}」` },
}
/** Follow-up prompt both work-detail screens send. Do not fold `这项工作` into `workComposerCopy`. */
export function followUpRequest(next: FollowUp, work: { title?: string | null; prompt: string; result_text?: string | null }): string {
  const ask = followUpCopy[next].ask(work.title || "这项工作")
  const result = work.result_text ? `\n\n上次已有输出：\n${work.result_text}` : ""
  return `${ask}\n\n原交代：\n${work.prompt}${result}`
}
/** Follow-up button when the result is known: continue the parent task, resume a stop as a new task, or redo. */
export const followUpActionCopy = {
  continueTask: "继续所属任务",
  resumeAsNew: "新任务继续",
  retryAsNew: "新任务重做",
} as const
export function workFollowUpActionLabel(input: { unknown: boolean; next: FollowUp; hasTaskTarget: boolean; state: string }): string {
  if (input.unknown) return followUpCopy[input.next].action
  if (input.hasTaskTarget) return followUpActionCopy.continueTask
  return input.state === "interrupted" ? followUpActionCopy.resumeAsNew : followUpActionCopy.retryAsNew
}
/** An unknown outcome may have done its writes, so the bot checks it rather than running it again; a stopped task goes on. */
export const followUp = (state: string, unknown: boolean): FollowUp => unknown ? "check" : state === "interrupted" ? "resume" : "retry"

// Live progress reports provider words such as "running" or "awaiting_input"; anything unknown reads as plain progress.
const progressStates: Record<string, string> = {
  running: "进行中", in_progress: "进行中", finishing: "收尾中", completed: "已完成", failed: "失败", interrupted: "已中断",
  unknown: "结果未知", awaiting_input: "待处理", declined: "已拒绝",
}
export const progressLabel = (status: string) => progressStates[status] ?? (/[\u4e00-\u9fff]/.test(status) ? status : "进行中")

export const taskAgent = (work: Pick<WorkCard, "kind"> & { resolved?: ResolvedModel }): ProviderId | null =>
  work.kind === "task" ? work.resolved?.provider ?? null : work.kind ?? null
/** A task's newest step: what it recorded, else the last line or status its device streams, as another device's bot records none. */
export function taskProgress(work: Pick<WorkRecord, "work_id" | "target_node" | "summary">, live: readonly LiveProgress[]) {
  if (work.summary) return work.summary
  const stream = live.find((item) => item.kind === "native" && item.work_id === work.work_id && item.target_node === work.target_node)
  const line = stream?.text.trim().split("\n").at(-1) ?? ""
  if (line) return line
  const status = stream?.status ? progressLabel(stream.status) : ""
  return status === "进行中" ? "" : status
}

/**
 * A work only the person can settle now reads as awaiting confirmation; a finished one as its outcome; a stop not yet
 * confirmed as that stop, which keeps being retried.
 */
export const shownState = (work: WorkCard, nodes: NodeInfo[] = []) =>
  confirmReason(work, nodes) ? "awaiting_confirmation" : work.outcome ?? work.stop ?? (work.state === "finished" ? "unknown" : work.state)
export const taskActive = (state: string) => ["accepted", "running", "interrupting", "dispatch_waiting", "stop_waiting", "stop_timed_out"].includes(state)
// Callers ask for every work of one snapshot in turn, so its children are grouped once per works array.
const childIndex = new WeakMap<readonly WorkCard[], ReadonlyMap<string, readonly WorkCard[]>>()
function childrenOf(works: readonly WorkCard[]) {
  let index = childIndex.get(works)
  if (!index) {
    const groups = new Map<string, WorkCard[]>()
    for (const work of works) {
      if (typeof work.parent !== "string") continue
      const group = groups.get(work.parent)
      if (group) group.push(work)
      else groups.set(work.parent, [work])
    }
    childIndex.set(works, index = groups)
  }
  return index
}
/**
 * A chat task's state: one that completed while a work it dispatched, or that work's own, still runs waits on them. No record
 * says so, so this reads only the works this device holds; a child not synced yet does not hold its parent.
 */
export function chatTaskState(work: WorkCard, works: readonly WorkCard[], nodes: NodeInfo[] = []): string {
  const state = shownState(work, nodes)
  if (state !== "completed") return state
  const seen = new Set([work.work_id]), children = childrenOf(works)
  const open = (id: string): boolean => (children.get(id) ?? []).some((child) => {
    if (seen.has(child.work_id)) return false
    seen.add(child.work_id)
    const shown = shownState(child, nodes)
    return taskActive(shown) || shown === "awaiting_confirmation" || open(child.work_id)
  })
  return open(work.work_id) ? "awaiting_children" : state
}

/** A failed work, or a dispatch its device refused: the person sees it until something follows it up. */
export const failedWork = (work: Pick<WorkRecord, "outcome" | "state">) => work.outcome === "failed" || work.outcome === "rejected" || work.state === "dispatch_rejected"
/** A failure fixed in its device's settings: no bot there to take it, or the AI service there not set up. */
export const fixOnDevice = (work: Pick<WorkRecord, "failure">) =>
  ["missing_key", "auth_failed", "missing_binary", "execution_disabled", "no_model", "no_bot"].includes(work.failure ?? "")
/** A prompt whose whole text or first line parses as JSON is machine text; plain words that merely open with "[" or "{" are not. */
function machineText(text: string) {
  if (!/^[{[]/.test(text)) return false
  const parses = (value: string) => { try { JSON.parse(value); return true } catch { return false } }
  return parses(text) || parses(text.split(/\r?\n/, 1)[0])
}
/** Characters as a person sees them, so a cut never splits an emoji; Hermes without `Intl.Segmenter` falls back to code points. */
function graphemes(text: string): string[] {
  return typeof Intl !== "undefined" && typeof Intl.Segmenter === "function" ? Array.from(new Intl.Segmenter(undefined, { granularity: "grapheme" }).segment(text), (part) => part.segment) : Array.from(text)
}
/**
 * What a task was asked, short enough for its page: the first plain line, cut at 80 characters. Machine text such as JSON gives none,
 * and neither does a line that only repeats the title. `folded`: the prompt says more than the summary, so its text waits in 详细信息.
 */
export function promptSummary(prompt: string, title: string): { summary: string; folded: boolean } {
  const text = prompt.trim()
  const first = machineText(text) ? "" : text.split(/\r?\n/).map((line) => line.replace(/^#+\s*/, "").trim()).find(Boolean) ?? ""
  const chars = graphemes(first)
  const cut = chars.length > 80 ? `${chars.slice(0, 79).join("")}…` : first
  const summary = cut === title.trim() ? "" : cut
  return { summary, folded: summary !== text && text !== title.trim() }
}
export const fixOnDeviceLabel = (device: string) => `去设置「${device}」`

export type SummaryStep = { state: "done" | "current" | "pending"; text: string }
/** Plan-step a11y labels. Do not merge `done` into scheduler `已完成` or `activityCopy.finished`. */
export const summaryStepLabels: Record<SummaryStep["state"], string> = { done: "已完成", current: "进行中", pending: "待做" }

/** Only a summary made entirely of marked lines is a step list. It is the latest summary, not execution history. */
export function parseSummarySteps(summary: string): SummaryStep[] | null {
  if (!summary) return null
  const steps: SummaryStep[] = []
  for (const line of summary.split(/\r?\n/)) {
    const match = /^([✓→·]) +(.+)$/.exec(line)
    if (!match || !match[2].trim()) return null
    steps.push({ state: match[1] === "✓" ? "done" : match[1] === "→" ? "current" : "pending", text: match[2] })
  }
  return steps
}

const schedulerStates: Partial<Record<JobState, { label: string; group: "open" | "history" }>> = {
  queued: { label: "排队中", group: "open" }, claimed: { label: "已领取", group: "open" }, running: { label: "执行中", group: "open" },
  steering: { label: "补充中", group: "open" }, cancelling: { label: "停止中", group: "open" }, publishing: { label: "回复同步中", group: "open" },
  pending_delivery: { label: "等待设备接收", group: "open" }, reconciling: { label: "正在查询上次回复", group: "open" }, steered: { label: "补充已结算", group: "history" }, completed: { label: "已完成", group: "history" },
  failed: { label: "失败", group: "history" }, cancelled: { label: "已取消", group: "history" }, interrupted: { label: "已中断", group: "history" },
}
export const schedulerStatus = (state: string): { label: string; group: "open" | "history" | "unknown" } => (isJobState(state) ? schedulerStates[state] : undefined) ?? { label: "状态未知", group: "unknown" }

/** Muting is independent of the device's reachability and never proves that a provider session is alive. */
export function externalSessionStatus(session: Pick<SessionHandoff, "node">, nodes: readonly NodeInfo[]): "revoked" | "unknown" | "offline" | "reachable" {
  const node = nodes.find((item) => item.device_id === session.node)
  return node?.revoked ? "revoked" : !node ? "unknown" : !node.online ? "offline" : "reachable"
}
export const externalSessionLabels = { revoked: "设备已撤权", unknown: "设备可达性未知", offline: "设备不可达", reachable: "设备可达" }
