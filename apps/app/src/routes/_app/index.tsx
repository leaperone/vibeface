import { EmptyState } from '@/components/arc/product-kit'
import { ConversationList } from '@/features/workspace/conversation-list'
import { useInbox } from '@/features/workspace/inbox'
import { PendingSection } from '@/features/workspace/pending-section'
import { useIsMobile } from '@/lib/hooks/use-mobile'
import { createFileRoute,Navigate } from '@tanstack/react-router'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { homeBot } from '@vibeface/client/workspace/home.ts'
import { waitingItems } from '@vibeface/client/workspace/inbox.ts'
import { MessageSquare } from 'lucide-react'
import { useState } from 'react'

export const Route = createFileRoute('/_app/')({
  validateSearch: (search: Record<string, unknown>): { conversation?: string; work?: string; routine?: string; message?: string; notification?: string } => ({ ...(typeof search.notification === 'string' ? { notification: search.notification } : {}), ...(typeof search.message === 'string' ? { message: search.message } : {}), ...(typeof search.conversation === 'string' ? { conversation: search.conversation } : {}), ...(typeof search.work === 'string' ? { work: search.work } : {}), ...(typeof search.routine === 'string' ? { routine: search.routine } : {}) }),
  component: Home,
})

/**
 * A phone shows the list with 待处理 on top. A wide screen, whose sidebar is the list, decides once per visit after the
 * first full read: something waiting keeps 待处理 in the pane, even after the last item is handled; else the last chat opens.
 */
function Home() {
  const workspace = useWorkspace()
  const { conversation, work, routine, message, notification } = Route.useSearch()
  const narrow = useIsMobile()
  const items = useInbox()
  const [stay, setStay] = useState<boolean | null>(null)
  if (stay === null && workspace.synced && workspace.workspaceState) setStay(waitingItems(items).length > 0)
  const bot = homeBot({ narrow: narrow || stay !== false, conversation, bots: workspace.bots, current: workspace.conversationId })
  if (bot) return work ? <Navigate to="/b/$botId/work/$workId" params={{ botId: bot.bot_id, workId: work }} search={message ? { message } : {}} replace /> : <Navigate to="/b/$botId" params={{ botId: bot.bot_id }} search={{ ...(routine ? { routine } : {}), ...(message ? { message } : {}), ...(notification ? { notification } : {}) }} replace />
  if (narrow || stay === false) return <ConversationList />
  return <div className="mx-auto grid w-full max-w-(--page-width) gap-6">{items.length ? <PendingSection /> : stay ? <EmptyState icon={MessageSquare} title="选一个 Bot 开始聊天" /> : null}</div>
}
