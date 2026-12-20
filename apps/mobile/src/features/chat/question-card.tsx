import { Textarea } from '@/components/arc/textarea'
import * as Haptics from 'expo-haptics'
import { Link } from 'expo-router'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { humanError } from '@vibeface/client/lib/errors.ts'
import { providerNames } from '@vibeface/client/lib/node.ts'
import { answerText, approvalNote, attentionLabel, approvalTask, browserTakeoverHint, bulkIgnoreConfirmAfterMs, bulkIgnoreLabels, bulkIgnoreSummary, questionCardCopy, questionMeta, questionParts, settledAnswer, settledLabel, sharedProject } from '@vibeface/client/workspace/questions.ts'
import type { AnswerResult } from '@vibeface/client/workspace/types.ts'
import { ArrowUp, CircleAlert, CircleCheck, CircleSlash, CircleX, FolderOpen, Hand, Info, ListChecks, LoaderCircle, MessageCircleQuestionMark, Laptop, RotateCw, TriangleAlert, type LucideIcon } from 'lucide-react-native'
import { useRef, useState } from 'react'
import { AccessibilityInfo, Platform, Pressable, View } from 'react-native'
import { ErrorText } from '@/components/action'
import { ActionCard, providerIcons, type Tone } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { useLive } from '@/data/live'
import { deviceIcon } from '@/features/devices/device-icon'
import type { Question } from '@/data/types'
import { touchRow } from '@/lib/layout'
import { cn } from '@/lib/utils'

const looks: Record<Question['severity'], { icon: LucideIcon; tone: Tone }> = {
  urgent: { icon: TriangleAlert, tone: 'warning' },
  attention: { icon: MessageCircleQuestionMark, tone: 'warning' },
  info: { icon: Info, tone: 'info' },
}

/**
 * As on the web, a choice sends on tap, the last line takes a written answer, and a new message in the chat sets it aside.
 * Answered or closed, it shows the result. `answer`: the chat's message answering it, shown here instead of as a bubble.
 * `inTask`: inside the task's own page, which already names the task, device and folder.
 */
export function QuestionCard({ question, answer, inTask = false }: { question: Question; answer?: string; inTask?: boolean }) {
  const workspace = useWorkspace()
  const shared = useLive()
  const { ready } = useDevice()
  const [text, setText] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [result, setResult] = useState<AnswerResult | null>(null)
  const running = useRef(false)
  const attempted = useRef('')
  const id = question.question_id
  const inputTarget = question.target
  const taskScope = inputTarget?.kind === 'task' || inputTarget?.kind === 'channel_task' ? inputTarget.task_id : null
  const standing = question.answer?.text ?? answer
  const settled = settledAnswer(standing, shared?.answered[id] ?? (result?.status === 'closed' ? undefined : result?.text), question.answer?.author, ready?.principal.device_id)
  const displayAnswer = (value: string) => answerText(question, value)
  // A held approval takes the Node's own actions; 忽略 or the person's own words decline it and stay as the reason.
  const note = approvalNote(question)
  const raced = result?.status === 'already_answered' && settled?.text === result.text && result.text !== attempted.current
  const elsewhere = settled?.elsewhere || raced
  const warned = settled?.beaten || raced
  const { ask, detail } = questionParts(question.text)
  const member = workspace.members.find((item) => item.device_id === question.about.node)
  // Read back later, an answered approval says which task on which device it settled.
  const heldTask = inTask ? null : approvalTask(question, [...shared?.openWorks ?? [], ...shared?.data?.works ?? []])
  const about = heldTask ? `${heldTask} · ${member?.name ?? '另一台设备'}` : undefined
  if (settled) {
    const { label, mark } = settledLabel(question, settled.text)
    return <Settled icon={warned ? CircleAlert : mark === 'ignored' ? CircleSlash : mark === 'declined' ? CircleX : CircleCheck} className={warned ? 'text-warning' : mark === 'ignored' ? undefined : mark === 'declined' ? 'text-danger' : 'text-success'} ask={ask} detail={detail} about={about}>{elsewhere ? questionCardCopy.answeredElsewhere(displayAnswer(settled.text)) : label}</Settled>
  }
  if (question.closed || result?.status === 'closed') return <Settled icon={CircleSlash} ask={ask} detail={detail} about={about}>{questionCardCopy.expired}</Settled>

  const pending = shared?.pendingAnswers.find((item) => item.question_id === id)
  const disabled = !shared?.writable || busy !== null
  const send = async (key: string, value: string) => {
    if (disabled || running.current || pending && value !== pending.text) return
    running.current = true
    attempted.current = value.trim()
    setBusy(key)
    setError('')
    try {
      setResult(await workspace.actions.answer(question, value))
      void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success)
    } catch (caught) {
      setError(humanError(caught instanceof Error ? caught.message : '', undefined, '这次回答'))
    } finally {
      running.current = false
      setBusy(null)
    }
  }
  const { approval, task, local } = questionMeta(question, shared?.openWorks ?? [], workspace.bots, ready?.entry.device_id)
  const project = question.about.cwd ? sharedProject(question.about.cwd, question.about.node, shared?.nodes ?? []) : null
  const { icon, tone } = looks[question.severity]
  return <ActionCard kind="approval" icon={approval ? Hand : icon} tone={tone} title={ask}>
    <Text className="text-sm text-muted">{attentionLabel(question)}{question.attention?.device_id ? ` · 处理设备 ${workspace.members.find((item) => item.device_id === question.attention?.device_id)?.name ?? '运行设备'}` : ''}</Text>
    {note ? <Text className="text-sm text-muted">{note}</Text> : null}
    {question.attention?.kind === 'browser_takeover' ? <Text className="text-sm text-muted">{browserTakeoverHint}</Text> : null}
    {detail ? <Text className="text-base">{detail}</Text> : null}
    {inTask ? null : <View className="flex-row flex-wrap items-center gap-x-3 gap-y-1">
      {taskScope ? <Link href={`/task/${taskScope}`} asChild><Pressable accessibilityRole="link" className={cn(touchRow, 'flex-row items-center gap-1 active:opacity-60')}><Icon as={ListChecks} className="size-4 text-muted" /><Text className="text-sm underline">{questionCardCopy.openTask}</Text></Pressable></Link> : null}
      {task ? <Link href={`/b/${task.bot_id}/work/${task.work_id}`} asChild>
        <Pressable accessibilityRole="link" accessibilityLabel={`任务 ${task.title}`} className={cn(touchRow, 'min-w-0 flex-row items-center gap-1 active:opacity-60')}>
          <Icon as={ListChecks} className="size-4 text-muted" />
          <Text numberOfLines={1} className="text-sm text-muted underline">{task.title}</Text>
        </Pressable>
      </Link> : null}
      {question.about.agent ? <Meta icon={providerIcons[question.about.agent]} label="来自">{providerNames[question.about.agent]}</Meta> : null}
      {project ? <Meta icon={FolderOpen} label="项目">{project.name}</Meta> : null}
      {local ? null : <Meta icon={member ? deviceIcon(member) : Laptop} label="设备">{member?.name ?? '另一台设备'}</Meta>}
    </View>}
    {pending ? <View role="status" className="gap-2">
      <Text className="text-base">{displayAnswer(pending.text)}</Text>
      <Text className="text-sm text-muted">{busy !== null ? questionCardCopy.sending : questionCardCopy.undelivered}</Text>
      <Button variant="secondary" className="self-start" disabled={disabled} accessibilityState={{ disabled, busy: busy === 'retry' }} onPress={() => void send('retry', pending.text)}>
        <Icon as={busy === 'retry' ? LoaderCircle : RotateCw} /><Text>{questionCardCopy.retry}</Text>
      </Button>
    </View> : <View className="gap-2">
      {question.choices.map((choice, index) => {
        const riskLabel = choice.risk === 'high' ? questionCardCopy.highRisk : choice.risk === 'medium' ? questionCardCopy.mediumRisk : undefined
        const choiceAccessibilityLabel = [displayAnswer(choice.label), choice.recommended ? questionCardCopy.recommended : undefined, riskLabel, choice.description].filter(Boolean).join('，')
        return <Button variant="ghost" key={index} accessibilityRole="button" accessibilityLabel={choiceAccessibilityLabel} accessibilityState={{ disabled, busy: busy === `choice:${index}` }} disabled={disabled} onPress={() => void send(`choice:${index}`, choice.label)}
        className={cn(row, 'active:bg-surface-muted', disabled && 'opacity-50')}>
        {/* The one choice that approves a held request reads as the primary action. */}
        {busy === `choice:${index}` ? <Icon as={LoaderCircle} className="mt-0.5 size-4 text-muted" /> : <Text className={cn('w-4 text-center', choice.action === 'allow_once' ? 'text-accent' : 'text-muted')}>{index + 1}</Text>}
        <View className="min-w-0 flex-1 gap-1">
          <View className="flex-row flex-wrap items-center gap-1.5">
            <Text className={cn('min-w-0 font-medium', choice.action === 'allow_once' && 'text-accent')}>{displayAnswer(choice.label)}</Text>
            {choice.recommended ? <Text className="rounded-control bg-surface-muted px-1.5 py-0.5 text-xs font-medium text-accent">{questionCardCopy.recommended}</Text> : null}
            {choice.risk === 'high' ? <Text className="rounded-control bg-surface-muted px-1.5 py-0.5 text-xs font-medium text-danger">{questionCardCopy.highRisk}</Text> : choice.risk === 'medium' ? <Text className="rounded-control bg-surface-muted px-1.5 py-0.5 text-xs font-medium text-warning">{questionCardCopy.mediumRisk}</Text> : null}
          </View>
          {choice.description ? <Text className="text-xs text-muted">{choice.description}</Text> : null}
        </View>
      </Button>
      })}
      <View className="flex-row items-end gap-2">
        <Textarea maxFontSizeMultiplier={2} accessibilityLabel={questionCardCopy.yourAnswer} placeholder={question.choices.length ? questionCardCopy.orWrite : questionCardCopy.writeAnswer}
          className="max-h-40 min-h-11 flex-1 text-base" value={text} maxLength={4000} editable={!disabled}
          multiline textAlignVertical="top" submitBehavior="newline" onChangeText={(value) => { setText(value); setError('') }} />
        <Button iconOnly accessibilityLabel={questionCardCopy.sendAnswer} disabled={disabled || !text.trim()} accessibilityState={{ disabled: disabled || !text.trim(), busy: busy === 'answer' }} onPress={() => void send('answer', text)}>
          <Icon as={busy === 'answer' ? LoaderCircle : ArrowUp} />
        </Button>
      </View>
    </View>}
    <ErrorText error={error} />
  </ActionCard>
}

const row = 'min-h-12 flex-row items-start gap-3 rounded-control border border-border bg-surface px-3 py-3'

function Settled({ icon, className, ask, detail, about, children }: { icon: LucideIcon; className?: string; ask: string; detail: string; about?: string; children: string }) {
  return <View role="status" className="min-h-9 flex-row items-start gap-2 py-2">
    <Icon as={icon} className={cn('mt-0.5 size-4 text-muted', className)} />
    <View className="min-w-0 flex-1 gap-0.5">
      {about ? <View className="min-w-0 flex-row items-center gap-1"><Icon as={ListChecks} className="size-3.5 text-muted" /><Text numberOfLines={1} className="shrink text-sm text-muted">{about}</Text></View> : null}
      <Text className="text-sm text-muted"><Text className="text-sm text-muted" numberOfLines={1}>{ask}</Text>{' · '}<Text className="text-sm">{children}</Text></Text>
      {detail ? <Text className="text-sm text-muted">{detail}</Text> : null}
    </View>
  </View>
}

function Meta({ icon, label, children }: { icon: LucideIcon; label: string; children: string }) {
  return <View accessible accessibilityLabel={`${label} ${children}`} className="min-w-0 flex-row items-center gap-1">
    <Icon as={icon} className="size-4 text-muted" />
    <Text numberOfLines={1} className="text-sm text-muted">{children}</Text>
  </View>
}

/**
 * Ignores every given question. The first press asks and says what it costs; 确认 does it, 取消 takes it back, and the
 * line under it says how it ended. The question is asked about the cards shown then: when that set changes, it has to
 * be asked again. While it runs the cards leave the list one by one, so the run keeps the set it started with and
 * stays on screen until it ends.
 */
export function IgnoreQuestions({ questions }: { questions: readonly Question[] }) {
  const live = useLive()
  const shown = questions.map((question) => question.question_id).join('\n')
  const [asked, setAsked] = useState<{ shown: string; at: number } | null>(null)
  const [running, setRunning] = useState<readonly Question[] | null>(null)
  const [note, setNote] = useState('')
  const [error, setError] = useState('')
  if (!live || !questions.length && !running && !note) return null
  const labels = bulkIgnoreLabels(running ?? questions)
  const busy = running !== null
  const say = (text: string) => { if (Platform.OS === 'ios') AccessibilityInfo.announceForAccessibility(text) }
  const ask = () => { setNote(''); setError(''); setAsked({ shown, at: Date.now() }); say(`${labels.confirm}？${labels.consequence}`) }
  const ignore = async () => {
    if (!asked || Date.now() - asked.at < bulkIgnoreConfirmAfterMs) return
    setRunning(questions)
    try { const summary = bulkIgnoreSummary(await live.ignoreQuestions(questions)); setNote(summary); say(summary) }
    catch (cause) { setError(humanError(cause instanceof Error ? cause.message : '', undefined, '这次忽略')) }
    setRunning(null)
    setAsked(null)
  }
  return <View className="items-end gap-2">
    {!questions.length && !busy ? null : !busy && asked?.shown !== shown ? <Button variant="ghost" disabled={!live.writable} accessibilityState={{ disabled: !live.writable }} onPress={ask}>
      <Icon as={CircleSlash} /><Text>{labels.ask}</Text>
    </Button> : <>
      <Text accessibilityLiveRegion="polite" className="text-right text-sm text-secondary">{labels.consequence}</Text>
      <View className="flex-row flex-wrap justify-end gap-2">
        <Button variant="ghost" disabled={busy} onPress={() => setAsked(null)}><Text>取消</Text></Button>
        <Button variant="danger" disabled={busy} accessibilityState={{ disabled: busy, busy }} onPress={() => void ignore()}>
          <Icon as={busy ? LoaderCircle : CircleSlash} /><Text>{labels.confirm}</Text>
        </Button>
      </View>
    </>}
    {note ? <Text accessibilityLiveRegion="polite" className="text-right text-sm text-secondary">{note}</Text> : null}
    <ErrorText error={error} />
  </View>
}
