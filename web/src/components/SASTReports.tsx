import { useEffect, useState } from 'react'
import { ApiError, Pipelines, type SASTReport, type SASTReportSummary } from '../api'
import { useT } from '../i18n'
import StatusBadge from './StatusBadge'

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
    <section className="space-y-2" aria-label={t('sast_reports.title')}>
      <h3 className="text-sm font-medium text-fg-muted">{t('sast_reports.title')}</h3>
      <div className="panel rows">
        {reports.map((report) => (
          <SASTReportCard key={report.job_id} owner={owner} name={name} pipelineID={pipelineID} report={report} />
        ))}
      </div>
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
    <details className="p-4" onToggle={(event) => { if (event.currentTarget.open) void load() }}>
      <summary className="cursor-pointer text-sm">
        <span className="inline-flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="font-semibold">{report.job_name}</span>
          <StatusBadge status={report.job_status} />
          <span className="text-fg-muted">{report.scanner}</span>
          <span className="text-fg-muted">{t('sast_reports.files', { count: report.scanned_files })}</span>
          <span className={report.finding_count > 0 ? 'text-amber-400' : 'text-fg-muted'}>
            {t('sast_reports.findings', { count: report.finding_count })}
          </span>
          {!report.complete && <span className="text-amber-400">{t('sast_reports.incomplete')}</span>}
        </span>
      </summary>
      {loading && <p className="mt-3 text-sm text-fg-muted">{t('common.loading')}</p>}
      {error && <p className="mt-3 text-sm text-red-400" role="alert">{error}</p>}
      {detail?.findings.length === 0 && <p className="mt-3 text-sm text-fg-muted">{t('sast_reports.empty')}</p>}
      {detail && detail.findings.length > 0 && (
        <ul className="mt-3 space-y-2 text-sm">
          {detail.findings.map((finding) => (
            <li key={JSON.stringify([finding.tool, finding.rule, finding.severity, finding.path, finding.line])}
              className="flex flex-wrap items-baseline gap-x-3 gap-y-1 rounded-lg border p-2">
              <span className="break-all font-mono">{finding.rule}</span>
              {finding.tool !== detail.scanner && <span className="text-fg-muted">{finding.tool}</span>}
              <span className={finding.severity === 'error' ? 'text-red-400' : 'text-fg-muted'}>
                {t(`sast_reports.severity.${finding.severity}`)}
              </span>
              {finding.path && <span className="break-all font-mono text-xs text-fg-muted">
                {finding.path}{finding.line ? `:${finding.line}` : ''}
              </span>}
            </li>
          ))}
        </ul>
      )}
      {detail && detail.finding_count > detail.findings.length && (
        <p className="mt-2 text-xs text-fg-muted">{t('sast_reports.limited', { count: detail.findings.length })}</p>
      )}
    </details>
  )
}
