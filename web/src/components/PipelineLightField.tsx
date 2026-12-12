import { useEffect, useRef } from 'react'
import { useTheme } from '../theme'
import { createWebglRenderer, type LightRenderer } from './lightField/webgl'
import { createWebgpuRenderer } from './lightField/webgpu'

interface LightFieldProps {
  stageIndex: number
  live: boolean
  tone: string
}

export default function PipelineLightField({ stageIndex, live, tone }: LightFieldProps) {
  const { theme } = useTheme()
  const ref = useRef<HTMLSpanElement>(null)
  const settings = useRef({ stageIndex, live })
  const redraw = useRef<(() => void) | null>(null)

  useEffect(() => {
    settings.current = { stageIndex, live }
    redraw.current?.()
  }, [stageIndex, live, tone, theme])

  useEffect(() => {
    if (!ref.current) return
    const host = ref.current
    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)')
    const forcedColors = window.matchMedia('(forced-colors: active)')
    const controller = new AbortController()
    const { signal } = controller
    let renderer: LightRenderer | null = null
    let canvas: HTMLCanvasElement | null = null
    let attempted = false
    let visible = false
    let width = 0
    let height = 0
    let timer = 0
    let frame = 0
    let rgb: number | undefined

    function cancel() {
      window.clearTimeout(timer)
      cancelAnimationFrame(frame)
    }

    function requestDraw() {
      cancel()
      if (!signal.aborted && visible && !document.hidden && !forcedColors.matches && width && height && (renderer || !attempted)) {
        frame = requestAnimationFrame(draw)
      }
    }

    function newCanvas() {
      const surface = document.createElement('canvas')
      surface.style.cssText = 'display:block;width:100%;height:100%'
      return surface
    }

    function release() {
      renderer?.dispose()
      renderer = null
      canvas = null
      host.replaceChildren()
      host.dataset.renderer = 'svg'
    }

    function mount(next: LightRenderer, surface: HTMLCanvasElement, name: 'webgpu' | 'webgl2') {
      renderer = next
      canvas = surface
      canvas.dataset.renderer = name
      host.replaceChildren(canvas)
      host.dataset.renderer = name
      requestDraw()
    }

    function startWebgl() {
      if (signal.aborted) return
      release()
      const surface = newCanvas()
      function initialize() {
        if (signal.aborted) return
        try {
          const gl = createWebglRenderer(surface)
          if (gl) mount(gl, surface, 'webgl2')
        } catch { release() }
      }
      surface.addEventListener('webglcontextlost', event => {
        event.preventDefault()
        cancel()
        release()
      }, { signal })
      surface.addEventListener('webglcontextrestored', initialize, { signal })
      initialize()
    }

    async function initialize() {
      attempted = true
      const surface = newCanvas()
      let lost = false
      const handleLoss = () => {
        lost = true
        if (canvas === surface) startWebgl()
      }
      const gpu = await createWebgpuRenderer(surface, signal, handleLoss).catch(() => null)
      if (signal.aborted) { gpu?.dispose(); return }
      if (gpu && !lost) mount(gpu, surface, 'webgpu')
      else { gpu?.dispose(); startWebgl() }
    }

    function draw(now: number) {
      if (!renderer || !canvas) { if (!attempted) void initialize(); return }
      const scale = Math.min(window.devicePixelRatio || 1, 1.5, 1536 / width, 240 / height)
      const w = Math.max(1, Math.round(width * scale))
      const h = Math.max(1, Math.round(height * scale))
      if (canvas.width !== w) canvas.width = w
      if (canvas.height !== h) canvas.height = h
      const { stageIndex, live } = settings.current
      const animated = live && !reducedMotion.matches
      try {
        if (rgb === undefined) {
          const [r, g, b] = getComputedStyle(host).getPropertyValue('--stage-channels').trim().split(/\s+/).map(Number)
          rgb = r << 16 | g << 8 | b
        }
        renderer.draw({
          width: w, height: h, center: (stageIndex + .5) / 4, rgb,
          time: animated ? now / 1000 : 0,
        })
      } catch {
        if (canvas.dataset.renderer === 'webgpu') startWebgl()
        else release()
        return
      }
      if (animated) timer = window.setTimeout(requestDraw, 1000 / 24)
    }

    function displayChanged() {
      host.style.visibility = forcedColors.matches ? 'hidden' : ''
      requestDraw()
    }
    const intersection = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting
      requestDraw()
    })
    const resize = new ResizeObserver(([entry]) => {
      width = entry.contentRect.width
      height = entry.contentRect.height
      requestDraw()
    })
    intersection.observe(host)
    resize.observe(host)
    reducedMotion.addEventListener('change', displayChanged, { signal })
    forcedColors.addEventListener('change', displayChanged, { signal })
    document.addEventListener('visibilitychange', requestDraw, { signal })
    redraw.current = () => { rgb = undefined; requestDraw() }
    displayChanged()
    return () => {
      redraw.current = null
      controller.abort()
      cancel()
      resize.disconnect()
      intersection.disconnect()
      release()
    }
  }, [])

  return <span ref={ref} aria-hidden="true" data-renderer="svg"
    style={{ position: 'absolute', inset: 0, display: 'block', pointerEvents: 'none' }} />
}
