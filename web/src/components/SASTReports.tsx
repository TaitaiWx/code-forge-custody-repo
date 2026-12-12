import { Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, Pipelines, type SASTReport, type SASTReportSummary } from '../api'
import { useT } from '../i18n'
import { PipelineStatusBadge } from './StatusBadge'
import viewStyles from './SASTReports.module.css'

type PipelineRef = { owner: string; name: string; pipelineID: number }

export default function SASTReports({ owner, name, pipelineID, status }: PipelineRef & { status: string }) {
  const t = useT()
  const [reports, setReports] = useState<SASTReportSummary[]>([])

  useEffect(() => {
    let canceled = false
    setReports([])
    void Pipelines.sastReports(owner, name, pipelineID).then((rows) => {
      if (!canceled) setReports(rows)
    }).catch(() => {})
    return () => { canceled = true }
  }, [owner, name, pipelineID, status])

  if (reports.length === 0) return null
  return (
    <section className={viewStyles['title-section']} aria-label={t('sast_reports.title')}>
      <h3 className={viewStyles['group-heading']}>{t('sast_reports.title')}</h3>
      <Card padding="none" className="rows">
        {reports.map((report) => (
          <SASTReportCard key={report.job_id} owner={owner} name={name} pipelineID={pipelineID} report={report} />
        ))}
      </Card>
    </section>
  )
}

function SASTReportCard({ owner, name, pipelineID, report }: PipelineRef & { report: SASTReportSummary }) {
  const t = useT()
  const [detail, setDetail] = useState<SASTReport | null>(null)
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)

  async function load() {
    if (detail || loading) return
    setLoading(true)
    setError('')
    try {
      setDetail(await Pipelines.sastReport(owner, name, pipelineID, report.job_id))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setLoading(false)
    }
  }

  return (
    <details className={viewStyles['sast-report-card-details']} onToggle={(event) => { if (event.currentTarget.open) void load() }}>
      <summary className={viewStyles['sast-report-card-expander']}>
        <span className={viewStyles['sast-report-card-detail']}>
          <span className={viewStyles['sast-report-card-job-name']}>{report.job_name}</span>
          <PipelineStatusBadge status={report.job_status} />
          <span className="muted-copy">{report.scanner}</span>
          <span className="muted-copy">{t('sast_reports.files', { count: report.scanned_files })}</span>
          <span className={report.finding_count > 0 ? viewStyles['sast-report-card-warning'] : "muted-copy"}>
            {t('sast_reports.findings', { count: report.finding_count })}
          </span>
          {!report.complete && <span className={viewStyles['sast-report-card-warning']}>{t('sast_reports.incomplete')}</span>}
        </span>
      </summary>
      {loading && <p className={viewStyles['sast-report-card-description']}>{t('common.loading')}</p>}
      {error && <p className={viewStyles['sast-report-card-status']} role="alert">{error}</p>}
      {detail?.findings.length === 0 && <p className={viewStyles['sast-report-card-description']}>{t('sast_reports.empty')}</p>}
      {detail && detail.findings.length > 0 && (
        <ul className={viewStyles['sast-report-card-list']}>
          {detail.findings.map((finding) => (
            <li key={JSON.stringify([finding.tool, finding.rule, finding.severity, finding.path, finding.line])}
              className={viewStyles['sast-report-card-item']}>
              <span className={viewStyles['sast-report-card-identifier']}>{finding.rule}</span>
              {finding.tool !== detail.scanner && <span className="muted-copy">{finding.tool}</span>}
              <span className={finding.severity === 'error' ? viewStyles['sast-report-card-error'] : "muted-copy"}>
                {t(`sast_reports.severity.${finding.severity}`)}
              </span>
              {finding.path && <span className={viewStyles['sast-report-card-identifier-compact']}>
                {finding.path}{finding.line ? `:${finding.line}` : ''}
              </span>}
            </li>
          ))}
        </ul>
      )}
      {detail && detail.finding_count > detail.findings.length && (
        <p className={viewStyles['sast-report-card-description-flow']}>{t('sast_reports.limited', { count: detail.findings.length })}</p>
      )}
    </details>
  )
}
