const listeners = new Set<() => void>()

export function registerEraseHook(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export function runEraseHooks() {
  for (const listener of listeners) listener()
}
