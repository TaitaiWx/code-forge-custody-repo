import { Button, Card, Input, TextLink } from 'minerva-design'
import { confirm } from '../components/Confirm'
import { FormEvent, useEffect, useState } from 'react'
import { Orgs, type OrgStorageUsage, type OrgUsageHistory, type OrgUsageStatement } from '../api'
import { useT } from '../i18n'
import viewStyles from './OrgStorage.module.css'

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
    <Card as="section" padding="none" aria-label={t('org.storage_title')} className={viewStyles['org-storage-panel-storage-title-section']}>
      <div className={viewStyles['org-storage-panel-toolbar']}>
        <h2 className={viewStyles['org-storage-panel-subheading']}>{t('org.storage_title')}</h2>
        <Button variant="ghost" color="neutral" size="small" type="button" className={viewStyles['org-storage-panel-action']} disabled={busy} onClick={refresh}>{t('common.refresh')}</Button>
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {busy && !usage && <p role="status" className="quiet-copy">{t('common.loading')}</p>}
      {usage && (
        <>
          <p className={viewStyles['org-storage-panel-description']}>{t('org.storage_used', {
            used: formatStorage(usage.used_bytes),
            limit: usage.quota_bytes ? formatStorage(usage.quota_bytes) : t('org.storage_unlimited'),
          })}</p>
          <dl className={viewStyles['org-storage-panel-dl']}>
            {breakdown.map(([label, amount]) => (
              <div key={label}><dt className="muted-copy">{label}</dt><dd>{formatStorage(amount)}</dd></div>
            ))}
          </dl>
          {editable && (
            <form key={usage.quota_bytes} onSubmit={save} className={viewStyles['org-storage-panel-form']}>
              <label className={viewStyles['org-storage-panel-field-label']}>
                <span className="label">{t('org.storage_quota')}</span>
                <Input  type="number" min={0} max={Number.MAX_SAFE_INTEGER} name="quota_bytes" defaultValue={usage.quota_bytes} required disabled={busy} />
              </label>
              <Button variant="solid" size="small"  type="submit" disabled={busy}>{t('common.save')}</Button>
            </form>
          )}
        </>
      )}
      <OrgUsageHistoryPanel name={name} version={version} />
      <MonthlyUsagePanel name={name} editable={editable} version={version} />
    </Card>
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
    if (!statement || statement.month !== month || !(await confirm(t('org.usage_statement_confirm')))) return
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
    <section aria-label={t('org.usage_statement')} className={viewStyles['monthly-usage-panel-usage-statement-section']}>
      <h3 className={viewStyles['monthly-usage-panel-group-heading']}>{t('org.usage_statement')}</h3>
      <label className={viewStyles['monthly-usage-panel-field-label']}>
        <span>{t('org.usage_month')}</span>
        <Input type="month" className={viewStyles['org-storage-panel-action']} value={month} max={currentMonth} disabled={saving}
          onChange={(event) => { if (event.target.value) setMonth(event.target.value) }} />
      </label>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!shown && !error && <p role="status" className="supporting-caption">{t('common.loading')}</p>}
      {shown && (
        <>
          <p className="supporting-caption">{shown.finalized_at
            ? t('org.usage_statement_saved', { time: new Date(shown.finalized_at).toLocaleString() })
            : t('org.usage_statement_preview')}</p>
          <dl className={viewStyles['monthly-usage-panel-dl']}>
            <div><dt>{t('org.usage_storage_byte_days')}</dt><dd>{BigInt(shown.storage_byte_days).toLocaleString()}</dd></div>
            <div><dt>{t('org.usage_storage_days')}</dt><dd>{shown.storage_sample_days}</dd></div>
            <div><dt>{t('org.usage_ci_days')}</dt><dd>{shown.ci_covered_days}</dd></div>
            <div><dt>{t('org.usage_local')}</dt><dd>{minutes(shown.ci_local_run_ms)}</dd></div>
            <div><dt>{t('org.usage_runner')}</dt><dd>{minutes(shown.ci_runner_run_ms)}</dd></div>
            <div><dt>{t('org.usage_open_attempts')}</dt><dd>{shown.open_ci_attempts}</dd></div>
          </dl>
          <div className={viewStyles['monthly-usage-panel-row']}>
            <TextLink className={viewStyles['org-storage-panel-action']} download={`forged-usage-${month}.json`}
              href={`/api/orgs/${encodeURIComponent(name)}/usage/monthly/${encodeURIComponent(month)}`}>{t('org.usage_statement_export')}</TextLink>
            {editable && shown.period_closed && shown.ci_covered_days > 0 && !shown.open_ci_attempts && !shown.finalized_at &&
              <Button variant="ghost" color="neutral" size="small" type="button" className={viewStyles['org-storage-panel-action']} disabled={saving} onClick={finalize}>{t('org.usage_statement_finalize')}</Button>}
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
    <section aria-label={t('org.usage_history')} className={viewStyles['monthly-usage-panel-usage-statement-section']}>
      <div className={viewStyles['org-usage-history-panel-toolbar']}>
        <h3 className={viewStyles['monthly-usage-panel-group-heading']}>{t('org.usage_history')}</h3>
        {download && <TextLink className={viewStyles['org-storage-panel-action']} href={`/api/orgs/${encodeURIComponent(name)}/usage?${download}`}>{t('org.usage_export')}</TextLink>}
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!history && !error && <p role="status" className="supporting-caption">{t('common.loading')}</p>}
      {history && (
        <>
          <form key={history.from + history.until} onSubmit={changeRange} className={viewStyles['org-usage-history-panel-form']}>
            <label className={viewStyles['org-storage-panel-field-label']}>
              <span className="label">{t('org.usage_from')}</span>
              <Input name="from" type="date" defaultValue={history.from} required className={viewStyles['org-storage-panel-action']} />
            </label>
            <label className={viewStyles['org-storage-panel-field-label']}>
              <span className="label">{t('org.usage_through')}</span>
              <Input name="through" type="date" defaultValue={shiftDate(history.until, -1)} required className={viewStyles['org-storage-panel-action']} />
            </label>
            <Button type="submit" variant="ghost" color="neutral" size="small" className={viewStyles['org-storage-panel-action']}>{t('org.usage_apply')}</Button>
          </form>
          <p className="supporting-caption">{t('org.usage_tracked_since', { time: new Date(history.tracked_since).toLocaleString() })}</p>
          {days.length > 0 && (
            <div className={viewStyles['org-usage-history-panel-viewport']}>
              <table className={viewStyles['org-usage-history-panel-table']}>
                <thead className={viewStyles['org-usage-history-panel-thead']}>
                  <tr>
                    <th scope="col" className={viewStyles['org-usage-history-panel-column-heading']}>{t('org.usage_date')}</th>
                    <th scope="col" className={viewStyles['org-usage-history-panel-column-heading']}>{t('org.usage_storage')}</th>
                    <th scope="col" className={viewStyles['org-usage-history-panel-column-heading']}>{t('org.usage_local')}</th>
                    <th scope="col" className={viewStyles['org-usage-history-panel-column-heading']}>{t('org.usage_runner')}</th>
                    <th scope="col" className={viewStyles['org-usage-history-panel-column-heading']}>{t('org.usage_finished')}</th>
                  </tr>
                </thead>
                <tbody>
                  {days.map(({ date, storage, ci }) => (
                    <tr key={date} className={viewStyles['org-usage-history-panel-table-row']}>
                      <th scope="row" className={viewStyles['org-usage-history-panel-column-heading-2']}>{date}</th>
                      <td className={viewStyles['org-usage-history-panel-column-heading']}>{storage ? formatStorage(storage.used_bytes) : '—'}</td>
                      <td className={viewStyles['org-usage-history-panel-cell']}>{ci ? minutes(ci.local_run_ms) : '—'}</td>
                      <td className={viewStyles['org-usage-history-panel-cell']}>{ci ? minutes(ci.runner_run_ms) : '—'}</td>
                      <td className={viewStyles['org-usage-history-panel-cell']}>{ci?.attempts_finished ?? '—'}</td>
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
