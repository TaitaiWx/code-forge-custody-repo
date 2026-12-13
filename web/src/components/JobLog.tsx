import { Alert, Button, IconButton, Input, Switch } from 'minerva-design'
import { memo, useEffect, useMemo, useRef, useState } from 'react'
import { Pipelines, type LogLine } from '../api'
import { useT } from '../i18n'
import { Icon } from './Icon'
import { createLogMatcher, parseLogText } from './jobLogText'
import { toast } from './Toast'
import styles from './JobLog.module.css'

type LogStyle = ReturnType<typeof parseLogText>['style']
type DisplayLine = Omit<LogLine, 'line'> & Omit<ReturnType<typeof parseLogText>, 'style'> & { cost: number }
type LogBuffer = { lines: DisplayLine[]; cost: number; truncated: boolean }
type Match = { seq: number; offset: number }

const logClock = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })
const emptyLog: LogBuffer = { lines: [], cost: 0, truncated: false }
const maxVisibleLines = 5_000
const maxVisibleCost = 1024 * 1024

function appendLogLines(current: LogBuffer, batch: DisplayLine[]): LogBuffer {
  const lines = current.lines.concat(batch)
  let cost = current.cost + batch.reduce((total, line) => total + line.cost, 0)
  let start = 0
  while (lines.length - start > maxVisibleLines || (lines.length - start > 1 && cost > maxVisibleCost)) {
    cost -= lines[start++].cost
  }
  return { lines: start ? lines.slice(start) : lines, cost, truncated: current.truncated || start > 0 }
}

const LogRow = memo(function LogRow({ line, matching, activeOffset, matchLength }: {
  line: DisplayLine; matching: boolean; activeOffset: number | undefined; matchLength: number
}) {
  const time = Date.parse(line.timestamp)

  function renderText(start: number, end: number) {
    if (activeOffset === undefined) return line.text.slice(start, end)
    const matchStart = Math.max(start, activeOffset)
    const matchEnd = Math.min(end, activeOffset + matchLength)
    if (matchStart >= matchEnd) return line.text.slice(start, end)
    return <>{line.text.slice(start, matchStart)}<mark>{line.text.slice(matchStart, matchEnd)}</mark>{line.text.slice(matchEnd, end)}</>
  }

  return <span className={styles.logLine} data-stream={line.stream} data-matching={matching || undefined}>
    <span aria-hidden="true" className={styles.lineNumber}>{line.seq + 1}</span>
    <time className={styles.lineTime} dateTime={line.timestamp} title={line.timestamp}>
      {Number.isFinite(time) ? logClock.format(time) : ''}
    </time>
    <span className={styles.lineText}>{line.runs ? line.runs.map(({ start, style }, index, runs) => (
      <span key={start} style={{
        color: style.inverse ? style.backgroundColor ?? 'var(--forge-console-surface)' : style.color,
        backgroundColor: style.inverse ? style.color ?? 'var(--log-default-color)' : style.backgroundColor,
        fontWeight: style.fontWeight,
        fontStyle: style.fontStyle,
        textDecorationLine: [style.underline && 'underline', style.strikethrough && 'line-through'].filter(Boolean).join(' ') || undefined,
      }}>{renderText(start, runs[index + 1]?.start ?? line.text.length)}</span>
    )) : renderText(0, line.text.length)}</span>
  </span>
})

export default function JobLog({ owner, name, jobID }: { owner: string; name: string; jobID: number }) {
  const t = useT()
  const consoleRef = useRef<HTMLDivElement>(null)
  const consoleID = 'job-log-' + jobID
  const [connection, setConnection] = useState<'open' | 'closed' | 'error'>('open')
  const [attempt, setAttempt] = useState(0)
  const [log, setLog] = useState(emptyLog)
  const [autoScroll, setAutoScroll] = useState(true)
  const [copying, setCopying] = useState(false)
  const [query, setQuery] = useState('')
  const [selection, setSelection] = useState<Match | null>(null)

  useEffect(() => {
    setLog(emptyLog)
    setConnection('open')
    const source = new EventSource(Pipelines.jobLogStreamURL(owner, name, jobID), { withCredentials: true })
    const streamStyles = new Map<LogLine['stream'], LogStyle>()
    let pending: DisplayLine[] = []
    let timer: ReturnType<typeof setTimeout> | undefined
    let lastSequence = -1

    function flush() {
      clearTimeout(timer)
      timer = undefined
      if (!pending.length) return
      const batch = pending
      pending = []
      setLog(current => appendLogLines(current, batch))
    }

    source.onopen = () => setConnection('open')
    source.onmessage = (event) => {
      try {
        const { seq, timestamp, stream, line } = JSON.parse(event.data) as LogLine
        if (seq <= lastSequence) return
        const { text, runs, style } = parseLogText(line, streamStyles.get(stream))
        lastSequence = seq
        streamStyles.set(stream, style)
        // Styled runs require additional DOM elements, even when the visible text is short.
        pending.push({ seq, timestamp, stream, text, runs, cost: line.length + (runs?.length ?? 0) * 32 })
        if (pending.length >= 128) flush()
        else timer ??= setTimeout(flush, 40)
      } catch {}
    }
    source.addEventListener('end', () => {
      flush()
      setConnection('closed')
      source.close()
    })
    source.onerror = () => {
      flush()
      setConnection('error')
    }
    return () => { clearTimeout(timer); source.close() }
  }, [owner, name, jobID, attempt])

  const [searchAttempt, setSearchAttempt] = useState(0)
  const [cursor, setCursor] = useState(0)
  const [history, setHistory] = useState<{ lines: DisplayLine[]; next: number | null }>()
  const [searchError, setSearchError] = useState(false)
  const fullSearch = log.truncated && !!query
  useEffect(() => {
    setHistory(undefined)
    setSearchError(false)
    if (!fullSearch) return
    const controller = new AbortController()
    const timer = setTimeout(async () => {
      try {
        let from = cursor
        while (!controller.signal.aborted) {
          const page = await Pipelines.searchLogs(owner, name, jobID, query, from, controller.signal)
          if (controller.signal.aborted) return
          if (page.lines.length || page.next === null) {
            setHistory({ lines: page.lines.map(line => ({ ...line, text: line.line, runs: undefined, cost: line.line.length })), next: page.next })
            return
          }
          from = page.next
        }
      } catch {
        if (!controller.signal.aborted) setSearchError(true)
      }
    }, 250)
    return () => { clearTimeout(timer); controller.abort() }
  }, [owner, name, jobID, query, cursor, fullSearch, connection, attempt, searchAttempt])
  const displayed = fullSearch ? history?.lines ?? emptyLog.lines : log.lines
  const matchLine = useMemo(() => createLogMatcher(query), [query])
  const search = useMemo(() => {
    const byLine = new Map<number, { offsets: ReturnType<typeof matchLine>; before: number }>()
    let count = 0
    if (query) for (const line of displayed) {
      const offsets = matchLine(line)
      if (!offsets.length) continue
      byLine.set(line.seq, { offsets, before: count })
      count += offsets.length
    }
    return { byLine, count }
  }, [displayed, matchLine, query])

  function matchAt(index: number): Match | undefined {
    for (const [seq, { offsets, before }] of search.byLine) {
      if (index < before + offsets.length) return { seq, offset: offsets[index - before] }
    }
  }

  const selectedLine = selection ? search.byLine.get(selection.seq) : undefined
  const selectedOffset = selection && selectedLine ? selectedLine.offsets.indexOf(selection.offset) : -1
  const currentIndex = selectedLine && selectedOffset >= 0 ? selectedLine.before + selectedOffset : 0
  const currentMatch = selectedOffset >= 0 ? selection : matchAt(0)
  const activeSeq = currentMatch?.seq
  const activeOffset = currentMatch?.offset

  useEffect(() => {
    const console = consoleRef.current
    if (autoScroll && console) console.scrollTop = console.scrollHeight
  }, [log.lines, autoScroll])

  useEffect(() => {
    const console = consoleRef.current
    const match = console?.querySelector('mark')?.getClientRects()[0]
    if (autoScroll || !console || !match) return
    const top = console.getBoundingClientRect().top + console.clientTop
    if (match.top < top || match.bottom > top + console.clientHeight) {
      console.scrollTop += match.top - top - (console.clientHeight - match.height) / 2
    }
  }, [query, selection, activeSeq, activeOffset, autoScroll])

  function updateQuery(value: string) {
    setCursor(0)
    setQuery(value)
    setSelection(null)
    if (value) setAutoScroll(false)
  }

  function goToMatch(direction: number) {
    if (!search.count) return
    const next = (currentIndex + direction + search.count) % search.count
    setSelection(matchAt(next) ?? null)
    setAutoScroll(false)
  }

  async function copyLog() {
    setCopying(true)
    try {
      if (log.truncated) {
        const text = Pipelines.logText(owner, name, jobID)
        if (typeof ClipboardItem !== 'undefined' && navigator.clipboard.write) {
          await navigator.clipboard.write([new ClipboardItem({ 'text/plain': text })])
        } else await navigator.clipboard.writeText(await (await text).text())
      } else await navigator.clipboard.writeText(log.lines.map(line => line.text).join('\n'))
      toast.success(t('common.copied'))
    } catch {
      toast.error(t('work.copyFailed'))
    } finally {
      setCopying(false)
    }
  }

  const scopeID = log.truncated ? consoleID + '-scope' : undefined
  return (
    <section className={styles.terminal} aria-label={t('work.log')}>
      <header className={styles.terminalBar}>
        <div className={styles.logTitle}><h4><Icon name="terminal" size={16} />{t('work.log')}</h4>
          <span className={styles.logCount}>{t('work.logLines', { count: log.lines.length })}</span>
        </div>
        <div className={styles.logActions}>
          <Switch checked={autoScroll} onChange={setAutoScroll} size="small" label={t('work.followLogs')} />
          <IconButton size="small" label={t(log.truncated ? 'work.copyLog' : 'common.copy')} loading={copying} disabled={!log.lines.length}
            icon={<Icon name="copy" size={15} />} onClick={copyLog} />
        </div>
        <div className={styles.logSearch} role="search" aria-label={t('work.searchLogs')}>
          <Input className={styles.searchInput} size="small" type="search" maxLength={128} value={query} onChange={event => updateQuery(event.target.value)}
            aria-label={t('work.searchLogs')} aria-controls={consoleID} aria-describedby={scopeID} placeholder={t('work.searchLogs')}
            prefix={<Icon name="search" size={15} />} onKeyDown={event => {
              if (event.nativeEvent.isComposing) return
              if (event.key === 'Enter') {
                event.preventDefault()
                goToMatch(event.shiftKey ? -1 : 1)
              } else if (event.key === 'Escape' && query) {
                event.preventDefault()
                updateQuery('')
              }
            }} />
          <div className={styles.matchActions}>
            <IconButton size="small" label={t('work.previousLogMatch')} aria-controls={consoleID} disabled={!search.count}
              icon={<Icon name="chevronDown" size={15} className={styles.previousIcon} />} onClick={() => goToMatch(-1)} />
            <IconButton size="small" label={t('work.nextLogMatch')} aria-controls={consoleID} disabled={!search.count}
              icon={<Icon name="chevronDown" size={15} />} onClick={() => goToMatch(1)} />
          </div>
          <span role="status" className={styles.matchStatus}>{fullSearch && !history ? (searchError ? t('common.failed') : t('common.loading')) : query && (search.count
            ? t('work.logMatches', { current: currentIndex + 1, total: search.count }) : t('work.noLogMatches'))}</span>
        </div>
        {fullSearch && <>
          {cursor > 0 && <Button variant="ghost" size="small" onClick={() => { setSelection(null); setCursor(0) }}>{t('work.firstMatches')}</Button>}
          {history?.next != null && <Button variant="ghost" size="small" onClick={() => { setSelection(null); setCursor(history.next ?? 0) }}>{t('work.moreMatches')}</Button>}
          <Button variant="ghost" size="small" onClick={() => setSearchAttempt(value => value + 1)}>{t('common.refresh')}</Button>
        </>}
        {scopeID && <p id={scopeID} className={styles.logScope}>{t('work.logSearchScope')}</p>}
      </header>
      {connection === 'error' && <Alert variant="subtle" color="warning" size="small">{t('work.logLost')}
        <Button size="small" variant="ghost" onClick={() => setAttempt(value => value + 1)}>{t('common.refresh')}</Button></Alert>}
      <div ref={consoleRef} id={consoleID} className={styles.console} tabIndex={0} aria-label={t('work.log')}>
        <pre>{displayed.map(line => <LogRow key={line.seq} line={line} matching={search.byLine.has(line.seq)}
          activeOffset={line.seq === activeSeq ? activeOffset : undefined} matchLength={line.seq === activeSeq ? query.length : 0} />)}</pre>
        {log.lines.length === 0 && connection !== 'error' && <p>{t(connection === 'closed' ? 'work.noLogs' : 'work.waitingLogs')}</p>}
      </div>
    </section>
  )
}
