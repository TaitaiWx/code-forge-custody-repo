import { Button, TextLink } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import starterWorkflow from '../assets/workflow-starter.yaml?raw'
import { PublicHeader } from '../components/AuthLayout'
import ForgeCanvas from '../components/ForgeCanvas'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useLang, useT } from '../i18n'
import styles from './Landing.module.css'

const workflowLines = starterWorkflow.trimEnd().split('\n')
const jobLines = workflowLines.flatMap((line, index) => {
  const job = /^ {2}([\w-]+):$/.exec(line)
  return job ? [{ name: job[1], index }] : []
})
const copy = {
  zh: {
    eyebrow: '单二进制 · Git · PR · CI · 包仓库',
    title: '默认验证工作流',
    config: '作业配置',
    jobs: '作业依赖',
    stageLabel: '当前阶段',
    hint: '拖动空白区旋转 3D 拓扑 · 点击发射脉冲 · 悬停引力交互',
    next: '下一阶段',
  },
  en: {
    eyebrow: 'Single binary · Git · PR · CI · Registry',
    title: 'Starter workflow',
    config: 'Job configuration',
    jobs: 'Job dependencies',
    stageLabel: 'Active stage',
    hint: 'Drag open space to orbit 3D field · Click to pulse · Hover to bend',
    next: 'Next stage',
  },
}

function StarterWorkflow({ selected, onSelect }: { selected: number; onSelect: (index: number) => void }) {
  const [lang] = useLang()
  const labels = copy[lang]
  const current = jobLines[selected] ?? jobLines[0]
  const { index, name } = current
  const excerpt = workflowLines.slice(index, jobLines[selected + 1]?.index)

  return (
    <figure className={styles.workflow} aria-label={labels.title}>
      <figcaption className={styles.workflowHead}>
        <div className={styles.workflowTitle}>
          <span className={styles.workflowBadge} aria-hidden="true">
            <Icon name="pipeline" size={15} />
          </span>
          <span>{labels.title}</span>
        </div>
        <span className={styles.stageTag}>
          <span className={styles.liveDot} aria-hidden="true" />
          <code>0{selected + 1} / {name}</code>
        </span>
      </figcaption>
      <div className={styles.hairline} aria-hidden="true" />
      <div className={styles.jobs} role="group" aria-label={labels.jobs}>
        {jobLines.map((job, i) => (
          <div className={styles.vertex} key={job.name}>
            {i > 0 && (
              <span
                aria-hidden="true"
                className={styles.edge}
                data-active={i <= selected ? 'true' : undefined}
              >
                <span className={styles.edgeTrack} />
                <span className={styles.edgePulse} />
                <Icon name="chevron" size={12} />
              </span>
            )}
            <Button
              color={selected === i ? 'primary' : 'neutral'}
              size="small"
              variant={selected === i ? 'solid' : 'outline'}
              aria-pressed={selected === i}
              aria-controls="starter-job-source"
              className={styles.job}
              onClick={() => onSelect(i)}
            >
              {job.name}
            </Button>
          </div>
        ))}
      </div>
      <div className={styles.file}>
        <div className={styles.path}>
          <span className={styles.consoleDots} aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
          <Icon name="file" size={14} />
          <span>.forge/<strong>workflow.yaml</strong></span>
          <button
            type="button"
            className={styles.nextStep}
            onClick={() => onSelect((selected + 1) % jobLines.length)}
          >
            {labels.next} →
          </button>
        </div>
        <div className={styles.consoleDivider} aria-hidden="true" />
        <pre id="starter-job-source" aria-label={labels.config + ' · ' + name} tabIndex={0}>
          <code>
            {excerpt.map((line, offset) => {
              const split = line.indexOf(':') + 1
              return (
                <span className={styles.sourceLine} key={index + offset}>
                  <span className={styles.lineNumber} aria-hidden="true">{index + offset + 1}</span>
                  <span className={styles.lineCode}>
                    {split > 0 ? <><b>{line.slice(0, split)}</b>{line.slice(split)}</> : line}
                  </span>
                </span>
              )
            })}
          </code>
        </pre>
      </div>
    </figure>
  )
}

export default function Landing() {
  const t = useT()
  const [lang] = useLang()
  const [selected, setSelected] = useState(0)
  useDocumentTitle(t('landing.title'))
  const pageRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const page = pageRef.current
    if (!page) return
    const fine = window.matchMedia('(pointer: fine)').matches
    const calm = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    if (!fine || calm) return
    let frame = 0
    const track = (event: PointerEvent) => {
      if (frame) return
      const { clientX, clientY } = event
      frame = requestAnimationFrame(() => {
        frame = 0
        const box = page.getBoundingClientRect()
        if (!box.width || !box.height) return
        page.style.setProperty('--mx', ((clientX - box.left) / box.width).toFixed(4))
        page.style.setProperty('--my', ((clientY - box.top) / box.height).toFixed(4))
      })
    }
    window.addEventListener('pointermove', track, { passive: true })
    return () => {
      window.removeEventListener('pointermove', track)
      if (frame) cancelAnimationFrame(frame)
    }
  }, [])

  const labels = copy[lang]

  return (
    <div className={styles.page} ref={pageRef}>
      <ForgeCanvas
        className={styles.scene}
        activeStage={selected}
        stageCount={jobLines.length}
        onNodePulse={setSelected}
      />
      <div className={styles.aura} aria-hidden="true" />
      <div className={styles.headerLayer}>
        <PublicHeader landing />
      </div>
      <main className={styles.main}>
        <div className={styles.intro}>
          <div className={styles.eyebrow}>
            <span className={styles.liveDot} aria-hidden="true" />
            <span>{labels.eyebrow}</span>
          </div>
          <h1>{t('landing.title')}</h1>
          <p>{t('landing.summary')}</p>
          <div className={styles.actions}>
            <TextLink asChild className={styles.enter}>
              <Link to="/login">
                <span>{t('landing.workspace')}</span>
                <Icon name="arrow" size={16} />
              </Link>
            </TextLink>
            <TextLink asChild className={styles.browse}>
              <Link to="/discover">{t('landing.browse')}</Link>
            </TextLink>
          </div>
          <p className={styles.hint} aria-hidden="true">
            <span className={styles.hintGlyph} />
            <span>{labels.hint}</span>
          </p>
        </div>
        <StarterWorkflow selected={selected} onSelect={setSelected} />
      </main>
    </div>
  )
}
