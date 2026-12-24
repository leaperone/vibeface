import { useState } from 'react'
import { View } from 'react-native'
import { memoryBase, memoryResultLabel, memorySaved, memorySyncConflictLabel, type MemoryControls } from '@vibeface/client/workspace/memory.ts'
import { memoryConflictCountLabel, memoryConflictEpochLine, memoryConflictLabel, memoryConflictRevisionLine, memoryContinueFromCurrent, memoryControlCopy, memoryEntryMetaLine, memoryMissingCopy, memorySavedLabel, memorySourceEventLine, memorySyncConflictCountLabel, memoryVersionLine } from '@vibeface/client/workspace/labels.ts'
import { newId } from '@vibeface/client/workspace/storage.ts'
import type { BotSettings, ContextProjection, MemoryBase, MemoryControlResult } from '@vibeface/client/workspace/types.ts'
import { ErrorText, useAction } from '@/components/action'
import { Details } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'

export function MemorySummary({ settings, context, memory }: { settings: BotSettings; context?: ContextProjection | null; memory: MemoryControls }) {
  const [draft, setDraft] = useState<{ memory_id: string; base: MemoryBase; text: string; result: MemoryControlResult | null } | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [notice, setNotice] = useState('')
  const { busy, run, error, clear } = useAction()
  const start = (entry?: BotSettings['memory'][number]) => {
    clear(); setNotice(''); setConfirmDelete(false)
    setDraft({ memory_id: entry?.memory_id ?? newId(), base: memoryBase(entry?.metadata ?? null), text: entry?.text ?? '', result: null })
  }
  const save = (after: string | null) => {
    if (!draft) return
    void run('memory', async () => {
      const result = await memory.controlMemory(memory.conversationId, draft.memory_id, draft.base, after)
      setNotice(memoryResultLabel(result))
      if (memorySaved(result)) { setDraft(null); setConfirmDelete(false) }
      else setDraft({ ...draft, result })
    })
  }
  return <View className="gap-3">
    <Text className="text-sm text-muted">已保存 {settings.memory.length} · 待提交 {settings.memory_staged_count ?? '未提供'} · 提交冲突 {settings.memory_conflicts?.length ?? '未提供'} · 本轮省略 {context?.coverage.memory_omitted ?? '未提供'}</Text>
    <Text className="text-sm text-muted">{memoryControlCopy.ownerObservation}</Text>
    <Button variant="secondary" className="self-start" disabled={!memory.writable || busy !== null || draft !== null} onPress={() => start()}><Text>{memoryControlCopy.add}</Text></Button>
    {draft ? <View className="gap-3 rounded-panel border border-border p-3">
      <Text className="text-sm font-medium">{memoryControlCopy.field}</Text>
      <Input accessibilityLabel={memoryControlCopy.field} multiline textAlignVertical="top" className="min-h-24" value={draft.text} editable={busy === null} onChangeText={(text) => setDraft({ ...draft, text })} />
      <Text className="text-sm text-muted">{memoryControlCopy.editLimit}</Text>
      {draft.result && !memorySaved(draft.result) ? <View className="gap-2"><Text accessibilityLiveRegion="polite" className="text-sm">{draft.result.current?.text ?? memoryMissingCopy}</Text><Button variant="secondary" className="self-start" disabled={busy !== null} onPress={() => { setDraft({ ...draft, base: memoryBase(draft.result?.current?.metadata ?? null), result: null }); setConfirmDelete(false); clear(); setNotice('') }}><Text>{memoryContinueFromCurrent}</Text></Button></View> : null}
      <View className="flex-row flex-wrap gap-2">
        <Button disabled={!memory.writable || busy !== null || !draft.text.trim()} onPress={() => save(draft.text)}><Text>{busy ? memoryControlCopy.resolving : memoryControlCopy.save}</Text></Button>
        {draft.base.version !== null ? <Button variant="secondary" disabled={!memory.writable || busy !== null} onPress={() => setConfirmDelete(true)}><Text>{memoryControlCopy.delete}</Text></Button> : null}
        <Button variant="ghost" disabled={busy !== null} onPress={() => { setDraft(null); setConfirmDelete(false); clear() }}><Text>{memoryControlCopy.cancel}</Text></Button>
      </View>
      {confirmDelete ? <View className="gap-2"><Text className="text-sm">{memoryControlCopy.deleteWarning}</Text><View className="flex-row flex-wrap gap-2"><Button variant="danger" disabled={!memory.writable || busy !== null} onPress={() => save(null)}><Text>{memoryControlCopy.confirmDelete}</Text></Button><Button variant="ghost" disabled={busy !== null} onPress={() => setConfirmDelete(false)}><Text>{memoryControlCopy.keep}</Text></Button></View></View> : null}
    </View> : null}
    <ErrorText error={error ? `${error} ${memoryControlCopy.draftKept}` : ''} />
    {notice ? <Text accessibilityLiveRegion="polite" className="text-sm">{notice}</Text> : null}
    <Details label={memorySavedLabel(settings.memory.length)}>
      {settings.memory.length ? settings.memory.map((entry) => <View key={entry.memory_id} className="gap-2">
        <Text selectable>{entry.text}</Text>
        <Text className="text-sm text-muted">{memoryEntryMetaLine(entry.metadata)}</Text>
        <Details label={memoryControlCopy.versionLabel}><Text selectable className="font-mono text-sm">{memoryVersionLine(entry.metadata)}</Text><Text selectable className="font-mono text-sm">{memorySourceEventLine(entry.metadata.source_event_hash)}</Text></Details>
        <Button variant="secondary" className="self-start" disabled={!memory.writable || busy !== null || draft !== null} onPress={() => start(entry)}><Text>{entry.metadata.user_controlled ? memoryControlCopy.edit : memoryControlCopy.takeOver}</Text></Button>
      </View>) : <Text className="text-muted">当前记录没有已保存记忆</Text>}
    </Details>
    {settings.memory_conflicts?.length ? <Details label={memoryConflictCountLabel(settings.memory_conflicts.length)}>{settings.memory_conflicts.map((conflict) => <View key={conflict.history_id} className="gap-1"><Text>{memoryConflictLabel(conflict.reason)}</Text><Text selectable className="font-mono text-sm">{memoryConflictEpochLine(conflict)}</Text><Text selectable className="font-mono text-sm">{memoryConflictRevisionLine(conflict)}</Text></View>)}</Details> : null}
    <Details label={memorySyncConflictCountLabel(settings.memory_sync_conflicts.items.length, settings.memory_sync_conflicts.has_more)}>
      <Text className="text-sm text-muted">{memoryControlCopy.syncConflictNote}</Text>
      {settings.memory_sync_conflicts.items.length ? settings.memory_sync_conflicts.items.map((conflict) => <View key={`${conflict.memory_id}:${conflict.losing_revision}`} className="gap-1"><Text>{memorySyncConflictLabel(conflict.reason)}</Text><Text selectable className="font-mono text-sm">记忆 {conflict.memory_id}</Text><Text selectable className="font-mono text-sm">当前 {conflict.winning_revision} · 其他分支 {conflict.losing_revision}</Text></View>) : <Text className="text-sm text-muted">{memoryControlCopy.noSyncConflicts}</Text>}
      {settings.memory_sync_conflicts.has_more ? <Text className="text-sm text-muted">{memoryControlCopy.syncConflictCap}</Text> : null}
    </Details>
  </View>
}
