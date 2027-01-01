import { Button } from '@/components/arc/button'
import { Text } from '@/components/arc/text'
import { executionTarget } from '@vibeface/client/execution-target.ts'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import { useState } from 'react'
import { View } from 'react-native'

export function ProjectPicker({ nodes, target, cwd, disabled, onSelect }: {
  nodes: readonly NodeInfo[]
  target?: string | null
  cwd: string
  disabled: boolean
  onSelect: (path: string) => void
}) {
  const [open, setOpen] = useState(false)
  const { projects } = executionTarget(nodes, target)
  if (!projects.length || disabled) return null
  return (
    <View className="gap-2">
      <Button variant="secondary" accessibilityState={{ expanded: open }} onPress={() => setOpen(!open)}>
        <Text>{open ? '收起项目' : '选择节点上的项目'}</Text>
      </Button>
      {open ? projects.map(path => (
        <Button key={path} variant="ghost" accessibilityState={{ selected: path === cwd }}
          onPress={() => { onSelect(path); setOpen(false) }}>
          <Text className="flex-1 text-sm">{path}</Text>
        </Button>
      )) : null}
    </View>
  )
}
