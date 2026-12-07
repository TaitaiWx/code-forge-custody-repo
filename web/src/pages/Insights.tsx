import { Button, Card, Select, SelectItem } from 'minerva-design'
import { useEffect, useMemo, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { AI, ApiError, RepoInsightsAPI, type AIRiskReport, type RepoInsights } from '../api'
import { useLang, useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'
import viewStyles from './Insights.module.css'

// Repo insights tab — "is this repo alive?" view at a glance.
export default function InsightsView() {
  const t = useT()
  const { owner, name } = useParams<{ owner: string; name: string }>()
  const [d, setD] = useState<RepoInsights | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!owner || !name) return
    RepoInsightsAPI.get(owner, name).then(setD).catch((e) =>
      setError(e instanceof ApiError ? e.message : 'load failed'))
  }, [owner, name])

  // Hooks must run on every render — keep useMemo above the early-return.
  const max = useMemo(
    () => (d?.commits_per_week ?? []).reduce((m, w) => Math.max(m, w.count), 0),
    [d],
  )

  if (error) return <div className="validation-message">{error}</div>
  if (!d) return <div className="quiet-copy">{t('common.loading')}</div>

  // Defensive: API may return null instead of [] (older instances or empty repos).
  const commitsPerWeek  = d.commits_per_week  ?? []
  const languages       = d.languages         ?? []
  const topContributors = d.top_contributors  ?? []

  return (
    <div className={viewStyles['insights-view-section']}>
      {/* Headline numbers */}
      <div className={viewStyles['insights-view-grid']}>
        <Stat label={t('insights.commits')} value={d.total_commits.toString()} />
        <Stat label={t('insights.contributors')} value={d.total_contributors.toString()} />
        <Stat label={t('insights.defaultBranch')} value={d.default_branch} mono />
        {d.license && <Stat label={t('insights.license')} value={d.license.spdx} mono />}
      </div>

      {/* Commits per week sparkline */}
      <Card padding="none" className={viewStyles['insights-view-content']}>
        <div className={viewStyles['insights-view-detail']}>{t('insights.commitsPerWeek')}</div>
        {max === 0 ? (
          <div className="quiet-caption">{t('insights.noCommits')}</div>
        ) : (
          <div className={viewStyles['insights-view-row']}>
            {commitsPerWeek.map((w, i) => (
              <div
                key={i}
                className={viewStyles['insights-view-content-2']}
                style={{ height: max ? `${Math.max(2, (w.count / max) * 100)}%` : '2px' }}
                title={`${w.week_start}: ${w.count} commits`}
              />
            ))}
          </div>
        )}
        <div className={viewStyles['insights-view-split']}>
          <span>{commitsPerWeek[0]?.week_start}</span>
          <span>{t('insights.now')}</span>
        </div>
      </Card>

      {/* Languages bar */}
      {languages.length > 0 && (
        <Card padding="none" className={viewStyles['insights-view-content']}>
          <div className={viewStyles['insights-view-detail']}>{t('insights.languages')}</div>
          <div className={viewStyles['insights-view-viewport']}>
            {languages.map((l, i) => (
              <div key={l.lang} title={`${l.lang}: ${l.pct}%`}
                style={{ width: `${l.pct}%`, backgroundColor: langColor(i) }} />
            ))}
          </div>
          <div className={viewStyles['insights-view-row-flow']}>
            {languages.map((l, i) => (
              <div key={l.lang} className={viewStyles['insights-view-row-2']}>
                <span className={viewStyles['insights-view-detail-2']} style={{ backgroundColor: langColor(i) }} />
                <span className="muted-copy">{l.lang}</span>
                <span className="secondary-copy">{l.pct}%</span>
              </div>
            ))}
          </div>
        </Card>
      )}

      {owner && name && <RiskFilesPanel owner={owner} name={name} branch={d.default_branch} />}

      {/* Top contributors */}
      {topContributors.length > 0 && (
        <Card padding="none" className={viewStyles['insights-view-content']}>
          <div className={viewStyles['insights-view-detail']}>{t('insights.topContributors')}</div>
          <div className={`rows-inset ${viewStyles['insights-view-detail-small']}`}>
            {topContributors.map((c) => (
              <div key={c.email} className={viewStyles['insights-view-row-3']}>
                <span className="muted-copy">
                  {c.login ? <Link to={`/users/${c.login}`} className={viewStyles['insights-view-link']}>{c.login}</Link> : c.name}
                </span>
                <span className={viewStyles['insights-view-caption']}>
                  {c.commits} commits · last {new Date(c.last_seen).toLocaleDateString()}
                </span>
              </div>
            ))}
          </div>
        </Card>
      )}
    </div>
  )
}

// AI risk files: high-churn files on the default branch, flagged by the
// model when they lack a test counterpart. Hidden when AI is not configured.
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
        <div className={viewStyles['risk-files-panel-section-2']}>
          <div className={viewStyles['insights-view-detail-small']}>{report.headline}</div>
          {report.picks.length > 0 && (
            <div className={viewStyles['risk-files-panel-section-3']}>
              {report.picks.map((p) => (
                <div key={p.path} className={viewStyles['risk-files-panel-section-4']}>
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
                <div key={f.path} className={viewStyles['risk-files-panel-row-2']}>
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

// 8 distinguishable language colors (GitHub-ish but our own).
const LANG_COLORS = ['#3b82f6', '#10b981', '#f59e0b', '#ef4444', '#a855f7', '#06b6d4', '#84cc16', '#ec4899']
function langColor(i: number) { return LANG_COLORS[i % LANG_COLORS.length] }
