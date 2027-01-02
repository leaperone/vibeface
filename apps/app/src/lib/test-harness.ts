import { readFileSync } from 'node:fs'
import { extname } from 'node:path'
import { Script, type Context } from 'node:vm'
import { JsxEmit, ModuleKind, transpileModule } from 'typescript'

const compiledModules = new Map<string, { text: string; output: string }>()

export function moduleLoader(
  sandbox: Context,
  require: (specifier: string, filename: string) => unknown,
  source = (filename: string) => readFileSync(filename, 'utf8'),
) {
  const modules = new Map<string, { exports: Record<string, unknown> }>()
  return function load(filename: string): Record<string, unknown> {
    if (extname(filename) === '.json') {
      return { __esModule: true, default: JSON.parse(readFileSync(filename, 'utf8')) }
    }
    const cached = modules.get(filename)
    if (cached) return cached.exports
    const module = { exports: {} }
    modules.set(filename, module)
    const text = source(filename)
    let compiled = compiledModules.get(filename)
    if (compiled?.text !== text) {
      compiled = { text, output: transpileModule(text, { compilerOptions: { module: ModuleKind.CommonJS, jsx: JsxEmit.ReactJSX } }).outputText }
      compiledModules.set(filename, compiled)
    }
    new Script(`(function (exports, require, module) {\n${compiled.output}\n})`, { filename }).runInContext(sandbox)(
      module.exports,
      (specifier: string) => require(specifier, filename),
      module,
    )
    return module.exports
  }
}

export function hookHarness(lazyInitialState = false) {
  const values: unknown[] = []
  const effects = new Map<number, { dependencies?: readonly unknown[]; cleanup?: () => void }>()
  const memos = new Map<number, { value: unknown; dependencies?: readonly unknown[] }>()
  const sameDependencies = (previous: readonly unknown[] | undefined, next: readonly unknown[] | undefined) =>
    previous !== undefined && next !== undefined && previous.length === next.length && next.every((value, index) => Object.is(value, previous[index]))
  const afterRender: (() => void)[] = []
  let cursor = 0
  const react = {
    createContext: (value: unknown) => ({ value }),
    useContext: (context: { value: unknown }) => context.value,
    useState(initial: unknown) {
      const index = cursor++
      if (!(index in values)) {
        values[index] = lazyInitialState && typeof initial === 'function' ? initial() : initial
      }
      return [values[index], (next: unknown) => {
        values[index] = typeof next === 'function' ? next(values[index]) : next
      }]
    },
    useRef(initial: unknown) {
      const index = cursor++
      if (!(index in values)) values[index] = { current: initial }
      return values[index]
    },
    useMemo(read: () => unknown, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = memos.get(index)
      if (!previous || !sameDependencies(previous.dependencies, dependencies)) {
        const value = read()
        memos.set(index, { value, dependencies: dependencies?.slice() })
        return value
      }
      return previous.value
    },
    useCallback(callback: unknown, dependencies?: readonly unknown[]) {
      return react.useMemo(() => callback, dependencies)
    },
    useEffect(run: () => (() => void) | void, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = effects.get(index)
      if (!previous || !sameDependencies(previous.dependencies, dependencies)) {
        afterRender.push(() => {
          previous?.cleanup?.()
          effects.set(index, { dependencies: dependencies?.slice(), cleanup: run() ?? undefined })
        })
      }
    },
  }
  return {
    react, values, effects, afterRender,
    next: () => cursor++,
    reset() {
      cursor = 0
    },
    remount() {
      for (const effect of effects.values()) effect.cleanup?.()
      effects.clear()
      memos.clear()
      values.length = 0
      afterRender.length = 0
      cursor = 0
    },
  }
}
