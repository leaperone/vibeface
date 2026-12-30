import { toast } from '@/components/kit'
import type { PhoneHistory } from '@vibeface/client/bot-history.ts'
import type { BotMessage } from '@vibeface/client/bots.ts'
import type { BotsStore } from '@vibeface/client/bots-store.ts'
import { useLayoutEffect, useRef, useState, type ComponentRef } from 'react'
import type { LayoutChangeEvent, NativeScrollEvent, NativeSyntheticEvent, ScrollView } from 'react-native'
import { locatePinnedMessage, type PinnedMessageRecord } from './bot-im-pins'
import * as scroll from './bot-im-scroll'

function metrics(event: NativeScrollEvent) {
  return { offsetY: event.contentOffset.y, contentHeight: event.contentSize.height, layoutHeight: event.layoutMeasurement.height }
}

export function useBotTimeline({ botId, scope, hidden, reduced, messages, store, history }: {
  botId: string
  scope: string
  hidden: boolean
  reduced: boolean
  messages: readonly BotMessage[]
  store: BotsStore
  history?: PhoneHistory
}) {
  const scrollRef = useRef<ComponentRef<typeof ScrollView>>(null)
  const [initial] = useState(() => scroll.createBotScrollState(scope))
  const viewport = useRef(initial)
  const [controls, setControls] = useState(() => scroll.selectScrollControls(initial))
  const [highlight, setHighlight] = useState<string | null>(null)
  const [locating, setLocating] = useState<string | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const search = useRef<AbortController | null>(null)

  function update(next: scroll.BotScrollState) {
    viewport.current = next
    const view = scroll.selectScrollControls(next)
    setControls(prev => prev.showJumpTop === view.showJumpTop && prev.showJumpLatest === view.showJumpLatest &&
      prev.unreadCount === view.unreadCount && prev.showReturnPrior === view.showReturnPrior ? prev : view)
  }

  function commit({ state, command, highlightMessageId }: scroll.ScrollTransition) {
    update(state)
    if (command?.type === 'scrollToEnd') scrollRef.current?.scrollToEnd({ animated: command.animated && !reduced })
    if (command?.type === 'scrollTo') scrollRef.current?.scrollTo({ y: command.y, animated: command.animated && !reduced })
    if (highlightMessageId) {
      clearTimeout(timer.current)
      setHighlight(highlightMessageId)
      timer.current = setTimeout(() => setHighlight(null), 1800)
    }
  }

  function cancelSearch() {
    search.current?.abort()
    search.current = null
    setLocating(null)
  }

  useLayoutEffect(() => {
    update(scroll.setScrollHidden(viewport.current, hidden))
    if (hidden) {
      cancelSearch()
      setHighlight(null)
    } else if (viewport.current.mode === 'following' && viewport.current.positioned) {
      scrollRef.current?.scrollToEnd({ animated: false })
    }
    return () => {
      search.current?.abort()
      clearTimeout(timer.current)
    }
  }, [hidden])

  useLayoutEffect(() => {
    commit(scroll.applyMessagesChanged(viewport.current, { messages, hasThread: messages.length > 0, animated: !reduced }))
  }, [messages, reduced])

  async function loadOlder() {
    const entry = store.getState().threads[botId]
    if (!entry?.thread?.next_before || entry.loadingOlder) return
    const before = entry.thread.next_before
    const keepAtEnd = search.current && viewport.current.mode === 'following'
    if (!keepAtEnd) update(scroll.applyBeginPrepend(viewport.current))
    await store.loadOlderMessages(botId)
    const after = store.getState().threads[botId]
    if (scrollRef.current && (after?.olderError || before === after?.thread?.next_before)) {
      update(scroll.applyCancelPrepend(viewport.current))
    }
  }

  function onScroll({ nativeEvent }: NativeSyntheticEvent<NativeScrollEvent>) {
    const next = scroll.applyScrollPosition(viewport.current, metrics(nativeEvent))
    update(next)
    if (next.offsetY > 48 || search.current) return
    const state = store.getState()
    const entry = state.threads[botId]
    if (scroll.shouldAutoLoadOlder(next, {
      connected: state.connected, hasNextBefore: !!entry?.thread?.next_before,
      loadingOlder: !!entry?.loadingOlder, hasOlderError: !!entry?.olderError,
    })) void loadOlder()
  }

  async function locate(pin: PinnedMessageRecord) {
    if (hidden) return false
    cancelSearch()
    const controller = new AbortController()
    const { signal } = controller
    search.current = controller
    setLocating(pin.key)
    const anchor = viewport.current.returnAnchor ?? scroll.capture(viewport.current)
    try {
      const result = await locatePinnedMessage({
        pin, isAborted: () => signal.aborted,
        readLiveState: () => {
          const state = store.getState()
          const entry = state.threads[botId]
          const live = entry?.thread
          return {
            messages: history?.view(botId, live).messages ?? live?.messages ?? [],
            nextBefore: live?.next_before ?? null, connected: state.connected,
            loadingOlder: !!entry?.loadingOlder, olderError: entry?.olderError ?? null,
          }
        },
        loadOlderMessages: loadOlder,
        waitForOlderIdle: () => new Promise<void>(resolve => {
          const done = () => {
            unsubscribe()
            signal.removeEventListener('abort', done)
            resolve()
          }
          const unsubscribe = store.subscribe(() => {
            if (!store.getState().threads[botId]?.loadingOlder) done()
          })
          signal.addEventListener('abort', done)
        }),
      })
      if (signal.aborted) return false
      if (result.status === 'found') {
        commit(scroll.applyJumpToMessage({ ...viewport.current, returnAnchor: anchor },
          { messageId: result.messageId, animated: !reduced, recordReturn: false }))
        return true
      }
      if (result.status === 'offline') toast('连接节点后再查找这条置顶消息', 'warning')
      if (result.status === 'error') toast('查找失败，点置顶消息重试', 'danger')
      if (result.status === 'not_found') toast('未找到原文，已保留置顶', 'neutral')
      return false
    } finally {
      if (search.current === controller && !signal.aborted) cancelSearch()
    }
  }

  function navigate(action: typeof scroll.applyJumpToTop) {
    cancelSearch()
    commit(action(viewport.current, { animated: !reduced }))
  }

  return {
    controls, highlight, locating, cancelSearch, locate, loadOlder,
    send: () => navigate(scroll.applySendInitiated),
    top: () => navigate(scroll.applyJumpToTop),
    latest: () => navigate(scroll.applyJumpToLatest),
    back: () => navigate(scroll.applyReturnToPrior),
    rowLayout(id: string, event: LayoutChangeEvent) {
      const result = scroll.applyRowLayout(viewport.current, id, event.nativeEvent.layout)
      if (result.command) commit(result)
    },
    scrollProps: {
      ref: scrollRef, onScroll, scrollEventThrottle: 16,
      onScrollBeginDrag() {
        cancelSearch()
        update(scroll.applyBeginDrag(viewport.current))
      },
      onScrollEndDrag(event: NativeSyntheticEvent<NativeScrollEvent>) {
        update(scroll.applyEndDrag(viewport.current, metrics(event.nativeEvent)))
      },
      onScrollToTop() {
        cancelSearch()
        update(scroll.applyScrollToTop(viewport.current))
      },
      onMomentumScrollEnd() { update(scroll.applyMomentumEnd(viewport.current)) },
      onLayout(event: LayoutChangeEvent) {
        commit(scroll.applyLayoutChange(viewport.current, event.nativeEvent.layout.height))
      },
      onContentSizeChange(_width: number, height: number) {
        commit(scroll.applyContentSizeChange(viewport.current, height))
      },
    },
  }
}
