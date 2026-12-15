import { useEffect, useRef, useState } from 'react'
import { ApiError } from '../api'
import { useT } from '../i18n'

type Pipeline = { owner: string; name: string; pipelineID: number }
type Summary = { job_id: number; created_at: string; finding_count: number; rescan?: { checked_at?: string; finding_count: number } }

export function useReportDetail<T>(
  { owner, name, pipelineID, report }: Pipeline & { report: Summary },
  load: (owner: string, name: string, pipelineID: number, jobID: number) => Promise<T>,
) {
  const t = useT()
  const ref = useRef<HTMLElement>(null)
  const [detail, setDetail] = useState<T | null>(null)
  const [error, setError] = useState('')
  const needed = report.finding_count > 0 || !!report.rescan?.finding_count
  useEffect(() => {
    setDetail(null)
    setError('')
    const element = ref.current
    if (!needed || !element) return
    let active = true
    const fetchReport = () => {
      load(owner, name, pipelineID, report.job_id).then(result => {
        if (active) setDetail(result)
      }).catch((err: unknown) => {
        if (active) setError(err instanceof ApiError ? err.message : t('common.failed'))
      })
    }
    const observer = typeof IntersectionObserver === 'undefined' ? null : new IntersectionObserver(entries => {
      if (active && entries.some(entry => entry.isIntersecting)) {
        observer?.disconnect()
        fetchReport()
      }
    }, { rootMargin: '400px' })
    if (observer) observer.observe(element)
    else fetchReport()
    return () => { active = false; observer?.disconnect() }
  }, [owner, name, pipelineID, report.job_id, report.created_at, report.rescan?.checked_at, needed, load, t])
  return { ref, detail, error, loading: needed && !detail && !error }
}
