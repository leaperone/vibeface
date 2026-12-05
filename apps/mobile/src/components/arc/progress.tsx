/**
 * Arc native port of `progress` (`packages/uiarc/src/progress/progress.tsx`).
 * Uses Arc surface/accent tokens, rounded-pill geometry, and native progressbar semantics.
 */
import { View } from 'react-native'
import { Text } from '@/components/arc/text'

export type ProgressProps = {
  value?: number
  max?: number
  label?: string
  showValue?: boolean
}

export function Progress({ value = 0, max = 100, label, showValue = false }: ProgressProps) {
  const safeMax = max > 0 ? max : 100
  const safeValue = Math.min(Math.max(value, 0), safeMax)
  const percentage = Math.round((safeValue / safeMax) * 100)
  return <View
    accessible
    accessibilityRole="progressbar"
    accessibilityLabel={label ?? '进度'}
    accessibilityValue={{ min: 0, max: safeMax, now: safeValue, text: `${percentage}%` }}
    className="gap-2"
  >
    {label || showValue ? <View className="flex-row items-center justify-between gap-2">
      {label ? <Text className="flex-1 text-sm font-medium text-foreground">{label}</Text> : <View />}
      {showValue ? <Text className="text-xs text-secondary">{percentage}%</Text> : null}
    </View> : null}
    <View className="h-2 w-full overflow-hidden rounded-pill bg-surface-muted">
      <View className="h-full rounded-pill bg-accent" style={{ width: `${percentage}%` }} />
    </View>
  </View>
}
