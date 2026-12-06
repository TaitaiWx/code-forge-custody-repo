import { FormEvent, useEffect, useState } from 'react'
import { Orgs, type OrgStorageUsage, type OrgUsageHistory, type OrgUsageStatement } from '../api'
import { useT } from '../i18n'

function formatStorage(bytes: number): string {
  let scaled = bytes
  let index = 0
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  while (scaled >= 1024 && index < units.length - 1) {
    scaled /= 1024
    index++
  }
  return `${scaled.toLocaleString(undefined, { maximumFractionDigits: 1 })} ${units[index]}`
}

export function OrgStoragePanel({ name, editable }: { name: string; editable: boolean }) {
  const t = useT()
  const [usage, setUsage] = useState<OrgStorageUsage | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(true)
  const [version, setVersion] = useState(0)
  const refresh = () => setVersion((current) => current + 1)

  useEffect(() => {
    let active = true
    setBusy(true)
    setError('')
    Orgs.storageUsage(name).then((result) => {
      if (active) setUsage(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    }).finally(() => {
      if (active) setBusy(false)
    })
    return () => { active = false }
  }, [name, version])

  async function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const quota = Number(new FormData(e.currentTarget).get('quota_bytes'))
    setBusy(true)
    setError('')
    try {
      await Orgs.setStorageQuota(name, quota)
      refresh()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      setBusy(false)
    }
  }

  const breakdown = usage ? [
    ['Git', usage.git_bytes],
    ['Git LFS', usage.lfs_bytes],
    [t('org.storage_releases'), usage.release_bytes],
    [t('org.storage_artifacts'), usage.artifact_bytes],
    [t('org.storage_cache'), usage.cache_bytes],
    [t('org.storage_packages'), usage.package_bytes],
    [t('org.storage_reserved'), usage.reserved_bytes],
  ] as const : []

  return (
    <section aria-label={t('org.storage_title')} className="panel space-y-3 p-4">
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-sm font-medium text-fg">{t('org.storage_title')}</h2>
        <button type="button" className="btn-ghost text-xs" disabled={busy} onClick={refresh}>{t('common.refresh')}</button>
      </div>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {busy && !usage && <p role="status" className="text-sm text-fg-subtle">{t('common.loading')}</p>}
      {usage && (
        <>
          <p className="text-sm text-fg">{t('org.storage_used', {
            used: formatStorage(usage.used_bytes),
            limit: usage.quota_bytes ? formatStorage(usage.quota_bytes) : t('org.storage_unlimited'),
          })}</p>
          <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4 text-sm">
            {breakdown.map(([label, amount]) => (
              <div key={label}><dt className="text-fg-muted">{label}</dt><dd>{formatStorage(amount)}</dd></div>
            ))}
          </dl>
          {editable && (
            <form key={usage.quota_bytes} onSubmit={save} className="flex flex-wrap items-end gap-3">
              <label className="space-y-1">
                <span className="label">{t('org.storage_quota')}</span>
                <input className="input" type="number" min={0} max={Number.MAX_SAFE_INTEGER} name="quota_bytes" defaultValue={usage.quota_bytes} required disabled={busy} />
              </label>
              <button className="btn-primary" type="submit" disabled={busy}>{t('common.save')}</button>
            </form>
          )}
        </>
      )}
      <OrgUsageHistoryPanel name={name} version={version} />
      <MonthlyUsagePanel name={name} editable={editable} version={version} />
    </section>
  )
}

function MonthlyUsagePanel({ name, editable, version }: { name: string; editable: boolean; version: number }) {
  const t = useT()
  const currentMonth = new Date().toISOString().slice(0, 7)
  const [month, setMonth] = useState(currentMonth)
  const [statement, setStatement] = useState<OrgUsageStatement | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    setStatement(null)
    setError('')
    Orgs.monthlyUsage(name, month).then((result) => {
      if (active) setStatement(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    })
    return () => { active = false }
  }, [name, month, version])

  async function finalize() {
    if (!statement || statement.month !== month || !window.confirm(t('org.usage_statement_confirm'))) return
    setSaving(true)
    setError('')
    try {
      setStatement(await Orgs.finalizeMonthlyUsage(name, month))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setSaving(false)
    }
  }

  const shown = statement?.month === month ? statement : null
  const minutes = (ms: string) => (Number(ms) / 60_000).toLocaleString(undefined, { maximumFractionDigits: 2 })
  return (
    <section aria-label={t('org.usage_statement')} className="space-y-2 pt-2">
      <h3 className="text-sm font-medium">{t('org.usage_statement')}</h3>
      <label className="flex max-w-fit items-center gap-2 text-xs">
        <span>{t('org.usage_month')}</span>
        <input type="month" className="input text-xs" value={month} max={currentMonth} disabled={saving}
          onChange={(event) => { if (event.target.value) setMonth(event.target.value) }} />
      </label>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {!shown && !error && <p role="status" className="text-xs text-fg-muted">{t('common.loading')}</p>}
      {shown && (
        <>
          <p className="text-xs text-fg-muted">{shown.finalized_at
            ? t('org.usage_statement_saved', { time: new Date(shown.finalized_at).toLocaleString() })
            : t('org.usage_statement_preview')}</p>
          <dl className="grid grid-cols-2 gap-3 text-xs sm:grid-cols-3">
            <div><dt>{t('org.usage_storage_byte_days')}</dt><dd>{BigInt(shown.storage_byte_days).toLocaleString()}</dd></div>
            <div><dt>{t('org.usage_storage_days')}</dt><dd>{shown.storage_sample_days}</dd></div>
            <div><dt>{t('org.usage_ci_days')}</dt><dd>{shown.ci_covered_days}</dd></div>
            <div><dt>{t('org.usage_local')}</dt><dd>{minutes(shown.ci_local_run_ms)}</dd></div>
            <div><dt>{t('org.usage_runner')}</dt><dd>{minutes(shown.ci_runner_run_ms)}</dd></div>
            <div><dt>{t('org.usage_open_attempts')}</dt><dd>{shown.open_ci_attempts}</dd></div>
          </dl>
          <div className="flex flex-wrap gap-2">
            <a className="btn-ghost text-xs" download={`forged-usage-${month}.json`}
              href={`/api/orgs/${encodeURIComponent(name)}/usage/monthly/${encodeURIComponent(month)}`}>{t('org.usage_statement_export')}</a>
            {editable && shown.period_closed && shown.ci_covered_days > 0 && !shown.open_ci_attempts && !shown.finalized_at &&
              <button type="button" className="btn-ghost text-xs" disabled={saving} onClick={finalize}>{t('org.usage_statement_finalize')}</button>}
          </div>
        </>
      )}
    </section>
  )
}

function OrgUsageHistoryPanel({ name, version }: { name: string; version: number }) {
  const t = useT()
  const [history, setHistory] = useState<OrgUsageHistory | null>(null)
  const [error, setError] = useState('')
  const [range, setRange] = useState<{ from: string; until: string }>()

  const shiftDate = (value: string, days: number) => {
    const date = new Date(value + 'T00:00:00Z')
    date.setUTCDate(date.getUTCDate() + days)
    return date.toISOString().slice(0, 10)
  }

  useEffect(() => {
    let active = true
    setError('')
    Orgs.usageHistory(name, range).then((result) => {
      if (active) setHistory(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    })
    return () => { active = false }
  }, [name, range, version])

  const days = history?.days.filter((day) => day.storage || day.ci).reverse() ?? []
  const download = history && new URLSearchParams({ format: 'csv', from: history.from, until: history.until })
  const minutes = (ms: number) => (ms / 60_000).toLocaleString(undefined, { maximumFractionDigits: 2 })

  function changeRange(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const values = new FormData(e.currentTarget)
    const from = String(values.get('from'))
    const through = String(values.get('through'))
    setRange({ from, until: shiftDate(through, 1) })
  }

  return (
    <section aria-label={t('org.usage_history')} className="space-y-2 pt-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{t('org.usage_history')}</h3>
        {download && <a className="btn-ghost text-xs" href={`/api/orgs/${encodeURIComponent(name)}/usage?${download}`}>{t('org.usage_export')}</a>}
      </div>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {!history && !error && <p role="status" className="text-xs text-fg-muted">{t('common.loading')}</p>}
      {history && (
        <>
          <form key={history.from + history.until} onSubmit={changeRange} className="flex flex-wrap items-end gap-2">
            <label className="space-y-1">
              <span className="label">{t('org.usage_from')}</span>
              <input name="from" type="date" defaultValue={history.from} required className="input text-xs" />
            </label>
            <label className="space-y-1">
              <span className="label">{t('org.usage_through')}</span>
              <input name="through" type="date" defaultValue={shiftDate(history.until, -1)} required className="input text-xs" />
            </label>
            <button className="btn-ghost text-xs">{t('org.usage_apply')}</button>
          </form>
          <p className="text-xs text-fg-muted">{t('org.usage_tracked_since', { time: new Date(history.tracked_since).toLocaleString() })}</p>
          {days.length > 0 && (
            <div className="max-h-80 overflow-auto">
              <table className="w-full text-left text-xs">
                <thead className="sticky top-0 bg-bg-subtle text-fg-muted">
                  <tr>
                    <th scope="col" className="p-2">{t('org.usage_date')}</th>
                    <th scope="col" className="p-2">{t('org.usage_storage')}</th>
                    <th scope="col" className="p-2">{t('org.usage_local')}</th>
                    <th scope="col" className="p-2">{t('org.usage_runner')}</th>
                    <th scope="col" className="p-2">{t('org.usage_finished')}</th>
                  </tr>
                </thead>
                <tbody>
                  {days.map(({ date, storage, ci }) => (
                    <tr key={date} className="odd:bg-bg-subtle">
                      <th scope="row" className="p-2 font-medium tabular-nums">{date}</th>
                      <td className="p-2">{storage ? formatStorage(storage.used_bytes) : '—'}</td>
                      <td className="p-2 tabular-nums">{ci ? minutes(ci.local_run_ms) : '—'}</td>
                      <td className="p-2 tabular-nums">{ci ? minutes(ci.runner_run_ms) : '—'}</td>
                      <td className="p-2 tabular-nums">{ci?.attempts_finished ?? '—'}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
    </section>
  )
}
