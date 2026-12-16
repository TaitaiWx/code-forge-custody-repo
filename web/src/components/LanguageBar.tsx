import { Tooltip } from 'minerva-design'
import styles from './LanguageBar.module.css'

type Language = { name: string; color: string; pct: number; bytes: number }

const COLORS = [
  '#7aa2ff', '#9aa1ad', '#b48ead', '#d08770', '#a3be8c',
  '#ebcb8b', '#88c0d0', '#bf616a', '#5e81ac', '#81a1c1',
]

export function humanBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`
  return `${(n / 1024 / 1024 / 1024).toFixed(1)} GB`
}

function percent(pct: number) {
  return pct > 0 && pct < 0.1 ? '<0.1%' : `${pct.toFixed(1)}%`
}

function summary(item: Language) {
  return [item.name, percent(item.pct), humanBytes(item.bytes)].join(' · ')
}

export default function LanguageBar({ languages, total }: { languages: Record<string, number>; total: number }) {
  if (!total || !languages) return null
  const entries = Object.entries(languages).sort((a, b) => b[1] - a[1])
  return <LanguageDistribution items={entries.map(([name, bytes], i) => ({
    name, bytes, pct: (bytes / total) * 100, color: COLORS[i % COLORS.length],
  }))} compact />
}

export function LanguageDistribution({ items, compact }: { items: Language[]; compact?: boolean }) {
  return (
    <div className={styles.section}>
      <div className={styles.viewport}>
        {items.map(item => (
          <Tooltip key={item.name} content={summary(item)} asChild enterDelay={50} followCursor>
            <span style={{ width: `${item.pct}%`, backgroundColor: item.color }} />
          </Tooltip>
        ))}
      </div>
      <ul className={compact ? `record-pairs ${styles.legend}` : styles.distribution}>
        {(compact ? items.slice(0, 6) : items).map(item => (
          <Tooltip key={item.name} content={summary(item)} asChild enterDelay={160} followCursor>
            <li>
              <span className={styles.label}>
                <span className={styles.swatch} style={{ backgroundColor: item.color }} />
                {item.name}
              </span>
              {!compact && <span>{humanBytes(item.bytes)}</span>}
              <span>{percent(item.pct)}</span>
            </li>
          </Tooltip>
        ))}
      </ul>
    </div>
  )
}
