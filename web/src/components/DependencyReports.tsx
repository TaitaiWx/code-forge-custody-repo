import { Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, Pipelines, type DependencyFinding, type DependencyReport, type DependencyReportSummary } from '../api'
import { useT } from '../i18n'
import RelativeTime from './RelativeTime'
import { PipelineStatusBadge } from './StatusBadge'
import viewStyles from './DependencyReports.module.css'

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
    <section className={viewStyles['title-section']} aria-label={t('dependency_reports.title')}>
      <h3 className={viewStyles['group-heading']}>{t('dependency_reports.title')}</h3>
      <Card padding="none" className="rows">
        {reports.map((report) => (
          <DependencyReportCard key={report.job_id} owner={owner} name={name} pipelineID={pipelineID} report={report} />
        ))}
      </Card>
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
    <details className={viewStyles['dependency-report-card-details']} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className={viewStyles['dependency-report-card-expander']}>
        <span className={viewStyles['dependency-report-card-detail']}>
          <span className={viewStyles['dependency-report-card-job-name']}>{report.job_name}</span>
          <PipelineStatusBadge status={report.job_status} />
          <span className="muted-copy">{t('dependency_reports.packages', { count: report.package_count })}</span>
          <span className={report.finding_count ? viewStyles['dependency-report-card-warning'] : "muted-copy"}>
            {t('dependency_reports.findings', { count: report.finding_count })}
          </span>
          <span className="quiet-caption"><RelativeTime date={report.created_at} /></span>
          {report.rescan && (
            <span className={report.rescan.finding_count || report.rescan.status === 'unavailable' ? viewStyles['dependency-report-card-warning'] : "muted-copy"}>
              {t(`dependency_reports.rescan.${report.rescan.status}`, { count: report.rescan.finding_count })}
            </span>
          )}
        </span>
      </summary>
      {loading && <p className={viewStyles['dependency-report-card-description']}>{t('dependency_reports.loading')}</p>}
      {error && <p className={viewStyles['dependency-report-card-status']} role="alert">{error}</p>}
      {detail && (
        <>
          {detail.rescan && <h4 className={viewStyles['dependency-report-card-h4']}>{t('dependency_reports.ci_results')}</h4>}
          <FindingList findings={detail.findings} count={detail.finding_count} />
          {detail.rescan?.checked_at && (
            <div className={viewStyles['dependency-report-card-content']}>
              <h4 className={viewStyles['dependency-report-card-h4-small']}>
                {t('dependency_reports.rescan_results')}
                <span className={viewStyles['dependency-report-card-caption']}><RelativeTime date={detail.rescan.checked_at} /></span>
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
  if (findings.length === 0) return <p className={viewStyles['finding-list-description']}>{t('dependency_reports.clean')}</p>
  return (
    <>
      <ul className={viewStyles['finding-list-list']}>
        {findings.map((finding) => (
          <li key={JSON.stringify([finding.ecosystem, finding.package, finding.version, finding.id])}
            className={viewStyles['finding-list-item']}>
            <span className={viewStyles['finding-list-identifier']}>{finding.package}@{finding.version}</span>
            <span className="muted-copy">{finding.ecosystem}</span>
            {finding.source && <span className={viewStyles['finding-list-caption']}>{finding.source}</span>}
            <a className={viewStyles['finding-list-link']} href={`https://osv.dev/vulnerability/${encodeURIComponent(finding.id)}`}
              rel="noreferrer" target="_blank">{finding.id}</a>
          </li>
        ))}
      </ul>
      {count > findings.length && (
        <p className={viewStyles['finding-list-description-flow']}>{t('dependency_reports.limited', { count: findings.length })}</p>
      )}
    </>
  )
}
