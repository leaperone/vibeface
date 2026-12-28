import assert from 'node:assert/strict'
import test from 'node:test'
import {
  botProfileMatchesUpdate,
  buildRetryTicketInput,
  createBot,
  createCallRef,
  decideBotProposal,
  diffBotFormAgainstProfile,
  getBot,
  isAbsoluteCwd,
  isTicketTerminal,
  isUncertainWriteError,
  listBots,
  proposalAwaitingSync,
  resolveTargetNode,
  sendBotMessage,
  updateBot,
  validateAgent,
  validateBotProfileInput,
  validateCallRef,
  validateDispatchDraft,
  validateTargetNode,
  type BotProfile,
  type BotProposal,
  type BotThread,
} from './bots.ts'
import type { NodeInfo } from './nodes.ts'
import type { TicketDetail, TicketSummary } from './tickets.ts'

const sampleBot: BotProfile = {
  call_ref: 'create-1',
  bot_id: 'bot-1',
  name: '构建助手',
  instructions: '协助排查测试失败',
  memory: '使用 pnpm',
  project: 'vibeface',
  agent: 'codex',
  model: null,
  target_node: 'node-a',
  cwd: '/repo',
  revision: 'rev-1',
  revision_order: 'rev-1',
  updated_at_ms: 1000,
}

const sampleTicket: TicketSummary = {
  ticket_id: `tkt-${'a'.repeat(64)}`,
  call_ref: 'ref-1',
  title: '运行测试',
  target_node: 'node-a',
  dispatcher: 'client-1',
  agent: 'codex',
  model: null,
  cwd: '/repo',
  state: 'open',
  outcome: null,
  failure_reason: null,
  cancel_reason: null,
  created_at_ms: 1000,
  updated_at_ms: 1000,
  finished_at_ms: null,
}

const sampleThread: BotThread = {
  bot: sampleBot,
  messages: [
    {
      call_ref: null,
      message_id: 'msg-1',
      role: 'assistant',
      content: '建议运行测试',
      created_at_ms: 1001,
      proposals: [
        {
          decision_ref: null,
          proposal_id: 'prop-1',
          draft: {
            title: '运行测试',
            prompt: 'pnpm test',
            cwd: '/repo',
            target_node: 'node-a',
            agent: 'codex',
            model: null,
          },
          state: 'pending',
          ticket_id: null,
          ticket: null,
        },
      ],
    },
  ],
  next_before: null,
  pending: null,
}

test('listBots reads bounded pages, sorts by activity and rejects repeated cursors', async () => {
  const calls: unknown[] = []
  const bots = await listBots(async (_method, params) => {
    calls.push(params)
    return calls.length === 1
      ? { bots: [sampleBot], next_after: sampleBot.bot_id }
      : { bots: [{ ...sampleBot, bot_id: 'bot-2', updated_at_ms: 2000 }] }
  })
  assert.deepEqual(calls, [{}, { after: sampleBot.bot_id }])
  assert.deepEqual(bots.map(bot => bot.bot_id), ['bot-2', 'bot-1'])
  await assert.rejects(listBots(async () => ({ bots: [sampleBot], next_after: sampleBot.bot_id })), /cursor/)
})

test('a malformed positive write receipt is uncertain, but a refused RPC stays refused', async () => {
  const malformed = async () => ({ bot: sampleBot })
  const check = (error: unknown) => isUncertainWriteError(error)
  await assert.rejects(createBot(malformed, { name: 'Bot', call_ref: 'create' }), check)
  await assert.rejects(updateBot(malformed, { ...sampleBot, call_ref: 'update' }), check)
  const send = { bot_id: sampleBot.bot_id, content: 'hi', call_ref: 'send' }
  await assert.rejects(sendBotMessage(malformed, send), check)
  await assert.rejects(decideBotProposal(malformed, {
    bot_id: sampleBot.bot_id, proposal_id: 'proposal', decision: 'dismiss', call_ref: 'dismiss',
  }), check)
  const denied = Object.assign(new Error('not allowed'), { responded: true })
  await assert.rejects(sendBotMessage(async () => { throw denied }, send), (e) => e === denied && !check(e))
})

test('createCallRef and validateCallRef match Rust protocol validate_id (no colon)', () => {
  const ref = createCallRef()
  assert.equal(validateCallRef(ref), true)
  assert.equal(validateCallRef('thread-1.turn_2'), true)
  assert.equal(validateCallRef('a'.repeat(128)), true)

  // Must reject colons, path traversal, whitespace, empty, and >128 chars to match crates/protocol/src/lib.rs.
  assert.equal(validateCallRef('scope:item'), false)
  assert.equal(validateCallRef('call:123'), false)
  assert.equal(validateCallRef('../bad'), false)
  assert.equal(validateCallRef(''), false)
  assert.equal(validateCallRef('bad space'), false)
  assert.equal(validateCallRef('a'.repeat(129)), false)
})

test('isAbsoluteCwd accepts POSIX and Windows absolute paths and rejects relative paths', () => {
  assert.equal(isAbsoluteCwd('/'), true)
  assert.equal(isAbsoluteCwd('/Users/alice/vibeface'), true)
  assert.equal(isAbsoluteCwd('C:\\work\\vibeface'), true)
  assert.equal(isAbsoluteCwd('D:/projects/app'), true)
  assert.equal(isAbsoluteCwd('\\\\fileserver\\share\\repo'), true)

  assert.equal(isAbsoluteCwd(''), false)
  assert.equal(isAbsoluteCwd('.'), false)
  assert.equal(isAbsoluteCwd('./repo'), false)
  assert.equal(isAbsoluteCwd('../repo'), false)
  assert.equal(isAbsoluteCwd('repo/sub'), false)
  assert.equal(isAbsoluteCwd('~/repo'), false)
  assert.equal(isAbsoluteCwd('C:relative\\path'), false)
  assert.equal(isAbsoluteCwd('\\drive-relative'), false)
  assert.equal(isAbsoluteCwd('/bad\npath'), false)
})

test('bot RPC helpers emit exact snake_case payloads, validate inputs, and omit unset optional fields', async () => {
  const calls: Array<{ method: string; params: Record<string, unknown> }> = []
  const rpc = async (method: string, params: Record<string, unknown>) => {
    calls.push({ method, params })
    if (method === 'bot_list') return { bots: [sampleBot] }
    if (method === 'bot_create' || method === 'bot_update') return sampleBot
    return sampleThread
  }

  const bots = await listBots(rpc)
  assert.equal(bots.length, 1)
  assert.deepEqual(calls[0], { method: 'bot_list', params: {} })

  await createBot(rpc, {
    call_ref: 'call-create-1',
    name: '构建助手',
    instructions: '',
    memory: '',
    project: '',
    agent: 'codex',
    model: '   ',
    target_node: null,
    cwd: '',
  })
  assert.deepEqual(calls[1], {
    method: 'bot_create',
    params: {
      call_ref: 'call-create-1',
      name: '构建助手',
      agent: 'codex',
      instructions: '',
      memory: '',
      project: '',
      cwd: '',
    },
  })
  assert.equal('model' in calls[1].params, false)
  assert.equal('target_node' in calls[1].params, false)

  await updateBot(rpc, {
    bot_id: 'bot-1',
    revision: 'rev-1',
    call_ref: 'call-update-1',
    name: '构建助手 2',
    instructions: '新指令',
    memory: '新记忆',
    project: 'vibeface',
    agent: 'claude',
    model: 'claude-sonnet',
    target_node: '',
    cwd: '/repo',
  })
  assert.deepEqual(calls[2], {
    method: 'bot_update',
    params: {
      bot_id: 'bot-1',
      revision: 'rev-1',
      call_ref: 'call-update-1',
      name: '构建助手 2',
      instructions: '新指令',
      memory: '新记忆',
      project: 'vibeface',
      agent: 'claude',
      model: 'claude-sonnet',
      cwd: '/repo',
    },
  })
  assert.equal('target_node' in calls[2].params, false)

  await getBot(rpc, 'bot-1', { before: 'tok-1', limit: 20 })
  assert.deepEqual(calls[3], {
    method: 'bot_get',
    params: { bot_id: 'bot-1', before: 'tok-1', limit: 20 },
  })

  await sendBotMessage(rpc, {
    bot_id: 'bot-1',
    content: '帮我跑单测',
    call_ref: 'call-send-1',
    intent: 'ticket',
  })
  assert.deepEqual(calls[4], {
    method: 'bot_send',
    params: {
      bot_id: 'bot-1',
      content: '帮我跑单测',
      call_ref: 'call-send-1',
      intent: 'ticket',
    },
  })

  await decideBotProposal(rpc, {
    bot_id: 'bot-1',
    proposal_id: 'prop-1',
    call_ref: 'call-dispatch-1',
    decision: 'dispatch',
    draft: {
      title: '运行单测',
      prompt: 'pnpm test',
      cwd: 'C:\\work\\repo',
      target_node: 'node-a',
      agent: 'antigravity',
      model: null,
    },
  })
  assert.deepEqual(calls[5], {
    method: 'bot_decide',
    params: {
      bot_id: 'bot-1',
      proposal_id: 'prop-1',
      call_ref: 'call-dispatch-1',
      decision: 'dispatch',
      draft: {
        title: '运行单测',
        prompt: 'pnpm test',
        cwd: 'C:\\work\\repo',
        target_node: 'node-a',
        agent: 'antigravity',
      },
    },
  })

  await decideBotProposal(rpc, {
    bot_id: 'bot-1',
    proposal_id: 'prop-1',
    call_ref: 'call-dismiss-1',
    decision: 'dismiss',
  })
  assert.deepEqual(calls[6], {
    method: 'bot_decide',
    params: {
      bot_id: 'bot-1',
      proposal_id: 'prop-1',
      call_ref: 'call-dismiss-1',
      decision: 'dismiss',
    },
  })
  assert.equal('draft' in calls[6].params, false)

  // Reject colon in call_ref, unauthorized agent, and relative cwd at boundary.
  await assert.rejects(
    () => sendBotMessage(rpc, { bot_id: 'bot-1', content: 'hi', call_ref: 'bad:colon' }),
    /无效的请求编号/,
  )
  await assert.rejects(
    () =>
      createBot(rpc, {
        call_ref: 'call-bad-agent',
        name: 'Bad',
        agent: 'unknown-agent',
      }),
    /执行代理仅支持/,
  )
  await assert.rejects(
    () =>
      createBot(rpc, {
        call_ref: 'call-rel-cwd',
        name: 'Bad',
        agent: 'codex',
        cwd: './relative',
      }),
    /绝对路径/,
  )
})

test('validateDispatchDraft and validateBotProfileInput enforce known nonrevoked node, authorized agent, and absolute cwd', () => {
  const nodes: NodeInfo[] = [
    { device_id: 'node-a', name: 'Mac Studio', local: true, online: true, revoked: false, max_seq: 10, head_hash: 'h1' },
    { device_id: 'node-revoked', name: 'Old Box', local: false, online: false, revoked: true, max_seq: 2, head_hash: 'h2' },
  ]
  assert.equal(resolveTargetNode(null, nodes).kind, 'unset')
  assert.equal(resolveTargetNode('node-a', nodes).kind, 'matched')
  assert.equal(resolveTargetNode('node-missing', nodes).kind, 'unknown')

  assert.equal(validateTargetNode('node-missing', nodes).needsNodeRefresh, true)
  assert.match(validateTargetNode('node-missing', nodes).error ?? '', /不在当前已知节点列表/)
  assert.equal(validateTargetNode('node-revoked', nodes).needsNodeRefresh, true)
  assert.match(validateTargetNode('node-revoked', nodes).error ?? '', /已被移除/)
  assert.equal(validateAgent('codex'), null)
  assert.equal(validateAgent('claude'), null)
  assert.equal(validateAgent('antigravity'), null)
  assert.match(validateAgent('cursor') ?? '', /执行代理仅支持/)

  assert.equal(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '/repo', target_node: null, agent: 'codex', model: null },
      nodes,
    ),
    '请先选择目标节点。',
  )
  assert.match(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '/repo', target_node: 'node-missing', agent: 'codex', model: null },
      nodes,
    ) ?? '',
    /不在当前已知节点列表/,
  )
  assert.match(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '/repo', target_node: 'node-revoked', agent: 'codex', model: null },
      nodes,
    ) ?? '',
    /已被移除/,
  )
  assert.match(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '../rel', target_node: 'node-a', agent: 'codex', model: null },
      nodes,
    ) ?? '',
    /绝对路径/,
  )
  assert.match(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '/repo', target_node: 'node-a', agent: 'custom', model: null },
      nodes,
    ) ?? '',
    /执行代理仅支持/,
  )
  assert.equal(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: '/repo', target_node: 'node-a', agent: 'codex', model: null },
      nodes,
    ),
    null,
  )
  assert.equal(
    validateDispatchDraft(
      { title: 'T', prompt: 'P', cwd: 'C:\\work\\repo', target_node: 'node-a', agent: 'claude', model: null },
      nodes,
    ),
    null,
  )

  // Bot profile allows empty target_node and cwd, but rejects invalid ones when provided.
  assert.equal(
    validateBotProfileInput({ name: 'B', agent: 'codex', target_node: null, cwd: '' }, nodes),
    null,
  )
  assert.match(
    validateBotProfileInput({ name: 'B', agent: 'codex', target_node: 'node-missing', cwd: '' }, nodes) ?? '',
    /不在当前已知节点列表/,
  )
  assert.match(
    validateBotProfileInput({ name: 'B', agent: 'codex', target_node: 'node-a', cwd: 'relative/dir' }, nodes) ?? '',
    /绝对路径/,
  )
})

test('diffBotFormAgainstProfile and botProfileMatchesUpdate detect stale edits vs remote changes', () => {
  const remote: BotProfile = {
    ...sampleBot,
    name: '远端新名称',
    memory: '远端新记忆',
    revision: 'rev-2',
  }
  const diffs = diffBotFormAgainstProfile(
    {
      name: '本地编辑名称',
      instructions: sampleBot.instructions,
      memory: sampleBot.memory,
      project: sampleBot.project,
      agent: sampleBot.agent,
      model: '',
      target_node: sampleBot.target_node ?? null,
      cwd: sampleBot.cwd,
    },
    remote,
  )
  assert.deepEqual(
    diffs.map((d) => d.field),
    ['name', 'memory'],
  )
  assert.equal(diffs[0].local, '本地编辑名称')
  assert.equal(diffs[0].remote, '远端新名称')

  assert.equal(
    botProfileMatchesUpdate(remote, {
      bot_id: remote.bot_id,
      revision: 'rev-1',
      call_ref: 'u-1',
      name: '远端新名称',
      instructions: remote.instructions,
      memory: '远端新记忆',
      project: remote.project,
      agent: remote.agent,
      model: remote.model,
      target_node: remote.target_node,
      cwd: remote.cwd,
    }),
    true,
  )
})

test('proposalAwaitingSync distinguishes dispatching and unhydrated linked tickets', () => {
  const baseDraft = { title: 'T', prompt: 'P', cwd: '/repo', target_node: 'node-a', agent: 'codex', model: null }
  const dispatching: BotProposal = { proposal_id: 'p1', draft: baseDraft, state: 'dispatching' }
  const linkedNoTicket: BotProposal = {
    proposal_id: 'p2',
    draft: baseDraft,
    state: 'linked',
    ticket_id: sampleTicket.ticket_id,
    ticket: null,
  }
  const linkedHydrated: BotProposal = {
    proposal_id: 'p3',
    draft: baseDraft,
    state: 'linked',
    ticket_id: sampleTicket.ticket_id,
    ticket: sampleTicket,
  }
  const pending: BotProposal = { proposal_id: 'p4', draft: baseDraft, state: 'pending' }

  assert.equal(proposalAwaitingSync(dispatching), true)
  assert.equal(proposalAwaitingSync(linkedNoTicket), true)
  assert.equal(proposalAwaitingSync(linkedHydrated), false)
  assert.equal(proposalAwaitingSync(pending), false)
})

test('buildRetryTicketInput requires terminal state and a new request reference', () => {
  const openDetail: TicketDetail = {
    ...sampleTicket,
    state: 'open',
    prompt: 'run tests',
    result_text: '',
  }
  assert.equal(isTicketTerminal(openDetail), false)
  assert.throws(() => buildRetryTicketInput(openDetail), /已结束或已取消/)

  const finishedDetail: TicketDetail = {
    ...openDetail,
    state: 'finished',
    outcome: 'failed',
    failure_reason: 'exit 1',
  }
  assert.equal(isTicketTerminal(finishedDetail), true)
  assert.throws(() => buildRetryTicketInput(finishedDetail, {}, 'bad:ref'), /无效的请求编号/)
  assert.throws(() => buildRetryTicketInput(finishedDetail, { cwd: 'relative/path' }, 'retry-ref-1'), /绝对路径/)
  assert.throws(() => buildRetryTicketInput(finishedDetail, { agent: 'invalid' }, 'retry-ref-1'), /执行代理仅支持/)

  const cleared = buildRetryTicketInput(
    { ...finishedDetail, model: 'previous-model' },
    { agent: 'claude', model: '' },
    'retry-changed-agent',
  )
  assert.equal(cleared.agent, 'claude')
  assert.equal(cleared.model, undefined)
  const retry = buildRetryTicketInput(finishedDetail, { title: '重试：运行测试' }, 'retry-ref-1')
  assert.deepEqual(retry, {
    title: '重试：运行测试',
    prompt: 'run tests',
    cwd: '/repo',
    target_node: 'node-a',
    agent: 'codex',
    call_ref: 'retry-ref-1',
  })
})
