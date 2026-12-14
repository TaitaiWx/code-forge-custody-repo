import { useLayoutEffect, type DependencyList } from 'react'

export function useGlobalShortcuts(bindings: Record<string, () => void>, deps: DependencyList = []) {
  useLayoutEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.defaultPrevented || e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return
      if (e.target instanceof HTMLElement && (e.target.isContentEditable ||
        e.target.closest('input, textarea, select, [role="textbox"], .monaco-editor'))) return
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
