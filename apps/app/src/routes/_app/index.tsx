import { ConversationList } from '@/features/workspace/conversation-list'
import { useInbox } from '@/features/workspace/inbox'
import { useIsMobile } from '@/lib/hooks/use-mobile'
import { createFileRoute,Navigate } from '@tanstack/react-router'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { homeBot } from '@vibeface/client/workspace/home.ts'

export const Route = createFileRoute('/_app/')({
  validateSearch: (search: Record<string, unknown>): { conversation?: string; work?: string; routine?: string; message?: string; notification?: string } => ({ ...(typeof search.notification === 'string' ? { notification: search.notification } : {}), ...(typeof search.message === 'string' ? { message: search.message } : {}), ...(typeof search.conversation === 'string' ? { conversation: search.conversation } : {}), ...(typeof search.work === 'string' ? { work: search.work } : {}), ...(typeof search.routine === 'string' ? { routine: search.routine } : {}) }),
  component: Home,
})

/** A wide screen opens a chat, unless something waits on the person: then 待处理 stays in view above the list. */
function Home() {
  const workspace = useWorkspace()
  const { conversation, work, routine, message, notification } = Route.useSearch()
  const narrow = useIsMobile()
  const pending = useInbox().length > 0
  const bot = homeBot({ narrow: narrow || pending, conversation, bots: workspace.bots, current: workspace.conversationId })
  return bot ? work ? <Navigate to="/b/$botId/work/$workId" params={{ botId: bot.bot_id, workId: work }} search={message ? { message } : {}} replace /> : <Navigate to="/b/$botId" params={{ botId: bot.bot_id }} search={{ ...(routine ? { routine } : {}), ...(message ? { message } : {}), ...(notification ? { notification } : {}) }} replace /> : <ConversationList />
}
