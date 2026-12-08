import { useEffect, useRef, useState } from 'react'
import { Icon, type IconName } from './Icon'
import { useT } from '../i18n'
import styles from './ForgeScene.module.css'

type Stage = { name: string; icon: IconName; title: string; body: string; meta: string }

export default function ForgeScene() {
  const t = useT()
  const root = useRef<HTMLDivElement>(null)
  const canvas = useRef<HTMLCanvasElement>(null)
  const pointer = useRef({ x: -1000, y: -1000, down: false, startX: 0, startY: 0, dragX: 0, dragY: 0 })
  const [active, setActive] = useState(1)
  const [dragging, setDragging] = useState(false)
  const stages: Stage[] = [
    { name: 'CODE', icon: 'code', title: t('scene.code.title'), body: t('scene.code.body'), meta: 'feat/delivery-flow' },
    { name: 'REVIEW', icon: 'pr', title: t('scene.review.title'), body: t('scene.review.body'), meta: '2 approvals' },
    { name: 'VERIFY', icon: 'pipeline', title: t('scene.verify.title'), body: t('scene.verify.body'), meta: '12 / 12 checks' },
    { name: 'SHIP', icon: 'deploy', title: t('scene.ship.title'), body: t('scene.ship.body'), meta: 'production' },
  ]

  useEffect(() => {
    const element = canvas.current
    const container = root.current
    if (!element || !container) return
    const context = element.getContext('2d')
    if (!context) return
    const reduceMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    let width = 0
    let height = 0
    let frame = 0
    let animation = 0
    const readAccent = () => getComputedStyle(container).getPropertyValue('--c-accent').trim().split(/\s+/).join(',') || '255,117,73'
    let accent = readAccent()
    const particles = Array.from({ length: 44 }, (_, i) => ({
      x: ((i * 47) % 101) / 101,
      y: ((i * 71 + 13) % 97) / 97,
      vx: ((i % 5) - 2) * .000035,
      vy: (((i + 2) % 5) - 2) * .000025,
      size: i % 7 === 0 ? 1.4 : .75,
    }))
    const resize = () => {
      const rect = container.getBoundingClientRect()
      const dpr = Math.min(window.devicePixelRatio || 1, 2)
      width = rect.width
      height = rect.height
      element.width = width * dpr
      element.height = height * dpr
      element.style.width = `${width}px`
      element.style.height = `${height}px`
      context.setTransform(dpr, 0, 0, dpr, 0, 0)
    }
    const observer = new ResizeObserver(resize)
    observer.observe(container)
    resize()

    const draw = () => {
      context.clearRect(0, 0, width, height)
      if (frame % 30 === 0) accent = readAccent()
      const points = particles.map((p) => {
        if (!reduceMotion) {
          p.x = (p.x + p.vx + 1) % 1
          p.y = (p.y + p.vy + 1) % 1
        }
        let x = p.x * width
        let y = p.y * height
        const dx = x - pointer.current.x
        const dy = y - pointer.current.y
        const distance = Math.sqrt(dx * dx + dy * dy)
        if (distance < 130 && distance > 0) {
          const force = (130 - distance) / 130
          x += (dx / distance) * force * 22
          y += (dy / distance) * force * 22
        }
        return { x, y, size: p.size }
      })
      for (let i = 0; i < points.length; i++) {
        for (let j = i + 1; j < points.length; j++) {
          const dx = points[i].x - points[j].x
          const dy = points[i].y - points[j].y
          const distance = Math.sqrt(dx * dx + dy * dy)
          if (distance < 105) {
            context.beginPath()
            context.moveTo(points[i].x, points[i].y)
            context.lineTo(points[j].x, points[j].y)
            context.strokeStyle = `rgba(${accent}, ${(1 - distance / 105) * .1})`
            context.lineWidth = .6
            context.stroke()
          }
        }
      }
      for (const point of points) {
        const nearPointer = Math.hypot(point.x - pointer.current.x, point.y - pointer.current.y) < 100
        context.beginPath()
        context.arc(point.x, point.y, nearPointer ? point.size * 1.8 : point.size, 0, Math.PI * 2)
        context.fillStyle = `rgba(${accent}, ${nearPointer ? .72 : .24})`
        context.fill()
      }
      frame++
      if (!reduceMotion) animation = requestAnimationFrame(draw)
    }
    draw()
    return () => { observer.disconnect(); cancelAnimationFrame(animation) }
  }, [])

  function updateTilt(e: React.PointerEvent<HTMLDivElement>) {
    const rect = e.currentTarget.getBoundingClientRect()
    pointer.current.x = e.clientX - rect.left
    pointer.current.y = e.clientY - rect.top
    const p = pointer.current
    if (p.down) {
      p.dragX = Math.max(-46, Math.min(46, p.dragX + e.clientX - p.startX))
      p.dragY = Math.max(-32, Math.min(32, p.dragY + e.clientY - p.startY))
      p.startX = e.clientX
      p.startY = e.clientY
    }
    const rx = ((e.clientY - rect.top) / rect.height - .5) * -4
    const ry = ((e.clientX - rect.left) / rect.width - .5) * 5
    e.currentTarget.style.setProperty('--scene-rx', `${rx}deg`)
    e.currentTarget.style.setProperty('--scene-ry', `${ry}deg`)
    e.currentTarget.style.setProperty('--drag-x', `${p.dragX}px`)
    e.currentTarget.style.setProperty('--drag-y', `${p.dragY}px`)
  }

  return (
    <div
      ref={root}
      className={`${styles.scene} ${dragging ? styles.dragging : ''}`}
      onPointerMove={updateTilt}
      onPointerLeave={(e) => {
        pointer.current.x = -1000
        pointer.current.y = -1000
        if (!pointer.current.down) {
          e.currentTarget.style.setProperty('--scene-rx', '0deg')
          e.currentTarget.style.setProperty('--scene-ry', '0deg')
        }
      }}
      onPointerDown={(e) => {
        if ((e.target as HTMLElement).closest('button, a')) return
        pointer.current.down = true
        pointer.current.startX = e.clientX
        pointer.current.startY = e.clientY
        e.currentTarget.setPointerCapture(e.pointerId)
        setDragging(true)
      }}
      onPointerUp={(e) => {
        pointer.current.down = false
        if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId)
        setDragging(false)
      }}
    >
      <canvas ref={canvas} className={styles.canvas} aria-hidden="true" />
      <div className={styles.grid} aria-hidden="true" />
      <div className={styles.glow} aria-hidden="true" />
      <div className={styles.board}>
        <div className={styles.boardTop}>
          <div className={styles.live}><i /> DELIVERY GRAPH</div>
          <div className={styles.revision}><span>main</span><span>·</span><span>8f3c2a1</span></div>
        </div>
        <div className={styles.graph}>
          <svg className={styles.paths} viewBox="0 0 600 330" preserveAspectRatio="none" aria-hidden="true">
            <path className={styles.pathBase} d="M80 88 C175 88 160 166 268 166 S390 88 500 88" />
            <path className={styles.pathActive} d="M80 88 C175 88 160 166 268 166 S390 88 500 88" />
            <path className={styles.pathBase} d="M268 166 C340 215 400 246 500 246" />
            <path className={styles.pathActiveAlt} d="M268 166 C340 215 400 246 500 246" />
          </svg>
          {stages.map((stage, index) => (
            <button
              key={stage.name}
              type="button"
              className={`${styles.node} ${styles[`node${index}`]} ${active === index ? styles.nodeActive : ''}`}
              onClick={() => setActive(index)}
              aria-pressed={active === index}
            >
              <span className={styles.nodeIndex}>0{index + 1}</span>
              <span className={styles.nodeIcon}><Icon name={stage.icon} size={20} /></span>
              <span className={styles.nodeName}>{stage.name}</span>
              <span className={styles.nodeStatus}><Icon name="check" size={10} />{index === 0 ? 'SYNCED' : index === 1 ? 'APPROVED' : index === 2 ? 'PASSED' : 'HEALTHY'}</span>
            </button>
          ))}
          <div className={styles.mergeOrb} aria-hidden="true"><span /><span /><span /></div>
        </div>
        <div className={styles.detail} key={active}>
          <div className={styles.detailIcon}><Icon name={stages[active].icon} size={19} /></div>
          <div className={styles.detailCopy}>
            <span>{stages[active].name} / 0{active + 1}</span>
            <strong>{stages[active].title}</strong>
            <p>{stages[active].body}</p>
          </div>
          <code>{stages[active].meta}</code>
        </div>
        <div className={styles.boardBottom}>
          <span><i /> {t('scene.interact')}</span>
          <span>FORGED PIPELINE <b>↗</b></span>
        </div>
      </div>
    </div>
  )
}
