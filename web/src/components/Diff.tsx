import { Button, SegmentedControl } from 'minerva-design'
import { Fragment, useMemo, useState, type ReactNode } from 'react'
import type { FileDiff } from '../api'
import { useT } from '../i18n'
import { Icon } from './Icon'
import styles from './Diff.module.css'

const copy = {
  zh: {
    'diff.mode': '差异视图', 'diff.unified': '统一视图', 'diff.split': '并排视图',
    'diff.old': '修改前', 'diff.new': '修改后', 'diff.count': '{count} 个文件有变更',
    'diff.emptyPatch': '此文件没有可显示的文本差异。', 'diff.line.old': '在旧版第 {line} 行添加评论',
    'diff.line.new': '在新版第 {line} 行添加评论', 'diff.added': '新增', 'diff.deleted': '删除',
    'diff.modified': '修改', 'diff.renamed': '重命名',
  },
  en: {
    'diff.mode': 'Diff view', 'diff.unified': 'Unified', 'diff.split': 'Side-by-side',
    'diff.old': 'Before', 'diff.new': 'After', 'diff.count': 'Changed files · {count}',
    'diff.emptyPatch': 'No textual diff for this file.', 'diff.line.old': 'Comment on old line {line}',
    'diff.line.new': 'Comment on new line {line}', 'diff.added': 'Added', 'diff.deleted': 'Deleted',
    'diff.modified': 'Modified', 'diff.renamed': 'Renamed',
  },
}

export type DiffMode = 'unified' | 'split'
export type DiffSide = 'old' | 'new'

export function useDiffMode() {
  const [mode, setMode] = useState<DiffMode>(() => {
    try { return localStorage.getItem('forged_diff_mode') === 'split' ? 'split' : 'unified' }
    catch { return 'unified' }
  })
  function choose(value: DiffMode) {
    setMode(value)
    try { localStorage.setItem('forged_diff_mode', value) } catch { /* Storage is optional. */ }
  }
  return [mode, choose] as const
}

export function DiffToolbar({ count, mode, onChange, reviewable = false }: {
  count: number; mode: DiffMode; onChange: (mode: DiffMode) => void; reviewable?: boolean
}) {
  const t = useT(copy)
  return <div className={styles.toolbar}>
    <span className="supporting-caption">{t(reviewable ? 'work.diffHint' : 'diff.count', { count })}</span>
    <SegmentedControl<DiffMode> size="small" value={mode} onChange={onChange} aria-label={t('diff.mode')}
      options={[{ value: 'unified', label: t('diff.unified') }, { value: 'split', label: t('diff.split') }]} />
  </div>
}

export default function Diff({ files }: { files: FileDiff[] }) {
  const t = useT()
  const [mode, choose] = useDiffMode()
  if (!files?.length) return <p className="quiet-copy">{t('work.noChanges')}</p>
  return <div className={styles.files}>
    <DiffToolbar count={files.length} mode={mode} onChange={choose} />
    {files.map(file => <DiffFile key={file.to || file.from} file={file} mode={mode} />)}
  </div>
}

type PatchLine = {
  kind: 'ctx' | 'del' | 'add' | 'hunk' | 'meta'
  text: string
  old?: number
  new?: number
}

function parsePatch(patch: string): PatchLine[] {
  const lines: PatchLine[] = []
  let old = 0, next = 0, inHunk = false
  for (const raw of patch.split('\n')) {
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw)
    if (hunk) {
      old = Number(hunk[1])
      next = Number(hunk[2])
      inHunk = true
      lines.push({ kind: 'hunk', text: raw })
    } else if (raw.startsWith('diff --git')) {
      inHunk = false
    } else if (inHunk && raw) {
      switch (raw[0]) {
        case '+': lines.push({ kind: 'add', text: raw.slice(1), new: next++ }); break
        case '-': lines.push({ kind: 'del', text: raw.slice(1), old: old++ }); break
        case ' ': lines.push({ kind: 'ctx', text: raw.slice(1), old: old++, new: next++ }); break
        case '\\': lines.push({ kind: 'meta', text: raw }); break
      }
    }
  }
  return lines
}

type DiffRow = { left?: PatchLine; right?: PatchLine; note?: PatchLine }

function layoutRows(lines: PatchLine[], mode: DiffMode): DiffRow[] {
  const rows: DiffRow[] = []
  for (let i = 0; i < lines.length;) {
    const line = lines[i++]
    if (line.kind === 'hunk' || line.kind === 'meta') {
      rows.push({ note: line })
    } else if (mode === 'split' && line.kind === 'del') {
      const removed = [line], added: PatchLine[] = []
      while (lines[i]?.kind === 'del') removed.push(lines[i++])
      while (lines[i]?.kind === 'add') added.push(lines[i++])
      for (let j = 0; j < Math.max(removed.length, added.length); j++) {
        rows.push({ left: removed[j], right: added[j] })
      }
    } else {
      rows.push({ left: line.old === undefined ? undefined : line, right: line.new === undefined ? undefined : line })
    }
  }
  return rows
}

type ReviewLines = {
  onSelect?: (side: DiffSide, line: number) => void
  renderAnnotation?: (side: DiffSide, line: number) => ReactNode
}

export function DiffFile({ file, mode, onSelect, renderAnnotation, reviewCount }: {
  file: FileDiff; mode: DiffMode; reviewCount?: number
} & ReviewLines) {
  const t = useT(copy)
  const [open, setOpen] = useState(true)
  const lines = useMemo(() => parsePatch(file.patch), [file.patch])
  const rows = useMemo(() => layoutRows(lines, mode), [lines, mode])
  const split = mode === 'split'
  const path = file.to || file.from
  function gutter(side: DiffSide, line?: PatchLine) {
    const number = line?.[side]
    const label = number !== undefined && onSelect ? t('diff.line.' + side, { line: number }) : undefined
    return <td className={styles.number} data-kind={line?.kind}>{label && number !== undefined
      ? <Button type="button" variant="ghost" color="neutral" size="small" className={styles.lineButton}
        aria-label={label} title={label} onClick={() => onSelect?.(side, number)}>{number}</Button>
      : number}</td>
  }
  function code(side: DiffSide, line?: PatchLine) {
    const number = line?.[side]
    return <td className={styles.code} data-kind={line?.kind} onClick={onSelect && number !== undefined
      ? () => { if (!window.getSelection()?.toString()) onSelect(side, number) } : undefined}>
      {line && <><span aria-hidden="true" className={styles.marker}>{line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '}</span>{line.text}</>}
    </td>
  }
  return <section className={styles.file} aria-label={path}>
    <Button variant="ghost" color="neutral" size="small" aria-expanded={open} className={styles.fileHeader}
      startIcon={<Icon name={open ? 'chevronDown' : 'chevron'} size={14} />} onClick={() => setOpen(!open)}>
      <span className={styles.fileTitle}><code>{path}</code>
        {file.action === 'renamed' && file.from !== file.to && <small>← {file.from}</small>}
        <small>{t('diff.' + file.action)}</small>
        {!!reviewCount && <small>{t('issues.comment.submit')} · {reviewCount}</small>}
      </span>
    </Button>
    {open && (rows.length ? <div className={styles.scroll}>
      <table className={styles.table} data-mode={mode} aria-label={t('diff.' + mode) + ' · ' + path}>
        <colgroup><col className={styles.gutter} />{split && <col />}<col className={styles.gutter} /><col /></colgroup>
        {split && <thead><tr><th colSpan={2}>{t('diff.old')}</th><th colSpan={2}>{t('diff.new')}</th></tr></thead>}
        <tbody>{rows.map(({ left, right, note }, i) => {
          const oldAnnotation = left?.old === undefined ? null : renderAnnotation?.('old', left.old)
          const newAnnotation = right?.new === undefined ? null : renderAnnotation?.('new', right.new)
          return <Fragment key={i}>
            {note ? <tr><td colSpan={split ? 4 : 3} className={styles.note} data-kind={note.kind}>{note.text}</td></tr>
              : <tr>
                {gutter('old', left)}
                {split && code('old', left)}
                {gutter('new', right)}
                {right || split ? code('new', right) : code('old', left)}
              </tr>}
            {(oldAnnotation || newAnnotation) && (split ? <tr className={styles.annotations}>
              <td colSpan={2}>{oldAnnotation}</td><td colSpan={2}>{newAnnotation}</td>
            </tr> : <tr className={styles.annotations}><td colSpan={3}>{oldAnnotation}{newAnnotation}</td></tr>)}
          </Fragment>
        })}</tbody>
      </table>
    </div> : <p className={styles.empty}>{t('diff.emptyPatch')}</p>)}
  </section>
}
