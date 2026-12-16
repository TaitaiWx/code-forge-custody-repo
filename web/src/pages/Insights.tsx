import { Button, Card, Select, SelectItem } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { AI, ApiError, RepoInsightsAPI, type AIRiskReport, type RepoInsights } from '../api'
import WeeklyCommits from '../components/WeeklyCommits'
import { LanguageDistribution } from '../components/LanguageBar'
import { useLang, useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'
import viewStyles from './Insights.module.css'

export default function InsightsView() {
  const t = useT()
  const { owner, name } = useParams<{ owner: string; name: string }>()
  const [lang] = useLang()
  const [d, setD] = useState<RepoInsights | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!owner || !name) return
    const controller = new AbortController()
    setD(null)
    setError(null)
    RepoInsightsAPI.get(owner, name, controller.signal).then(setD).catch((e) => {
      if (!controller.signal.aborted) setError(e instanceof ApiError ? e.message : t('common.failed'))
    })
    return () => controller.abort()
  }, [owner, name, t])

  if (error) return <div className="validation-message">{error}</div>
  if (!d) return <div className="quiet-copy">{t('common.loading')}</div>

  const languages       = d.languages         ?? []
  const topContributors = d.top_contributors  ?? []

  return (
    <div className={viewStyles['insights-view-section']}>

      <div className={viewStyles['insights-view-grid']}>
        <Stat label={t('insights.commits')} value={d.total_commits.toString()} />
        <Stat label={t('insights.contributors')} value={d.total_contributors.toString()} />
        <Stat label={t('insights.defaultBranch')} value={d.default_branch} mono />
        {d.license && <Stat label={t('insights.license')} value={d.license.spdx} mono />}
      </div>

      {owner && name && <WeeklyCommits key={d.head} insights={d} owner={owner} name={name} />}

      {languages.length > 0 && (
        <Card padding="none" className={viewStyles['insights-view-content']}>
          <div className={viewStyles['insights-view-detail']}>{t('insights.languages')}</div>
          <LanguageDistribution items={languages.map((l, i) => ({
            name: l.lang, color: langColor(i), pct: l.pct, bytes: l.bytes,
          }))} />
        </Card>
      )}

      {owner && name && <RiskFilesPanel owner={owner} name={name} branch={d.default_branch} />}

      {topContributors.length > 0 && (
        <Card padding="none" className={viewStyles['insights-view-content']}>
          <div className={viewStyles['insights-view-detail']}>{t('insights.topContributors')}</div>
          <div className={`rows-inset ${viewStyles['insights-view-detail-small']}`}>
            {topContributors.map((c) => (
              <div key={c.email} className={viewStyles['insights-view-contributor-row']}>
                <span className="muted-copy">
                  {c.login ? <Link to={`/users/${c.login}`} className={viewStyles['insights-view-link']}>{c.login}</Link> : c.name}
                </span>
                <span className={viewStyles['insights-view-caption']}>
                  {t('insights.count', { n: c.commits })} · {t('insights.last', { date: new Date(c.last_seen).toLocaleDateString(lang) })}
                </span>
              </div>
            ))}
          </div>
        </Card>
      )}
    </div>
  )
}

function RiskFilesPanel({ owner, name, branch }: { owner: string; name: string; branch: string }) {
  const t = useT()
  const [lang] = useLang()
  const [enabled, setEnabled] = useState(false)
  const [days, setDays] = useState(90)
  const [busy, setBusy] = useState(false)
  const [report, setReport] = useState<AIRiskReport | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    AI.status().then((s) => setEnabled(s.enabled)).catch(() => setEnabled(false))
  }, [])

  async function run() {
    setBusy(true)
    setError(null)
    try {
      setReport(await AI.riskFiles(owner, name, { days, lang }))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'AI request failed')
    } finally {
      setBusy(false)
    }
  }

  if (!enabled) return null
  const picked = new Set((report?.picks ?? []).map((p) => p.path))

  return (
    <Card padding="none" className={viewStyles['risk-files-panel-section']}>
      <div className={viewStyles['risk-files-panel-row']}>
        <div className={viewStyles['risk-files-panel-detail']}>{t('insights.riskFiles')}</div>
        <Select size="small"
          value={String(days)}
          onChange={(value) => setDays(parseInt(value, 10))}
          className={viewStyles['risk-files-panel-choice']}
        >
          {[30, 90, 180, 365].map((d) => (
            <SelectItem key={d} value={String(d)}>{t('insights.riskWindow', { n: d })}</SelectItem>
          ))}
        </Select>
        <Button variant="outline" color="neutral" size="small" onClick={run} disabled={busy} className={viewStyles['risk-files-panel-action']}>
          {busy ? t('insights.riskRunning') : '✨ ' + t('insights.riskRun')}
        </Button>
      </div>
      {!report && !error && <div className="quiet-caption">{t('insights.riskHint')}</div>}
      {error && <div className="validation-caption">{error}</div>}
      {report && (
        <div className={viewStyles['risk-files-panel-report']}>
          <div className={viewStyles['insights-view-detail-small']}>{report.headline}</div>
          {report.picks.length > 0 && (
            <div className={viewStyles['risk-files-panel-picks']}>
              {report.picks.map((p) => (
                <div key={p.path} className={viewStyles['risk-files-panel-pick']}>
                  <Link to={repositoryFilePage(owner, name, 'blob', branch, p.path)} className={viewStyles['risk-files-panel-link']}>{p.path}</Link>
                  <div className="supporting-caption">{p.why_risky}</div>
                  <div className={viewStyles['risk-files-panel-action']}><span className="secondary-copy">{t('insights.riskSuggestion')}:</span> {p.refactor_suggestion}</div>
                </div>
              ))}
            </div>
          )}
          {report.files.length > 0 && (
            <div className={`rows-inset ${viewStyles['risk-files-panel-action']}`}>
              {report.files.map((f) => (
                <div key={f.path} className={viewStyles['risk-files-panel-file-row']}>
                  <span className={`${viewStyles['risk-files-panel-identifier']} ` + (picked.has(f.path) ? viewStyles['risk-files-panel-warning'] : "muted-copy")}>{f.path}</span>
                  <span className={viewStyles['risk-files-panel-caption']}>
                    {f.commits} commits · {f.authors} authors · {f.has_test_pair ? t('insights.riskHasTest') : t('insights.riskNoTest')}
                  </span>
                </div>
              ))}
            </div>
          )}
          <div className={viewStyles['risk-files-panel-detail-muted']}>{report.model} · {report.lookback_days}d</div>
        </div>
      )}
    </Card>
  )
}

function Stat({ label, value, mono }: { label: string; value: string; mono?: boolean }) {
  return (
    <Card padding="none" className={viewStyles['stat-content']}>
      <div className={viewStyles['stat-detail']}>{label}</div>
      <div className={`${viewStyles['stat-content-large']} ` + (mono ? viewStyles['risk-files-panel-identifier'] : viewStyles['stat-variant'])}>{value}</div>
    </Card>
  )
}

const LANG_COLORS = ['#3b82f6', '#10b981', '#f59e0b', '#ef4444', '#a855f7', '#06b6d4', '#84cc16', '#ec4899']
function langColor(i: number) { return LANG_COLORS[i % LANG_COLORS.length] }
