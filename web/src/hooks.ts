import { useEffect } from 'react'

// useDocumentTitle sets <title> for the lifetime of the component, then
// restores the previous value on unmount (so route changes are clean).
export function useDocumentTitle(title: string, suffix = 'forged') {
  useEffect(() => {
    const prev = document.title
    document.title = title ? `${title} · ${suffix}` : suffix
    return () => { document.title = prev }
  }, [title, suffix])
}

// useGlobalKey runs `handler` on every keydown. Skip when the active element
// is an editable field, unless `evenWhenTyping` is set. Returns nothing.
export function useGlobalKey(
  predicate: (e: KeyboardEvent) => boolean,
  handler: (e: KeyboardEvent) => void,
  opts: { evenWhenTyping?: boolean } = {},
) {
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (!opts.evenWhenTyping) {
        const tag = (e.target as HTMLElement | null)?.tagName
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return
        if ((e.target as HTMLElement | null)?.isContentEditable) return
      }
      if (predicate(e)) handler(e)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
}
