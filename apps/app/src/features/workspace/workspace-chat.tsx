import { PromptInput } from '@/components/arc/conversation-composer'
import { Chat,type ChatEntry } from '@/components/arc/conversation-thread'
import { Details,EmptyState,InlineError,StatusPill,useAction } from '@/components/arc/product-kit'
import { RoutedAction } from "@/components/arc/routed-action"
import { ResultFeedback } from '@/features/chat/elements/result-feedback'
import '@/features/chat/chat.css'
import { webPlatform } from '@/lib/platform'
import { Link,useNavigate,useRouterState } from '@tanstack/react-router'
import { inputIntentLabel,inputTargetKey,promptIntent,sameTarget } from '@vibeface/client/chat/protocol.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { activityCopy, attachmentCountLabel } from '@vibeface/client/workspace/labels.ts'
import { questionFocusGoneInScope, questionFocusSyncPending } from '@vibeface/client/workspace/questions.ts'
import { networkKey,storageOf } from '@vibeface/client/workspace/storage.ts'
import { assertDeferredInputControllable, channelCoordinatorRoster, contextSourceLabels, contextSourceSummary, inputReceiptDescriptor, inputReceiptLocksDeferredControl, pendingInputLabel } from '@vibeface/client/workspace/presentation.ts'
import type { ContextProjection,InputControlAction,InputTarget,PendingMessage,QueuedInput,ScopeContext,WorkspaceHistory,WorkspaceTask } from '@vibeface/client/workspace/types.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Drawer,DrawerContent,DrawerTrigger } from '@vibeface/uiarc/drawer/drawer.tsx'
import { Checkbox } from "@vibeface/uiarc/checkbox/checkbox.tsx"
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { BrainCircuit,ChevronLeft,CircleQuestionMark,ListChecks,MessagesSquare,Reply,Settings,X } from 'lucide-react'
import { useEffect,useRef,useState,useSyncExternalStore,type ReactNode } from 'react'
import { ChannelForm } from './channels'
import { QuestionCard } from './question-card'
import { TaskDagPanel } from './task-dag-panel'
import { WorkspaceTaskLink,WorkspaceTaskPill } from './workspace-tasks'
import styles from './workspace-chat.module.css'

type ComposerDraft = { text: string; files: File[]; target: string; conversationId: string }

const narrowContextQuery = '(width < 40rem)'
function subscribeContextWidth(change: () => void) {
  const query = window.matchMedia(narrowContextQuery)
  query.addEventListener('change', change)
  return () => query.removeEventListener('change', change)
}

export function InputTargetLink({ target, conversationId }: { target: InputTarget; conversationId: string }) {
  const workspace = useWorkspace()
  const bot = workspace.bots.find((item) => item.conversation_id === conversationId)
  if (target.kind === 'task' || target.kind === 'channel_task') return <Link to="/tasks/$taskId" params={{ taskId: target.task_id }} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">打开所属任务</Link>
  if (target.kind === 'channel_member') return <Link to="/channels/$channelId" params={{ channelId: target.channel_id }} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">打开所属频道</Link>
  if (target.kind === 'work' && bot) return <Link to="/b/$botId/work/$workId" params={{ botId: bot.bot_id, workId: target.work_id }} search={{ from: 'home' }} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">打开所属工作</Link>
  return bot ? <Link to="/b/$botId" params={{ botId: bot.bot_id }} search={target.kind === 'routine' ? { routine: target.trigger } : {}} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">打开 {bot.name}{target.kind === 'routine' ? ' 的例行任务' : ''}</Link> : null
}

export function InputQueue({ target, channelId }: { target: InputTarget; channelId?: string }) {
  const workspace = useWorkspace()
  const action = useAction()
  const [editing, setEditing] = useState<string | null>(null)
  const [text, setText] = useState('')
  const [attachments, setAttachments] = useState<NonNullable<PendingMessage['attachments']>>([])
  const queued = (workspace.workspaceState?.inputs ?? []).filter((item) => item.deferred && !item.cancelled && (channelId ? (item.input.target.kind === 'channel_task' || item.input.target.kind === 'channel_member') && item.input.target.channel_id === channelId : sameTarget(item.input.target, target))).sort((left, right) => left.effective_order - right.effective_order)
  const control = (item: QueuedInput, command: InputControlAction) => action.run(item.input.message_id, async () => {
    const receipt = await workspace.queryInput({ message_id: item.input.message_id, target: item.input.target, conversation_id: item.conversation_id })
    assertDeferredInputControllable(receipt)
    await workspace.controlInput({ message_id: item.input.message_id, expected_event: item.control_event, action: command })
    await workspace.readWorkspaceState()
    if (command.kind === 'edit') setEditing(null)
  })
  if (!queued.length) return null
  return <Details label={`稍后处理 ${queued.length} 条`} className="basis-full">
    <ul className="grid gap-3" aria-label="稍后输入队列">{queued.map((item) => {
      const lane = queued.filter((other) => sameTarget(other.input.target, item.input.target))
      const index = lane.findIndex((other) => other.input.message_id === item.input.message_id)
      const pending = workspace.pendingMessages.find((value) => value.message_id === item.input.message_id)
      const locked = Boolean(action.busy) || !workspace.writable || inputReceiptLocksDeferredControl(pending?.receipt?.stage)
      return <li key={item.input.message_id} className="grid gap-2 rounded-panel border bg-surface p-3">
        {editing === item.input.message_id ? <div className="grid gap-2"><div className="grid gap-2"><Textarea label={activityCopy.editDeferred} value={text} maxLength={100000} onChange={(event) => setText(event.currentTarget.value)} /></div>{(item.input.attachments ?? []).map((attachment) => <label key={attachment.hash} className="flex min-h-11 items-center gap-2"><Checkbox aria-label={`保留附件 ${attachment.name}`} checked={attachments.some((value) => value.hash === attachment.hash)} onCheckedChange={next => { const checked = next === true;  setAttachments((current) => checked ? [...current, attachment] : current.filter((value) => value.hash !== attachment.hash))  }} />保留附件 {attachment.name}</label>)}<div className="flex flex-wrap gap-2"><Button type="button" size="sm" disabled={Boolean(locked)} onClick={() => void control(item, { kind: 'edit', text, attachments })}>{activityCopy.saveEdit}</Button><Button type="button" size="sm" variant="ghost" onClick={() => setEditing(null)}>{activityCopy.abandonEdit}</Button></div></div> : <><p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{item.input.text || attachmentCountLabel(item.input.attachments?.length ?? 0)}</p><div className="flex flex-wrap gap-2"><Button type="button" size="sm" variant="secondary" disabled={Boolean(locked)} onClick={() => void control(item, { kind: 'release' })}>{activityCopy.handleNow}</Button><Button type="button" size="sm" variant="ghost" disabled={Boolean(locked)} onClick={() => { setEditing(item.input.message_id); setText(item.input.text); setAttachments(item.input.attachments ?? []) }}>{activityCopy.editInput}</Button><Button type="button" size="sm" variant="ghost" disabled={Boolean(locked)} onClick={() => void control(item, { kind: 'cancel' })}>{activityCopy.cancelDeferred}</Button><Button type="button" size="sm" variant="ghost" disabled={Boolean(locked) || index === 0} onClick={() => void control(item, { kind: 'move', before_message_id: lane[index - 1]?.input.message_id })}>{activityCopy.moveUp}</Button><Button type="button" size="sm" variant="ghost" disabled={Boolean(locked) || index === lane.length - 1} onClick={() => void control(item, { kind: 'move', ...(lane[index + 2] ? { before_message_id: lane[index + 2].input.message_id } : {}) })}>{activityCopy.moveDown}</Button></div></>}
      </li>
    })}</ul><InlineError error={action.error} />
  </Details>
}

export function WorkspaceTaskDetail({ taskId }: { taskId: string }) {
  const workspace = useWorkspace()
  const action = useAction()
  const [contextOpen, setContextOpen] = useState(false)
  const [contextDrawerOpen, setContextDrawerOpen] = useState(false)
  const mobileContextTrigger = useRef<HTMLButtonElement>(null)
  const desktopContextTrigger = useRef<HTMLButtonElement>(null)
  const narrowContext = useSyncExternalStore(subscribeContextWidth, () => typeof window !== 'undefined' && window.matchMedia(narrowContextQuery).matches, () => false)
  useEffect(() => { setContextDrawerOpen(false) }, [narrowContext])
  const [revising, setRevising] = useState(false)
  const [correction, setCorrection] = useState('')
  const task = workspace.workspaceState?.tasks.find((item) => item.task_id === taskId)
  const saved = workspace.pendingMessages.find((item) => (item.target.kind === 'task' || item.target.kind === 'channel_task') && item.target.task_id === taskId)
  const bot = workspace.bots.find((item) => item.bot_id === task?.owner_bot || !task && item.conversation_id === saved?.conversation_id)
  const latest = useRef(workspace)
  latest.current = workspace
  useEffect(() => { void latest.current.readWorkspaceState({ task_id: taskId }).catch(() => {}) }, [taskId, workspace.generation])
  if (!task && saved && bot) return <div className="flex min-h-0 min-w-0 flex-1 flex-col"><header className="grid gap-2 border-b px-4 py-3"><h2 className="text-lg font-medium">任务已在本地保存</h2><p className="text-sm text-secondary">正在读取任务记录。后续补充保留在这个任务。</p></header><ScopedConversation key={taskId} target={saved.target} conversationId={saved.conversation_id} expectedRevision={saved.expected_revision} label={`${bot.name} · 已保存的任务`} /></div>
  if (!task || !bot) return <EmptyState icon={ListChecks} title={workspace.workspaceState ? '尚未读到这个任务或所属 Bot' : '正在读取任务'} action={<Button type="button" variant="secondary" onClick={() => void action.run('read', () => workspace.readWorkspaceState({ task_id: taskId }))}>重新读取</Button>} />
  const target: InputTarget = task.channel_id ? { kind: 'channel_task', channel_id: task.channel_id, task_id: task.task_id, bot_id: task.owner_bot } : { kind: 'task', task_id: task.task_id }
  const control = (choice: 'continue' | 'stop' | 'cancel' | 'defer') => action.run(choice, () => workspace.workspaceCommand({ kind: 'control_task', task_id: task.task_id, expected_revision: task.revision, action: choice }))
  const taskActions = <div className="flex flex-wrap gap-2"><Button type="button" size="sm" variant="secondary" onClick={() => { setCorrection(task.request); setRevising((value) => !value) }}>纠正任务</Button>{task.channel_id ? <RoutedAction size="sm" variant="ghost" to="/channels/$channelId" params={{ channelId: task.channel_id }}>打开频道</RoutedAction> : null}<Button type="button" size="sm" variant="ghost" disabled={!workspace.writable || Boolean(action.busy)} onClick={() => void control('defer')}>稍后处理</Button><Button type="button" size="sm" variant="ghost" disabled={!workspace.writable || Boolean(action.busy)} onClick={() => void control('continue')}>继续任务</Button><Button type="button" size="sm" variant="ghost" disabled={!workspace.writable || Boolean(action.busy)} onClick={() => void control('cancel')}>取消任务</Button></div>
  return <Drawer open={narrowContext && contextDrawerOpen} onOpenChange={setContextDrawerOpen}><div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <header className={`${styles.taskHeader} grid max-h-[40%] min-h-0 shrink-0 gap-3 overflow-y-auto border-b px-4 py-3 [overflow-wrap:anywhere] sm:px-6`}>
      <div className="flex min-w-0 flex-wrap items-start gap-2"><RoutedAction variant="ghost" size="md" className="-ms-2 shrink-0" to="/b/$botId" params={{ botId: bot.bot_id }} aria-label={`返回 ${bot.name}`}><ChevronLeft aria-hidden="true" /></RoutedAction><div className="min-w-0 flex-1"><h2 className="[overflow-wrap:anywhere] text-lg font-medium">{task.title}</h2><p className="mt-1 text-sm text-secondary">{bot.name} · 第 {task.revision} 版</p></div><WorkspaceTaskPill task={task} /></div>
      {task.waiting_reason ? <p role="status" className="text-sm text-warning">{task.waiting_reason}</p> : null}
      <div className="flex flex-wrap items-start gap-2"><DrawerTrigger asChild><Button ref={mobileContextTrigger} type="button" size="sm" variant="secondary" className={styles.mobileContextTrigger}><BrainCircuit aria-hidden="true" />上下文和历史</Button></DrawerTrigger><Button ref={desktopContextTrigger} type="button" size="sm" variant="secondary" className={styles.desktopContextTrigger} aria-expanded={contextOpen} onClick={() => setContextOpen((value) => !value)}><BrainCircuit aria-hidden="true" />{contextOpen ? '收起上下文' : '上下文和历史'}</Button><Details label="任务操作" className={styles.mobileTaskActions}>{taskActions}</Details><div className={styles.desktopTaskActions}>{taskActions}</div></div>
      <InlineError error={action.error} />
      {revising ? <form className="grid gap-2" onSubmit={(event) => { event.preventDefault(); void action.run('revise', async () => {
        const result = await workspace.workspaceCommand({ kind: 'revise_task', task_id: task.task_id, expected_revision: task.revision, request: correction.trim(), expected_result: task.expected_result, dependencies: task.dependencies })
        const revised = result.tasks.find((item) => item.task_id === task.task_id)
        if (!revised) throw new Error('任务修订已提交，尚未确认新版本。请查询任务。')
        await workspace.sendMessage(correction.trim(), [], undefined, { target, expected_revision: revised.revision, conversation_id: bot.conversation_id })
        setRevising(false)
      }) }}><div className="grid gap-2 text-sm"><Textarea label="更新任务交代" required value={correction} maxLength={100000} onChange={(event) => setCorrection(event.currentTarget.value)} /></div><p className="text-sm text-secondary">保留任务身份并新增版本。旧版本结果不能完成这次更新。</p><Button type="submit" className="justify-self-start" disabled={!workspace.writable || Boolean(action.busy)}>保存修订并补充</Button></form> : null}
      {(workspace.workspaceState?.tasks.filter((item) => item.root_task_id === task.root_task_id).length ?? 0) > 1 ? <TaskDagPanel tasks={workspace.workspaceState?.tasks ?? []} rootTaskId={task.root_task_id} activeTaskId={task.task_id} /> : null}
      {contextOpen && !narrowContext ? <WorkspaceTaskContext task={task} /> : null}
    </header>
    <ScopedConversation key={task.task_id} target={target} conversationId={bot.conversation_id} task={task} label={`${bot.name} · ${task.title}`} onStop={() => control('stop')} />
  </div><DrawerContent title="任务上下文和历史" description="查看原始交代、版本和本轮实际上下文来源。" className={styles.contextDrawer} onCloseAutoFocus={(event) => {
    event.preventDefault()
    const opener = window.matchMedia(narrowContextQuery).matches ? mobileContextTrigger.current : desktopContextTrigger.current
    if (opener?.isConnected) opener.focus({ preventScroll: true })
  }}><WorkspaceTaskContext task={task} reading /></DrawerContent></Drawer>
}

export function ChannelWorkspace({ channelId }: { channelId: string }) {
  const workspace = useWorkspace()
  const { ready } = useDevice()
  const storage = storageOf(webPlatform.storage)
  const selectionKey = networkKey(`channel-target:${channelId}`, ready?.principal.network_id ?? '')
  const cached = storage.readStorage(selectionKey, null)
  const cachedBot = cached && typeof cached === 'object' && 'bot_id' in cached && typeof cached.bot_id === 'string' ? cached.bot_id : ''
  const cachedTask = cached && typeof cached === 'object' && 'task_id' in cached && typeof cached.task_id === 'string' ? cached.task_id : null
  const selectionRevision = useRef(0)
  const savedSelection = selectionRevision.current
  const [settings, setSettings] = useState(false)
  const [recipient, setRecipient] = useState(cachedTask ? cachedBot : '')
  const [replyTask, setReplyTask] = useState<string | null>(cachedTask)
  const [savedInput, setSavedInput] = useState<PendingMessage | null>(null)
  const [readError, setReadError] = useState<unknown>(null)
  const latest = useRef(workspace)
  latest.current = workspace
  useEffect(() => { void latest.current.readWorkspaceState({ channel_id: channelId }).then(() => replyTask ? latest.current.readWorkspaceState({ task_id: replyTask }) : undefined).catch(setReadError) }, [channelId, workspace.generation, replyTask])
  const channel = workspace.workspaceState?.channels.find((item) => item.channel_id === channelId)
  // A remembered recipient that was deleted or left the channel gives way to the coordinator.
  const botId = recipient && channel?.members.includes(recipient) && workspace.bots.some((item) => item.bot_id === recipient) ? recipient : channel?.coordinator_bot
  const bot = workspace.bots.find((item) => item.bot_id === botId)
  const tasks = (workspace.workspaceState?.tasks ?? []).filter((item) => item.channel_id === channelId)
  const selectedTask = replyTask ? tasks.find((item) => item.task_id === replyTask) : [...tasks].reverse().find((item) => item.owner_bot === botId && !['completed', 'cancelled'].includes(item.state))
  const pending = savedInput ?? [...workspace.pendingMessages].reverse().find((item) => item.target.kind === 'channel_task' && item.target.channel_id === channelId && item.target.task_id === replyTask)
  if (!channel || !bot) return <div className="grid gap-3"><InlineError error={readError} /><EmptyState icon={MessagesSquare} title={workspace.workspaceState ? '尚未读到这个频道或协调 Bot' : '正在读取频道'} action={<Button type="button" variant="secondary" onClick={() => void workspace.readWorkspaceState({ channel_id: channelId }).catch(setReadError)}>重新读取</Button>} /></div>
  const target: InputTarget = selectedTask ? { kind: 'channel_task', channel_id: channelId, task_id: selectedTask.task_id, bot_id: selectedTask.owner_bot } : replyTask ? { kind: 'channel_task', channel_id: channelId, task_id: replyTask, bot_id: bot.bot_id } : { kind: 'channel_member', channel_id: channelId, bot_id: bot.bot_id }
  return <div className="flex min-h-0 min-w-0 flex-1">
    <div className="flex min-h-0 min-w-0 flex-1 flex-col"><header className={`${styles.channelHeader} grid max-h-[40%] min-h-0 shrink-0 gap-2 overflow-y-auto border-b px-4 py-3 [overflow-wrap:anywhere] sm:px-6`}><div className="flex min-w-0 items-start gap-3"><div className="min-w-0 flex-1"><h2 className="[overflow-wrap:anywhere] text-lg font-medium">{channel.title}</h2>{channel.purpose ? <p className="mt-1 hidden text-sm text-secondary sm:block">{channel.purpose}</p> : null}</div><Button type="button" variant="ghost" size="md" aria-label="频道设置" onClick={() => setSettings(true)}><Settings aria-hidden="true" /></Button></div><p className="hidden text-sm text-secondary sm:block">{channelCoordinatorRoster(channel.members, channel.coordinator_bot, workspace.bots)}</p>
      <Details label={`频道说明与任务 · ${tasks.length}`} className="sm:hidden">{channel.purpose ? <p>{channel.purpose}</p> : null}<p>{channelCoordinatorRoster(channel.members, channel.coordinator_bot, workspace.bots)}</p>{tasks.length ? <TaskDagPanel tasks={tasks} activeTaskId={selectedTask?.task_id} title="频道任务进度" /> : <p>发送第一条交代，创建频道任务。</p>}</Details>
      <Details label={`频道任务 · ${tasks.length}`} className="hidden sm:block lg:hidden">{tasks.length ? <TaskDagPanel tasks={tasks} activeTaskId={selectedTask?.task_id} title="频道任务进度" /> : <p>发送第一条交代，创建频道任务。</p>}</Details></header>
      <ScopedConversation key={channelId} target={target} conversationId={(workspace.bots.find((item) => item.bot_id === selectedTask?.owner_bot) ?? bot).conversation_id} task={selectedTask} expectedRevision={selectedTask?.revision ?? pending?.expected_revision} channelId={channelId} onSaved={(input) => { if (savedSelection !== selectionRevision.current || !workspace.isCurrent()) return; if (input.target.kind !== "channel_task" || input.target.channel_id !== channelId) return; setSavedInput(input); setRecipient(input.target.bot_id); setReplyTask(input.target.task_id); storage.writeStorage(selectionKey, { bot_id: input.target.bot_id, task_id: input.target.task_id }) }} label={`${workspace.bots.find((item) => item.bot_id === selectedTask?.owner_bot)?.name ?? bot.name}${selectedTask ? ` · ${selectedTask.title}` : replyTask ? ' · 已保存的频道任务' : ' · 新频道任务'}`} onReply={(taskId, recipientBot) => { selectionRevision.current++; setSavedInput(null); setReplyTask(taskId); setRecipient(recipientBot); storage.writeStorage(selectionKey, { bot_id: recipientBot, task_id: taskId }) }} targetControl={<>{replyTask ? <Button type="button" variant="ghost" size="sm" onClick={() => { selectionRevision.current++; setReplyTask(null); setSavedInput(null); setRecipient(''); storage.writeStorage(selectionKey, null) }}><X aria-hidden="true" />结束回复选择</Button> : null}</>} />
    </div>
    <aside className="hidden w-[22rem] shrink-0 overflow-y-auto border-s p-4 lg:block" aria-label="频道任务"><h3 className="mb-3 font-medium">频道任务</h3>{tasks.length ? <TaskDagPanel tasks={tasks} activeTaskId={selectedTask?.task_id} title="频道任务进度" /> : <p className="text-sm text-secondary">发送第一条交代，创建频道任务。</p>}</aside>
    {settings ? <ChannelForm key={channel.event_hash} open={settings} onOpenChange={setSettings} channel={channel} /> : null}
  </div>
}

function ScopedConversation({ target, conversationId, label, task, channelId, expectedRevision, targetControl, onReply, onStop, onSaved }: { target: InputTarget; conversationId: string; label: string; task?: WorkspaceTask; channelId?: string; expectedRevision?: number; onSaved?: (input: PendingMessage) => void; targetControl?: ReactNode; onReply?: (taskId: string, botId: string) => void; onStop?: () => Promise<unknown> }) {
  const workspace = useWorkspace()
  const { ready } = useDevice()
  const navigate = useNavigate()
  const focus = useRouterState({ select: (state) => 'message' in state.location.search && typeof state.location.search.message === 'string' ? state.location.search.message : undefined })
  const routeActive = useRef(true)
  useEffect(() => { routeActive.current = true; return () => { routeActive.current = false } }, [])
  const [history, setHistory] = useState<WorkspaceHistory | null>(null)
  const [historyError, setHistoryError] = useState<unknown>(null)
  const [query, setQuery] = useState('')
  const [error, setError] = useState<unknown>(null)
  const [files, setFiles] = useState<File[]>([])
  const scopeTaskId = task?.task_id ?? (target.kind === 'task' || target.kind === 'channel_task' ? target.task_id : undefined)
  const storage = storageOf(webPlatform.storage)
  const draftKey = networkKey(`draft:${channelId ? `channel:${channelId}` : `task:${scopeTaskId}`}`, ready?.principal.network_id ?? '')
  const [text, setText] = useState(() => { const saved = storage.readStorage(draftKey, ''); return typeof saved === 'string' ? saved : '' })
  const targetKey = inputTargetKey(target)
  const draftRef = useRef<ComposerDraft>({ text, files, target: targetKey, conversationId })
  if (draftRef.current.text !== text || draftRef.current.files !== files || draftRef.current.target !== targetKey || draftRef.current.conversationId !== conversationId) draftRef.current = { text, files, target: targetKey, conversationId }
  const draft = draftRef.current
  const savingDrafts = useRef(new Set<ComposerDraft>())
  const latest = useRef(workspace)
  latest.current = workspace
  const filter = channelId ? { channel_id: channelId } : { task_id: scopeTaskId }
  const refresh = async () => {
    const current = latest.current
    if (!channelId && !scopeTaskId) throw new Error('输入范围尚未确认。')
    try {
      const [result] = await Promise.all([
        current.readWorkspaceHistory(filter),
        current.readWorkspaceState(channelId ? { channel_id: channelId } : undefined).catch(() => undefined),
      ])
      if (current.isCurrent()) { setHistory(result); setHistoryError(null); setError(null) }
    } catch (cause) {
      if (current.isCurrent()) setHistoryError(cause)
      throw cause
    }
  }
  useEffect(() => {
    let active = true
    const read = () => { if (active) void refresh().catch((cause) => { if (active) setError(cause) }) }
    read()
    const timer = setInterval(read, 3000)
    return () => { active = false; clearInterval(timer) }
  }, [workspace.generation, channelId, scopeTaskId])
  const setDraft = (value: string) => { setText(value); storage.writeStorage(draftKey, value) }
  const pending = workspace.pendingMessages.filter((item) => channelId ? (item.target.kind === 'channel_task' || item.target.kind === 'channel_member') && item.target.channel_id === channelId : sameTarget(item.target, target))
  const entries: ChatEntry[] = []
  for (const event of (history?.events ?? []).filter((item) => !query.trim() || JSON.stringify(item.body).toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()))) {
    const body = event.body
    const actor = event.speaker
    const speaker = actor.kind === 'bot' ? workspace.bots.find((bot) => bot.bot_id === actor.bot_id)?.name ?? 'Bot 未加载' : actor.kind === 'human' ? '你' : workspace.nodes.find((node) => node.device_id === actor.device_id)?.name ?? '执行设备'
    if (body.type === 'input_posted' || body.type === 'message_posted') {
      entries.push({ key: event.event_hash, conversationId: event.scope_id, anchor: body.type === 'input_posted', message: { message_id: body.message_id, event_hash: event.event_hash, role: body.type === 'input_posted' ? 'user' : channelId && actor.kind === 'bot' ? 'bot' : body.role, text: body.text, created_at_ms: event.created_at_ms, attachments: body.attachments, ...(body.type === 'input_posted' && body.quotes ? { quotes: body.quotes } : {}), ...(body.type === 'message_posted' ? { in_reply_to: body.in_reply_to, status: body.status, ...(channelId && actor.kind === 'bot' ? { sender: { conversation_id: workspace.bots.find((bot) => bot.bot_id === actor.bot_id)?.conversation_id ?? '', name: speaker } } : {}) } : {}) } })
      if (body.type === 'input_posted' && body.target.kind === 'channel_task' && onReply) { const reply = body.target; entries.push({ key: `reply:${event.event_hash}`, node: <Button type="button" variant="ghost" size="sm" onClick={() => onReply(reply.task_id, reply.bot_id)}><Reply aria-hidden="true" />回复这个任务</Button> }) }
    } else if (body.type === 'work_finished') entries.push({ key: event.event_hash, node: <div className="grid gap-2 rounded-panel border bg-surface p-4"><p className="text-sm font-medium">工作结果 · {body.outcome === 'completed' ? '已完成' : body.outcome === 'interrupted' ? '已停止' : '需要留意'}</p><p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{body.result_text || body.failure_reason || '没有结果文本'}</p>{body.result_text ? <ResultFeedback source={{ kind: 'work_result', scope_id: event.scope_id, work_id: body.work_id, event_hash: event.event_hash }} conversationId={event.scope_id} /> : null}</div> })
    else if (body.type === 'workspace_commanded') {
      const command = body.command
      if (command.kind === 'assignment_progress' && command.result) {
        const assignment = workspace.workspaceState?.assignments.find(item => item.assignment_id === command.assignment_id)
        const submitted = assignment?.submitted_result?.event_hash === event.event_hash ? assignment.submitted_result : null
        const resultTaskId = assignment?.task_id ?? scopeTaskId
        const resultBot = workspace.bots.find(item => item.bot_id === (assignment?.bot_id ?? task?.owner_bot))
        entries.push({ key: event.event_hash, node: <div className="grid gap-2 rounded-panel border bg-surface p-4"><p className="text-sm text-secondary">第 {submitted?.revision ?? command.revision} 版提交的结果，执行状态以任务记录为准</p><p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{submitted?.text ?? command.result}</p>{resultTaskId && resultBot ? <ResultFeedback source={{ kind: 'task_result', scope_id: event.scope_id, task_id: resultTaskId, revision: submitted?.revision ?? command.revision, event_hash: submitted?.event_hash ?? event.event_hash }} conversationId={resultBot.conversation_id} /> : null}</div> })
      }
      else if (command.kind === 'post_channel_message') entries.push({ key: event.event_hash, node: <div className="grid gap-2 rounded-panel border bg-surface p-4"><p className="text-sm text-secondary">{speaker} · 频道记录</p><p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{command.text}</p>{command.attachments.length ? <p className="text-sm text-secondary">{command.attachments.length} 个附件</p> : null}</div> })
      else if (command.kind === 'create_task') { const item = workspace.workspaceState?.tasks.find((task) => task.task_id === command.task_id); if (item) entries.push({ key: event.event_hash, node: <WorkspaceTaskLink task={item} /> }) }
      else if (command.kind === 'revise_task') entries.push({ key: event.event_hash, node: <p className="text-sm text-secondary">任务交代已更新为第 {command.expected_revision + 1} 版。</p> })
      else if (command.kind === 'set_task_gate') entries.push({ key: event.event_hash, node: <p className="text-sm text-secondary">{command.question_id ? '任务已暂停，等待你的确认。' : '确认已完成，任务继续推进。'}</p> })
    }
  }
  const postedIds = new Set((history?.events ?? []).flatMap((event) => event.body.type === 'input_posted' ? [event.body.message_id] : []))
  const questions = workspace.questions.filter((question) => question.target && (channelId ? (question.target.kind === 'channel_task' || question.target.kind === 'channel_member') && question.target.channel_id === channelId : sameTarget(question.target, target)))
  for (const question of questions) entries.push({ key: `question:${question.question_id}`, node: <QuestionCard question={question} inTask /> })
  for (const item of pending) if (!postedIds.has(item.message_id)) entries.push({ key: item.message_id, conversationId: item.conversation_id, anchor: true, message: { message_id: item.message_id, event_hash: item.message_id, role: 'user', text: item.text, created_at_ms: item.created_at_ms, state: 'sending', ...(item.quotes ? { quotes: item.quotes } : {}) } })
  for (const item of pending) entries.push({ key: `delivery:${item.message_id}`, node: <WorkspaceInputStatus pending={item} refresh={refresh} /> })
  const busy = Boolean(task && ['running', 'update_pending'].includes(task.state))
  const historySummary = history ? `已加载最近 ${history.events.length} 条${history.coverage.truncated ? '，更早的记录未加载' : ''}` : historyError ? '历史读取失败' : '正在读取历史'
  const empty = !history || historyError && !history.events.length
    ? <EmptyState className={styles.empty} icon={MessagesSquare} title={historyError ? '暂时无法读取对话记录' : `正在读取${channelId ? '频道' : '任务'}历史`} description={historyError ? '重新读取历史后再搜索；这不代表没有记录。' : ''} action={historyError ? <Button type="button" variant="secondary" onClick={() => void refresh().catch(setError)}>重新读取历史</Button> : undefined} />
    : query.trim()
      ? <EmptyState className={styles.empty} icon={MessagesSquare} title="没有符合关键词的记录" description={history.coverage.truncated ? '仅搜索最近已加载的记录，更早的记录尚未加载。' : '试试其他关键词，或清除搜索查看已加载的记录。'} action={<Button type="button" variant="secondary" onClick={() => setQuery('')}>清除搜索</Button>} />
      : <EmptyState className={styles.empty} icon={MessagesSquare} title={!history.events.length && !history.coverage.truncated ? '发送一条交代开始对话' : '已加载范围内暂无可显示的对话'} description={history.coverage.truncated ? '更早的记录尚未加载，当前范围不代表完整历史。' : history.events.length ? '已读取的记录尚未包含消息或工作结果。' : ''} />
  return <section className={`conversation-screen ${styles.conversation}`} data-composer-idle={!text && !files.length || undefined} aria-label={channelId ? '频道对话' : '任务对话'}>
    <div className={`${styles.search} mx-auto grid w-full max-w-(--page-width) shrink-0 gap-1 px-4 pt-3 text-sm text-secondary sm:px-6`}><Input label={channelId ? '搜索当前频道已加载的记录' : '搜索当前任务已加载的记录'} type="search" value={query} onChange={(event) => setQuery(event.currentTarget.value)} placeholder="输入关键词" /></div>
    {focus?.startsWith('question:') && (!workspace.synced || !workspace.connectionOnline) ? <p role="status" className="px-4 py-2 text-sm text-secondary">{questionFocusSyncPending}</p> : focus?.startsWith('question:') && !questions.some((question) => `question:${question.question_id}` === focus) ? <p role="status" className="px-4 py-2 text-sm text-secondary">{questionFocusGoneInScope(Boolean(channelId))}</p> : null}
    <div className={styles.history} data-conversation-history=""><Chat key={channelId ?? scopeTaskId} entries={entries} empty={empty} focus={focus} /></div>
    <PromptInput value={text} onChange={setDraft} files={files} onFiles={setFiles} hint="" reason={workspace.readOnlyNotice || workspace.writeNotice} disabled={!workspace.canSaveMessages} label={`${busy ? '补充给' : '发给'} ${label}`} sendLabel={inputIntentLabel('continue', busy)} target={<div className={styles.targetControls}>
        {targetControl}
        <InputQueue target={target} channelId={channelId} />
    </div>} onStop={workspace.writable && task && !['completed', 'cancelled', 'deferred'].includes(task.state) ? () => { void (onStop ? onStop() : workspace.stopInputTarget({ target, expected_revision: task.revision })).catch(setError) } : undefined} onSubmit={() => {
      if (!text.trim() && !files.length) return
      const submittedDraft = draft
      if (savingDrafts.current.has(submittedDraft)) return
      savingDrafts.current.add(submittedDraft)
      const submitted = text
      const selectedFiles = files
      setError(null)
      void workspace.sendMessage(submitted, selectedFiles, undefined, { target, intent: promptIntent(submitted), conversation_id: conversationId, supersede: true, ...((expectedRevision ?? task?.revision) !== undefined ? { expected_revision: expectedRevision ?? task?.revision } : {}), onSaved: (input) => { if (!routeActive.current || !workspace.isCurrent()) return; if (draftRef.current === submittedDraft) { setText((current) => { if (current !== submitted) return current; storage.writeStorage(draftKey, ''); return '' }); setFiles((current) => current === selectedFiles ? [] : current) } onSaved?.(input); if (draftRef.current === submittedDraft && !channelId && (input.target.kind === 'task' || input.target.kind === 'channel_task') && input.target.task_id !== scopeTaskId) void navigate({ to: '/tasks/$taskId', params: { taskId: input.target.task_id } }) } }).then((saved) => {
        if (saved && latest.current.isCurrent()) { if (draftRef.current === submittedDraft) { setText((current) => { if (current !== submitted) return current; storage.writeStorage(draftKey, ''); return '' }); setFiles((current) => current === selectedFiles ? [] : current) } void refresh().catch(setError) }
      }).catch(setError).finally(() => { savingDrafts.current.delete(submittedDraft) })
    }}><InlineError error={error} action={{ label: '重新读取', onClick: () => void refresh().catch(setError) }} /><Details label={`${historySummary} · 接收说明`} className={styles.receiptHelp}><p>执行服务是否接收、输入归入哪个回合，请查看每条输入的状态。</p>{historyError && history ? <p>刷新历史失败，当前保留上次读取的记录。</p> : null}</Details></PromptInput>
  </section>
}

export function WorkspaceInputStatus({ pending, refresh }: { pending: PendingMessage; refresh?: () => Promise<void> }) {
  const workspace = useWorkspace()
  const action = useAction()
  const receipt = pending.receipt
  const queued = workspace.workspaceState?.inputs.find((item) => item.conversation_id === pending.conversation_id && item.input.message_id === pending.message_id)
  const releasePending = pending.release_expected_event !== undefined || pending.release_command_id !== undefined
  const inputMissing = pending.rejection_code === 'input_missing'
  const canClose = !inputMissing && pending.delivery === 'accepted' && receipt?.stage === 'refused' && pending.rejection_code !== 'input_conflict' && !releasePending
    && receipt.message_id === pending.message_id && inputTargetKey(receipt.target) === inputTargetKey(pending.target)
  const canDiscard = !inputMissing && pending.delivery === 'saved' && receipt === undefined && pending.rejection_code !== 'input_conflict' && !releasePending
  const canRetry = !inputMissing && workspace.writable && !releasePending && !queued?.cancelled && !queued?.deferred && (pending.delivery === 'saved' && pending.rejection_code === 'input_not_saved' && pending.entry_device_id !== undefined && receipt === undefined || pending.delivery === 'accepted' && receipt?.stage === 'refused' && receipt.retry_safe === true && Boolean(receipt.control_event?.trim()) && pending.rejection_code !== 'input_conflict'
    && receipt.message_id === pending.message_id && inputTargetKey(receipt.target) === inputTargetKey(pending.target))
  const confirmEntry = pending.entry_device_id === undefined && (pending.delivery === 'unknown' || pending.delivery === 'submitting') && !releasePending && workspace.connectionOnline ? workspace.info : null
  return <div role="status" className="grid gap-2 rounded-control bg-surface-muted/60 px-3 py-2 text-sm">
    <p className={pending.rejected || pending.delivery === 'unknown' || receipt?.stage === 'unknown' ? 'text-warning' : 'text-secondary'}>{pendingInputLabel(pending)}</p>
    {receipt?.reason ? <p className="text-secondary">{receipt.reason}</p> : null}
    {confirmEntry ? <p className="text-secondary">最初发给 {confirmEntry.name || '当前连接的设备'} · {confirmEntry.device_id.slice(0, 8)}？</p> : null}
    <div className="flex flex-wrap gap-2">{!inputMissing ? <Button type="button" variant="ghost" size="sm" disabled={Boolean(action.busy)} onClick={() => void action.run('query', async () => { await workspace.queryInput({ message_id: pending.message_id, target: pending.target, conversation_id: pending.conversation_id }); await refresh?.() })}><CircleQuestionMark aria-hidden="true" />查询结果</Button> : null}{canRetry ? <Button type="button" variant="secondary" size="sm" disabled={Boolean(action.busy)} onClick={() => { if (canRetry) void action.run('retry-input', () => workspace.retryPendingMessage(pending.message_id)) }}>重试原输入</Button> : null}{canClose || canDiscard ? <Button type="button" variant="ghost" size="sm" disabled={Boolean(action.busy)} onClick={() => void action.run('release', () => workspace.releaseMessagePending(pending.message_id))}>{canClose ? '关闭提醒' : '不再发送'}</Button> : null}</div>
    {confirmEntry ? <Button type="button" variant="secondary" size="sm" className="justify-self-start" disabled={Boolean(action.busy)} onClick={() => void action.run('confirm-input-entry', async () => { await workspace.confirmInputEntry(pending.message_id, confirmEntry.device_id); await refresh?.() })}>确认原设备并查询</Button> : null}
    <InlineError error={action.error} />
  </div>
}

function WorkspaceTaskContext({ task, reading = false }: { task: WorkspaceTask; reading?: boolean }) {
  const workspace = useWorkspace()
  const [context, setContext] = useState<ScopeContext | null>(null)
  const [error, setError] = useState<unknown>(null)
  const latest = useRef(workspace)
  latest.current = workspace
  const target: InputTarget = task.channel_id ? { kind: 'channel_task', channel_id: task.channel_id, task_id: task.task_id, bot_id: task.owner_bot } : { kind: 'task', task_id: task.task_id }
  useEffect(() => {
    let active = true
    setContext(null); setError(null)
    void latest.current.readScopeContext({ target }).then((value) => { if (active) { setContext(value); setError(null) } }, (cause) => { if (active) setError(cause) })
    return () => { active = false }
  }, [task.task_id, task.revision, workspace.generation])
  const assignment = workspace.workspaceState?.assignments.find((item) => item.assignment_id === task.current_assignment)
  return <div className={`${reading ? styles.contextReading : ''} grid max-h-[40dvh] gap-3 overflow-y-auto rounded-panel bg-surface-muted/50 p-3 text-sm`} aria-label="任务上下文和来源">
    <div className="flex flex-wrap items-center gap-2"><BrainCircuit aria-hidden="true" className="size-4" /><h3 className="font-medium">本轮来源</h3><StatusPill>任务独立对话</StatusPill></div>
    <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">原始交代 · {task.request}</p><p>期望结果 · {task.expected_result}</p>{assignment?.work_id ? <RoutedAction variant="secondary" size="sm" className="justify-self-start" to="/b/$botId/work/$workId" params={{ botId: task.owner_bot, workId: assignment.work_id }}>查看执行工作</RoutedAction> : null}
    <p>任务第 {task.revision} 版{assignment ? ` · 当前执行从第 ${assignment.started_revision} 版开始` : ' · 尚未读到执行尝试'}</p>
    <p>依赖任务 · {task.dependencies.length ? task.dependencies.map((id) => workspace.workspaceState?.tasks.find((item) => item.task_id === id)?.title ?? id).join('、') : '无'}</p>
    <Details label="来源与固定依据"><p className="break-all">任务来源事件 · {task.request_event}</p>{task.source_events.map((source) => <p key={source} className="break-all">引用来源 · {source}</p>)}{assignment ? <p className="break-all">本轮依据 · {JSON.stringify(assignment.basis)}</p> : null}</Details>
    <p className="text-secondary">任务历史和 Bot 的长期记忆分别保存。执行服务的会话缓存由执行设备管理。本轮采用的内容以来源记录为准，补充的接收与回合归属以输入状态为准。</p>
    <Button type="button" variant="ghost" size="sm" className="justify-self-start" onClick={() => { setError(null); void workspace.readScopeContext({ target }).then(setContext, setError) }}>重新读取上下文</Button>
    <InlineError error={error} />
    {context?.available ? <ScopeContextDetails context={context.context} /> : <><p className="text-secondary">{context ? context.reason === 'scope_has_not_run' ? '这个任务尚未运行；实际执行后才会提供本轮上下文。' : context.reason ? '暂时无法提供这个任务的上下文。可以重新读取。' : '这个任务尚无可用的上下文。' : error ? '本次未读到任务上下文。' : '正在查询这个任务的上下文。'}</p>{context?.reason ? <Details label="上下文状态详情"><p className="[overflow-wrap:anywhere]">状态标识 · {context.reason}</p></Details> : null}</>}
    <RoutedAction variant="ghost" size="sm" className="justify-self-start" to="/b/$botId" params={{ botId: task.owner_bot }}>打开 Bot 上下文</RoutedAction>
  </div>
}

export function ScopeContextDetails({ context }: { context: ContextProjection }) {
  return <div role="region" className="grid gap-3 text-sm" aria-label="实际上下文来源与补充回执">
    <h3 className="font-medium">本轮上下文引用</h3>
    <p className="text-secondary">{context.stage === 'compiled' ? '上下文已整理，尚未确认执行服务收到。' : '以下来源来自这个执行范围的上下文编译记录。'}</p>
    <ul className="flex flex-wrap gap-x-4 gap-y-1">{contextSourceSummary(context.sources).map(({ kind, label, count }) => <li key={kind}>{label} {count} 项</li>)}</ul>
    <p>因预算省略 · 消息 {context.coverage.messages_omitted} 条 · 附件 {context.coverage.attachments_omitted} 个 · 记忆 {context.coverage.memory_omitted} 条</p>
    {context.sources_omitted ? <p className="text-secondary">另有 {context.sources_omitted} 个来源引用未在这份有界记录中展开。</p> : null}
    <Details label="查看来源引用"><ul className="grid gap-2">{context.sources.map((source, index) => <li key={`${source.kind}:${index}`} className="break-all">{contextSourceLabels[source.kind]} · {source.reference ?? source.event_id ?? (source.author ? `${source.author}:${source.seq ?? ''}` : '未提供引用编号')}</li>)}</ul></Details>
    <div className="grid gap-2"><h3 className="font-medium">补充归属</h3>{context.inputs.length ? context.inputs.map((input, index) => <div key={input.message_id} className="grid gap-1 rounded-control bg-background/70 p-2"><p>第 {index + 1} 条补充 · {inputReceiptDescriptor[input.stage].label}</p><Details label="消息和回合编号"><p className="break-all">消息 · {input.message_id}</p><p className="break-all">目标回合 · {input.expected_turn_id}</p><p className="break-all">实际回合 · {input.actual_turn_id ?? '尚未确认'}</p></Details></div>) : <p className="text-secondary">这个范围的上下文记录没有补充回执。</p>}{context.inputs_omitted ? <p className="text-secondary">另有 {context.inputs_omitted} 条补充回执未展开。</p> : null}</div>
  </div>
}
