import { FormEvent, useEffect, useState } from 'react'
import { ApiError, SecretProtection, secretProtectionModes, type SecretFinding, type SecretHistoryScan, type SecretProtectionMode, type SecretProtectionPolicy, type SecretScanEvent } from '../api'
import { useT } from '../i18n'
import RelativeTime from './RelativeTime'

export default function SecretProtectionSettings({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const [saved, setSaved] = useState<SecretProtectionPolicy | null>(null)
  const [mode, setMode] = useState<SecretProtectionMode>('disabled')
  const [events, setEvents] = useState<SecretScanEvent[]>([])
  const [result, setResult] = useState<SecretHistoryScan | null>(null)
  const [running, setRunning] = useState<'save' | 'scan' | null>(null)
  const [loadingFindings, setLoadingFindings] = useState(false)
  const [error, setError] = useState('')
  const scanActive = result?.status === 'queued' || result?.status === 'running'
  const refreshScan = scanActive || result?.cleanup_pending === true

  useEffect(() => {
    let ignore = false
    setSaved(null)
    setError('')
    setEvents([])
    setResult(null)
    Promise.all([SecretProtection.get(owner, name), SecretProtection.history(owner, name)]).then(([settings, history]) => {
      if (ignore) return
      setSaved(settings)
      setMode(settings.mode)
      setEvents(settings.events)
      setResult(history)
    }).catch((err: unknown) => {
      if (!ignore) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { ignore = true }
  }, [owner, name, t])

  useEffect(() => {
    if (!refreshScan) return
    let canceled = false
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const next = await SecretProtection.history(owner, name)
        if (canceled) return
        if (next?.status === 'queued' || next?.status === 'running' || next?.cleanup_pending) {
          setResult((current) => keepHistoryPages(current, next))
          timer = setTimeout(poll, 1000)
          return
        }
        const settings = await SecretProtection.get(owner, name).catch(() => null)
        if (canceled) return
        if (settings) setEvents(settings.events)
        setResult((current) => keepHistoryPages(current, next))
      } catch (err) {
        if (canceled) return
        if (err instanceof ApiError && [401, 403, 404].includes(err.status)) {
          setError(err.message)
          setResult(null)
        } else {
          timer = setTimeout(poll, 3000)
        }
      }
    }
    timer = setTimeout(poll, 1000)
    return () => { canceled = true; clearTimeout(timer) }
  }, [owner, name, refreshScan])

  async function save(e: FormEvent) {
    e.preventDefault()
    setRunning('save')
    setError('')
    try {
      const settings = await SecretProtection.set(owner, name, mode)
      setSaved(settings)
      setMode(settings.mode)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setRunning(null)
    }
  }

  async function scan() {
    setRunning('scan')
    setError('')
    try {
      setResult(await SecretProtection.scan(owner, name))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setRunning(null)
    }
  }

  async function loadMore() {
    if (!result?.next_after) return
    setLoadingFindings(true)
    setError('')
    try {
      const next = await SecretProtection.history(owner, name, { generation: result.generation, after: result.next_after })
      if (next) {
        setResult((current) => current?.generation === next.generation
          ? { ...current, next_after: next.next_after, findings: [...current.findings, ...next.findings] } : current)
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setLoadingFindings(false)
    }
  }

  return (
    <section className="space-y-4" aria-label={t('secret_protection.title')}>
      <h2 className="text-lg font-semibold">{t('secret_protection.title')}</h2>
      <p className="text-sm text-fg-muted">{t('secret_protection.description')}</p>
      {error && <p className="text-sm text-red-400" role="alert">{error}</p>}
      {saved !== null && (
        <>
          <SecretProtectionStatus policy={saved} />
          <form className="panel flex flex-wrap items-end gap-3 p-5" onSubmit={save}>
            <label className="min-w-40">
              <span className="label">{t('secret_protection.mode')}</span>
              <select className="input" value={mode} onChange={(e) => setMode(e.target.value as SecretProtectionMode)}>
                {secretProtectionModes.map((value) => <option key={value} value={value}>{t(`secret_protection.mode.${value}`)}</option>)}
              </select>
            </label>
            <button type="submit" className="btn-primary" disabled={running !== null || saved.mode === mode}>{t('common.save')}</button>
            <button type="button" className="btn-secondary ml-auto" onClick={scan} disabled={running !== null || refreshScan || loadingFindings}>
              {t(running === 'scan' || scanActive ? 'secret_protection.scanning' : 'secret_protection.scan')}
            </button>
          </form>
          {result && (
            <div className="panel space-y-2 p-4 text-sm">
              <p role="status">
                {result.status === 'running'
                  ? t('secret_protection.progress', { checked: result.checked_objects, total: result.total_objects })
                  : t(`secret_protection.history.${result.status}`, { count: result.finding_count })}
              </p>
              {result.reason === 'shallow_history' && <p className="text-fg-muted">{t('secret_protection.reason.shallow_history')}</p>}
              {result.skipped_objects > 0 && <p className="text-fg-muted">
                {t('secret_protection.skipped', { count: result.skipped_objects })}
              </p>}
              <FindingList findings={result.findings} />
              {!scanActive && result.next_after && (
                <button type="button" className="btn-ghost" onClick={loadMore} disabled={loadingFindings}>
                  {t('secret_protection.more_findings')}
                </button>
              )}
            </div>
          )}
          {events.length > 0 && (
            <div className="panel p-4">
              <h3 className="mb-3 text-sm font-semibold">{t('secret_protection.activity')}</h3>
              <ul className="space-y-3 text-sm">
                {events.map((event) => (
                  <li key={event.id} className="rounded-lg border border-border-subtle px-3 py-2">
                    <div className="flex flex-wrap gap-x-3 gap-y-1">
                      <span className="font-medium">{t(`secret_protection.outcome.${event.outcome}`)}</span>
                      <span className="text-fg-muted">{t(`secret_protection.origin.${event.origin}`)}</span>
                      <span className="text-fg-muted">{event.actor}</span>
                      <span className="text-fg-subtle"><RelativeTime date={event.at} /></span>
                    </div>
                    {event.reason && <p className="text-fg-muted">{t(`secret_protection.reason.${event.reason}`)}</p>}
                    <FindingList findings={event.findings} />
                  </li>
                ))}
              </ul>
            </div>
          )}
        </>
      )}
    </section>
  )
}

function keepHistoryPages(current: SecretHistoryScan | null, next: SecretHistoryScan | null) {
  if (next && current?.generation === next.generation && current.findings.length > next.findings.length) {
    return { ...next, findings: current.findings, next_after: current.next_after }
  }
  return next
}

export function SecretProtectionStatus({ policy }: { policy: SecretProtectionPolicy }) {
  const t = useT()
  return (
    <div className="flex flex-wrap gap-x-5 gap-y-1 text-sm text-fg-muted">
      <p>{t('secret_protection.effective', { mode: t(`secret_protection.mode.${policy.effective_mode}`) })}</p>
      {policy.inherited_minimum !== 'disabled' &&
        <p>{t('secret_protection.inherited', { mode: t(`secret_protection.mode.${policy.inherited_minimum}`) })}</p>}
    </div>
  )
}

function FindingList({ findings }: { findings: SecretFinding[] | null }) {
  const t = useT()
  if (!findings?.length) return null
  return (
    <ul className="space-y-1 text-xs text-fg-muted">
      {findings.map((finding) => (
        <li key={`${finding.rule}-${finding.object ?? finding.kind}-${finding.line}`} className="flex flex-wrap gap-2">
          <span className="font-mono">{finding.rule}</span>
          <span>{t(`secret_protection.object.${finding.kind}`)}</span>
          {finding.object && <code title={finding.object}>{finding.object.slice(0, 12)}</code>}
          <span>{t('secret_protection.line', { line: finding.line })}</span>
        </li>
      ))}
    </ul>
  )
}
