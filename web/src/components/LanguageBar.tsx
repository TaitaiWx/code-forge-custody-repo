import viewStyles from './LanguageBar.module.css'

type Props = {
  languages: Record<string, number>
  total: number
}

const COLORS = [
  '#7aa2ff', '#9aa1ad', '#b48ead', '#d08770', '#a3be8c',
  '#ebcb8b', '#88c0d0', '#bf616a', '#5e81ac', '#81a1c1',
]

export default function LanguageBar({ languages, total }: Props) {
  if (!total || !languages) return null
  const entries = Object.entries(languages).sort((a, b) => b[1] - a[1]).slice(0, 10)
  const top = entries.map(([name, bytes], i) => ({
    name, bytes, pct: (bytes / total) * 100, color: COLORS[i % COLORS.length],
  }))
  return (
    <div className={viewStyles['section']}>
      <div className={viewStyles['viewport']}>
        {top.map((l) => (
          <div key={l.name} style={{ width: `${l.pct}%`, backgroundColor: l.color }} title={`${l.name}: ${l.pct.toFixed(1)}%`} />
        ))}
      </div>
      <LanguageLegend items={top.slice(0, 6)} />
    </div>
  )
}

export function LanguageLegend({ items }: { items: { name: string; color: string; pct: number }[] }) {
  return (
    <ul className={`record-pairs ${viewStyles.legend}`}>
      {items.map(item => (
        <li key={item.name}>
          <span className={viewStyles.label}>
            <span className={viewStyles.swatch} style={{ backgroundColor: item.color }} />
            {item.name}
          </span>
          <span>{item.pct.toFixed(1)}%</span>
        </li>
      ))}
    </ul>
  )
}
