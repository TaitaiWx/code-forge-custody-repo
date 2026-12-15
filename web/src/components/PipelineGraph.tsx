import { Alert, Button, SegmentedControl } from 'minerva-design'
import { useEffect, useId, useMemo, useRef, useState, type CSSProperties } from 'react'
import type { Job } from '../api'
import { useT } from '../i18n'
import { Icon } from './Icon'
import { pipelineStatusPresentation } from '../pipelineStatus'
import styles from './PipelineGraph.module.css'

const finished = new Set(['success', 'failure', 'canceled', 'skipped'])

type Edge = { from: number; to: number }
type Point = { x: number; y: number }
type PositionedJob = Point & { job: Job; level: number }

function layers(jobs: Job[]) {
  const byId = new Map(jobs.map(job => [job.id, job]))
  const children = new Map<number, number[]>()
  const remaining = new Map<number, number>()
  const edges: Edge[] = []
  const ready: Job[] = []
  const depth = new Map<number, number>()
  let complete = true
  for (const job of jobs) {
    if (!Array.isArray(job.dependency_ids)) complete = false
    const parents = new Set(job.dependency_ids ?? [])
    remaining.set(job.id, parents.size)
    if (parents.size === 0) ready.push(job)
    for (const id of parents) {
      if (!byId.has(id)) { complete = false; continue }
      edges.push({ from: id, to: job.id })
      if (!children.has(id)) children.set(id, [])
      children.get(id)!.push(job.id)
    }
  }
  const columns: Job[][] = []
  for (let i = 0; i < ready.length; i++) {
    const job = ready[i]
    const level = depth.get(job.id) ?? 0
    const column = columns[level] ??= []
    column.push(job)
    for (const child of children.get(job.id) ?? []) {
      depth.set(child, Math.max(depth.get(child) ?? 0, level + 1))
      const count = remaining.get(child)! - 1
      remaining.set(child, count)
      if (count === 0) ready.push(byId.get(child)!)
    }
  }
  return { columns, edges, complete: complete && ready.length === jobs.length }
}

function positionGraph(columns: Job[][], edges: Edge[], frameWidth: number) {
  const vertical = frameWidth > 0 && frameWidth < 580
  const widest = Math.max(1, ...columns.map(column => column.length))
  const nodeHeight = columns.some(column => column.some(job => job.matrix_key)) ? 80 : 66
  const gapX = vertical ? 9 : 54
  const gapY = vertical ? 30 : 18
  const pad = vertical ? 10 : 21
  const depth = new Map(columns.flatMap((column, level) => column.map(job => [job.id, level] as const)))
  const hasLongEdge = edges.some(({ from, to }) => depth.get(to)! - depth.get(from)! > 1)
  const clearance = hasLongEdge ? 17 : 0
  const slots = Math.min(widest, 3)
  const available = frameWidth - 2 * pad - clearance - (slots - 1) * gapX
  const nodeWidth = vertical ? Math.max(80, Math.min(155, Math.floor(available / slots))) : 186
  const width = (vertical ? widest : columns.length) * (nodeWidth + gapX) - gapX + pad * 2 + (vertical ? clearance : 0)
  const height = (vertical ? columns.length : widest) * (nodeHeight + gapY) - gapY + pad * 2 + (vertical ? 0 : clearance)
  const points = new Map<number, PositionedJob>()
  columns.forEach((column, level) => column.forEach((job, index) => {
    const lane = index + (widest - column.length) / 2
    const x = pad + (vertical ? clearance + lane * (nodeWidth + gapX) : level * (nodeWidth + gapX))
    const y = pad + (vertical ? level * (nodeHeight + gapY) : clearance + lane * (nodeHeight + gapY))
    points.set(job.id, { x, y, level, job })
  }))
  const paths = edges.map(({ from, to }) => {
    const a = points.get(from)!
    const b = points.get(to)!
    const across = vertical ? nodeHeight : nodeWidth
    const half = (vertical ? nodeWidth : nodeHeight) / 2
    const start = vertical ? { x: a.y + across, y: a.x + half } : { x: a.x + across, y: a.y + half }
    const end = vertical ? { x: b.y, y: b.x + half } : { x: b.x, y: b.y + half }
    const xy = (x: number, y: number) => vertical ? `${y},${x}` : `${x},${y}`
    const turn = (vertical ? gapY : gapX) / 2
    let d = `M${xy(start.x, start.y)} C${xy(start.x + turn, start.y)} ${xy(end.x - turn, end.y)} ${xy(end.x, end.y)}`
    if (b.level - a.level > 1) {
      const detour = [start, { x: start.x + turn, y: start.y }, { x: start.x + turn, y: pad / 2 },
        { x: end.x - turn, y: pad / 2 }, { x: end.x - turn, y: end.y }, end]
      d = 'M' + detour.map(({ x, y }) => xy(x, y)).join(' L')
    }
    return { from, to, d }
  })
  return { points, paths, width, height, nodeWidth, nodeHeight }
}

export default function PipelineGraph({ jobs, selected, onSelect }: {
  jobs: Job[]; selected?: number; onSelect: (id: number) => void
}) {
  const t = useT()
  const arrow = useId()
  const [mode, setMode] = useState<'graph' | 'list'>('graph')
  const [frameWidth, setFrameWidth] = useState(0)
  const frame = useRef<HTMLDivElement>(null)
  const selectedNode = useRef<HTMLButtonElement>(null)
  const graph = useMemo(() => layers(jobs), [jobs])
  const geometry = useMemo(() => graph.complete ? positionGraph(graph.columns, graph.edges, frameWidth) : null, [graph, frameWidth])
  const chart = mode === 'graph' && geometry

  useEffect(() => {
    const target = frame.current
    if (!target) return
    const resize = new ResizeObserver(([entry]) => setFrameWidth(Math.floor(entry.contentRect.width)))
    resize.observe(target)
    return () => resize.disconnect()
  }, [])

  useEffect(() => {
    const viewport = frame.current
    const node = selectedNode.current
    if (!viewport || !node || !chart) return
    const bounds = viewport.getBoundingClientRect()
    const item = node.getBoundingClientRect()
    if (item.left < bounds.left || item.right > bounds.right) viewport.scrollLeft += item.left - bounds.left - (bounds.width - item.width) / 2
    if (item.top < bounds.top || item.bottom > bounds.bottom) viewport.scrollTop += item.top - bounds.top - (bounds.height - item.height) / 2
  }, [selected, frameWidth, mode, Boolean(chart)])

  function node(job: Job, style?: CSSProperties) {
    const matrix = job.matrix_key && ` (${job.matrix_key})`
    const title = matrix && job.name.endsWith(matrix) ? job.name.slice(0, -matrix.length) : job.name
    const axis = typeof style?.width === 'number' && style.width < 140
      ? job.matrix_key?.replace(/^[\w.-]+=([^,=]+)$/, '$1')
      : job.matrix_key
    const status = pipelineStatusPresentation(job.status)
    return <Button key={job.id} ref={selected === job.id ? selectedNode : undefined} variant="outline" color="neutral"
      className={styles.node} aria-label={job.name} title={job.name} aria-describedby={`ci-job-status-${job.id}`}
      aria-current={selected === job.id ? 'true' : undefined} onClick={() => onSelect(job.id)}
      data-compact={typeof style?.width === 'number' && style.width < 140 || undefined}
      data-status={job.status} data-executing={job.status === 'running' || undefined} style={style}>
      <span className={styles.nodeText}>
        <span className={styles.nodeFace} data-tone={status.color}><Icon name={status.icon} size={15} /></span>
        <strong>{title}</strong>
        {axis && <span className={styles.axis} title={job.matrix_key}>{axis}</span>}
        <span id={`ci-job-status-${job.id}`} className={styles.state}>
          {t(status.labelKey)}
        </span>
        <Icon className={styles.enter} name="chevron" size={14} />
      </span>
    </Button>
  }

  return <section className={styles.section} aria-label={t('execution.graph')}>
    <header className={styles.heading}>
      <div className={styles.legend}><h3>{t('execution.graph')}</h3>
        <p>{t('execution.jobs', { count: jobs.length })}{graph.complete && graph.edges.length > 0 && <> · {t('execution.dependencies', { count: graph.edges.length })}</>}</p>
      </div>
      {jobs.length > 1 && graph.complete && <SegmentedControl<'graph' | 'list'> size="small" aria-label={t('execution.view')} value={mode} onChange={setMode}
        options={[{ value: 'graph', label: t('execution.diagram') }, { value: 'list', label: t('execution.list') }]} />}
    </header>
    {!graph.complete && <Alert size="small" color="warning">{t('execution.graphUnavailable')}</Alert>}
    <div ref={frame} className={jobs.length === 1 ? styles.singleFrame : chart ? styles.frame : styles.listFrame}>
      {jobs.length === 1 ? node(jobs[0]) : chart ? <div className={styles.canvas} style={{ width: chart.width, height: chart.height }}>
        <svg className={styles.edges} width={chart.width} height={chart.height} aria-hidden="true">
          <defs>{['line', 'selected'].map(tone => <marker key={tone} id={arrow + tone}
            viewBox="0 0 8 8" refX="8" refY="4" markerWidth="8" markerHeight="8" markerUnits="userSpaceOnUse" orient="auto">
            <polygon points="0,0 8,4 0,8 2,4" fill={tone === 'selected' ? 'var(--forge-signal-ink)' : 'var(--text-muted-color)'} />
          </marker>)}</defs>
          {chart.paths.map(edge => <path key={edge.from + '-' + edge.to} d={edge.d} data-from={edge.from} data-to={edge.to}
            data-pending={!finished.has(chart.points.get(edge.from)!.job.status) || undefined}
            markerEnd={`url(#${arrow}${edge.from === selected || edge.to === selected ? 'selected' : 'line'})`}
            className={edge.from === selected || edge.to === selected ? styles.related : undefined} />)}
        </svg>
        {[...chart.points.values()].map(({ job, x, y }) => node(job, { left: x, top: y, width: chart.nodeWidth, height: chart.nodeHeight }))}
      </div> : <div className={`record-list ${styles.list}`}>{jobs.map(job => node(job))}</div>}
    </div>
  </section>
}
