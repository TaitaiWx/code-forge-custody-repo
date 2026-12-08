import { Avatar, Badge, Button, IconButton, Tab, TabList, Tabs, Tag } from 'minerva-design'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Icon, type IconName } from './Icon'
import { useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './ForgeScene.module.css'

type StageKey = 'code' | 'review' | 'verify' | 'ship'

type StageConfig = {
  value: StageKey
  codeNum: string
  label: string
  icon: IconName
  title: string
  body: string
  meta: string
  command: string
  checks: string[]
  accentDark: [number, number, number]
  accentLight: [number, number, number]
  targetYaw: number
  targetPitch: number
}

type Node3D = {
  id: number
  baseX: number
  baseY: number
  baseZ: number
  radius: number
  stageIndex: number
  isAnchor: boolean
  phase: number
}

type Edge3D = {
  from: number
  to: number
  stageIndex: number
  isSpine: boolean
}

type PulsePacket = {
  edgeIndex: number
  progress: number
  speed: number
  stageIndex: number
}

type Shockwave = {
  x: number
  y: number
  radius: number
  maxRadius: number
  alpha: number
  color: [number, number, number]
}

type ProjectedNode = {
  node: Node3D
  sx: number
  sy: number
  depth: number
  scale: number
}

// Wide, sculpturally balanced tetrahedral constellation filling the 3D stage.
const ANCHOR_POSITIONS: ReadonlyArray<readonly [number, number, number]> = [
  [-1.62, -0.44, 0.46],
  [-0.16, -0.88, -0.52],
  [1.62, -0.18, 0.44],
  [0.24, 0.88, -0.18],
]

function buildGraph(): { nodes: Node3D[]; edges: Edge3D[] } {
  const nodes: Node3D[] = []
  const edges: Edge3D[] = []

  ANCHOR_POSITIONS.forEach(([x, y, z], index) => {
    nodes.push({
      id: index,
      baseX: x,
      baseY: y,
      baseZ: z,
      radius: 7.4,
      stageIndex: index,
      isAnchor: true,
      phase: index * 1.45,
    })
  })

  // Main delivery spine connecting code -> review -> verify -> ship
  edges.push({ from: 0, to: 1, stageIndex: 0, isSpine: true })
  edges.push({ from: 1, to: 2, stageIndex: 1, isSpine: true })
  edges.push({ from: 2, to: 3, stageIndex: 2, isSpine: true })
  edges.push({ from: 3, to: 0, stageIndex: 3, isSpine: true })
  edges.push({ from: 0, to: 2, stageIndex: 1, isSpine: true })
  edges.push({ from: 1, to: 3, stageIndex: 2, isSpine: true })

  // Orbital satellite commit/job clusters around each delivery stage
  let nextId = nodes.length
  for (let stage = 0; stage < 4; stage++) {
    const anchor = nodes[stage]
    const satellites = 9
    for (let s = 0; s < satellites; s++) {
      const goldenAngle = s * 2.39996 + stage * 1.05
      const ringRadius = 0.46 + (s % 3) * 0.22
      const elev = Math.sin(s * 1.35 + stage) * 0.36
      const bx = anchor.baseX + Math.cos(goldenAngle) * ringRadius
      const by = anchor.baseY + elev
      const bz = anchor.baseZ + Math.sin(goldenAngle) * ringRadius
      nodes.push({
        id: nextId,
        baseX: bx,
        baseY: by,
        baseZ: bz,
        radius: 2.0 + (s % 3) * 0.85,
        stageIndex: stage,
        isAnchor: false,
        phase: nextId * 0.77,
      })
      edges.push({ from: stage, to: nextId, stageIndex: stage, isSpine: false })
      if (s > 0 && s % 2 === 0) {
        edges.push({ from: nextId - 1, to: nextId, stageIndex: stage, isSpine: false })
      }
      nextId++
    }
  }

  // Outer celestial telemetry dust field forming the spatial shell
  for (let i = 0; i < 34; i++) {
    const phi = Math.acos(1 - (2 * (i + 0.5)) / 34)
    const theta = Math.PI * (1 + Math.sqrt(5)) * i
    const r = 2.08 + (i % 3) * 0.18
    const bx = r * Math.sin(phi) * Math.cos(theta) * 1.12
    const by = r * Math.cos(phi) * 0.72
    const bz = r * Math.sin(phi) * Math.sin(theta)
    nodes.push({
      id: nextId,
      baseX: bx,
      baseY: by,
      baseZ: bz,
      radius: 1.35,
      stageIndex: i % 4,
      isAnchor: false,
      phase: i * 0.52,
    })
    nextId++
  }

  return { nodes, edges }
}

function drawRoundedPill(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  ctx.beginPath()
  ctx.moveTo(x + r, y)
  ctx.lineTo(x + w - r, y)
  ctx.quadraticCurveTo(x + w, y, x + w, y + r)
  ctx.lineTo(x + w, y + h - r)
  ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h)
  ctx.lineTo(x + r, y + h)
  ctx.quadraticCurveTo(x, y + h, x, y + h - r)
  ctx.lineTo(x, y + r)
  ctx.quadraticCurveTo(x, y, x + r, y)
  ctx.closePath()
}

export default function ForgeScene() {
  const t = useT()
  const { theme } = useTheme()
  const [active, setActive] = useState<StageKey>('review')
  const [hoveredStage, setHoveredStage] = useState<StageKey | null>(null)
  const [pulseCount, setPulseCount] = useState(128)
  const [dragging, setDragging] = useState(false)

  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const stageRef = useRef<HTMLDivElement | null>(null)
  const activeIndexRef = useRef(1)
  const themeRef = useRef(theme)

  const interactionRef = useRef({
    yaw: 0.24,
    pitch: 0.16,
    velYaw: 0.0018,
    velPitch: 0,
    targetYaw: 0.24,
    targetPitch: 0.16,
    isDragging: false,
    lastX: 0,
    lastY: 0,
    dragDistance: 0,
    pointerX: 0,
    pointerY: 0,
    pointerActive: false,
    autoOrbit: true,
  })

  const shockwavesRef = useRef<Shockwave[]>([])
  const packetsRef = useRef<PulsePacket[]>([])
  const projectedAnchorsRef = useRef<ProjectedNode[]>([])

  const stages = useMemo<StageConfig[]>(() => [
    {
      value: 'code',
      codeNum: '01',
      label: t('scene.tab.code'),
      icon: 'code',
      title: t('scene.code.title'),
      body: t('scene.code.body'),
      meta: 'main · 8f3c2a1',
      command: 'git push origin main --signed',
      checks: ['Git HTTP / SSH', 'Signed commits', 'Branch protection'],
      accentDark: [255, 117, 73],
      accentLight: [200, 67, 27],
      targetYaw: -0.32,
      targetPitch: 0.18,
    },
    {
      value: 'review',
      codeNum: '02',
      label: t('scene.tab.review'),
      icon: 'pr',
      title: t('scene.review.title'),
      body: t('scene.review.body'),
      meta: '2 approvals · 0 unresolved',
      command: 'forge pr merge #128 --queue',
      checks: ['CODEOWNERS', 'Line comments', 'Merge queue'],
      accentDark: [255, 168, 86],
      accentLight: [194, 96, 20],
      targetYaw: 0.24,
      targetPitch: 0.16,
    },
    {
      value: 'verify',
      codeNum: '03',
      label: t('scene.tab.verify'),
      icon: 'pipeline',
      title: t('scene.verify.title'),
      body: t('scene.verify.body'),
      meta: '12 checks · 1m 42s',
      command: 'forged-runner exec matrix:rust-24',
      checks: ['Build & test', 'Security scan', 'Artifacts'],
      accentDark: [108, 208, 248],
      accentLight: [22, 118, 164],
      targetYaw: 0.72,
      targetPitch: -0.1,
    },
    {
      value: 'ship',
      codeNum: '04',
      label: t('scene.tab.ship'),
      icon: 'deploy',
      title: t('scene.ship.title'),
      body: t('scene.ship.body'),
      meta: 'production · healthy',
      command: 'forge release publish v1.0.0',
      checks: ['Release', 'Registry', 'Deployment'],
      accentDark: [104, 211, 153],
      accentLight: [31, 126, 78],
      targetYaw: -0.78,
      targetPitch: -0.14,
    },
  ], [t])

  const stagesRef = useRef(stages)
  stagesRef.current = stages
  themeRef.current = theme

  const activeStage = stages.find((s) => s.value === active) ?? stages[1]

  const triggerPulse = useCallback((stageIdx: number, originX?: number, originY?: number) => {
    const canvas = canvasRef.current
    const cfg = stagesRef.current[stageIdx] ?? stagesRef.current[0]
    const color = themeRef.current === 'dark' ? cfg.accentDark : cfg.accentLight
    const cx = originX ?? (canvas ? canvas.clientWidth * 0.5 : 280)
    const cy = originY ?? (canvas ? canvas.clientHeight * 0.5 : 180)
    shockwavesRef.current.push({
      x: cx,
      y: cy,
      radius: 12,
      maxRadius: 210,
      alpha: 0.78,
      color,
    })
    for (let i = 0; i < 7; i++) {
      packetsRef.current.push({
        edgeIndex: (stageIdx * 5 + i) % 42,
        progress: 0,
        speed: 0.014 + (i % 3) * 0.0055,
        stageIndex: stageIdx,
      })
    }
    setPulseCount((prev) => prev + 1)
  }, [])

  const selectStage = useCallback((next: StageKey, fireWave = true) => {
    setActive(next)
    const idx = stagesRef.current.findIndex((s) => s.value === next)
    if (idx >= 0) {
      activeIndexRef.current = idx
      const cfg = stagesRef.current[idx]
      interactionRef.current.targetYaw = cfg.targetYaw
      interactionRef.current.targetPitch = cfg.targetPitch
      interactionRef.current.autoOrbit = true
      if (fireWave) {
        const projected = projectedAnchorsRef.current[idx]
        triggerPulse(idx, projected?.sx, projected?.sy)
      }
    }
  }, [triggerPulse])

  const resetOrbit = useCallback(() => {
    const cfg = stagesRef.current[activeIndexRef.current]
    interactionRef.current.targetYaw = cfg.targetYaw
    interactionRef.current.targetPitch = cfg.targetPitch
    interactionRef.current.velYaw = 0.0018
    interactionRef.current.velPitch = 0
    interactionRef.current.autoOrbit = true
    triggerPulse(activeIndexRef.current)
  }, [triggerPulse])

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    const graph = buildGraph()
    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches

    packetsRef.current = Array.from({ length: 18 }, (_, idx) => ({
      edgeIndex: idx < 8 ? idx % 6 : idx % graph.edges.length,
      progress: (idx * 0.14) % 1,
      speed: 0.0055 + (idx % 4) * 0.0022,
      stageIndex: graph.edges[idx % graph.edges.length].stageIndex,
    }))

    let width = 0
    let height = 0
    let dpr = Math.min(window.devicePixelRatio || 1, 2)

    const resize = () => {
      const rect = canvas.getBoundingClientRect()
      width = Math.max(1, Math.floor(rect.width))
      height = Math.max(1, Math.floor(rect.height))
      dpr = Math.min(window.devicePixelRatio || 1, 2)
      canvas.width = Math.floor(width * dpr)
      canvas.height = Math.floor(height * dpr)
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
    }

    resize()
    const observer = new ResizeObserver(resize)
    observer.observe(canvas)

    let rafId = 0
    let time = 0

    const render = () => {
      time += reducedMotion ? 0 : 0.011
      const isDark = themeRef.current === 'dark'
      const stageIdx = activeIndexRef.current
      const stageCfg = stagesRef.current[stageIdx] ?? stagesRef.current[0]
      const accent = isDark ? stageCfg.accentDark : stageCfg.accentLight
      const secondary: [number, number, number] = isDark ? [108, 208, 248] : [22, 118, 164]
      const neutralLine = isDark ? [196, 200, 190] : [58, 62, 54]
      const state = interactionRef.current

      if (!state.isDragging) {
        if (state.autoOrbit && !reducedMotion) {
          state.targetYaw += 0.0021
        }
        state.yaw += (state.targetYaw - state.yaw) * 0.065 + state.velYaw
        state.pitch += (state.targetPitch - state.pitch) * 0.065 + state.velPitch
        state.velYaw *= 0.92
        state.velPitch *= 0.92
      }

      const parallaxYaw = state.pointerActive ? ((state.pointerX / Math.max(width, 1)) - 0.5) * 0.24 : 0
      const parallaxPitch = state.pointerActive ? ((state.pointerY / Math.max(height, 1)) - 0.5) * 0.18 : 0
      const yaw = state.yaw + parallaxYaw
      const pitch = Math.max(-1.02, Math.min(1.02, state.pitch + parallaxPitch))

      const cosY = Math.cos(yaw)
      const sinY = Math.sin(yaw)
      const cosP = Math.cos(pitch)
      const sinP = Math.sin(pitch)

      ctx.clearRect(0, 0, width, height)

      const cx = width * 0.5
      const cy = height * 0.5
      // Wide architectural camera framing so the 3D constellation fills ~78% of the canvas
      const fov = Math.min(width * 0.62, height * 1.18)
      const cameraZ = 3.72

      const projectPoint = (x: number, y: number, z: number) => {
        const x1 = x * cosY - z * sinY
        const z1 = x * sinY + z * cosY
        const y2 = y * cosP - z1 * sinP
        const z2 = y * sinP + z1 * cosP
        const sc = fov / (cameraZ - z2)
        return { sx: cx + x1 * sc, sy: cy + y2 * sc, depth: z2, scale: sc }
      }

      // Project all 3D nodes first so volumetric lighting tracks the live active stage
      const projected: ProjectedNode[] = new Array(graph.nodes.length)
      const anchors: ProjectedNode[] = []

      for (let i = 0; i < graph.nodes.length; i++) {
        const n = graph.nodes[i]
        const breathe = reducedMotion ? 0 : Math.sin(time * 1.3 + n.phase) * (n.isAnchor ? 0.035 : 0.065)
        const nx = n.baseX + Math.cos(time * 0.65 + n.phase) * breathe * 0.55
        const ny = n.baseY + breathe
        const nz = n.baseZ + Math.sin(time * 0.6 + n.phase) * breathe * 0.55
        const p = projectPoint(nx, ny, nz)
        let sx = p.sx
        let sy = p.sy

        // Tactile magnetic cursor field
        if (state.pointerActive && !state.isDragging) {
          const dx = sx - state.pointerX
          const dy = sy - state.pointerY
          const dist = Math.hypot(dx, dy)
          if (dist < 135 && dist > 1) {
            const pull = (1 - dist / 135) * (n.isAnchor ? 6 : 13)
            sx += (dx / dist) * pull * (n.isAnchor ? -0.55 : 0.5)
            sy += (dy / dist) * pull * (n.isAnchor ? -0.55 : 0.5)
          }
        }

        const entry: ProjectedNode = { node: n, sx, sy, depth: p.depth, scale: p.scale }
        projected[i] = entry
        if (n.isAnchor) anchors.push(entry)
      }
      projectedAnchorsRef.current = anchors

      // Dynamic volumetric aura anchored to active 3D stage + secondary counter-light
      const activeAnchor = anchors[stageIdx]
      const lightX = activeAnchor ? activeAnchor.sx : cx
      const lightY = activeAnchor ? activeAnchor.sy : cy
      const aura = ctx.createRadialGradient(lightX, lightY, 10, lightX, lightY, Math.max(width, height) * 0.54)
      aura.addColorStop(0, `rgba(${accent[0]}, ${accent[1]}, ${accent[2]}, ${isDark ? 0.24 : 0.14})`)
      aura.addColorStop(0.45, `rgba(${secondary[0]}, ${secondary[1]}, ${secondary[2]}, ${isDark ? 0.075 : 0.05})`)
      aura.addColorStop(1, 'rgba(0, 0, 0, 0)')
      ctx.fillStyle = aura
      ctx.fillRect(0, 0, width, height)

      // Three tilted 3D gyroscopic orbital rings with meridian ticks
      const ringSpecs = [
        { radius: 2.02, tiltX: 0.3, speed: 0.12, accent: true, width: 1.25, ticks: true },
        { radius: 1.62, tiltX: -0.56, speed: -0.17, accent: false, width: 0.9, ticks: false },
        { radius: 1.24, tiltX: 0.92, speed: 0.21, accent: false, width: 0.75, ticks: false },
      ]

      for (let rIdx = 0; rIdx < ringSpecs.length; rIdx++) {
        const spec = ringSpecs[rIdx]
        ctx.beginPath()
        const segments = 96
        for (let s = 0; s <= segments; s++) {
          const a = (s / segments) * Math.PI * 2 + time * spec.speed
          const rx = Math.cos(a) * spec.radius * 1.12
          const ry = Math.sin(a) * Math.sin(spec.tiltX) * spec.radius * 0.76
          const rz = Math.sin(a) * Math.cos(spec.tiltX) * spec.radius
          const pt = projectPoint(rx, ry, rz)
          if (s === 0) ctx.moveTo(pt.sx, pt.sy)
          else ctx.lineTo(pt.sx, pt.sy)
        }
        ctx.strokeStyle = spec.accent
          ? `rgba(${accent[0]}, ${accent[1]}, ${accent[2]}, ${isDark ? 0.26 : 0.22})`
          : `rgba(${neutralLine[0]}, ${neutralLine[1]}, ${neutralLine[2]}, ${isDark ? 0.14 : 0.13})`
        ctx.lineWidth = spec.width
        ctx.stroke()

        if (spec.ticks) {
          for (let tIdx = 0; tIdx < 24; tIdx++) {
            const a = (tIdx / 24) * Math.PI * 2 + time * spec.speed
            const rIn = spec.radius * 0.975
            const rOut = spec.radius * 1.025
            const p1 = projectPoint(
              Math.cos(a) * rIn * 1.12,
              Math.sin(a) * Math.sin(spec.tiltX) * rIn * 0.76,
              Math.sin(a) * Math.cos(spec.tiltX) * rIn,
            )
            const p2 = projectPoint(
              Math.cos(a) * rOut * 1.12,
              Math.sin(a) * Math.sin(spec.tiltX) * rOut * 0.76,
              Math.sin(a) * Math.cos(spec.tiltX) * rOut,
            )
            ctx.beginPath()
            ctx.moveTo(p1.sx, p1.sy)
            ctx.lineTo(p2.sx, p2.sy)
            ctx.strokeStyle = `rgba(${accent[0]}, ${accent[1]}, ${accent[2]}, ${isDark ? 0.34 : 0.28})`
            ctx.lineWidth = 1
            ctx.stroke()
          }
        }
      }

      // Draw edges: luminous curved ribbons on the main pipeline spine, crisp hairlines on satellites
      for (let i = 0; i < graph.edges.length; i++) {
        const edge = graph.edges[i]
        const a = projected[edge.from]
        const b = projected[edge.to]
        const avgDepth = (a.depth + b.depth) * 0.5
        const depthAlpha = Math.max(0.12, Math.min(0.9, (avgDepth + 2.2) / 3.4))
        const isHighlighted = edge.stageIndex === stageIdx || edge.isSpine

        ctx.beginPath()
        if (edge.isSpine) {
          const midX = (a.sx + b.sx) * 0.5 + (a.sy - b.sy) * 0.08
          const midY = (a.sy + b.sy) * 0.5 + (b.sx - a.sx) * 0.08
          ctx.moveTo(a.sx, a.sy)
          ctx.quadraticCurveTo(midX, midY, b.sx, b.sy)
          const edgeCfg = stagesRef.current[edge.stageIndex] ?? stageCfg
          const eCol = isDark ? edgeCfg.accentDark : edgeCfg.accentLight
          ctx.strokeStyle = `rgba(${eCol[0]}, ${eCol[1]}, ${eCol[2]}, ${depthAlpha * (edge.stageIndex === stageIdx ? (isDark ? 0.72 : 0.62) : (isDark ? 0.32 : 0.28))})`
          ctx.lineWidth = edge.stageIndex === stageIdx ? 2.1 : 1.35
        } else {
          ctx.moveTo(a.sx, a.sy)
          ctx.lineTo(b.sx, b.sy)
          ctx.strokeStyle = isHighlighted
            ? `rgba(${accent[0]}, ${accent[1]}, ${accent[2]}, ${depthAlpha * (isDark ? 0.42 : 0.34)})`
            : `rgba(${neutralLine[0]}, ${neutralLine[1]}, ${neutralLine[2]}, ${depthAlpha * (isDark ? 0.17 : 0.16)})`
          ctx.lineWidth = isHighlighted ? 1.0 : 0.75
        }
        ctx.stroke()
      }

      // Luminous comet-tail commit & CI packets streaming along edges
      const nextPackets: PulsePacket[] = []
      for (let i = 0; i < packetsRef.current.length; i++) {
        const p = packetsRef.current[i]
        if (!reducedMotion) p.progress += p.speed
        if (p.progress > 1) {
          if (i < 18) {
            p.progress = 0
            p.edgeIndex = i < 8 ? (p.edgeIndex + 1) % 6 : (p.edgeIndex + 3) % graph.edges.length
            nextPackets.push(p)
          }
          continue
        }
        nextPackets.push(p)

        const edge = graph.edges[p.edgeIndex % graph.edges.length]
        const a = projected[edge.from]
        const b = projected[edge.to]

        const samplePoint = (tVal: number) => {
          const clamped = Math.max(0, Math.min(1, tVal))
          if (edge.isSpine) {
            const midX = (a.sx + b.sx) * 0.5 + (a.sy - b.sy) * 0.08
            const midY = (a.sy + b.sy) * 0.5 + (b.sx - a.sx) * 0.08
            const inv = 1 - clamped
            return {
              x: inv * inv * a.sx + 2 * inv * clamped * midX + clamped * clamped * b.sx,
              y: inv * inv * a.sy + 2 * inv * clamped * midY + clamped * clamped * b.sy,
            }
          }
          return {
            x: a.sx + (b.sx - a.sx) * clamped,
            y: a.sy + (b.sy - a.sy) * clamped,
          }
        }

        const head = samplePoint(p.progress)
        const tail = samplePoint(p.progress - 0.12)
        const pCfg = stagesRef.current[edge.stageIndex] ?? stageCfg
        const pCol = isDark ? pCfg.accentDark : pCfg.accentLight

        const trailGrad = ctx.createLinearGradient(tail.x, tail.y, head.x, head.y)
        trailGrad.addColorStop(0, `rgba(${pCol[0]}, ${pCol[1]}, ${pCol[2]}, 0)`)
        trailGrad.addColorStop(1, `rgba(${pCol[0]}, ${pCol[1]}, ${pCol[2]}, 0.85)`)
        ctx.beginPath()
        ctx.moveTo(tail.x, tail.y)
        ctx.lineTo(head.x, head.y)
        ctx.strokeStyle = trailGrad
        ctx.lineWidth = edge.isSpine ? 2.4 : 1.6
        ctx.stroke()

        const glow = ctx.createRadialGradient(head.x, head.y, 0, head.x, head.y, 12)
        glow.addColorStop(0, `rgba(${pCol[0]}, ${pCol[1]}, ${pCol[2]}, 0.92)`)
        glow.addColorStop(1, `rgba(${pCol[0]}, ${pCol[1]}, ${pCol[2]}, 0)`)
        ctx.fillStyle = glow
        ctx.beginPath()
        ctx.arc(head.x, head.y, 12, 0, Math.PI * 2)
        ctx.fill()

        ctx.fillStyle = isDark ? '#fbfaf6' : `rgb(${pCol[0]}, ${pCol[1]}, ${pCol[2]})`
        ctx.beginPath()
        ctx.arc(head.x, head.y, 2.5, 0, Math.PI * 2)
        ctx.fill()
      }
      packetsRef.current = nextPackets

      // Interactive shockwave ripples on click
      const nextWaves: Shockwave[] = []
      for (let i = 0; i < shockwavesRef.current.length; i++) {
        const w = shockwavesRef.current[i]
        w.radius += reducedMotion ? 9 : 4.2
        w.alpha *= 0.945
        if (w.alpha > 0.02 && w.radius < w.maxRadius) {
          nextWaves.push(w)
          ctx.beginPath()
          ctx.arc(w.x, w.y, w.radius, 0, Math.PI * 2)
          ctx.strokeStyle = `rgba(${w.color[0]}, ${w.color[1]}, ${w.color[2]}, ${w.alpha})`
          ctx.lineWidth = 1.6
          ctx.stroke()
        }
      }
      shockwavesRef.current = nextWaves

      // Draw non-anchor nodes back-to-front first, then anchors & callouts on top for crisp clarity
      const sorted = [...projected].sort((a, b) => a.depth - b.depth)
      let closestAnchorIdx = -1
      let closestDist = 48

      for (let i = 0; i < sorted.length; i++) {
        const item = sorted[i]
        const { node, sx, sy, depth } = item
        if (node.isAnchor) continue
        const depthFactor = Math.max(0.35, Math.min(1.25, (depth + 2.2) / 3.4))
        const isActiveStage = node.stageIndex === stageIdx
        const nodeStageCfg = stagesRef.current[node.stageIndex] ?? stageCfg
        const col = isDark ? nodeStageCfg.accentDark : nodeStageCfg.accentLight
        const r = node.radius * (0.68 + depthFactor * 0.45)

        ctx.beginPath()
        ctx.arc(sx, sy, r, 0, Math.PI * 2)
        ctx.fillStyle = isActiveStage
          ? `rgba(${col[0]}, ${col[1]}, ${col[2]}, ${0.38 + depthFactor * 0.45})`
          : `rgba(${neutralLine[0]}, ${neutralLine[1]}, ${neutralLine[2]}, ${0.2 + depthFactor * 0.32})`
        ctx.fill()
      }

      const sortedAnchors = [...anchors].sort((a, b) => a.depth - b.depth)
      for (let i = 0; i < sortedAnchors.length; i++) {
        const item = sortedAnchors[i]
        const { node, sx, sy, depth } = item
        const depthFactor = Math.max(0.55, Math.min(1.3, (depth + 2.2) / 3.2))
        const isActiveStage = node.stageIndex === stageIdx
        const nodeStageCfg = stagesRef.current[node.stageIndex] ?? stageCfg
        const col = isDark ? nodeStageCfg.accentDark : nodeStageCfg.accentLight

        if (state.pointerActive) {
          const dist = Math.hypot(sx - state.pointerX, sy - state.pointerY)
          if (dist < closestDist) {
            closestDist = dist
            closestAnchorIdx = node.stageIndex
          }
        }

        const r = node.radius * (0.76 + depthFactor * 0.34)
        const haloRadius = r * (isActiveStage ? 5.2 : 3.4)
        const halo = ctx.createRadialGradient(sx, sy, 0, sx, sy, haloRadius)
        halo.addColorStop(0, `rgba(${col[0]}, ${col[1]}, ${col[2]}, ${isActiveStage ? 0.58 : 0.28})`)
        halo.addColorStop(1, `rgba(${col[0]}, ${col[1]}, ${col[2]}, 0)`)
        ctx.fillStyle = halo
        ctx.beginPath()
        ctx.arc(sx, sy, haloRadius, 0, Math.PI * 2)
        ctx.fill()

        // Outer precision beacon ring
        ctx.beginPath()
        ctx.arc(sx, sy, r + (isActiveStage ? 7 + Math.sin(time * 3) * 1.8 : 4), 0, Math.PI * 2)
        ctx.strokeStyle = `rgba(${col[0]}, ${col[1]}, ${col[2]}, ${isActiveStage ? 0.94 : 0.48})`
        ctx.lineWidth = isActiveStage ? 1.8 : 1.1
        ctx.stroke()

        // Core luminous sphere
        ctx.beginPath()
        ctx.arc(sx, sy, r, 0, Math.PI * 2)
        ctx.fillStyle = `rgb(${col[0]}, ${col[1]}, ${col[2]})`
        ctx.fill()

        ctx.beginPath()
        ctx.arc(sx - r * 0.26, sy - r * 0.26, r * 0.35, 0, Math.PI * 2)
        ctx.fillStyle = 'rgba(255, 255, 255, 0.88)'
        ctx.fill()

        // Crisp frosted pill badge callout, offset away from canvas center so labels stay separated
        const labelText = `${nodeStageCfg.codeNum} ${nodeStageCfg.label}`
        ctx.font = `600 12px "SFMono-Regular", "JetBrains Mono", "PingFang SC", sans-serif`
        const textWidth = ctx.measureText(labelText).width
        const pillW = textWidth + 18
        const pillH = 24
        const placeLeft = sx < cx - 32
        let pillX = placeLeft ? sx - r - 12 - pillW : sx + r + 12
        let pillY = sy - pillH * 0.5
        pillX = Math.max(10, Math.min(width - pillW - 10, pillX))
        pillY = Math.max(10, Math.min(height - pillH - 10, pillY))

        drawRoundedPill(ctx, pillX, pillY, pillW, pillH, 12)
        ctx.fillStyle = isDark
          ? (isActiveStage ? 'rgba(21, 22, 21, 0.92)' : 'rgba(17, 18, 17, 0.78)')
          : (isActiveStage ? 'rgba(255, 254, 250, 0.96)' : 'rgba(248, 247, 242, 0.86)')
        ctx.fill()
        ctx.strokeStyle = isActiveStage
          ? `rgba(${col[0]}, ${col[1]}, ${col[2]}, ${isDark ? 0.85 : 0.75})`
          : `rgba(${neutralLine[0]}, ${neutralLine[1]}, ${neutralLine[2]}, ${isDark ? 0.28 : 0.26})`
        ctx.lineWidth = isActiveStage ? 1.25 : 1
        ctx.stroke()

        ctx.fillStyle = isActiveStage
          ? (isDark ? '#f3f2eb' : '#181916')
          : (isDark ? 'rgba(214, 216, 206, 0.88)' : 'rgba(54, 56, 48, 0.88)')
        ctx.fillText(labelText, pillX + 9, pillY + 16)
      }

      if (closestAnchorIdx >= 0) {
        const hovered = stagesRef.current[closestAnchorIdx].value
        setHoveredStage((prev) => (prev === hovered ? prev : hovered))
      } else {
        setHoveredStage((prev) => (prev === null ? prev : null))
      }

      if (state.pointerActive && !state.isDragging) {
        ctx.beginPath()
        ctx.arc(state.pointerX, state.pointerY, closestAnchorIdx >= 0 ? 20 : 11, 0, Math.PI * 2)
        ctx.strokeStyle = `rgba(${accent[0]}, ${accent[1]}, ${accent[2]}, ${closestAnchorIdx >= 0 ? 0.72 : 0.3})`
        ctx.lineWidth = 1.1
        ctx.stroke()
      }

      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(render)
      }
    }

    render()
    return () => {
      observer.disconnect()
      if (rafId) window.cancelAnimationFrame(rafId)
    }
  }, [theme])

  function handlePointerDown(e: React.PointerEvent<HTMLCanvasElement>) {
    const rect = e.currentTarget.getBoundingClientRect()
    const x = e.clientX - rect.left
    const y = e.clientY - rect.top
    const state = interactionRef.current
    state.isDragging = true
    state.autoOrbit = false
    state.lastX = x
    state.lastY = y
    state.dragDistance = 0
    setDragging(true)
    e.currentTarget.setPointerCapture(e.pointerId)
  }

  function handlePointerMove(e: React.PointerEvent<HTMLCanvasElement>) {
    const rect = e.currentTarget.getBoundingClientRect()
    const x = e.clientX - rect.left
    const y = e.clientY - rect.top
    const state = interactionRef.current
    state.pointerX = x
    state.pointerY = y
    state.pointerActive = true

    if (stageRef.current) {
      stageRef.current.style.setProperty('--flow-x', `${x}px`)
      stageRef.current.style.setProperty('--flow-y', `${y}px`)
    }

    if (state.isDragging) {
      const dx = x - state.lastX
      const dy = y - state.lastY
      state.dragDistance += Math.hypot(dx, dy)
      state.yaw += dx * 0.0085
      state.pitch = Math.max(-1.02, Math.min(1.02, state.pitch + dy * 0.0085))
      state.targetYaw = state.yaw
      state.targetPitch = state.pitch
      state.velYaw = dx * 0.0014
      state.velPitch = dy * 0.0012
      state.lastX = x
      state.lastY = y
    }
  }

  function handlePointerUp(e: React.PointerEvent<HTMLCanvasElement>) {
    const rect = e.currentTarget.getBoundingClientRect()
    const x = e.clientX - rect.left
    const y = e.clientY - rect.top
    const state = interactionRef.current
    const wasClick = state.dragDistance < 7
    state.isDragging = false
    setDragging(false)
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId)
    }

    if (wasClick) {
      let hitIndex = -1
      let bestDist = 52
      projectedAnchorsRef.current.forEach((anchor, idx) => {
        const d = Math.hypot(anchor.sx - x, anchor.sy - y)
        if (d < bestDist) {
          bestDist = d
          hitIndex = idx
        }
      })

      if (hitIndex >= 0) {
        selectStage(stages[hitIndex].value, false)
        triggerPulse(hitIndex, x, y)
      } else {
        triggerPulse(activeIndexRef.current, x, y)
      }
    }
  }

  function handlePointerLeave() {
    interactionRef.current.pointerActive = false
    if (!interactionRef.current.isDragging) {
      setHoveredStage(null)
    }
  }

  const nextStage = () => {
    const idx = stages.findIndex((s) => s.value === active)
    const next = stages[(idx + 1) % stages.length]
    selectStage(next.value, true)
  }

  return (
    <div ref={stageRef} className={styles.stage} data-dragging={dragging ? 'true' : 'false'}>
      <div className={styles.canvasShell}>
        <div className={styles.topBar}>
          <div className={styles.repoPill}>
            <Avatar name="Forge Core" size="xsmall" shape="rounded" />
            <div className={styles.repoIdentity}>
              <strong>acme / forge-core</strong>
              <span>main · PR #{pulseCount}</span>
            </div>
          </div>
          <div className={styles.topControls}>
            <Badge variant="subtle" color="success" size="small" content={activeStage.meta} />
            <IconButton
              icon={<Icon name="refresh" size={15} />}
              label="Reset orbit"
              showTooltip={false}
              variant="ghost"
              color="neutral"
              size="small"
              onClick={resetOrbit}
            />
          </div>
        </div>

        <canvas
          ref={canvasRef}
          className={styles.canvas}
          data-hovering={hoveredStage ? 'true' : 'false'}
          aria-label={t('scene.interact')}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerUp}
          onPointerLeave={handlePointerLeave}
          onDoubleClick={resetOrbit}
        />

        <div className={styles.hud}>
          <Tabs
            value={active}
            onChange={(value) => selectStage(value as StageKey, true)}
            variant="soft"
            color="primary"
            className={styles.tabs}
          >
            <TabList>
              {stages.map((stage) => (
                <Tab key={stage.value} value={stage.value}>
                  <span className={styles.tabLabel}>
                    <Icon name={stage.icon} size={15} />
                    {stage.label}
                  </span>
                </Tab>
              ))}
            </TabList>
          </Tabs>

          <div className={styles.readout}>
            <div className={styles.readoutCopy}>
              <h2>{activeStage.title}</h2>
              <p>{activeStage.body}</p>
            </div>
            <div className={styles.tagsRow}>
              {activeStage.checks.map((check) => (
                <Tag
                  key={check}
                  variant="subtle"
                  color="neutral"
                  size="small"
                  icon={<Icon name="check" size={12} />}
                >
                  {check}
                </Tag>
              ))}
            </div>
            <div className={styles.commandBar}>
              <code><span>$</span> {activeStage.command}</code>
              <Button
                variant="outline"
                color="neutral"
                size="small"
                onClick={nextStage}
                endIcon={<Icon name="arrow" size={14} />}
              >
                {t('scene.next')}
              </Button>
            </div>
          </div>
        </div>
      </div>

      <p className={styles.hint}>
        <Icon name="sparkles" size={14} />
        <span>{t('scene.interact')}</span>
      </p>
    </div>
  )
}
