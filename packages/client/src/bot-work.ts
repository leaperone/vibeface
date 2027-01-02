import type { BotProposal, BotThread, BotWork, TicketDraft } from './bots.ts'

export const workCopy = {
  planHint: '按依赖顺序派发。同项目的全部步骤可以一起确认，也可以发送“确认执行计划”。',
  runPlan: '确认执行计划',
  resumePlan: '继续执行计划',
  ticketDraftHint: '由模型结合对话起草 · 确认后才会派发',
  draftHint: '可回复“确认派发”“修改草稿…”或“取消草稿”。',
  syncFirst: '请先将手机对话同步到节点。',
  handoffTitle: '交给节点处理工单？',
  handoffBody: '只将这条指令交给节点，不切换聊天服务。',
}

type Resolution = { action: BotWork } | { problem: string } | null

// Only an entire user command counts. Never search quoted messages, reports or provider text.
export function resolveWork(text: string, live?: BotThread | null, locked: (id: string) => boolean = () => false): Resolution {
  const input = text.trim().replace(/[。！!]+$/, '').toLowerCase()
  const kind = /^(?:(?:好(?:的)?[，, ]*)?确认(?:并)?派发(?:工单)?|确认执行|好[，, ]*去做吧|就按这个执行|confirm dispatch)$/.test(input) ? 'confirm'
    : /^(?:忽略(?:这张)?(?:工单|草稿)|取消(?:这张)?草稿|不要派发|dismiss draft)$/.test(input) ? 'dismiss'
    : /^(?:取消(?:这张)?工单|停止执行|cancel ticket)$/.test(input) ? 'cancel'
    : /^(?:确认执行计划|继续执行计划|执行整个计划|run plan)$/.test(input) ? 'run_plan'
    : /^(?:修改(?:工单|草稿)|把(?:工单|草稿).{0,16}改为|revise draft\b).+/.test(input) ? 'revise' : null
  if (!kind) return null
  if (!live || live.pending) return { problem: '请等节点更新对话后再操作。' }
  const revision = live.bot.revision
  const all = live.messages.flatMap(message => message.proposals)
  const pending = all.filter(card => card.state === 'pending')
  if (kind === 'cancel') {
    const open = all.filter(card => card.state === 'linked' && card.ticket?.state === 'open')
    if (open.length === 1 && open[0].ticket) return { action: { kind, ticket_id: open[0].ticket.ticket_id, revision } }
    if (open.length || pending.length !== 1) return { problem: '请在要取消的工单上操作，以免选错。' }
    return { problem: '当前只有待确认草稿。发送“取消草稿”即可忽略。' }
  }
  if (!pending.length) return { problem: '没有待确认的工单。请先描述任务，或刷新对话。' }
  if (pending.some(card => locked(card.proposal_id))) return { problem: '请先在工单卡片上提交修改或检查上次操作的结果。' }
  const group = live.messages.find(m => m.proposals.includes(pending[0]))!.proposals
  if (kind === 'run_plan' ? !pending.every(p => group.includes(p)) : pending.length !== 1) {
    return { problem: '有多个待办，请在对应卡片上操作。执行同一组所有步骤可点“确认执行计划”。' }
  }
  if (kind === 'revise' && group.some(p => p.draft.depends_on?.length)) return { problem: '请在计划中编辑对应步骤，保留原有依赖。' }
  return { action: { kind, proposal_id: pending[0].proposal_id, revision } }
}

export function prerequisiteHint(card: BotProposal, group: readonly BotProposal[]): string | null {
  const steps = card.draft.depends_on ?? []
  for (const step of steps) {
    const parent = group[step - 1]
    if (!parent || parent.state === 'dismissed' || parent.ticket?.state === 'cancelled'
      || parent.ticket?.state === 'finished' && parent.ticket.outcome !== 'completed') {
      return `第 ${step} 步未成功，已停止后续派发。`
    }
    if (parent.ticket?.state !== 'finished') return `等待第 ${step} 步成功后派发。`
  }
  return null
}

export function planStepPrefix(index: number, total: number): string {
  return total > 1 ? `第 ${index + 1} 步 / 共 ${total} 步 · ` : ''
}

// Mirrors the Node's refusal to continue a plan whose prerequisite did not succeed.
function planStopped(group: readonly BotProposal[]): boolean {
  for (const [index, card] of group.entries()) {
    if (card.state !== 'pending') continue
    let ready = true
    for (const step of card.draft.depends_on ?? []) {
      const parent = step >= 1 && step <= index ? group[step - 1] : undefined
      if (!parent || parent.state === 'dismissed') return true
      const ticket = parent.ticket
      if (ticket?.state === 'finished' || ticket?.state === 'cancelled') {
        if (ticket.state !== 'finished' || ticket.outcome !== 'completed') return true
      } else ready = false
    }
    if (ready) return false
  }
  return false
}

// The button sends the same command a user could type, so it appears only where that command applies.
export function planCommand(live: BotThread | null | undefined, group: readonly BotProposal[]): string | null {
  if (!live || group.length < 2) return null
  const pending = live.messages.flatMap(message => message.proposals).filter(card => card.state === 'pending')
  if (!pending.length || !pending.every(card => group.some(step => step.proposal_id === card.proposal_id))) return null
  if (planStopped(group)) return null
  return pending.length < group.length ? workCopy.resumePlan : workCopy.runPlan
}

export function draftEdited(original: TicketDraft, edited: TicketDraft): boolean {
  return (['title', 'prompt', 'cwd', 'target_node', 'agent', 'model'] as const)
    .some(field => (original[field] ?? '') !== (edited[field] ?? ''))
}
