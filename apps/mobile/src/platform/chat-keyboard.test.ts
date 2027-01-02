import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { moduleLoader } from '../../../app/src/lib/test-harness.ts'

type Element = { type: any; key?: string; props: Record<string, any> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const ui = new Proxy({}, { get: (_, name) => name === '__esModule' ? false : String(name) })
const file = (path: string) => fileURLToPath(new URL(path, import.meta.url))
const tick = () => new Promise(resolve => setImmediate(resolve))

test('the chat layout lifts the composer above the keyboard on Android and iOS without doubling the safe area', async () => {
  for (const os of ['android', 'ios']) {
    const keyboard = { heightWhenOpened: { value: 0 }, progress: { value: 0 }, isClosed: { value: true } }
    const shared = (value: unknown) => ({ value })
    const react = { forwardRef: (render: unknown) => render, useRef: (current: unknown) => ({ current }), useCallback: (fn: unknown) => fn, useMemo: (read: () => unknown) => read() }
    const library: Record<string, unknown> = {
      react: { ...react, default: react },
      'react/jsx-runtime': { jsx, jsxs: jsx },
      'react-native': { View: 'View' },
      'react-native-reanimated': { default: { View: 'Animated' }, interpolate: (v: number, _: number[], [a, b]: number[]) => a + (b - a) * v, runOnUI: (fn: unknown) => fn, useSharedValue: shared },
      '../../bindings': { KeyboardControllerNative: { viewPositionInWindow: async () => ({ x: 0, y: 100 }) } },
      '../../hooks': { useWindowDimensions: () => ({ height: 800 }) },
      '../../reanimated': { useAnimatedStyle: (read: () => object) => read, useDerivedValue: (read: () => unknown) => ({ get value() { return read() } }) },
      '../../utils/findNodeHandle': { findNodeHandle: () => 1 },
      '../hooks/useCombinedRef': { default: (ref: unknown) => ref },
      './hooks': { useKeyboardAnimation: () => keyboard, useTranslateAnimation: () => ({ translate: shared(0), padding: shared(0) }) },
    }
    const Avoiding = moduleLoader(createContext({}), name => ({ __esModule: true, ...(library[name] as object) }))(
      file('../../node_modules/react-native-keyboard-controller/src/components/KeyboardAvoidingView/index.tsx')).default as (props: object) => Element
    const app: Record<string, unknown> = {
      'react/jsx-runtime': { jsx, jsxs: jsx },
      'react-native': { Platform: { OS: os } },
      'react-native-keyboard-controller': { KeyboardAvoidingView: Avoiding },
    }
    const { ChatLayout } = moduleLoader(createContext({}), name => app[name] ?? ui)(file('../features/chat/conversation.tsx'))
    const layout = (ChatLayout as (props: object) => Element)({ children: null })
    const view = Avoiding(layout.props)
    // Below a 100pt header and above a 20pt safe area.
    view.props.onLayout({ nativeEvent: { layout: { x: 0, y: 0, width: 400, height: 680 } } })
    await tick()
    const padding = () => view.props.style[1]().paddingBottom
    assert.equal(padding(), 0, os)
    keyboard.heightWhenOpened.value = 300
    keyboard.progress.value = 1
    keyboard.isClosed.value = false
    assert.equal(padding(), 280, os)
  }
})
