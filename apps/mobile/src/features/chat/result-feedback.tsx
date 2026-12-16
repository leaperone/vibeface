import { Link } from 'expo-router'
import { useRef,useState } from 'react'
import { View } from 'react-native'
import { feedbackComposerCopy,feedbackDraftKeptError,feedbackLabel,feedbackMessage,feedbackReference,feedbackSavedStatus,validFeedbackSource,type FeedbackSource } from '@vibeface/client/workspace/feedback.ts'
import { ErrorText,useAction } from '@/components/action'
import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'
import { Details } from '@/components/kit'
import { useLive } from '@/data/live'

type Draft = { source: FeedbackSource; botId: string; botName: string; conversationId: string; generation: number; text: string }
type Saved = Draft & { messageId: string | null }

export function ResultFeedback({ source, conversationId }: { source: FeedbackSource; conversationId: string }) {
  const workspace = useLive()
  const bot = workspace?.bots.find(item => item.conversation_id === conversationId)
  const [draft, setDraft] = useState<Draft | null>(null)
  const [saved, setSaved] = useState<Saved | null>(null)
  const sending = useRef(false)
  const action = useAction()
  if (!workspace || !bot || !validFeedbackSource(source)) return null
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
  return <View className="min-w-0 gap-2">
    {!draft ? <Button variant="ghost" size="sm" className="self-start" onPress={() => { setDraft({ source: { ...source }, botId: bot.bot_id, botName: bot.name, conversationId, generation: workspace.generation, text: '' }); setSaved(null); action.clear() }}><Text>{feedbackComposerCopy.start}</Text></Button> : <View className="min-w-0 gap-3">
      <Text className="text-sm font-medium">{feedbackComposerCopy.heading(feedbackLabel(draft.source), draft.botName)}</Text>
      <Text className="text-sm text-muted">{feedbackComposerCopy.note}</Text>
      <Details label={feedbackComposerCopy.viewReference}><Text selectable className="text-sm">{feedbackReference(draft.source)}</Text></Details>
      <Input accessibilityLabel={feedbackComposerCopy.field} multiline textAlignVertical="top" className="min-h-24" value={draft.text} maxLength={32000} editable={action.busy === null} onChangeText={text => setDraft({ ...draft, text })} />
      {changed ? <Text accessibilityLiveRegion="polite" className="text-sm text-warning">{feedbackComposerCopy.switched}</Text> : null}
      <View className="flex-row flex-wrap gap-2"><Button disabled={!workspace.canSaveMessages || action.busy !== null || changed || !draft.text.trim()} onPress={save}><Text>{action.busy ? feedbackComposerCopy.saving : feedbackComposerCopy.send}</Text></Button><Button variant="ghost" disabled={action.busy !== null} onPress={() => { setDraft(null); action.clear() }}><Text>{feedbackComposerCopy.cancel}</Text></Button></View>
    </View>}
    <ErrorText error={action.error} />
    {saved ? <View accessibilityLiveRegion="polite" className="gap-1"><Text className="text-sm text-muted">{feedbackSavedStatus(saved.botName, saved.messageId)}</Text><Link href={{ pathname: '/b/[botId]', params: { botId: saved.botId, ...(saved.messageId ? { message: saved.messageId } : {}) } }} asChild><Button variant="ghost" className="self-start"><Text>{saved.messageId ? feedbackComposerCopy.viewMessage : feedbackComposerCopy.openMainChat}</Text></Button></Link>{saved.source.kind === 'task_result' ? <Link href={`/task/${saved.source.task_id}`} asChild><Button variant="ghost" className="self-start"><Text>{feedbackComposerCopy.returnToTask}</Text></Button></Link> : null}</View> : null}
  </View>
}
