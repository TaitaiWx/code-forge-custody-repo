import { useLayoutEffect, type DependencyList } from 'react'

export function useGlobalShortcuts(bindings: Record<string, () => void>, deps: DependencyList = []) {
  useLayoutEffect(() => {
    function onKey(e: KeyboardEvent) {
      const t = e.target as HTMLElement | null
      if (t) {
        const tag = t.tagName
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return
        if (t.isContentEditable) return
      }
      let key = e.key
      if (key === 'Escape') key = 'Esc'
      const fn = bindings[key]
      if (fn) {
        e.preventDefault()
        fn()
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps)
}
