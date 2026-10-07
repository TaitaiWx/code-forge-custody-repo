import { useEffect, useMemo, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, RepoInsightsAPI, type RepoInsights } from '../api'
import { useT } from '../i18n'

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
