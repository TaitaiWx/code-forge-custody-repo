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
    <div className="space-y-2">
      <div className="flex h-2 rounded-full overflow-hidden bg-bg-panel">
        {top.map((l) => (
          <div key={l.name} style={{ width: `${l.pct}%`, backgroundColor: l.color }} title={`${l.name}: ${l.pct.toFixed(1)}%`} />
        ))}
      </div>
      <div className="flex flex-wrap gap-3 text-xs text-fg-muted">
        {top.slice(0, 6).map((l) => (
          <span key={l.name} className="flex items-center gap-1.5">
            <span className="w-2 h-2 rounded-full" style={{ backgroundColor: l.color }} />
            <span className="text-fg">{l.name}</span>
            <span>{l.pct.toFixed(1)}%</span>
          </span>
        ))}
      </div>
    </div>
  )
}
