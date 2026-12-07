import { Button } from 'minerva-design'
import { useMemo, useState } from 'react'
import type { FileDiff } from '../api'
import viewStyles from './Diff.module.css'

export default function Diff({ files }: { files: FileDiff[] }) {
  const [split, setSplit] = useState(false)
  if (!files || files.length === 0) {
    return <div className="quiet-copy">No file changes.</div>
  }
  return (
    <div className={viewStyles['section']}>
      <div className="split-header">
        <div className="supporting-caption">
          {files.length} file{files.length === 1 ? '' : 's'} changed
        </div>
        <div className={viewStyles['row']}>
          <Button variant="ghost" color="neutral" size="small" onClick={() => setSplit(false)} className={`${viewStyles['action']} ` + (!split ? viewStyles['selected'] : viewStyles['muted'])}>Unified</Button>
          <Button variant="ghost" color="neutral" size="small" onClick={() => setSplit(true)} className={`${viewStyles['action']} ` + (split ? viewStyles['selected'] : viewStyles['muted'])}>Split</Button>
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
    <div className={viewStyles['file-block-viewport']}>
      <Button variant="ghost" color="neutral" size="small"
        onClick={() => setOpen((v) => !v)}
        className={`row-hover ${viewStyles['file-block-action']}`}
      >
        <span className="quiet-caption">{open ? '▾' : '▸'}</span>
        <span className={`${viewStyles['file-block-detail']} ` + badge.className}>
          {badge.label}
        </span>
        <span className={viewStyles['file-block-identifier']}>{path}</span>
        {file.action === 'renamed' && file.from !== file.to && (
          <span className={viewStyles['file-block-identifier-compact']}>← {file.from}</span>
        )}
      </Button>
      {open && (split ? <SplitDiff patch={file.patch} /> : <UnifiedDiff patch={file.patch} />)}
    </div>
  )
}

function SplitDiff({ patch }: { patch: string }) {
  const lines = useMemo(() => parsePatch(patch), [patch])
  if (!lines.length) return <div className={viewStyles['split-diff-detail']}>No textual diff.</div>
  // Pair up del/add lines into rows; bare ctx lines occupy both columns.
  type Cell = { text: string; kind: DLine['kind']; num?: number }
  const rows: { left?: Cell; right?: Cell }[] = []
  let i = 0
  while (i < lines.length) {
    const l = lines[i]
    if (l.kind === 'hunk' || l.kind === 'meta') {
      rows.push({ left: { text: l.text, kind: l.kind }, right: { text: l.text, kind: l.kind } })
      i++; continue
    }
    if (l.kind === 'ctx') {
      rows.push({ left: { text: l.text, kind: 'ctx', num: l.oldLine }, right: { text: l.text, kind: 'ctx', num: l.newLine } })
      i++; continue
    }
    if (l.kind === 'del') {
      // Look ahead: pair up consecutive dels with following adds.
      const dels: DLine[] = []
      while (i < lines.length && lines[i].kind === 'del') { dels.push(lines[i]); i++ }
      const adds: DLine[] = []
      while (i < lines.length && lines[i].kind === 'add') { adds.push(lines[i]); i++ }
      const max = Math.max(dels.length, adds.length)
      for (let j = 0; j < max; j++) {
        const d = dels[j]
        const a = adds[j]
        rows.push({
          left: d ? { text: d.text, kind: 'del', num: d.oldLine } : undefined,
          right: a ? { text: a.text, kind: 'add', num: a.newLine } : undefined,
        })
      }
      continue
    }
    if (l.kind === 'add') {
      rows.push({ right: { text: l.text, kind: 'add', num: l.newLine } })
      i++; continue
    }
  }
  return (
    <div className={viewStyles['split-diff-detail-horizontal']}>
      <table className={viewStyles['split-diff-table']}>
        <colgroup>
          <col className={viewStyles['split-diff-col']} />
          <col />
          <col className={viewStyles['split-diff-col']} />
          <col />
        </colgroup>
        <tbody>
          {rows.map((r, idx) => (
            <tr key={idx}>
              <td className={`${viewStyles['split-diff-cell']} ` + bgFor(r.left?.kind)}>{r.left?.num ?? ''}</td>
              <td className={`${viewStyles['split-diff-cell-2']} ` + bgFor(r.left?.kind)}>
                {r.left?.text || ''}
              </td>
              <td className={`${viewStyles['split-diff-cell']} ` + bgFor(r.right?.kind)}>{r.right?.num ?? ''}</td>
              <td className={`${viewStyles['split-diff-cell-2']} ` + bgFor(r.right?.kind)}>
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
    case 'add': return viewStyles['bg-for-add']
    case 'del': return viewStyles['bg-for-del']
    case 'hunk': return viewStyles['bg-for-hunk']
    case 'meta': return viewStyles['bg-for-meta']
    default: return viewStyles['bg-for-default']
  }
}

function UnifiedDiff({ patch }: { patch: string }) {
  const lines = useMemo(() => parsePatch(patch), [patch])
  if (!lines.length) {
    return <div className={viewStyles['split-diff-detail']}>No textual diff (binary or empty).</div>
  }
  return (
    <div className={viewStyles['split-diff-detail-horizontal']}>
      {lines.map((l, i) => (
        <div
          key={i}
          className={
            `${viewStyles['unified-diff-content']} ` +
            (l.kind === 'add'
              ? viewStyles['bg-for-add']
              : l.kind === 'del'
                ? viewStyles['bg-for-del']
                : l.kind === 'hunk'
                  ? viewStyles['bg-for-hunk']
                  : l.kind === 'meta'
                    ? viewStyles['bg-for-meta']
                    : viewStyles['bg-for-default'])
          }
        >
          <span className={viewStyles['unified-diff-caption']}>
            {l.oldLine ?? ''}
          </span>
          <span className={viewStyles['unified-diff-caption']}>
            {l.newLine ?? ''}
          </span>
          <span className={viewStyles['unified-diff-caption-muted']}>
            {l.kind === 'add' ? '+' : l.kind === 'del' ? '-' : ' '}
          </span>
          <span className={viewStyles['unified-diff-detail']}>{l.text}</span>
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
  let inHunk = false
  for (const raw of patch.split('\n')) {
    // File-header lines (diff --git, index, mode, ---/+++) precede the first
    // @@; the file header row already shows the path, so drop them.
    if (raw.startsWith('diff --git')) inHunk = false
    if (!inHunk && !raw.startsWith('@@')) continue
    // A bare empty string is the patch's trailing newline; blank context
    // lines carry a leading space.
    if (raw === '') continue
    if (raw.startsWith('@@')) {
      inHunk = true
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
      return { label: 'added', className: viewStyles['action-badge-added'] }
    case 'deleted':
      return { label: 'deleted', className: viewStyles['action-badge-deleted'] }
    case 'renamed':
      return { label: 'renamed', className: viewStyles['action-badge-renamed'] }
    default:
      return { label: 'modified', className: viewStyles['action-badge-modified'] }
  }
}
