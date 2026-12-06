import { useEffect, useMemo, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { AI, ApiError, RepoInsightsAPI, type AIRiskReport, type RepoInsights } from '../api'
import { useLang, useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'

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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!d) return <div className="text-sm text-fg-subtle">{t('common.loading')}</div>

  // Defensive: API may return null instead of [] (older instances or empty repos).
  const commitsPerWeek  = d.commits_per_week  ?? []
  const languages       = d.languages         ?? []
  const topContributors = d.top_contributors  ?? []

  return (
    <div className="space-y-6">
      {/* Headline numbers */}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-3">
        <Stat label={t('insights.commits')} value={d.total_commits.toString()} />
        <Stat label={t('insights.contributors')} value={d.total_contributors.toString()} />
        <Stat label={t('insights.defaultBranch')} value={d.default_branch} mono />
        {d.license && <Stat label={t('insights.license')} value={d.license.spdx} mono />}
      </div>

      {/* Commits per week sparkline */}
      <div className="panel p-4">
        <div className="text-sm font-semibold mb-3">{t('insights.commitsPerWeek')}</div>
        {max === 0 ? (
          <div className="text-xs text-fg-subtle">{t('insights.noCommits')}</div>
        ) : (
          <div className="flex items-end gap-[2px] h-24">
            {commitsPerWeek.map((w, i) => (
              <div
                key={i}
                className="flex-1 bg-accent/40 hover:bg-accent rounded-sm transition-colors"
                style={{ height: max ? `${Math.max(2, (w.count / max) * 100)}%` : '2px' }}
                title={`${w.week_start}: ${w.count} commits`}
              />
            ))}
          </div>
        )}
        <div className="flex items-baseline justify-between mt-1 text-[10px] text-fg-subtle font-mono">
          <span>{commitsPerWeek[0]?.week_start}</span>
          <span>{t('insights.now')}</span>
        </div>
      </div>

      {/* Languages bar */}
      {languages.length > 0 && (
        <div className="panel p-4">
          <div className="text-sm font-semibold mb-3">{t('insights.languages')}</div>
          <div className="flex h-2 rounded overflow-hidden">
            {languages.map((l, i) => (
              <div key={l.lang} title={`${l.lang}: ${l.pct}%`}
                style={{ width: `${l.pct}%`, backgroundColor: langColor(i) }} />
            ))}
          </div>
          <div className="flex flex-wrap gap-3 mt-2 text-xs">
            {languages.map((l, i) => (
              <div key={l.lang} className="flex items-center gap-1.5">
                <span className="w-2 h-2 rounded-full" style={{ backgroundColor: langColor(i) }} />
                <span className="text-fg-muted">{l.lang}</span>
                <span className="text-fg-subtle">{l.pct}%</span>
              </div>
            ))}
          </div>
        </div>
      )}

      {owner && name && <RiskFilesPanel owner={owner} name={name} branch={d.default_branch} />}

      {/* Top contributors */}
      {topContributors.length > 0 && (
        <div className="panel p-4">
          <div className="text-sm font-semibold mb-3">{t('insights.topContributors')}</div>
          <div className="rows-inset text-sm">
            {topContributors.map((c) => (
              <div key={c.email} className="py-2 flex items-center gap-3">
                <span className="text-fg-muted">
                  {c.login ? <Link to={`/users/${c.login}`} className="hover:text-fg">{c.login}</Link> : c.name}
                </span>
                <span className="ml-auto text-xs text-fg-subtle">
                  {c.commits} commits · last {new Date(c.last_seen).toLocaleDateString()}
                </span>
              </div>
            ))}
          </div>
        </div>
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
    <div className="panel p-4 space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <div className="text-sm font-semibold">{t('insights.riskFiles')}</div>
        <select
          value={days}
          onChange={(e) => setDays(parseInt(e.target.value, 10))}
          className="input py-1 text-xs w-auto ml-auto"
        >
          {[30, 90, 180, 365].map((d) => (
            <option key={d} value={d}>{t('insights.riskWindow', { n: d })}</option>
          ))}
        </select>
        <button onClick={run} disabled={busy} className="btn-secondary text-xs">
          {busy ? t('insights.riskRunning') : '✨ ' + t('insights.riskRun')}
        </button>
      </div>
      {!report && !error && <div className="text-xs text-fg-subtle">{t('insights.riskHint')}</div>}
      {error && <div className="text-xs text-red-400">{error}</div>}
      {report && (
        <div className="space-y-3">
          <div className="text-sm">{report.headline}</div>
          {report.picks.length > 0 && (
            <div className="space-y-2">
              {report.picks.map((p) => (
                <div key={p.path} className="rounded-md border border-line bg-bg-subtle p-3 space-y-1">
                  <Link to={repositoryFilePage(owner, name, 'blob', branch, p.path)} className="font-mono text-sm text-accent hover:underline">{p.path}</Link>
                  <div className="text-xs text-fg-muted">{p.why_risky}</div>
                  <div className="text-xs"><span className="text-fg-subtle">{t('insights.riskSuggestion')}:</span> {p.refactor_suggestion}</div>
                </div>
              ))}
            </div>
          )}
          {report.files.length > 0 && (
            <div className="rows-inset text-xs">
              {report.files.map((f) => (
                <div key={f.path} className="py-1.5 flex items-center gap-3">
                  <span className={'font-mono ' + (picked.has(f.path) ? 'text-amber-400' : 'text-fg-muted')}>{f.path}</span>
                  <span className="ml-auto text-fg-subtle">
                    {f.commits} commits · {f.authors} authors · {f.has_test_pair ? t('insights.riskHasTest') : t('insights.riskNoTest')}
                  </span>
                </div>
              ))}
            </div>
          )}
          <div className="text-[10px] text-fg-subtle">{report.model} · {report.lookback_days}d</div>
        </div>
      )}
    </div>
  )
}

function Stat({ label, value, mono }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="panel p-3">
      <div className="text-[11px] text-fg-subtle uppercase tracking-wide">{label}</div>
      <div className={'text-lg ' + (mono ? 'font-mono' : 'font-semibold')}>{value}</div>
    </div>
  )
}

// 8 distinguishable language colors (GitHub-ish but our own).
const LANG_COLORS = ['#3b82f6', '#10b981', '#f59e0b', '#ef4444', '#a855f7', '#06b6d4', '#84cc16', '#ec4899']
function langColor(i: number) { return LANG_COLORS[i % LANG_COLORS.length] }
