import { SelectionItem } from '@/components/arc/selection'
import { Link, Stack, useRouter } from 'expo-router'
import { Check, ChevronRight, FolderOpen, LoaderCircle } from 'lucide-react-native'
import { useState } from 'react'
import { Pressable, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy, setUpOnManager } from '@vibeface/client/identity/copy.ts'
import { botCopy, folderLabels, folderSetup, pendingBotCopy, projectChoices, projectKey } from '@vibeface/client/workspace/bot-settings.ts'
import { nodeName } from '@vibeface/client/workspace/labels.ts'
import { projectName } from '@vibeface/client/workspace/questions.ts'
import type { BotProject } from '@vibeface/client/workspace/types.ts'
import { ErrorText, useAction } from '@/components/action'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { useLive } from '@/data/live'
import { cn } from '@/lib/utils'
import { cooperationExamples } from '@vibeface/client/chat/first-cooperation.ts'

/** A new bot, as the web form: a name, what it does and a folder it works in; an unconfirmed one is retried unchanged. */
export default function NewBot() {
  const shared = useLive()
  const { directory, ready } = useDevice()
  const router = useRouter()
  const pending = shared?.pendingBot ?? null
  const [name, setName] = useState(pending?.name ?? '')
  const [instructions, setInstructions] = useState(pending?.instructions ?? '')
  const [project, setProject] = useState<BotProject | undefined>(pending?.project)
  const { busy, error, run } = useAction()
  if (!shared) return null
  const lookup = { nodes: shared.nodes, directory }
  const projects = projectChoices(shared.nodes, (node, index) => nodeName(node.device_id, lookup, deviceCopy.unnamed(index)))
  const same = (item?: BotProject) => item?.target_node === project?.target_node && item?.cwd === project?.cwd
  const options: { project?: BotProject; label: string }[] = [{ project: undefined, label: folderLabels.none }, ...projects]
  const saved = pending?.project && projectKey(pending.project)
  if (pending?.project && !projects.some((item) => item.key === saved)) options.push({ project: pending.project, label: `${nodeName(pending.project.target_node, lookup, deviceCopy.originalDevice)} · ${projectName(pending.project.cwd)}` })
  const create = () => run('create', async () => {
    const bot = await shared.createBot(pending ? { name: pending.name, instructions: pending.instructions, project: pending.project } : { name, instructions, project })
    if (bot) router.replace(`/b/${bot.bot_id}`)
  })
  const here = ready?.entry.device_id
  const setup = ready && here ? folderSetup(shared.nodes, ready.principal, here) : undefined
  const locked = Boolean(pending) || busy !== null
  const disabled = busy !== null || !shared.writable || !(pending?.name ?? name).trim()
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12">
    {/* In the header, so the keyboard never covers it. */}
    <Stack.Screen options={{ headerRight: () => <Button variant="ghost" className="px-3" disabled={disabled} onPress={() => void create()}>
      {busy ? <Icon as={LoaderCircle} /> : null}<Text className="font-medium">{pending ? pendingBotCopy.retry : '创建'}</Text>
    </Button> }} />
    {pending ? <Text role="status" className="rounded-control bg-surface-muted p-3 text-sm">{pending.submission?.state === 'rejected' ? pendingBotCopy.rejected : pendingBotCopy.unconfirmed}</Text> : null}
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted">名称</Text>
      <Input accessibilityLabel="名称" placeholder={pendingBotCopy.namePlaceholder} maxLength={512} value={name} editable={!locked} onChangeText={setName} />
    </View>
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted">{pendingBotCopy.responsibilityLabel} <Text className="text-sm text-muted/70">可选</Text></Text>
      <Textarea accessibilityLabel={pendingBotCopy.responsibilityLabel} placeholder={pendingBotCopy.instructionsPlaceholder} className="min-h-28" maxLength={8192} value={instructions} editable={!locked} onChangeText={setInstructions} />
      <View className="flex-row flex-wrap gap-2">{cooperationExamples.map(example => <Button key={example.label} variant="secondary" size="sm" disabled={locked} onPress={() => setInstructions(current => `${current.trim()}${current.trim() ? '\n\n' : ''}${example.text}`)}><Text>{example.label}</Text></Button>)}</View>
      <Text className="text-sm text-muted">{pendingBotCopy.instructionsNote}</Text>
    </View>
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted">{folderLabels.project} <Text className="text-sm text-muted/70">可选</Text></Text>
      {options.length > 1 ? <View accessibilityRole="radiogroup" className="overflow-hidden rounded-panel border border-border bg-surface  ">
        {options.map((item, index) => {
          const selected = same(item.project)
          return <SelectionItem key={item.project ? projectKey(item.project) : 'none'} accessibilityRole="radio" accessibilityState={{ checked: selected, disabled: locked }}
            disabled={locked} onPress={() => setProject(item.project)}
            className={cn('min-h-12 flex-row items-center gap-3 px-4 py-2 active:bg-surface-muted', index > 0 && 'border-t border-border', locked && !selected && 'opacity-50')}>
            <Icon as={FolderOpen} className="size-4 text-muted" />
            <Text numberOfLines={1} className="min-w-0 flex-1">{item.label}</Text>
            {selected ? <Icon as={Check} className="size-4" /> : null}
          </SelectionItem>
        })}
      </View> : <View className="flex-row flex-wrap items-center gap-x-2">
        <Icon as={FolderOpen} className="size-4 text-muted" />
        <Text className="text-sm text-muted">{setup?.add ? pendingBotCopy.noFolders : pendingBotCopy.foldersAfterDevice}</Text>
        {/* This phone edits only the AI settings of the device it connects through. */}
        {pending || !setup ? null : setup.device === here ? <Link href={{ pathname: '/ai', params: { sheet: '1' } }} asChild><Pressable accessibilityRole="link" className="min-h-11 flex-row items-center gap-0.5">
          <Text className="text-sm font-medium">{setup.add ? botCopy.goAdd : botCopy.goSetup}</Text><Icon as={ChevronRight} className="size-3.5" />
        </Pressable></Link> : setup.device ? null : <Text className="text-sm text-muted">{setUpOnManager(shared.members.filter((member) => member.admin).map((member) => member.name))}</Text>}
      </View>}
    </View>
    <ErrorText error={error} />
    {!shared.writable ? <Text role="status" className="text-sm text-muted">{shared.writeNotice || pendingBotCopy.createWhenOnline}</Text> : null}
  </KeyboardAwareScrollView>
}
