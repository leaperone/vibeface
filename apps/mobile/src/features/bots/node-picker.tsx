import { Button } from '@/components/arc/button'
import { RadioMark, SelectionItem } from '@/components/arc/selection'
import { Text } from '@/components/arc/text'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import { View } from 'react-native'

interface NodePickerProps {
  label: string
  nodes: readonly NodeInfo[]
  value: string | null
  onChange: (deviceId: string | null) => void
  allowUnset?: boolean
  unsetLabel?: string
  disabled?: boolean
  refreshing?: boolean
  nodesError?: string | null
  onRefreshNodes?: () => void
}

export function NodePicker({
  label,
  nodes,
  value,
  onChange,
  allowUnset = false,
  unsetLabel = '暂不预设（派发时指定）',
  disabled = false,
  refreshing = false,
  nodesError = null,
  onRefreshNodes,
}: NodePickerProps) {
  const activeNodes = nodes.filter((node) => !node.revoked)
  const revokedSelected = value ? nodes.find((node) => node.device_id === value && node.revoked) ?? null : null
  const unknownSelected = Boolean(value && !revokedSelected && !activeNodes.some((node) => node.device_id === value))
  const needsActionableRefresh = activeNodes.length === 0 || Boolean(revokedSelected) || unknownSelected || Boolean(nodesError)

  return (
    <View className="gap-2">
      <View className="flex-row items-center justify-between gap-2">
        <Text className="text-sm font-medium text-foreground">{label}</Text>
        {onRefreshNodes && needsActionableRefresh ? (
          <Button variant="ghost" size="sm" onPress={onRefreshNodes} disabled={refreshing || disabled}>
            <Text>{refreshing ? '刷新中…' : '刷新节点'}</Text>
          </Button>
        ) : null}
      </View>

      {nodesError ? <Text className="text-xs text-danger">{nodesError}</Text> : null}

      {allowUnset ? (
        <SelectionItem
          disabled={disabled}
          accessibilityRole="radio"
          accessibilityState={{ checked: !value, disabled }}
          onPress={() => onChange(null)}
        >
          <RadioMark checked={!value} />
          <View className="min-w-0 flex-1">
            <Text className="text-sm text-foreground">{unsetLabel}</Text>
          </View>
        </SelectionItem>
      ) : null}

      {activeNodes.length === 0 ? (
        <Text className="text-xs text-muted">
          当前没有可选节点，请先确认设备已上线并刷新节点列表。
        </Text>
      ) : (
        activeNodes.map((node) => {
          const checked = value === node.device_id
          return (
            <SelectionItem
              key={node.device_id}
              disabled={disabled}
              accessibilityRole="radio"
              accessibilityState={{ checked, disabled }}
              onPress={() => onChange(node.device_id)}
            >
              <RadioMark checked={checked} />
              <View className="min-w-0 flex-1">
                <Text numberOfLines={1} className="text-sm font-medium text-foreground">
                  {node.name || node.device_id.slice(0, 12)}
                </Text>
                <Text numberOfLines={1} className="text-xs text-muted">
                  {node.online ? '在线' : '离线'} · {node.device_id.slice(0, 12)}…
                </Text>
              </View>
            </SelectionItem>
          )
        })
      )}

      {revokedSelected && value ? (
        <SelectionItem
          disabled={disabled}
          accessibilityRole="radio"
          accessibilityState={{ checked: true, disabled }}
          onPress={() => onChange(value)}
        >
          <RadioMark checked />
          <View className="min-w-0 flex-1">
            <Text numberOfLines={1} className="text-sm font-medium text-foreground">
              {revokedSelected.name || value.slice(0, 14)}
            </Text>
            <Text className="text-xs text-danger">该节点已被移除，请刷新并改选可用节点</Text>
          </View>
        </SelectionItem>
      ) : null}

      {unknownSelected && value ? (
        <SelectionItem
          disabled={disabled}
          accessibilityRole="radio"
          accessibilityState={{ checked: true, disabled }}
          onPress={() => onChange(value)}
        >
          <RadioMark checked />
          <View className="min-w-0 flex-1">
            <Text numberOfLines={1} className="text-sm font-medium text-foreground">
              {value.slice(0, 14)}…
            </Text>
            <Text className="text-xs text-warning">未在当前已知节点列表中，请刷新节点列表或重新选择</Text>
          </View>
        </SelectionItem>
      ) : null}
    </View>
  )
}
