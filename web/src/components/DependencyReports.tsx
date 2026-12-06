import { useEffect, useState } from 'react'
import { ApiError, Pipelines, type DependencyFinding, type DependencyReport, type DependencyReportSummary } from '../api'
import { useT } from '../i18n'
import RelativeTime from './RelativeTime'
import StatusBadge from './StatusBadge'

type PipelineRef = { owner: string; name: string; pipelineID: number }

export default function DependencyReports({ owner, name, pipelineID, status }: PipelineRef & { status: string }) {
  const t = useT()
  const [reports, setReports] = useState<DependencyReportSummary[]>([])
  useEffect(() => {
    let canceled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    setReports([])
    async function refresh(polling = false) {
      try {
        const rows = await Pipelines.dependencyReports(owner, name, pipelineID)
        if (canceled) return
        setReports(rows)
        if (rows.some((row) => row.rescan)) {
          const delay = rows.some((row) => row.rescan?.status === 'pending') ? 2000 : 30000
          timer = setTimeout(() => { void refresh(true) }, delay)
        }
      } catch (err) {
        if (canceled) return
        if (err instanceof ApiError && [401, 403, 404].includes(err.status)) {
          setReports([])
        } else if (polling) {
          timer = setTimeout(() => { void refresh(true) }, 30000)
        }
      }
    }
    void refresh()
    return () => { canceled = true; clearTimeout(timer) }
  }, [owner, name, pipelineID, status])

  if (!reports.length) return null
  return (
    <section className="space-y-2" aria-label={t('dependency_reports.title')}>
      <h3 className="text-sm font-medium text-fg-muted">{t('dependency_reports.title')}</h3>
      <div className="panel rows">
        {reports.map((report) => (
          <DependencyReportCard key={report.job_id} owner={owner} name={name} pipelineID={pipelineID} report={report} />
        ))}
      </div>
    </section>
  )
}

function DependencyReportCard({ owner, name, pipelineID, report }: PipelineRef & { report: DependencyReportSummary }) {
  const t = useT()
  const [detail, setDetail] = useState<DependencyReport | null>(null)
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const [open, setOpen] = useState(false)

  useEffect(() => {
    if (!open) return
    let canceled = false
    setLoading(true)
    setError('')
    Pipelines.dependencyReport(owner, name, pipelineID, report.job_id).then((next) => {
      if (!canceled) setDetail(next)
    }).catch((err: unknown) => {
      if (!canceled) setError(err instanceof ApiError ? err.message : t('common.failed'))
    }).finally(() => {
      if (!canceled) setLoading(false)
    })
    return () => { canceled = true }
  }, [open, owner, name, pipelineID, report.job_id, report.created_at, report.rescan?.status, report.rescan?.checked_at, t])

  return (
    <details className="p-4" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer text-sm">
        <span className="inline-flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="font-semibold">{report.job_name}</span>
          <StatusBadge status={report.job_status} />
          <span className="text-fg-muted">{t('dependency_reports.packages', { count: report.package_count })}</span>
          <span className={report.finding_count ? 'text-amber-400' : 'text-fg-muted'}>
            {t('dependency_reports.findings', { count: report.finding_count })}
          </span>
          <span className="text-xs text-fg-subtle"><RelativeTime date={report.created_at} /></span>
          {report.rescan && (
            <span className={report.rescan.finding_count || report.rescan.status === 'unavailable' ? 'text-amber-400' : 'text-fg-muted'}>
              {t(`dependency_reports.rescan.${report.rescan.status}`, { count: report.rescan.finding_count })}
            </span>
          )}
        </span>
      </summary>
      {loading && <p className="mt-3 text-sm text-fg-muted">{t('dependency_reports.loading')}</p>}
      {error && <p className="mt-3 text-sm text-red-400" role="alert">{error}</p>}
      {detail && (
        <>
          {detail.rescan && <h4 className="mt-3 text-sm font-medium">{t('dependency_reports.ci_results')}</h4>}
          <FindingList findings={detail.findings} count={detail.finding_count} />
          {detail.rescan?.checked_at && (
            <div className="mt-4">
              <h4 className="flex flex-wrap items-center gap-x-2 text-sm font-medium">
                {t('dependency_reports.rescan_results')}
                <span className="text-xs font-normal text-fg-subtle"><RelativeTime date={detail.rescan.checked_at} /></span>
              </h4>
              <FindingList findings={detail.rescan_findings ?? []} count={detail.rescan.finding_count} />
            </div>
          )}
        </>
      )}
    </details>
  )
}

function FindingList({ findings, count }: { findings: DependencyFinding[]; count: number }) {
  const t = useT()
  if (findings.length === 0) return <p className="mt-2 text-sm text-fg-muted">{t('dependency_reports.clean')}</p>
  return (
    <>
      <ul className="mt-2 space-y-2 text-sm">
        {findings.map((finding) => (
          <li key={JSON.stringify([finding.ecosystem, finding.package, finding.version, finding.id])}
            className="flex flex-wrap items-baseline gap-x-3 gap-y-1 rounded-lg border p-2">
            <span className="font-mono">{finding.package}@{finding.version}</span>
            <span className="text-fg-muted">{finding.ecosystem}</span>
            {finding.source && <span className="break-all text-xs text-fg-muted">{finding.source}</span>}
            <a className="ml-auto text-accent hover:underline" href={`https://osv.dev/vulnerability/${encodeURIComponent(finding.id)}`}
              rel="noreferrer" target="_blank">{finding.id}</a>
          </li>
        ))}
      </ul>
      {count > findings.length && (
        <p className="mt-2 text-xs text-fg-muted">{t('dependency_reports.limited', { count: findings.length })}</p>
      )}
    </>
  )
}
