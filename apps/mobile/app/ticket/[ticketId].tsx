import { Button } from '@/components/arc/button'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import {
  cancelTicket,
  getTicket,
  getTicketLogs,
  type TicketDetail,
  type TicketLogsResponse,
} from '@vibeface/client/tickets.ts'
import { useLocalSearchParams } from 'expo-router'
import { useCallback, useEffect, useState } from 'react'
import { ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function TicketDetailScreen() {
  const { ticketId } = useLocalSearchParams<{ ticketId: string }>()
  const { ready } = useDevice()
  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [error, setError] = useState<string | null>(null)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  useEffect(() => {
    if (!ready || !ticketId) return
    void getTicket(rpc, ticketId)
      .then(setDetail)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
  }, [ready, rpc, ticketId])

  async function onLoadLogs() {
    if (!ticketId) return
    try {
      setLogs(await getTicketLogs(rpc, ticketId, { tail: true }))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  async function onCancel() {
    if (!ticketId) return
    try {
      setDetail(await cancelTicket(rpc, ticketId, 'cancelled from mobile'))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  return (
    <SafeAreaView className="flex-1 bg-background">
      <ScrollView className="flex-1 px-4" contentContainerClassName="gap-4 pb-8 pt-3">
        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{error}</Text>
          </AlertPanel>
        ) : null}

        {detail ? (
          <>
            <Card>
              <Text role="heading" className="text-lg font-medium">
                {detail.title}
              </Text>
              <Text className="text-xs text-muted">
                {detail.outcome ?? detail.state} · {detail.agent} · {detail.cwd}
              </Text>
              <Text className="text-sm">{detail.prompt}</Text>
              {detail.result_text ? <Text className="text-sm text-secondary">{detail.result_text}</Text> : null}
              <View className="flex-row gap-2">
                <Button variant="secondary" size="sm" onPress={() => void onLoadLogs()}>
                  <Text>拉取日志</Text>
                </Button>
                {detail.state === 'open' ? (
                  <Button variant="danger" size="sm" onPress={() => void onCancel()}>
                    <Text>取消工单</Text>
                  </Button>
                ) : null}
              </View>
            </Card>

            {logs ? (
              <Card>
                <Text className="text-sm font-medium">本地脱敏日志</Text>
                <Text className="font-mono text-xs text-secondary">
                  {logs.lines.length === 0
                    ? '(暂无日志输出)'
                    : logs.lines.map((line) => `[${line.stream}] ${line.text}`).join('\n')}
                </Text>
              </Card>
            ) : null}
          </>
        ) : null}
      </ScrollView>
    </SafeAreaView>
  )
}
