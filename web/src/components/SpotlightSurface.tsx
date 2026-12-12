import { useCallback, useRef } from 'react'

export function usePointerGlow<T extends HTMLElement>() {
  const ref = useRef<T | null>(null)
  const frame = useRef<number>(0)

  const onPointerMove = useCallback((event: React.PointerEvent<T>) => {
    const el = ref.current
    if (!el) return
    const clientX = event.clientX
    const clientY = event.clientY
    if (frame.current) cancelAnimationFrame(frame.current)
    frame.current = requestAnimationFrame(() => {
      const rect = el.getBoundingClientRect()
      const x = clientX - rect.left
      const y = clientY - rect.top
      const px = rect.width > 0 ? Math.max(0, Math.min(100, (x / rect.width) * 100)) : 50
      el.style.setProperty('--glow-x', `${x.toFixed(1)}px`)
      el.style.setProperty('--glow-y', `${y.toFixed(1)}px`)
      el.style.setProperty('--glow-px', `${px.toFixed(2)}%`)
      el.dataset.glow = 'on'
    })
  }, [])

  const onPointerLeave = useCallback(() => {
    if (frame.current) {
      cancelAnimationFrame(frame.current)
      frame.current = 0
    }
    const el = ref.current
    if (!el) return
    el.dataset.glow = 'off'
  }, [])

  return { ref, onPointerMove, onPointerLeave }
}
