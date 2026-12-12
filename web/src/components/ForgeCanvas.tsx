import { useEffect, useRef } from 'react'
import { useTheme } from '../theme'

interface ForgeCanvasProps {
  activeStage?: number
  stageCount?: number
  className?: string
  interactive?: boolean
  onNodePulse?: (stageIndex: number) => void
}

interface Vec3 {
  x: number
  y: number
  z: number
}

interface SceneNode {
  id: number
  base: Vec3
  radius: number
  kind: 'stage' | 'branch' | 'ember'
  stageIndex: number
  phase: number
  orbitSpeed: number
  orbitAmp: number
  energy: number
  tone: 'accent' | 'info' | 'success' | 'fg'
}

interface SceneEdge {
  from: number
  to: number
  kind: 'spine' | 'branch' | 'lattice'
  curveOffset: Vec3
  stageIndex: number
}

interface EnergyPacket {
  edgeIndex: number
  t: number
  speed: number
  size: number
  tone: 'accent' | 'info' | 'success'
}

interface Shockwave {
  x: number
  y: number
  radius: number
  maxRadius: number
  alpha: number
  tone: 'accent' | 'info' | 'success'
}

interface Spark {
  x: number
  y: number
  vx: number
  vy: number
  life: number
  maxLife: number
  size: number
  tone: 'accent' | 'info' | 'success'
}

interface Projected {
  x: number
  y: number
  z: number
  scale: number
  depth: number
}

interface Palette {
  dark: boolean
  bg: [number, number, number]
  accent: [number, number, number]
  info: [number, number, number]
  success: [number, number, number]
  warning: [number, number, number]
  fg: [number, number, number]
  line: [number, number, number]
}

function parseRgbVar(styles: CSSStyleDeclaration, name: string, fallback: [number, number, number]): [number, number, number] {
  const raw = styles.getPropertyValue(name).trim()
  if (!raw) return fallback
  const parts = raw.split(/\s+/).map(Number)
  if (parts.length >= 3 && parts.every(n => Number.isFinite(n))) {
    return [parts[0], parts[1], parts[2]]
  }
  return fallback
}

function readPalette(dark: boolean): Palette {
  const styles = getComputedStyle(document.documentElement)
  return {
    dark,
    bg: parseRgbVar(styles, '--c-bg', dark ? [15, 14, 13] : [246, 243, 238]),
    accent: parseRgbVar(styles, '--c-accent', dark ? [240, 138, 75] : [184, 67, 31]),
    info: parseRgbVar(styles, '--c-info', dark ? [122, 178, 217] : [38, 106, 148]),
    success: parseRgbVar(styles, '--c-success', dark ? [95, 195, 139] : [38, 110, 68]),
    warning: parseRgbVar(styles, '--c-warning', dark ? [232, 176, 92] : [158, 98, 22]),
    fg: parseRgbVar(styles, '--c-fg', dark ? [240, 236, 229] : [26, 23, 19]),
    line: parseRgbVar(styles, '--c-line', dark ? [74, 69, 61] : [214, 206, 194]),
  }
}

function rgba(rgb: [number, number, number], alpha: number): string {
  return `rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, ${Math.max(0, Math.min(1, alpha)).toFixed(3)})`
}

function seededRandom(seed: number): () => number {
  let state = seed >>> 0
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0
    return state / 4294967296
  }
}

function buildScene(stageCount: number): {
  nodes: SceneNode[]
  edges: SceneEdge[]
  packets: EnergyPacket[]
} {
  const rand = seededRandom(20261211)
  const nodes: SceneNode[] = []
  const edges: SceneEdge[] = []
  const packets: EnergyPacket[] = []
  const stages = Math.max(2, stageCount)
  const tones: Array<'accent' | 'info' | 'success'> = ['accent', 'info', 'success']

  // 1. Primary helical workflow spine anchor nodes
  for (let i = 0; i < stages; i++) {
    const u = stages === 1 ? 0.5 : i / (stages - 1)
    const angle = (u - 0.5) * 1.95
    const x = (u - 0.5) * 2.45
    const y = Math.sin(angle * 1.45) * 0.42 - (u - 0.5) * 0.25
    const z = Math.cos(angle * 1.35) * 0.65 - 0.2
    nodes.push({
      id: nodes.length,
      base: { x, y, z },
      radius: 7.5,
      kind: 'stage',
      stageIndex: i,
      phase: i * 1.37,
      orbitSpeed: 0.42 + i * 0.08,
      orbitAmp: 0.035,
      energy: i === 0 ? 1 : 0.25,
      tone: tones[i % tones.length],
    })
  }

  for (let i = 0; i < stages - 1; i++) {
    edges.push({
      from: i,
      to: i + 1,
      kind: 'spine',
      stageIndex: i,
      curveOffset: {
        x: 0,
        y: (i % 2 === 0 ? -1 : 1) * 0.34,
        z: (i % 2 === 0 ? 1 : -1) * 0.28,
      },
    })
  }

  // 2. Branch & commit constellation satellites orbiting around each stage
  const branchCount = 36
  for (let i = 0; i < branchCount; i++) {
    const parentStage = i % stages
    const anchor = nodes[parentStage].base
    const theta = rand() * Math.PI * 2
    const phi = Math.acos(2 * rand() - 1)
    const dist = 0.42 + rand() * 0.92
    const x = anchor.x + Math.sin(phi) * Math.cos(theta) * dist * 1.15
    const y = anchor.y + Math.cos(phi) * dist * 0.85
    const z = anchor.z + Math.sin(phi) * Math.sin(theta) * dist
    const id = nodes.length
    nodes.push({
      id,
      base: { x, y, z },
      radius: 2.2 + rand() * 2.4,
      kind: 'branch',
      stageIndex: parentStage,
      phase: rand() * Math.PI * 2,
      orbitSpeed: 0.25 + rand() * 0.55,
      orbitAmp: 0.04 + rand() * 0.06,
      energy: 0.15 + rand() * 0.25,
      tone: rand() < 0.55 ? 'accent' : rand() < 0.8 ? 'info' : 'success',
    })

    edges.push({
      from: parentStage,
      to: id,
      kind: 'branch',
      stageIndex: parentStage,
      curveOffset: {
        x: (rand() - 0.5) * 0.3,
        y: (rand() - 0.5) * 0.3,
        z: (rand() - 0.5) * 0.3,
      },
    })
  }

  // Cross-branch lattice edges for spatial depth
  const firstBranch = stages
  for (let i = firstBranch; i < nodes.length; i++) {
    let bestJ = -1
    let bestDist = Infinity
    for (let j = i + 1; j < nodes.length; j++) {
      const a = nodes[i].base
      const b = nodes[j].base
      const d = Math.hypot(a.x - b.x, a.y - b.y, a.z - b.z)
      if (d < 0.78 && d < bestDist) {
        bestDist = d
        bestJ = j
      }
    }
    if (bestJ !== -1) {
      edges.push({
        from: i,
        to: bestJ,
        kind: 'lattice',
        stageIndex: nodes[i].stageIndex,
        curveOffset: {
          x: (rand() - 0.5) * 0.16,
          y: (rand() - 0.5) * 0.16,
          z: (rand() - 0.5) * 0.16,
        },
      })
    }
  }

  // 3. Ambient floating forge embers
  const emberCount = 72
  for (let i = 0; i < emberCount; i++) {
    const radius = 0.65 + rand() * 2.2
    const angle = rand() * Math.PI * 2
    nodes.push({
      id: nodes.length,
      base: {
        x: Math.cos(angle) * radius * 1.25,
        y: (rand() - 0.5) * 2.2,
        z: Math.sin(angle) * radius,
      },
      radius: 0.95 + rand() * 1.55,
      kind: 'ember',
      stageIndex: i % stages,
      phase: rand() * Math.PI * 2,
      orbitSpeed: 0.14 + rand() * 0.35,
      orbitAmp: 0.08 + rand() * 0.12,
      energy: 0.1 + rand() * 0.3,
      tone: rand() < 0.62 ? 'accent' : rand() < 0.85 ? 'info' : 'fg',
    })
  }

  // 4. Streaming energy packets along spine & branch splines
  for (let i = 0; i < edges.length; i++) {
    const edge = edges[i]
    const count = edge.kind === 'spine' ? 3 : edge.kind === 'branch' && i % 2 === 0 ? 1 : 0
    for (let k = 0; k < count; k++) {
      packets.push({
        edgeIndex: i,
        t: rand(),
        speed: edge.kind === 'spine' ? 0.24 + rand() * 0.14 : 0.14 + rand() * 0.14,
        size: edge.kind === 'spine' ? 3.2 : 2.1,
        tone: tones[edge.stageIndex % tones.length],
      })
    }
  }

  return { nodes, edges, packets }
}

function rotatePoint(p: Vec3, yaw: number, pitch: number): Vec3 {
  const cy = Math.cos(yaw)
  const sy = Math.sin(yaw)
  const cp = Math.cos(pitch)
  const sp = Math.sin(pitch)
  const x1 = p.x * cy - p.z * sy
  const z1 = p.x * sy + p.z * cy
  const y2 = p.y * cp - z1 * sp
  const z2 = p.y * sp + z1 * cp
  return { x: x1, y: y2, z: z2 }
}

function project(p: Vec3, cx: number, cy: number, fov: number, camDist: number): Projected {
  const z = p.z + camDist
  const safeZ = Math.max(0.65, z)
  const scale = fov / safeZ
  return {
    x: cx + p.x * scale,
    y: cy + p.y * scale,
    z: p.z,
    scale,
    depth: Math.max(0.15, Math.min(1.25, (camDist - p.z) / (camDist * 1.45))),
  }
}

function evalQuad(a: Projected, c: Projected, b: Projected, t: number): { x: number; y: number } {
  const inv = 1 - t
  return {
    x: inv * inv * a.x + 2 * inv * t * c.x + t * t * b.x,
    y: inv * inv * a.y + 2 * inv * t * c.y + t * t * b.y,
  }
}

export default function ForgeCanvas({
  activeStage = 0,
  stageCount = 3,
  className,
  interactive = true,
  onNodePulse,
}: ForgeCanvasProps) {
  const { theme } = useTheme()
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const stageRef = useRef(activeStage)
  const pulseCallbackRef = useRef(onNodePulse)
  const triggerStagePulseRef = useRef<((index: number) => void) | null>(null)

  pulseCallbackRef.current = onNodePulse

  useEffect(() => {
    const changed = stageRef.current !== activeStage
    stageRef.current = activeStage
    if (changed) triggerStagePulseRef.current?.(activeStage)
  }, [activeStage])

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)')
    const scene = buildScene(stageCount)
    let palette = readPalette(theme === 'dark')

    let width = 0
    let height = 0
    let dpr = 1
    let visible = true
    let raf = 0
    let lastTime = performance.now()
    let elapsed = 0

    // Camera & smooth spring physics
    let yaw = -0.26
    let pitch = 0.22
    let targetYaw = -0.26
    let targetPitch = 0.22
    let velYaw = 0
    let velPitch = 0
    let floorPulse = 0

    // Pointer interaction state
    const pointer = {
      active: false,
      dragging: false,
      downX: 0,
      downY: 0,
      lastX: 0,
      lastY: 0,
      x: 0.62,
      y: 0.45,
      smoothX: 0.62,
      smoothY: 0.45,
      moved: 0,
    }

    const shockwaves: Shockwave[] = []
    const sparks: Spark[] = []
    const projectedNodes: Projected[] = new Array(scene.nodes.length)

    function toneRgb(tone: 'accent' | 'info' | 'success' | 'fg'): [number, number, number] {
      if (tone === 'info') return palette.info
      if (tone === 'success') return palette.success
      if (tone === 'fg') return palette.fg
      return palette.accent
    }

    function spawnShockwave(x: number, y: number, tone: 'accent' | 'info' | 'success' = 'accent') {
      floorPulse = 1
      shockwaves.push({
        x,
        y,
        radius: 6,
        maxRadius: Math.min(width, height) * 0.58,
        alpha: 0.88,
        tone,
      })
      const count = 20
      for (let i = 0; i < count; i++) {
        const ang = (Math.PI * 2 * i) / count + (Math.random() - 0.5) * 0.25
        const speed = 1.6 + Math.random() * 4.1
        sparks.push({
          x,
          y,
          vx: Math.cos(ang) * speed,
          vy: Math.sin(ang) * speed,
          life: 0,
          maxLife: 0.55 + Math.random() * 0.45,
          size: 1.5 + Math.random() * 2.2,
          tone: i % 3 === 0 ? 'info' : tone,
        })
      }
    }

    triggerStagePulseRef.current = (stageIndex: number) => {
      const node = scene.nodes[stageIndex]
      if (!node) return
      node.energy = 1.45
      const u = stageCount > 1 ? stageIndex / (stageCount - 1) : 0.5
      targetYaw = -0.34 + (u - 0.5) * 0.42
      targetPitch = 0.2 + (stageIndex % 2 === 0 ? -0.05 : 0.06)
      const proj = projectedNodes[stageIndex]
      if (proj && width > 0 && height > 0) {
        const nodeTone = node.tone
        spawnShockwave(proj.x, proj.y, nodeTone === 'fg' ? 'accent' : nodeTone)
      }
    }

    function resize() {
      if (!canvas) return
      const rect = canvas.getBoundingClientRect()
      width = Math.max(1, rect.width)
      height = Math.max(1, rect.height)
      dpr = Math.min(window.devicePixelRatio || 1, 2)
      canvas.width = Math.round(width * dpr)
      canvas.height = Math.round(height * dpr)
      ctx?.setTransform(dpr, 0, 0, dpr, 0, 0)
    }

    function onPointerMove(e: PointerEvent) {
      if (!canvas) return
      const rect = canvas.getBoundingClientRect()
      const lx = e.clientX - rect.left
      const ly = e.clientY - rect.top
      const nx = lx / Math.max(1, rect.width)
      const ny = ly / Math.max(1, rect.height)
      pointer.active = nx >= -0.08 && nx <= 1.08 && ny >= -0.08 && ny <= 1.08
      pointer.x = Math.max(0, Math.min(1, nx))
      pointer.y = Math.max(0, Math.min(1, ny))

      if (pointer.dragging) {
        const dx = lx - pointer.lastX
        const dy = ly - pointer.lastY
        pointer.moved += Math.hypot(dx, dy)
        velYaw = dx * 0.0068
        velPitch = dy * 0.0052
        targetYaw += velYaw
        targetPitch = Math.max(-0.95, Math.min(0.95, targetPitch + velPitch))
        pointer.lastX = lx
        pointer.lastY = ly
      }
    }

    function onPointerDown(e: PointerEvent) {
      if (!interactive || !canvas || e.button !== 0) return
      const rect = canvas.getBoundingClientRect()
      const lx = e.clientX - rect.left
      const ly = e.clientY - rect.top
      pointer.dragging = true
      pointer.downX = lx
      pointer.downY = ly
      pointer.lastX = lx
      pointer.lastY = ly
      pointer.moved = 0
      canvas.setPointerCapture(e.pointerId)
    }

    function onPointerUp(e: PointerEvent) {
      if (!canvas) return
      const wasDragging = pointer.dragging
      pointer.dragging = false
      if (canvas.hasPointerCapture(e.pointerId)) {
        canvas.releasePointerCapture(e.pointerId)
      }
      if (wasDragging && pointer.moved < 8) {
        const rect = canvas.getBoundingClientRect()
        const lx = e.clientX - rect.left
        const ly = e.clientY - rect.top
        let hitStage = -1
        let bestD = 42
        for (let i = 0; i < stageCount; i++) {
          const proj = projectedNodes[i]
          if (!proj) continue
          const d = Math.hypot(proj.x - lx, proj.y - ly)
          if (d < bestD) {
            bestD = d
            hitStage = i
          }
        }
        if (hitStage >= 0) {
          scene.nodes[hitStage].energy = 1.6
          const hitTone = scene.nodes[hitStage].tone
          spawnShockwave(projectedNodes[hitStage].x, projectedNodes[hitStage].y, hitTone === 'fg' ? 'accent' : hitTone)
          pulseCallbackRef.current?.(hitStage)
        } else {
          spawnShockwave(lx, ly, 'accent')
          for (let i = 0; i < scene.nodes.length; i++) {
            const proj = projectedNodes[i]
            if (!proj) continue
            const d = Math.hypot(proj.x - lx, proj.y - ly)
            if (d < 185) {
              scene.nodes[i].energy = Math.min(1.5, scene.nodes[i].energy + (1 - d / 185) * 0.95)
            }
          }
        }
      }
    }

    function onDoubleClick(e: MouseEvent) {
      if (!interactive || !canvas) return
      const rect = canvas.getBoundingClientRect()
      targetYaw = -0.26
      targetPitch = 0.22
      velYaw = 0
      velPitch = 0
      spawnShockwave(e.clientX - rect.left, e.clientY - rect.top, 'info')
    }

    function onPointerLeave() {
      pointer.active = false
      pointer.dragging = false
    }

    function drawFrame(now: number) {
      if (!ctx) return
      const dt = Math.min(0.05, Math.max(0.001, (now - lastTime) / 1000))
      lastTime = now
      const animated = !reducedMotion.matches
      if (animated) elapsed += dt
      floorPulse = Math.max(0, floorPulse - dt * 1.45)

      pointer.smoothX += (pointer.x - pointer.smoothX) * Math.min(1, dt * 7)
      pointer.smoothY += (pointer.y - pointer.smoothY) * Math.min(1, dt * 7)

      if (!pointer.dragging) {
        velYaw *= Math.pow(0.92, dt * 60)
        velPitch *= Math.pow(0.92, dt * 60)
        targetYaw += velYaw + (animated ? dt * 0.055 : 0)
        targetPitch = Math.max(-0.85, Math.min(0.85, targetPitch + velPitch))
      }

      const parallaxYaw = pointer.active ? (pointer.smoothX - 0.5) * 0.36 : 0
      const parallaxPitch = pointer.active ? (0.5 - pointer.smoothY) * 0.25 : 0
      yaw += (targetYaw + parallaxYaw - yaw) * Math.min(1, dt * 5.5)
      pitch += (targetPitch + parallaxPitch - pitch) * Math.min(1, dt * 5.5)

      ctx.clearRect(0, 0, width, height)

      const wide = width >= 900
      const cx = wide ? width * 0.54 : width * 0.5
      const cy = wide ? height * 0.49 : height * 0.42
      const fov = Math.min(width, height) * (wide ? 0.62 : 0.68)
      const camDist = 4.35
      const px = pointer.smoothX * width
      const py = pointer.smoothY * height

      // 1. Volumetric ambient light pools (strictly using theme tokens)
      const gMain = ctx.createRadialGradient(
        wide ? width * 0.66 : width * 0.55,
        height * 0.36,
        0,
        wide ? width * 0.66 : width * 0.55,
        height * 0.36,
        Math.max(width, height) * 0.58,
      )
      gMain.addColorStop(0, rgba(palette.accent, palette.dark ? 0.17 : 0.12))
      gMain.addColorStop(0.45, rgba(palette.accent, palette.dark ? 0.055 : 0.04))
      gMain.addColorStop(1, rgba(palette.accent, 0))
      ctx.fillStyle = gMain
      ctx.fillRect(0, 0, width, height)

      const gCool = ctx.createRadialGradient(
        width * 0.14,
        height * 0.88,
        0,
        width * 0.14,
        height * 0.88,
        Math.max(width, height) * 0.48,
      )
      gCool.addColorStop(0, rgba(palette.info, palette.dark ? 0.13 : 0.09))
      gCool.addColorStop(0.55, rgba(palette.info, palette.dark ? 0.035 : 0.025))
      gCool.addColorStop(1, rgba(palette.info, 0))
      ctx.fillStyle = gCool
      ctx.fillRect(0, 0, width, height)

      // Live pointer volumetric spotlight
      const gCursor = ctx.createRadialGradient(px, py, 0, px, py, Math.min(width, height) * 0.44)
      gCursor.addColorStop(0, rgba(palette.accent, palette.dark ? (pointer.active ? 0.19 : 0.09) : (pointer.active ? 0.12 : 0.06)))
      gCursor.addColorStop(0.5, rgba(palette.info, palette.dark ? 0.045 : 0.025))
      gCursor.addColorStop(1, rgba(palette.accent, 0))
      ctx.fillStyle = gCursor
      ctx.fillRect(0, 0, width, height)

      // 2. Interactive 3D Spacetime Ripple Floor Mesh (longitudinal + latitudinal + cursor gravity well)
      ctx.save()
      ctx.lineWidth = 1
      const gridRows = 7
      const gridCols = 9
      const gridY = 1.28
      const cursorWorldX = (pointer.smoothX - 0.5) * 4.4
      const cursorWorldZ = (pointer.smoothY - 0.5) * 3.6
      const rowCount = gridRows * 2 + 1
      const colCount = gridCols * 2 + 1
      const gridPts: Projected[][] = new Array(rowCount)

      for (let ri = 0; ri < rowCount; ri++) {
        const r = ri - gridRows
        const rowArr: Projected[] = new Array(colCount)
        for (let ci = 0; ci < colCount; ci++) {
          const c = ci - gridCols
          const gx = c * 0.46
          const gz = r * 0.46
          const wave = Math.sin(gx * 1.1 + elapsed * 0.65) * Math.cos(gz * 1.1 - elapsed * 0.45) * 0.055
          const distCursor = Math.hypot(gx - cursorWorldX, gz - cursorWorldZ)
          const gravityWell = pointer.active ? Math.exp(-distCursor * distCursor * 0.52) * 0.24 : 0
          const clickRipple = floorPulse > 0.01 ? Math.sin(distCursor * 4.5 - (1 - floorPulse) * 9) * floorPulse * 0.075 * Math.exp(-distCursor * 0.35) : 0
          const rot = rotatePoint({ x: gx, y: gridY + wave + gravityWell + clickRipple, z: gz }, yaw * 0.45, pitch * 0.35 + 0.18)
          rowArr[ci] = project(rot, cx, cy, fov, camDist + 0.5)
        }
        gridPts[ri] = rowArr
      }

      // Latitudinal lines
      for (let ri = 0; ri < rowCount; ri++) {
        const r = ri - gridRows
        ctx.beginPath()
        for (let ci = 0; ci < colCount; ci++) {
          const pt = gridPts[ri][ci]
          if (ci === 0) ctx.moveTo(pt.x, pt.y)
          else ctx.lineTo(pt.x, pt.y)
        }
        const fade = 1 - Math.abs(r) / (gridRows + 1)
        ctx.strokeStyle = rgba(palette.line, (palette.dark ? 0.2 : 0.25) * fade)
        ctx.stroke()
      }

      // Longitudinal lines
      for (let ci = 0; ci < colCount; ci++) {
        const c = ci - gridCols
        ctx.beginPath()
        for (let ri = 0; ri < rowCount; ri++) {
          const pt = gridPts[ri][ci]
          if (ri === 0) ctx.moveTo(pt.x, pt.y)
          else ctx.lineTo(pt.x, pt.y)
        }
        const fade = 1 - Math.abs(c) / (gridCols + 1)
        ctx.strokeStyle = rgba(palette.line, (palette.dark ? 0.13 : 0.16) * fade)
        ctx.stroke()
      }

      // Glowing lattice intersections near pointer
      if (pointer.active) {
        for (let ri = 0; ri < rowCount; ri++) {
          for (let ci = 0; ci < colCount; ci++) {
            const pt = gridPts[ri][ci]
            const d = Math.hypot(pt.x - px, pt.y - py)
            if (d < 175) {
              const s = 1 - d / 175
              ctx.beginPath()
              ctx.arc(pt.x, pt.y, 1.1 + s * 1.4, 0, Math.PI * 2)
              ctx.fillStyle = rgba(palette.accent, s * (palette.dark ? 0.55 : 0.45))
              ctx.fill()
            }
          }
        }
      }
      ctx.restore()

      // 3. Three interlocking 3D precision orbital rings (astrolabe / forge hearth geometry)
      const rings: Array<{ r: number; tiltX: number; tiltZ: number; speed: number; tone: 'accent' | 'info' | 'line'; dashed: boolean }> = [
        { r: 1.56, tiltX: 0.42, tiltZ: 0.18, speed: 0.16, tone: 'accent', dashed: false },
        { r: 1.92, tiltX: -0.58, tiltZ: 0.64, speed: -0.11, tone: 'info', dashed: true },
        { r: 1.18, tiltX: 1.02, tiltZ: -0.45, speed: 0.22, tone: 'line', dashed: false },
      ]

      for (const ring of rings) {
        const segments = 76
        const spin = elapsed * ring.speed
        const cTx = Math.cos(ring.tiltX)
        const sTx = Math.sin(ring.tiltX)
        const cTz = Math.cos(ring.tiltZ)
        const sTz = Math.sin(ring.tiltZ)
        ctx.save()
        if (ring.dashed) ctx.setLineDash([4, 9])
        ctx.beginPath()
        for (let s = 0; s <= segments; s++) {
          const a = (s / segments) * Math.PI * 2 + spin
          const x0 = Math.cos(a) * ring.r
          const y0 = Math.sin(a) * ring.r
          const y1 = y0 * cTx
          const z1 = y0 * sTx
          const x2 = x0 * cTz - y1 * sTz
          const y2 = x0 * sTz + y1 * cTz
          const rot = rotatePoint({ x: x2, y: y2, z: z1 }, yaw, pitch)
          const pt = project(rot, cx, cy, fov, camDist)
          if (s === 0) ctx.moveTo(pt.x, pt.y)
          else ctx.lineTo(pt.x, pt.y)
        }
        const ringColor = ring.tone === 'accent' ? palette.accent : ring.tone === 'info' ? palette.info : palette.line
        ctx.strokeStyle = rgba(ringColor, palette.dark ? (ring.tone === 'accent' ? 0.28 : 0.18) : (ring.tone === 'accent' ? 0.3 : 0.23))
        ctx.lineWidth = ring.tone === 'accent' ? 1.3 : 1
        ctx.stroke()
        ctx.restore()
      }

      // 4. Update & project all 3D nodes (with subtle orbital drift + cursor magnetic field)
      const currentStage = stageRef.current
      for (let i = 0; i < scene.nodes.length; i++) {
        const node = scene.nodes[i]
        const targetEnergy = node.kind === 'stage' && node.stageIndex === currentStage
          ? 1.15
          : node.stageIndex === currentStage
            ? 0.55
            : node.kind === 'stage'
              ? 0.35
              : 0.16
        node.energy += (targetEnergy - node.energy) * Math.min(1, dt * 3.2)

        const drift = elapsed * node.orbitSpeed + node.phase
        const pos: Vec3 = {
          x: node.base.x + Math.cos(drift) * node.orbitAmp,
          y: node.base.y + Math.sin(drift * 1.15) * node.orbitAmp * (node.kind === 'ember' ? 1.5 : 1),
          z: node.base.z + Math.sin(drift * 0.8) * node.orbitAmp,
        }

        const rot = rotatePoint(pos, yaw, pitch)
        const proj = project(rot, cx, cy, fov, camDist)

        if (pointer.active && node.kind !== 'stage') {
          const dx = proj.x - px
          const dy = proj.y - py
          const dist = Math.hypot(dx, dy)
          const influence = 190
          if (dist > 1 && dist < influence) {
            const pull = Math.pow(1 - dist / influence, 2) * (node.kind === 'ember' ? 24 : 11)
            proj.x += (dx / dist) * pull
            proj.y += (dy / dist) * pull
            node.energy = Math.min(1.35, node.energy + (1 - dist / influence) * dt * 2.5)
          }
        }
        projectedNodes[i] = proj
      }

      // 5. Draw curved 3D Bézier edges (lattice -> branches -> glowing workflow spine)
      const edgeMidpoints: Projected[] = new Array(scene.edges.length)
      for (let i = 0; i < scene.edges.length; i++) {
        const edge = scene.edges[i]
        const aNode = scene.nodes[edge.from]
        const bNode = scene.nodes[edge.to]
        const a = projectedNodes[edge.from]
        const b = projectedNodes[edge.to]
        const midWorld: Vec3 = {
          x: (aNode.base.x + bNode.base.x) * 0.5 + edge.curveOffset.x,
          y: (aNode.base.y + bNode.base.y) * 0.5 + edge.curveOffset.y,
          z: (aNode.base.z + bNode.base.z) * 0.5 + edge.curveOffset.z,
        }
        const midProj = project(rotatePoint(midWorld, yaw, pitch), cx, cy, fov, camDist)
        edgeMidpoints[i] = midProj

        const isActiveEdge = edge.stageIndex === currentStage || (edge.kind === 'spine' && edge.stageIndex <= currentStage)
        const avgDepth = (a.depth + b.depth) * 0.5

        ctx.beginPath()
        ctx.moveTo(a.x, a.y)
        ctx.quadraticCurveTo(midProj.x, midProj.y, b.x, b.y)

        if (edge.kind === 'spine') {
          const grad = ctx.createLinearGradient(a.x, a.y, b.x, b.y)
          const c1 = toneRgb(aNode.tone)
          const c2 = toneRgb(bNode.tone)
          const alpha = (isActiveEdge ? 0.9 : 0.45) * avgDepth
          grad.addColorStop(0, rgba(c1, alpha))
          grad.addColorStop(1, rgba(c2, alpha))

          // Outer glow bloom for spine
          ctx.save()
          ctx.strokeStyle = grad
          ctx.lineWidth = isActiveEdge ? 6.5 : 3.4
          ctx.globalAlpha = palette.dark ? 0.26 : 0.16
          ctx.stroke()
          ctx.restore()

          ctx.strokeStyle = grad
          ctx.lineWidth = isActiveEdge ? 2.2 : 1.4
          ctx.stroke()
        } else if (edge.kind === 'branch') {
          const rgb = toneRgb(bNode.tone)
          const alpha = (isActiveEdge ? 0.36 : 0.15) * avgDepth
          ctx.strokeStyle = rgba(rgb, palette.dark ? alpha : alpha * 1.15)
          ctx.lineWidth = isActiveEdge ? 1.15 : 0.8
          ctx.stroke()
        } else {
          ctx.strokeStyle = rgba(palette.line, (palette.dark ? 0.17 : 0.24) * avgDepth)
          ctx.lineWidth = 0.7
          ctx.stroke()
        }
      }

      // 6. Interactive pointer magnetic tether lines & living ember constellation web
      if (pointer.active) {
        const tetherRadius = 165
        const nearEmbers: number[] = []
        for (let i = 0; i < scene.nodes.length; i++) {
          const node = scene.nodes[i]
          const p = projectedNodes[i]
          const dist = Math.hypot(p.x - px, p.y - py)
          if (node.kind === 'ember') {
            if (dist < 160 && nearEmbers.length < 14) nearEmbers.push(i)
            continue
          }
          if (dist < tetherRadius) {
            const strength = 1 - dist / tetherRadius
            const rgb = toneRgb(node.tone)
            ctx.beginPath()
            ctx.moveTo(px, py)
            ctx.lineTo(p.x, p.y)
            ctx.strokeStyle = rgba(rgb, strength * (palette.dark ? 0.46 : 0.38))
            ctx.lineWidth = 0.85 + strength * 0.9
            ctx.stroke()
          }
        }
        // Weave delicate constellation gossamer threads among embers near cursor
        for (let aIdx = 0; aIdx < nearEmbers.length; aIdx++) {
          const pa = projectedNodes[nearEmbers[aIdx]]
          for (let bIdx = aIdx + 1; bIdx < nearEmbers.length; bIdx++) {
            const pb = projectedNodes[nearEmbers[bIdx]]
            const pairDist = Math.hypot(pa.x - pb.x, pa.y - pb.y)
            if (pairDist < 105) {
              const s = 1 - pairDist / 105
              ctx.beginPath()
              ctx.moveTo(pa.x, pa.y)
              ctx.lineTo(pb.x, pb.y)
              ctx.strokeStyle = rgba(palette.accent, s * (palette.dark ? 0.28 : 0.22))
              ctx.lineWidth = 0.7
              ctx.stroke()
            }
          }
        }
      }

      // 7. Streaming luminous energy packets along splines
      for (const packet of scene.packets) {
        const edge = scene.edges[packet.edgeIndex]
        const boost = edge.stageIndex === currentStage ? 1.65 : 1
        if (animated) {
          packet.t = (packet.t + dt * packet.speed * boost) % 1
        }
        const a = projectedNodes[edge.from]
        const b = projectedNodes[edge.to]
        const m = edgeMidpoints[packet.edgeIndex]
        const pt = evalQuad(a, m, b, packet.t)
        const trailPt = evalQuad(a, m, b, Math.max(0, packet.t - 0.065))
        const rgb = toneRgb(packet.tone)

        const trailGrad = ctx.createLinearGradient(trailPt.x, trailPt.y, pt.x, pt.y)
        trailGrad.addColorStop(0, rgba(rgb, 0))
        trailGrad.addColorStop(1, rgba(rgb, palette.dark ? 0.92 : 0.85))
        ctx.beginPath()
        ctx.moveTo(trailPt.x, trailPt.y)
        ctx.lineTo(pt.x, pt.y)
        ctx.strokeStyle = trailGrad
        ctx.lineWidth = packet.size * 0.95
        ctx.lineCap = 'round'
        ctx.stroke()

        const halo = ctx.createRadialGradient(pt.x, pt.y, 0, pt.x, pt.y, packet.size * 3.5)
        halo.addColorStop(0, rgba(palette.dark ? [255, 245, 232] : rgb, 0.95))
        halo.addColorStop(0.35, rgba(rgb, 0.55))
        halo.addColorStop(1, rgba(rgb, 0))
        ctx.fillStyle = halo
        ctx.beginPath()
        ctx.arc(pt.x, pt.y, packet.size * 3.5, 0, Math.PI * 2)
        ctx.fill()
      }

      // 8. Depth-sorted 3D nodes (back to front)
      const order = scene.nodes.map((_, idx) => idx).sort((i, j) => projectedNodes[j].z - projectedNodes[i].z)
      for (const idx of order) {
        const node = scene.nodes[idx]
        const p = projectedNodes[idx]
        const rgb = toneRgb(node.tone)
        const r = Math.max(0.8, node.radius * (p.scale / (fov / camDist)))

        if (node.kind === 'stage') {
          const active = node.stageIndex === currentStage
          const pulse = 1 + Math.sin(elapsed * 2.8 + node.phase) * 0.09
          const glowR = r * (active ? 5.4 : 3.5) * pulse

          const halo = ctx.createRadialGradient(p.x, p.y, 0, p.x, p.y, glowR)
          halo.addColorStop(0, rgba(rgb, (active ? 0.65 : 0.34) * p.depth))
          halo.addColorStop(0.45, rgba(rgb, (active ? 0.22 : 0.1) * p.depth))
          halo.addColorStop(1, rgba(rgb, 0))
          ctx.fillStyle = halo
          ctx.beginPath()
          ctx.arc(p.x, p.y, glowR, 0, Math.PI * 2)
          ctx.fill()

          ctx.beginPath()
          ctx.arc(p.x, p.y, r * (active ? 2.2 : 1.65) * pulse, 0, Math.PI * 2)
          ctx.strokeStyle = rgba(rgb, (active ? 0.76 : 0.36) * p.depth)
          ctx.lineWidth = active ? 1.45 : 1
          ctx.stroke()

          ctx.beginPath()
          ctx.arc(p.x, p.y, r * (active ? 1.15 : 0.92), 0, Math.PI * 2)
          ctx.fillStyle = rgba(rgb, 0.96)
          ctx.fill()

          ctx.beginPath()
          ctx.arc(p.x - r * 0.22, p.y - r * 0.22, r * 0.42, 0, Math.PI * 2)
          ctx.fillStyle = palette.dark ? 'rgba(255, 248, 238, 0.92)' : 'rgba(255, 255, 255, 0.88)'
          ctx.fill()
        } else if (node.kind === 'branch') {
          const glowR = r * (2.2 + node.energy * 1.45)
          const halo = ctx.createRadialGradient(p.x, p.y, 0, p.x, p.y, glowR)
          halo.addColorStop(0, rgba(rgb, (0.36 + node.energy * 0.36) * p.depth))
          halo.addColorStop(1, rgba(rgb, 0))
          ctx.fillStyle = halo
          ctx.beginPath()
          ctx.arc(p.x, p.y, glowR, 0, Math.PI * 2)
          ctx.fill()

          ctx.beginPath()
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2)
          ctx.fillStyle = rgba(rgb, (0.56 + node.energy * 0.4) * p.depth)
          ctx.fill()
        } else {
          ctx.beginPath()
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2)
          ctx.fillStyle = rgba(rgb, (palette.dark ? 0.44 : 0.34) * p.depth * (0.65 + 0.35 * Math.sin(elapsed * 2 + node.phase)))
          ctx.fill()
        }
      }

      // 9. Expanding click/stage shockwaves & sparks
      for (let i = shockwaves.length - 1; i >= 0; i--) {
        const sw = shockwaves[i]
        sw.radius += dt * 430
        sw.alpha *= Math.pow(0.91, dt * 60)
        if (sw.radius >= sw.maxRadius || sw.alpha <= 0.015) {
          shockwaves.splice(i, 1)
          continue
        }
        const rgb = toneRgb(sw.tone)
        ctx.beginPath()
        ctx.arc(sw.x, sw.y, sw.radius, 0, Math.PI * 2)
        ctx.strokeStyle = rgba(rgb, sw.alpha * (palette.dark ? 0.68 : 0.56))
        ctx.lineWidth = 1.65
        ctx.stroke()

        ctx.beginPath()
        ctx.arc(sw.x, sw.y, sw.radius * 0.72, 0, Math.PI * 2)
        ctx.strokeStyle = rgba(rgb, sw.alpha * 0.28)
        ctx.lineWidth = 0.9
        ctx.stroke()
      }

      for (let i = sparks.length - 1; i >= 0; i--) {
        const sp = sparks[i]
        sp.life += dt
        if (sp.life >= sp.maxLife) {
          sparks.splice(i, 1)
          continue
        }
        sp.x += sp.vx * dt * 60
        sp.y += sp.vy * dt * 60
        sp.vx *= Math.pow(0.95, dt * 60)
        sp.vy *= Math.pow(0.95, dt * 60)
        const fade = 1 - sp.life / sp.maxLife
        const rgb = toneRgb(sp.tone)
        ctx.beginPath()
        ctx.arc(sp.x, sp.y, sp.size * fade, 0, Math.PI * 2)
        ctx.fillStyle = rgba(rgb, fade * 0.92)
        ctx.fill()
      }

      // 10. Aerospace precision orbital reticle when hovering/dragging interactively
      if (pointer.active && interactive) {
        const outerR = pointer.dragging ? 20 : 14
        ctx.save()
        // Rotating dashed dial arc
        ctx.translate(px, py)
        ctx.rotate(elapsed * 0.55)
        ctx.setLineDash([3, 5])
        ctx.beginPath()
        ctx.arc(0, 0, outerR, 0, Math.PI * 2)
        ctx.strokeStyle = rgba(palette.accent, palette.dark ? 0.5 : 0.45)
        ctx.lineWidth = 1
        ctx.stroke()
        ctx.restore()

        // Crisp cardinal crosshair ticks
        ctx.save()
        ctx.strokeStyle = rgba(palette.accent, palette.dark ? 0.44 : 0.4)
        ctx.lineWidth = 1
        const tickIn = outerR + 3
        const tickOut = outerR + 7
        ctx.beginPath()
        ctx.moveTo(px - tickOut, py)
        ctx.lineTo(px - tickIn, py)
        ctx.moveTo(px + tickIn, py)
        ctx.lineTo(px + tickOut, py)
        ctx.moveTo(px, py - tickOut)
        ctx.lineTo(px, py - tickIn)
        ctx.moveTo(px, py + tickIn)
        ctx.lineTo(px, py + tickOut)
        ctx.stroke()

        // Center focal dot
        ctx.beginPath()
        ctx.arc(px, py, 2.2, 0, Math.PI * 2)
        ctx.fillStyle = rgba(palette.accent, 0.88)
        ctx.fill()
        ctx.restore()
      }

      if (animated && visible && !document.hidden) {
        raf = requestAnimationFrame(drawFrame)
      }
    }

    function schedule() {
      cancelAnimationFrame(raf)
      if (!visible || document.hidden) return
      lastTime = performance.now()
      raf = requestAnimationFrame(drawFrame)
    }

    resize()
    const resizeObserver = new ResizeObserver(() => {
      resize()
      if (reducedMotion.matches) drawFrame(performance.now())
    })
    resizeObserver.observe(canvas)

    const intersection = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting
      if (visible) schedule()
      else cancelAnimationFrame(raf)
    })
    intersection.observe(canvas)

    const onVisibility = () => {
      if (!document.hidden && visible) schedule()
      else cancelAnimationFrame(raf)
    }
    const onMotionChange = () => schedule()

    window.addEventListener('pointermove', onPointerMove, { passive: true })
    if (interactive) {
      canvas.addEventListener('pointerdown', onPointerDown)
      canvas.addEventListener('pointerup', onPointerUp)
      canvas.addEventListener('dblclick', onDoubleClick)
      canvas.addEventListener('pointercancel', onPointerLeave)
      canvas.addEventListener('pointerleave', onPointerLeave)
    }
    document.addEventListener('visibilitychange', onVisibility)
    reducedMotion.addEventListener('change', onMotionChange)

    palette = readPalette(theme === 'dark')
    schedule()

    return () => {
      triggerStagePulseRef.current = null
      cancelAnimationFrame(raf)
      resizeObserver.disconnect()
      intersection.disconnect()
      window.removeEventListener('pointermove', onPointerMove)
      if (interactive) {
        canvas.removeEventListener('pointerdown', onPointerDown)
        canvas.removeEventListener('pointerup', onPointerUp)
        canvas.removeEventListener('dblclick', onDoubleClick)
        canvas.removeEventListener('pointercancel', onPointerLeave)
        canvas.removeEventListener('pointerleave', onPointerLeave)
      }
      document.removeEventListener('visibilitychange', onVisibility)
      reducedMotion.removeEventListener('change', onMotionChange)
    }
  }, [theme, stageCount, interactive])

  return (
    <canvas
      ref={canvasRef}
      className={className}
      aria-hidden="true"
    />
  )
}
