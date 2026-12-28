import { BotsHome } from '@/features/bots/bots-home'
import { createFileRoute } from '@tanstack/react-router'

export const Route = createFileRoute('/_app/')({ component: BotsHomePage })

function BotsHomePage() {
  return <BotsHome />
}
