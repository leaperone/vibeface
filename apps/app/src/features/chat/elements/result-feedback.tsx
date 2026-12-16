import { Details,InlineError,useAction } from '@/components/arc/product-kit'
import { Link } from '@tanstack/react-router'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { feedbackComposerCopy,feedbackDraftKeptError,feedbackLabel,feedbackMessage,feedbackReference,feedbackSavedStatus,validFeedbackSource,type FeedbackSource } from '@vibeface/client/workspace/feedback.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { useRef,useState } from 'react'

type Draft = { source: FeedbackSource; botId: string; botName: string; conversationId: string; generation: number; text: string }
type Saved = Draft & { messageId: string | null }

export function ResultFeedback({ source, conversationId }: { source: FeedbackSource; conversationId: string }) {
  const workspace = useWorkspace()
  const bot = workspace.bots.find(item => item.conversation_id === conversationId)
  const [draft, setDraft] = useState<Draft | null>(null)
  const [saved, setSaved] = useState<Saved | null>(null)
  const sending = useRef(false)
  const action = useAction()
  if (!bot || !validFeedbackSource(source)) return null
  const changed = draft !== null && draft.generation !== workspace.generation
  const save = () => {
    if (!draft || changed || sending.current) return
    sending.current = true
    void action.run('feedback', async () => {
      try {
        let messageId: string | null = null
        const recorded = await workspace.sendMessage(feedbackMessage(draft.source, draft.conversationId, draft.text), [], undefined, { target: { kind: 'bot_main', bot_id: draft.botId }, intent: 'continue', conversation_id: draft.conversationId, onSaved: input => { if (input.conversation_id === draft.conversationId && input.target.kind === 'bot_main' && input.target.bot_id === draft.botId && input.message_id) messageId = input.message_id } })
        if (!recorded) throw new Error(feedbackDraftKeptError)
        setSaved({ ...draft, messageId }); setDraft(null)
      } finally { sending.current = false }
    })
  }
  return <div className="grid min-w-0 gap-2">
    {!draft ? <Button type="button" variant="ghost" size="sm" className="justify-self-start" onClick={() => { setDraft({ source: { ...source }, botId: bot.bot_id, botName: bot.name, conversationId, generation: workspace.generation, text: '' }); setSaved(null); action.clear() }}>{feedbackComposerCopy.start}</Button> : <div className="grid min-w-0 gap-3">
      <p className="text-sm font-medium">{feedbackComposerCopy.heading(feedbackLabel(draft.source), draft.botName)}</p>
      <p className="text-sm text-secondary">{feedbackComposerCopy.note}</p>
      <Details label={feedbackComposerCopy.viewReference}><p className="whitespace-pre-wrap break-all text-sm">{feedbackReference(draft.source)}</p></Details>
      <Textarea label={feedbackComposerCopy.field} rows={3} value={draft.text} maxLength={32000} disabled={action.busy !== null} onChange={event => setDraft({ ...draft, text: event.currentTarget.value })} />
      {changed ? <p role="status" className="text-sm text-warning">{feedbackComposerCopy.switched}</p> : null}
      <div className="flex flex-wrap gap-2"><Button type="button" disabled={!workspace.canSaveMessages || action.busy !== null || changed || !draft.text.trim()} onClick={save}>{action.busy ? feedbackComposerCopy.saving : feedbackComposerCopy.send}</Button><Button type="button" variant="ghost" disabled={action.busy !== null} onClick={() => { setDraft(null); action.clear() }}>{feedbackComposerCopy.cancel}</Button></div>
    </div>}
    <InlineError error={action.error} />
    {saved ? <div role="status" className="grid gap-1 text-sm text-secondary"><p>{feedbackSavedStatus(saved.botName, saved.messageId)}</p><Link to="/b/$botId" params={{ botId: saved.botId }} search={saved.messageId ? { message: saved.messageId } : {}} className="inline-flex min-h-11 w-fit items-center underline underline-offset-4">{saved.messageId ? feedbackComposerCopy.viewMessage : feedbackComposerCopy.openMainChat}</Link>{saved.source.kind === 'task_result' ? <Link to="/tasks/$taskId" params={{ taskId: saved.source.task_id }} className="inline-flex min-h-11 w-fit items-center underline underline-offset-4">{feedbackComposerCopy.returnToTask}</Link> : null}</div> : null}
  </div>
}
