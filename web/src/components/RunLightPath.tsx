import type { CSSProperties } from 'react'
import PipelineLightField from './PipelineLightField'
import styles from './RunProgress.module.css'

interface Props {
  reached: boolean[]
  stageIndex: number
  live: boolean
  tone: string
}

const strands = [
  'M0 50 C43 50 62 15 111 22 S197 64 250 50',
  'M0 50 C50 47 74 23 126 30 S204 61 250 50',
  'M0 50 C54 54 77 38 126 41 S205 55 250 50',
  'M0 50 C53 46 80 62 132 59 S207 45 250 50',
  'M0 50 C44 48 76 76 124 68 S203 40 250 50',
]

export default function RunLightPath({ reached, stageIndex, live, tone }: Props) {
  return <div className={styles.field} aria-hidden="true">
    {reached[stageIndex - 1] && <PipelineLightField stageIndex={stageIndex} live={live} tone={tone} />}
    <svg className={styles.trace} viewBox="0 0 1000 100" preserveAspectRatio="none" focusable="false">
      {reached.slice(1).map((toReached, i) => {
        const connected = reached[i] && toReached
        const incoming = connected && i + 1 === stageIndex
        return <g key={i} transform={'translate(' + (125 + i * 250) + ' 0)'}>
          <path d="M0 50H250" className={connected ? styles.connected : styles.future} data-current={incoming || undefined} />
          {incoming && <g className={styles.fibers}>
            <path d={strands[1]} className={styles.bloom} />
            {strands.map((d, j) => <path key={d} d={d} pathLength="100" className={styles.strand}
              style={{ '--strand-opacity': j === 1 ? .92 : .4 } as CSSProperties} />)}
            {live && <path d={strands[1]} pathLength="100" className={styles.traveler} />}
          </g>}
        </g>
      })}
    </svg>
  </div>
}
