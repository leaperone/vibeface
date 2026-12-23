import { BotFace } from '@/components/app/bot-face'
import { Details } from '@/components/arc/product-kit'
import { openSchedule } from '@/features/workspace/bot-panel'
import { ActionButton } from '@/features/workspace/present'
import { cn } from '@/lib/utils'
import { avatarChangeWords } from '@vibeface/client/avatar/pick.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { providerNames } from '@vibeface/client/lib/node.ts'
import { changeCopy,changeTitle,firedAt,formatWhen,lineDiff,overwriteCopy,restoreRequest,scheduleDetail,scheduleFrequency,type DiffLine } from '@vibeface/client/workspace/bot-settings.ts'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { nodeName } from '@vibeface/client/workspace/labels.ts'
import type { AvatarEdit,BotChange,BotChangeRecord,BotSchedule,BotSkill,Overwritten,ScheduleView,SkillSet } from '@vibeface/client/workspace/types.ts'
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { AlarmClock,ArrowRight,BookOpen,Bot,CircleCheck,CirclePause,Cpu,Minus,NotebookPen,Plus,Repeat,ScrollText,Smile,Trash2,TriangleAlert,Undo2,type LucideIcon } from 'lucide-react'
import { useId,type ReactNode } from 'react'

/**
 * What one turn of the conversation changed, item by item, before → after. `schedules` are the conversation's schedules now;
 * `overwritten` the changes another device replaced without seeing them.
 */
export function ChangeCard({ records, schedules, overwritten }: { records: BotChangeRecord[]; schedules: readonly ScheduleView[]; overwritten: readonly Overwritten[] }) {
  const id = useId()
  const changes = records.map((record) => record.change)
  return <section aria-labelledby={id} className="grid gap-3 rounded-panel border bg-surface  p-4">
    <header className="flex items-center gap-2">
      <CircleCheck aria-hidden="true" className="size-4 shrink-0 text-success" />
      <h3 id={id} className="text-sm font-medium text-secondary">{changeTitle(changes)}</h3>
    </header>
    <ul className="grid gap-4">
      {records.map((record) => <ChangeRows key={record.change_id} change={record.change} conversationId={record.conversation_id} schedules={schedules}
        overwritten={overwritten.filter((item) => item.change_id === record.change_id)} />)}
    </ul>
  </section>
}

function ChangeRows({ change, conversationId, schedules, overwritten }: { change: BotChange; conversationId: string; schedules: readonly ScheduleView[]; overwritten: readonly Overwritten[] }) {
  if (change.kind === 'profile') {
    const note = (field: Overwritten['field']) => {
      const item = overwritten.find((entry) => entry.field === field)
      return item ? <OverwrittenNote item={item} change={change} conversationId={conversationId} /> : null
    }
    return <>
      {change.name ? <Row icon={Bot} label="名称"><BeforeAfter before={change.name.before} after={change.name.after} />{note('name')}</Row> : null}
      {change.instructions ? <Row icon={ScrollText} label="说明"><DiffLines lines={lineDiff(change.instructions.before, change.instructions.after)} />{note('instructions')}</Row> : null}
      {change.model ? <Row icon={Cpu} label='模型' tag={providerNames[change.model.provider]}><BeforeAfter before={change.model.before || changeCopy.deviceDefault} after={change.model.after || changeCopy.deviceDefault} />{note('model')}</Row> : null}
      {change.reasoning_effort ? <Row icon={Cpu} label={changeCopy.reasoningEffort} tag={providerNames[change.reasoning_effort.provider]}><BeforeAfter before={change.reasoning_effort.before || changeCopy.deviceDefault} after={change.reasoning_effort.after || changeCopy.deviceDefault} />{note('reasoning_effort')}</Row> : null}
      {change.skills ? <Row icon={BookOpen} label='Skill'><BeforeAfter before={skillCount(change.skills.before)} after={skillCount(change.skills.after)} />{note('skills')}</Row> : null}
      {change.avatar ? <Row icon={Smile} label='长相'><AvatarChange edit={change.avatar} conversationId={conversationId} />{note('avatar')}</Row> : null}
    </>
  }
  if (change.kind === 'skill') return <SkillRow before={change.before} after={change.after} />
  if (change.kind === 'memory') return <MemoryRow before={change.before} after={change.after} />
  return <ScheduleRow id={change.schedule_id} before={change.before} after={change.after} current={schedules.find((schedule) => schedule.schedule_id === change.schedule_id)} />
}

/** Another device's write replaced this setting without seeing it: what it is now, and setting it back the usual way. */
function OverwrittenNote({ item, change, conversationId }: { item: Overwritten; change: BotChange; conversationId: string }) {
  const workspace = useWorkspace()
  const { directory } = useDevice()
  const bot = workspace.bots.find((entry) => entry.conversation_id === conversationId)
  const request = restoreRequest(item, change)
  const restore = async () => {
    if (!bot || !request) return
    if ('avatar' in request) await workspace.setBotAvatar(conversationId, bot.avatar_version, request.avatar)
    else await workspace.sendMessage(request.text)
  }
  return <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-sm">
    <p className="flex min-w-0 items-start gap-1.5 text-warning [overflow-wrap:anywhere]">
      <TriangleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
      {overwriteCopy.line(item, bot?.name ?? '这个 Bot', nodeName(item.by, { nodes: workspace.nodes, directory }))}
    </p>
    {bot && request ? <ActionButton variant="ghost" action={restore}><Undo2 aria-hidden="true" />{overwriteCopy.restore}</ActionButton> : null}
  </div>
}

const skillCount = (set: SkillSet) => set === null ? '全部' : `${set.length} 个`

function Row({ icon: Icon, label, tag, removed, children }: { icon: LucideIcon; label: ReactNode; tag?: string; removed?: boolean; children?: ReactNode }) {
  return <li className="grid grid-cols-[1rem_minmax(0,1fr)] gap-x-3">
    <Icon aria-hidden="true" className="mt-1 size-4 text-secondary" />
    <div className="grid min-w-0 gap-1">
      <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 [overflow-wrap:anywhere]">
        <span className={cn('font-medium', removed && 'text-secondary line-through')}>{label}</span>
        {tag ? <span className="text-sm text-secondary">{tag}</span> : null}
      </p>
      {children}
    </div>
  </li>
}

/** "Old → new" inline, wrapping when long. */
function BeforeAfter({ before, after, className }: { before: string; after: string; className?: string }) {
  return <p className={cn('flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 [overflow-wrap:anywhere]', className)}>
    <span className="text-secondary">{before}</span>
    <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    <span className="sr-only">改为</span>
    <span>{after}</span>
  </p>
}

/** The face before and after, drawn and read out in words; spacing and tilt come from the bot's id, so a deleted bot's is a guess. */
function AvatarChange({ edit, conversationId }: { edit: AvatarEdit; conversationId: string }) {
  const botId = useWorkspace().bots.find((bot) => bot.conversation_id === conversationId)?.bot_id ?? conversationId
  return <p role='img' aria-label={avatarChangeWords(botId, edit.before, edit.after)} className='flex items-center gap-2'>
    <BotFace bot={{ bot_id: botId, avatar: edit.before }} mood='idle' size={28} still />
    <ArrowRight aria-hidden='true' className='size-4 shrink-0 text-secondary' />
    <BotFace bot={{ bot_id: botId, avatar: edit.after }} mood='idle' size={28} still />
  </p>
}

/** Removed lines struck through, added lines highlighted; long diffs fold after a few lines. */
function DiffLines({ lines, limit = 6 }: { lines: DiffLine[]; limit?: number }) {
  if (!lines.length) return <p className="text-sm text-secondary">只调整了空行</p>
  const shown = lines.length > limit ? lines.slice(0, limit - 2) : lines
  const rest = lines.slice(shown.length)
  return <>
    <DiffList lines={shown} />
    {rest.length ? <Details label={`还有 ${rest.length} 行`}><DiffList lines={rest} /></Details> : null}
  </>
}

function DiffList({ lines }: { lines: DiffLine[] }) {
  return <ul className="grid gap-0.5 text-base">
    {lines.map((line, index) => {
      const added = line.kind === 'added'
      return <li key={index} className={cn('flex min-w-0 gap-2 rounded-control px-2 py-0.5 whitespace-pre-wrap [overflow-wrap:anywhere] [word-break:normal]', added ? 'bg-success-subtle text-foreground' : 'text-secondary')}>
        {added ? <Plus aria-hidden="true" className="mt-1 size-4 shrink-0 text-success" /> : <Minus aria-hidden="true" className="mt-1 size-4 shrink-0" />}
        <span className="sr-only">{added ? '新增：' : '删去：'}</span>
        <span className={cn('min-w-0', !added && 'line-through')}>{line.text}</span>
      </li>
    })}
  </ul>
}

function SkillRow({ before, after }: { before: BotSkill | null; after: BotSkill | null }) {
  const skill = after ?? before!
  const renamed = before && after && before.name !== after.name
  const body = !after ? null : !before ? <p className="whitespace-pre-wrap text-foreground [word-break:normal] [overflow-wrap:anywhere]">{after.body}</p>
    : before.body !== after.body ? <DiffLines lines={lineDiff(before.body, after.body)} limit={Infinity} /> : null
  return <Row icon={BookOpen} label={skill.name} tag={!before ? changeCopy.newSkill : !after ? changeCopy.deleted : changeCopy.updated} removed={!after}>
    {renamed ? <BeforeAfter className="text-sm" before={before.name} after={after.name} /> : null}
    {after?.description ? <p className="text-sm text-secondary">{after.description}</p> : null}
    {body ? <Details label={before ? '内容改动' : '内容'}>{body}</Details> : null}
  </Row>
}

/**
 * A one-time schedule shows when it runs. A repeating one shows its next run from the schedule as it is now,
 * so a card for a removed, paused or finished one shows none.
 */
function ScheduleRow({ id, before, after, current }: { id: string; before: BotSchedule | null; after: BotSchedule | null; current?: ScheduleView }) {
  const { data } = useWorkspace()
  const schedule = after ?? before!
  const once = schedule.every_minutes === undefined
  const fired = once ? firedAt(data?.messages ?? [], id, schedule.first_run_at_ms) : null
  const icon = once ? AlarmClock : Repeat
  const tag = !before ? changeCopy.newSchedule : !after ? changeCopy.deleted : before.enabled !== after.enabled ? (after.enabled ? changeCopy.restored : changeCopy.paused) : changeCopy.updated
  if (!after) return <Row icon={icon} label={schedule.name} tag={tag} removed />
  const frequency = scheduleFrequency(after), previous = before ? scheduleFrequency(before) : frequency
  const next = once ? after.first_run_at_ms : current?.enabled ? current.next_run_at_ms : null
  const detail = scheduleDetail(after)
  // One still listed opens the bot panel on it, where it is paused, resumed or deleted.
  const label = current && fired === null ? <Button variant="ghost" type="button" className="text-left underline-offset-4 " onClick={() => openSchedule(current.schedule_id)}>{after.name}</Button> : after.name
  return <Row icon={icon} label={label} tag={tag}>
    {before && before.name !== after.name ? <BeforeAfter className="text-sm" before={before.name} after={after.name} /> : null}
    {previous !== frequency ? <BeforeAfter className="text-sm" before={previous} after={frequency} /> : null}
    <p className="flex flex-wrap items-center gap-x-2 text-sm text-secondary tabular-nums">
      {previous === frequency ? <span>{frequency}</span> : null}
      {/* A repeating schedule no longer listed was deleted since; one listed says whether it is paused now, not then. */}
      {fired !== null ? <span className="inline-flex items-center gap-1"><CircleCheck aria-hidden="true" className="size-4" />已提醒 {formatWhen(fired)}</span>
        : !once && !current ? <span className="inline-flex items-center gap-1"><Trash2 aria-hidden="true" className="size-4" />现已删除</span>
        : !(current ?? after).enabled ? <span className="inline-flex items-center gap-1"><CirclePause aria-hidden="true" className="size-4" />{current && after.enabled ? '现已暂停' : changeCopy.paused}</span>
        : next !== null ? <span>{once ? '' : '下次 '}{formatWhen(next)}</span> : null}
    </p>
    {detail ? <Details label="要做的事"><p className="whitespace-pre-wrap text-foreground [word-break:normal] [overflow-wrap:anywhere]">{detail}</p></Details> : null}
  </Row>
}

function MemoryRow({ before, after }: { before: string | null; after: string | null }) {
  if (!after) return <Row icon={NotebookPen} label={before} tag={changeCopy.forgotten} removed />
  if (!before) return <Row icon={NotebookPen} label={after} tag={changeCopy.newNote} />
  return <Row icon={NotebookPen} label="笔记" tag={changeCopy.updated}><BeforeAfter before={before} after={after} /></Row>
}
