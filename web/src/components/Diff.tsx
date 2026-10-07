import { useMemo, useState } from 'react'
import type { FileDiff } from '../api'

export default function Diff({ files }: { files: FileDiff[] }) {
  const [split, setSplit] = useState(false)
  if (!files || files.length === 0) {
    return <div className="text-sm text-fg-subtle">No file changes.</div>
  }
  return (
    <div className="space-y-3">
      <div className="flex items-center justify-between">
        <div className="text-xs text-fg-muted">
          {files.length} file{files.length === 1 ? '' : 's'} changed
        </div>
        <div className="flex items-center gap-1 text-xs">
          <button onClick={() => setSplit(false)} className={'px-2 py-0.5 rounded ' + (!split ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg')}>Unified</button>
          <button onClick={() => setSplit(true)} className={'px-2 py-0.5 rounded ' + (split ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg')}>Split</button>
        </div>
      </div>
      {files.map((f, i) => (
        <FileBlock key={i} file={f} split={split} />
      ))}
    </div>
  )
}

function FileBlock({ file, split }: { file: FileDiff; split: boolean }) {
  const [open, setOpen] = useState(true)
  const path = file.to || file.from
  const badge = actionBadge(file.action)
  return (
    <div className="rounded-md border border-line overflow-hidden bg-bg-subtle">
      <button
        onClick={() => setOpen((v) => !v)}
        className="w-full flex items-center gap-2 px-3 py-2 text-left text-sm row-hover bg-bg-panel"
      >
        <span className="text-fg-subtle text-xs">{open ? '▾' : '▸'}</span>
        <span className={'text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 ' + badge.className}>
          {badge.label}
        </span>
        <span className="font-mono text-sm text-fg">{path}</span>
        {file.action === 'renamed' && file.from !== file.to && (
          <span className="ml-2 font-mono text-xs text-fg-subtle">← {file.from}</span>
        )}
      </button>
      {open && (split ? <SplitDiff patch={file.patch} /> : <UnifiedDiff patch={file.patch} />)}
    </div>
  )
}

function SplitDiff({ patch }: { patch: string }) {
  const lines = useMemo(() => parsePatch(patch), [patch])
  if (!lines.length) return <div className="px-3 py-2 text-xs text-fg-subtle">No textual diff.</div>
  // Pair up del/add lines into rows; bare ctx lines occupy both columns.
  const rows: { left?: { text: string; kind: 'del' | 'ctx' | 'meta' | 'hunk' }; right?: { text: string; kind: 'add' | 'ctx' | 'meta' | 'hunk' } }[] = []
  let i = 0
  while (i < lines.length) {
    const l = lines[i]
    if (l.kind === 'hunk' || l.kind === 'meta') {
      rows.push({ left: { text: l.text, kind: l.kind }, right: { text: l.text, kind: l.kind } })
      i++; continue
    }
    if (l.kind === 'ctx') {
      rows.push({ left: { text: l.text, kind: 'ctx' }, right: { text: l.text, kind: 'ctx' } })
      i++; continue
    }
    if (l.kind === 'del') {
      // Look ahead: pair up consecutive dels with following adds.
      const dels = []
      while (i < lines.length && lines[i].kind === 'del') { dels.push(lines[i].text); i++ }
      const adds = []
      while (i < lines.length && lines[i].kind === 'add') { adds.push(lines[i].text); i++ }
      const max = Math.max(dels.length, adds.length)
      for (let j = 0; j < max; j++) {
        rows.push({
          left: dels[j] !== undefined ? { text: dels[j], kind: 'del' } : undefined,
          right: adds[j] !== undefined ? { text: adds[j], kind: 'add' } : undefined,
        })
      }
      continue
    }
    if (l.kind === 'add') {
      rows.push({ right: { text: l.text, kind: 'add' } })
      i++; continue
    }
  }
  return (
    <div className="overflow-x-auto text-xs font-mono leading-relaxed">
      <table className="w-full table-fixed border-separate border-spacing-x-1 border-spacing-y-0">
        <tbody>
          {rows.map((r, idx) => (
            <tr key={idx}>
              <td className={'px-2 align-top whitespace-pre w-1/2 ' + bgFor(r.left?.kind)}>
                {r.left?.text || ''}
              </td>
              <td className={'px-2 align-top whitespace-pre w-1/2 ' + bgFor(r.right?.kind)}>
                {r.right?.text || ''}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function bgFor(k?: string): string {
  switch (k) {
    case 'add': return 'bg-emerald-950/30 text-emerald-200'
    case 'del': return 'bg-red-950/30 text-red-200'
    case 'hunk': return 'bg-bg-hover text-accent'
    case 'meta': return 'bg-bg-hover text-fg-subtle'
    default: return 'text-fg'
  }
}

function UnifiedDiff({ patch }: { patch: string }) {
  const lines = useMemo(() => parsePatch(patch), [patch])
  if (!lines.length) {
    return <div className="px-3 py-2 text-xs text-fg-subtle">No textual diff (binary or empty).</div>
  }
  return (
    <div className="overflow-x-auto text-xs font-mono leading-relaxed">
      {lines.map((l, i) => (
        <div
          key={i}
          className={
            'flex ' +
            (l.kind === 'add'
              ? 'bg-emerald-950/30 text-emerald-200'
              : l.kind === 'del'
                ? 'bg-red-950/30 text-red-200'
                : l.kind === 'hunk'
                  ? 'bg-bg-hover text-accent'
                  : l.kind === 'meta'
                    ? 'bg-bg-hover text-fg-subtle'
                    : 'text-fg')
          }
        >
          <span className="select-none text-fg-subtle/70 text-right inline-block w-10 px-1 bg-fg/5 shrink-0">
            {l.oldLine ?? ''}
          </span>
          <span className="select-none text-fg-subtle/70 text-right inline-block w-10 px-1 bg-fg/5 shrink-0">
            {l.newLine ?? ''}
          </span>
          <span className="select-none text-fg-subtle inline-block w-5 px-1 shrink-0">
            {l.kind === 'add' ? '+' : l.kind === 'del' ? '-' : ' '}
          </span>
          <span className="whitespace-pre flex-1">{l.text}</span>
        </div>
      ))}
    </div>
  )
}

type DLine = {
  kind: 'add' | 'del' | 'ctx' | 'hunk' | 'meta'
  text: string
  oldLine?: number  // line number in the OLD file (del + ctx have it)
  newLine?: number  // line number in the NEW file (add + ctx have it)
}

// parsePatch tracks running line numbers from each `@@ -OLD,N +NEW,M @@`
// hunk header so the unified renderer can show 2-column line numbers.
function parsePatch(patch: string): DLine[] {
  const out: DLine[] = []
  if (!patch) return out
  let oldNum = 0
  let newNum = 0
  for (const raw of patch.split('\n')) {
    if (raw.startsWith('+++') || raw.startsWith('---')) {
      out.push({ kind: 'meta', text: raw })
      continue
    }
    if (raw.startsWith('@@')) {
      // Parse "@@ -21,3 +21,4 @@ ..." → oldNum=21, newNum=21
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw)
      if (m) {
        oldNum = parseInt(m[1], 10)
        newNum = parseInt(m[2], 10)
      }
      out.push({ kind: 'hunk', text: raw })
      continue
    }
    if (raw.startsWith('+')) {
      out.push({ kind: 'add', text: raw.slice(1), newLine: newNum })
      newNum++
      continue
    }
    if (raw.startsWith('-')) {
      out.push({ kind: 'del', text: raw.slice(1), oldLine: oldNum })
      oldNum++
      continue
    }
    if (raw.startsWith('\\')) {
      // "\ No newline at end of file" — meta, no line number bump
      out.push({ kind: 'meta', text: raw })
      continue
    }
    out.push({
      kind: 'ctx',
      text: raw.startsWith(' ') ? raw.slice(1) : raw,
      oldLine: oldNum,
      newLine: newNum,
    })
    oldNum++
    newNum++
  }
  return out
}

function actionBadge(a: string) {
  switch (a) {
    case 'added':
      return { label: 'added', className: 'bg-emerald-950/40 text-emerald-300' }
    case 'deleted':
      return { label: 'deleted', className: 'bg-red-950/40 text-red-300' }
    case 'renamed':
      return { label: 'renamed', className: 'bg-amber-950/40 text-amber-300' }
    default:
      return { label: 'modified', className: 'bg-blue-950/40 text-blue-300' }
  }
}
