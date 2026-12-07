import { useLayoutEffect, type DependencyList } from 'react'

// useGlobalShortcuts wires document-level keyboard shortcuts. Skips if the user
// is typing into an input / textarea / contenteditable so we don't hijack their
// keystrokes mid-paragraph.
//
// The bindings map is captured fresh each render so callers can safely close
// over local state. Use sparingly — too many global keys = accidental triggers.
export function useGlobalShortcuts(bindings: Record<string, () => void>, deps: DependencyList = []) {
  useLayoutEffect(() => {
    function onKey(e: KeyboardEvent) {
      const t = e.target as HTMLElement | null
      if (t) {
        const tag = t.tagName
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return
        if (t.isContentEditable) return
      }
      // Build the binding key. We support plain letters, "/", "?", "Esc".
      let key = e.key
      // Normalize.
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
