import { arcTokens } from '@vibeface/theme/tokens'
import { GlassView, isGlassEffectAPIAvailable, isLiquidGlassAvailable } from 'expo-glass-effect'
import type { ComponentProps, ReactNode } from 'react'
import { Platform, StyleSheet, TextInput, View } from 'react-native'
import { caret } from './input'
import { cn } from '@/lib/utils'

// iOS 26+ draws the panel in system Liquid Glass, which brings its own shadow and honors Reduce Transparency; elsewhere it stays an Arc floating surface.
const glass = Platform.OS === 'ios' && isLiquidGlassAvailable() && isGlassEffectAPIAvailable()

/** Arc ai-chat's input dock. Compact puts the controls beside a one-line editor; the editor keeps its tree slot so focus survives the switch. */
export function ComposerPanel({ attachments, editor, leading, trailing, compact }: { attachments?: ReactNode; editor: ReactNode; leading: ReactNode; trailing: ReactNode; compact: boolean }) {
  return <View className={cn('gap-1 rounded-panel p-1', !glass && 'border border-border bg-surface shadow-[0_20px_48px_rgba(0,0,0,0.105),0_3px_10px_rgba(0,0,0,0.045)] dark:shadow-[0_22px_55px_rgba(0,0,0,0.34)]')}>
    {glass ? <GlassView pointerEvents="none" glassEffectStyle="regular" style={[StyleSheet.absoluteFill, { borderRadius: arcTokens.radius.panel, borderCurve: 'continuous' }]} /> : null}
    {attachments}
    <View className="flex-row items-center gap-1">
      {compact ? leading : null}
      <View className="min-w-0 flex-1">{editor}</View>
      {compact ? trailing : null}
    </View>
    {compact ? null : <View className="flex-row items-center justify-between gap-1">{leading}{trailing}</View>}
  </View>
}
/** Arc chat bubbles stay neutral; assistant messages use the full content column. */
export function MessageBubble({ className, ...props }: ComponentProps<typeof View>) {
  return <View {...props} className={cn('rounded-[20px] bg-surface-muted px-4 py-3', className)} />
}

/** Arc ai-chat's multiline field. Keyboard and draft ownership remain in the feature. */
export function ComposerInput({ className, ...props }: ComponentProps<typeof TextInput>) {
  return <TextInput {...caret} multiline maxFontSizeMultiplier={2} placeholderTextColorClassName="accent-text-muted" {...props} className={cn('max-h-40 min-h-11 min-w-0 px-3 py-2 font-sans text-base leading-6 text-foreground', className)} />
}
