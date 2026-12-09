import { IconButton } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { useT } from '../i18n'
import { useTheme } from '../theme'
import { ForgeMark, Icon } from './Icon'
import styles from './ForgeScene.module.css'

type Point = readonly [number, number]
type Position = { yaw: number; pitch: number; stage: number }
type Scene = { select: (stage: number) => void; rotate: (dx: number, dy: number) => void; reset: () => void; repaint: () => void }

const letter: readonly Point[] = [
  [-85, -104], [86, -104], [62, -61], [-38, -61],
  [-38, -19], [47, -19], [23, 23], [-38, 23], [-38, 100], [-85, 100],
]
const spark: readonly Point[] = [[60, 7], [89, 34], [60, 96], [32, 34]]
const views = [
  { yaw: -.68, pitch: .48 }, { yaw: -.84, pitch: .31 },
  { yaw: -.48, pitch: .62 }, { yaw: -.57, pitch: .25 },
]
const plateCount = 20

function drawPlates(ctx: CanvasRenderingContext2D, width: number, height: number, pose: Position, dark: boolean) {
  const scale = Math.min(width / 348, height / 316)
  const cosY = Math.cos(pose.yaw), sinY = Math.sin(pose.yaw)
  const cosP = Math.cos(pose.pitch), sinP = Math.sin(pose.pitch)
  const roll = -.15
  const cosR = Math.cos(roll), sinR = Math.sin(roll)
  function project(x: number, y: number, z: number): Point {
    const horizontal = x * cosY + z * sinY
    const vertical = y * cosP - (z * cosY - x * sinY) * sinP
    return [width / 2 + (horizontal * cosR - vertical * sinR) * scale,
      height * .5 + (horizontal * sinR + vertical * cosR) * scale]
  }
  function polygon(points: readonly Point[]) {
    ctx.beginPath()
    ctx.moveTo(...points[0])
    for (const point of points.slice(1)) ctx.lineTo(...point)
    ctx.closePath()
  }

  ctx.clearRect(0, 0, width, height)
  const front = cosY >= 0
  const focus = plateCount - 3 - 5 * pose.stage
  for (let i = 0; i < plateCount; i++) {
    const index = front ? i : plateCount - 1 - i
    const z = (index - (plateCount - 1) / 2) * 5.7 + Math.tanh((index - focus) / 1.5) * 7
    const end = z + (front ? 2.5 : -2.5)
    const copper = Math.abs(index - focus) <= 2.5
    const cap = front ? index === plateCount - 1 : index === 0

    for (const shape of [letter, spark]) {
      const face = shape.map(([x, y]) => project(x, y, end))
      const back = shape.map(([x, y]) => project(x, y, z))
      for (let side = 0; side < face.length; side++) {
        const next = (side + 1) % face.length
        const brightness = Math.round(29 + 12 * Math.cos(side * 1.62 + pose.yaw))
        ctx.fillStyle = copper ? `rgb(${brightness + 72} ${brightness + 9} ${brightness - 9})` : `rgb(${brightness} ${brightness + 4} ${brightness + 3})`
        polygon([back[side], back[next], face[next], face[side]])
        ctx.fill()
      }

      const metal = ctx.createLinearGradient(width * .24, height * .15, width * .7, height * .9)
      if (copper) {
        metal.addColorStop(0, '#ffc499')
        metal.addColorStop(.28, '#db8450')
        metal.addColorStop(.59, '#a44624')
        metal.addColorStop(.82, '#cb7341')
        metal.addColorStop(1, '#854321')
      } else {
        metal.addColorStop(0, dark ? '#c7d0cc' : '#a6b0ab')
        metal.addColorStop(.35, '#737e77')
        metal.addColorStop(.7, '#39443e')
        metal.addColorStop(1, '#606a63')
      }
      polygon(face)
      ctx.fillStyle = metal
      ctx.fill()
      ctx.lineWidth = Math.max(.7, scale * .75)
      ctx.strokeStyle = copper ? '#ffc297' : (dark ? '#b2bbb3' : '#919b92')
      ctx.stroke()

      if (cap) {
        ctx.save()
        ctx.clip()
        ctx.strokeStyle = copper ? 'rgba(255,226,194,.25)' : 'rgba(224,234,222,.22)'
        ctx.lineWidth = Math.max(.55, scale * .45)
        ctx.beginPath()
        for (let x = -240; x < 215; x += 2.8) {
          ctx.moveTo(...project(x, -106, end))
          ctx.lineTo(...project(x + 116, 106, end))
        }
        ctx.stroke()
        ctx.restore()
      }
    }
  }
}

export default function ForgeScene({ stage }: { stage: number }) {
  const t = useT()
  const { theme } = useTheme()
  const [available, setAvailable] = useState(true)
  const dark = useRef(theme === 'dark')
  const canvas = useRef<HTMLCanvasElement>(null)
  const scene = useRef<Scene | null>(null)
  const pointer = useRef<{ id: number; x: number; y: number } | null>(null)
  const selectedStage = useRef(stage)

  useEffect(() => {
    const element = canvas.current
    const ctx = element?.getContext('2d')
    if (!element || !ctx) {
      setAvailable(false)
      return
    }
    const reduce = window.matchMedia('(prefers-reduced-motion: reduce)')
    let target = { ...views[selectedStage.current], stage: selectedStage.current }
    let pose = { ...target }
    let frame = 0
    let width = 0, height = 0

    const paint = () => {
      frame = 0
      const speed = reduce.matches ? 1 : .22
      const moving = Math.max(Math.abs(target.yaw - pose.yaw), Math.abs(target.pitch - pose.pitch), Math.abs(target.stage - pose.stage)) > .002
      pose = moving ? {
        yaw: pose.yaw + (target.yaw - pose.yaw) * speed,
        pitch: pose.pitch + (target.pitch - pose.pitch) * speed,
        stage: pose.stage + (target.stage - pose.stage) * speed,
      } : { ...target }
      drawPlates(ctx, width, height, pose, dark.current)
      if (moving && !reduce.matches) schedule()
    }
    function schedule() {
      if (!frame) frame = requestAnimationFrame(paint)
    }
    const resize = () => {
      const rect = element.getBoundingClientRect()
      width = rect.width
      height = rect.height
      const density = Math.min(window.devicePixelRatio || 1, 2)
      element.width = Math.max(1, Math.round(width * density))
      element.height = Math.max(1, Math.round(height * density))
      ctx.setTransform(density, 0, 0, density, 0, 0)
      schedule()
    }
    function select(index: number) {
      const view = views[index]
      const turn = Math.PI * 2
      const yaw = view.yaw + Math.round((target.yaw - view.yaw) / turn) * turn
      target = { yaw, pitch: view.pitch, stage: index }
      schedule()
    }
    scene.current = {
      select,
      repaint: schedule,
      reset: () => select(selectedStage.current),
      rotate(dx, dy) {
        target.yaw += dx * .012
        target.pitch = Math.max(-1.1, Math.min(1.1, target.pitch - dy * .009))
        schedule()
      },
    }
    const observer = new ResizeObserver(resize)
    observer.observe(element)
    resize()
    reduce.addEventListener('change', schedule)
    return () => {
      scene.current = null
      observer.disconnect()
      cancelAnimationFrame(frame)
      reduce.removeEventListener('change', schedule)
    }
  }, [])

  useEffect(() => {
    dark.current = theme === 'dark'
    scene.current?.repaint()
  }, [theme])

  useEffect(() => {
    selectedStage.current = stage
    scene.current?.select(stage)
  }, [stage])

  return (
    <figure className={styles.figure}>
      <div className={styles.field}>
        {available ? <canvas ref={canvas} className={styles.canvas} role="img" tabIndex={0}
          aria-label={t('scene.description')} aria-describedby="scene-controls"
          aria-keyshortcuts="ArrowLeft ArrowRight ArrowUp ArrowDown Home"
          onKeyDown={(event) => {
            const directions: Record<string, Point> = {
              ArrowLeft: [-24, 0], ArrowRight: [24, 0], ArrowUp: [0, -24], ArrowDown: [0, 24],
            }
            if (event.altKey || event.ctrlKey || event.metaKey) return
            if (event.key === 'Home') scene.current?.reset()
            else if (directions[event.key]) scene.current?.rotate(...directions[event.key])
            else return
            event.preventDefault()
          }}
          onPointerDown={(event) => {
            if (!event.isPrimary || event.button !== 0) return
            pointer.current = { id: event.pointerId, x: event.clientX, y: event.clientY }
            event.currentTarget.setPointerCapture(event.pointerId)
          }}
          onPointerMove={(event) => {
            const last = pointer.current
            if (!last || event.pointerId !== last.id) return
            scene.current?.rotate(event.clientX - last.x, event.clientY - last.y)
            pointer.current = { id: last.id, x: event.clientX, y: event.clientY }
          }}
          onLostPointerCapture={() => { pointer.current = null }}
          onDoubleClick={() => scene.current?.reset()}
        /> : <div className={styles.staticMark} role="img" aria-label="forged"><ForgeMark size={160} /></div>}
      </div>
      {available && <figcaption className={styles.caption}>
        <span id="scene-controls">{t('scene.interact')}</span>
        <IconButton variant="ghost" color="neutral" size="small" icon={<Icon name="refresh" size={15} />}
          label={t('scene.reset')} onClick={() => scene.current?.reset()} />
      </figcaption>}
    </figure>
  )
}
