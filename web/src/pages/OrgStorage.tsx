import { Button, FormField, Input, ProgressIndicator, TableBody, TableCell, TableHead, TableHeader, TableRoot, TableRow, TextLink } from 'minerva-design'
import { type FormEvent, type ReactNode, useEffect, useId, useState } from 'react'
import { Orgs, type OrgStorageUsage, type OrgUsageHistory, type OrgUsageStatement } from '../api'
import { confirm } from '../components/Confirm'
import { Icon } from '../components/Icon'
import { useT } from '../i18n'
import styles from './OrgStorage.module.css'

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

function minutes(ms: number | string) {
  return (Number(ms) / 60_000).toLocaleString(undefined, { maximumFractionDigits: 2 })
}

export function OrgStoragePanel({ name, editable }: { name: string; editable: boolean }) {
  const t = useT()
  const [usage, setUsage] = useState<OrgStorageUsage | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(true)
  const [version, setVersion] = useState(0)
  const [report, setReport] = useState<'history' | 'monthly' | null>(null)
  const refresh = () => setVersion(current => current + 1)

  useEffect(() => {
    let active = true
    setBusy(true)
    setError('')
    Orgs.storageUsage(name).then(result => {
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
    <section aria-label={t('org.storage_title')} className={styles.panel}>
      <header className={styles.heading}>
        <h2>{t('org.storage_title')}</h2>
        <Button variant="ghost" color="neutral" size="small" type="button" startIcon={<Icon name="refresh" size={14} />} disabled={busy} onClick={refresh}>{t('common.refresh')}</Button>
      </header>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {busy && !usage && <p role="status" className="quiet-copy">{t('common.loading')}</p>}
      {usage && <>
        <div className={styles.summary}>
          <strong>{t('org.storage_used', {
            used: formatStorage(usage.used_bytes),
            limit: usage.quota_bytes ? formatStorage(usage.quota_bytes) : t('org.storage_unlimited'),
          })}</strong>
          {usage.quota_bytes > 0 && <ProgressIndicator variant="bar" size="xsmall" decorative full value={usage.used_bytes} max={usage.quota_bytes} />}
        </div>
        <dl className={styles.metrics}>
          {breakdown.map(([label, amount]) => <div key={label}><dt>{label}</dt><dd>{formatStorage(amount)}</dd></div>)}
        </dl>
        {editable && <form key={usage.quota_bytes} onSubmit={save} className={styles.controls}>
          <FormField className={styles.field} label={t('org.storage_quota')}><Input size="small" type="number" min={0} max={Number.MAX_SAFE_INTEGER} name="quota_bytes" defaultValue={usage.quota_bytes} required disabled={busy} /></FormField>
          <Button size="small" type="submit" disabled={busy}>{t('common.save')}</Button>
        </form>}
      </>}
      <div className={styles.reports}>
        <Report title={t('org.usage_history')} open={report === 'history'} onToggle={() => setReport(report === 'history' ? null : 'history')}>
          <UsageHistory name={name} version={version} open={report === 'history'} />
        </Report>
        <Report title={t('org.usage_statement')} open={report === 'monthly'} onToggle={() => setReport(report === 'monthly' ? null : 'monthly')}>
          <MonthlyUsage name={name} editable={editable} version={version} open={report === 'monthly'} />
        </Report>
      </div>
    </section>
  )
}

function Report({ title, open, onToggle, children }: { title: string; open: boolean; onToggle: () => void; children: ReactNode }) {
  const id = useId()
  return <div>
    <h3 className={styles.reportTitle}>
      <Button type="button" variant="ghost" color="neutral" size="small" aria-expanded={open} aria-controls={id} onClick={onToggle}
        startIcon={<Icon name={open ? 'chevronDown' : 'chevron'} size={14} />}>{title}</Button>
    </h3>
    <section id={id} aria-label={title} hidden={!open} className={styles.reportBody}>{children}</section>
  </div>
}

function MonthlyUsage({ name, editable, version, open }: { name: string; editable: boolean; version: number; open: boolean }) {
  const t = useT()
  const currentMonth = new Date().toISOString().slice(0, 7)
  const [month, setMonth] = useState(currentMonth)
  const [statement, setStatement] = useState<OrgUsageStatement | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    if (!open) return
    let active = true
    setStatement(null)
    setError('')
    Orgs.monthlyUsage(name, month).then(result => {
      if (active) setStatement(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    })
    return () => { active = false }
  }, [name, month, version, open])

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
  if (!open) return null
  return <>
    <div className={styles.controls}>
      <FormField className={styles.field} label={t('org.usage_month')}><Input type="month" size="small" value={month} max={currentMonth} disabled={saving}
        onChange={event => { if (event.target.value) setMonth(event.target.value) }} /></FormField>
      {shown && <TextLink download={`forged-usage-${month}.json`} href={`/api/orgs/${encodeURIComponent(name)}/usage/monthly/${encodeURIComponent(month)}`}>{t('org.usage_statement_export')}</TextLink>}
    </div>
    {error && <p role="alert" className="validation-message">{error}</p>}
    {!shown && !error && <p role="status" className="supporting-caption">{t('common.loading')}</p>}
    {shown && <>
      <p className="supporting-caption">{shown.finalized_at
        ? t('org.usage_statement_saved', { time: new Date(shown.finalized_at).toLocaleString() })
        : t('org.usage_statement_preview')}</p>
      <dl className={styles.metrics}>
        <div><dt>{t('org.usage_storage_byte_days')}</dt><dd>{BigInt(shown.storage_byte_days).toLocaleString()}</dd></div>
        <div><dt>{t('org.usage_storage_days')}</dt><dd>{shown.storage_sample_days}</dd></div>
        <div><dt>{t('org.usage_ci_days')}</dt><dd>{shown.ci_covered_days}</dd></div>
        <div><dt>{t('org.usage_local')}</dt><dd>{minutes(shown.ci_local_run_ms)}</dd></div>
        <div><dt>{t('org.usage_runner')}</dt><dd>{minutes(shown.ci_runner_run_ms)}</dd></div>
        <div><dt>{t('org.usage_open_attempts')}</dt><dd>{shown.open_ci_attempts}</dd></div>
      </dl>
      {editable && shown.period_closed && shown.ci_covered_days > 0 && !shown.open_ci_attempts && !shown.finalized_at &&
        <Button variant="outline" color="neutral" size="small" type="button" disabled={saving} onClick={finalize}>{t('org.usage_statement_finalize')}</Button>}
    </>}
  </>
}

function shiftDate(value: string, days: number) {
  const date = new Date(value + 'T00:00:00Z')
  date.setUTCDate(date.getUTCDate() + days)
  return date.toISOString().slice(0, 10)
}

function UsageHistory({ name, version, open }: { name: string; version: number; open: boolean }) {
  const t = useT()
  const [history, setHistory] = useState<OrgUsageHistory | null>(null)
  const [error, setError] = useState('')
  const [range, setRange] = useState<{ from: string; until: string }>()

  useEffect(() => {
    if (!open) return
    let active = true
    setError('')
    Orgs.usageHistory(name, range).then(result => {
      if (active) setHistory(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    })
    return () => { active = false }
  }, [name, range, version, open])

  const days = history?.days.filter(day => day.storage || day.ci).reverse() ?? []
  const download = history && new URLSearchParams({ format: 'csv', from: history.from, until: history.until })

  function changeRange(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const values = new FormData(e.currentTarget)
    const from = String(values.get('from'))
    const through = String(values.get('through'))
    setRange({ from, until: shiftDate(through, 1) })
  }

  if (!open) return null
  return <>
    {error && <p role="alert" className="validation-message">{error}</p>}
    {!history && !error && <p role="status" className="supporting-caption">{t('common.loading')}</p>}
    {history && <>
      <form key={history.from + history.until} onSubmit={changeRange} className={styles.controls}>
        <FormField className={styles.field} label={t('org.usage_from')}><Input name="from" size="small" type="date" defaultValue={history.from} required /></FormField>
        <FormField className={styles.field} label={t('org.usage_through')}><Input name="through" size="small" type="date" defaultValue={shiftDate(history.until, -1)} required /></FormField>
        <Button type="submit" variant="outline" color="neutral" size="small">{t('org.usage_apply')}</Button>
        {download && <TextLink href={`/api/orgs/${encodeURIComponent(name)}/usage?${download}`}>{t('org.usage_export')}</TextLink>}
      </form>
      <p className="supporting-caption">{t('org.usage_tracked_since', { time: new Date(history.tracked_since).toLocaleString() })}</p>
      {days.length > 0 && <div className={styles.viewport}>
        <TableRoot size="small" aria-label={t('org.usage_history')} className={styles.table}>
          <TableHead><TableRow>
            <TableHeader scope="col">{t('org.usage_date')}</TableHeader>
            <TableHeader scope="col">{t('org.usage_storage')}</TableHeader>
            <TableHeader scope="col">{t('org.usage_local')}</TableHeader>
            <TableHeader scope="col">{t('org.usage_runner')}</TableHeader>
            <TableHeader scope="col">{t('org.usage_finished')}</TableHeader>
          </TableRow></TableHead>
          <TableBody>{days.map(({ date, storage, ci }) => <TableRow key={date}>
            <TableHeader scope="row">{date}</TableHeader>
            <TableCell>{storage ? formatStorage(storage.used_bytes) : '—'}</TableCell>
            <TableCell>{ci ? minutes(ci.local_run_ms) : '—'}</TableCell>
            <TableCell>{ci ? minutes(ci.runner_run_ms) : '—'}</TableCell>
            <TableCell>{ci?.attempts_finished ?? '—'}</TableCell>
          </TableRow>)}</TableBody>
        </TableRoot>
      </div>}
    </>}
  </>
}
