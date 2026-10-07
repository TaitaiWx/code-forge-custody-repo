import { useEffect, useState } from 'react'
import { ApiError, Storage, type StorageOverview, type TrashItem } from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'

// Admin-only storage durability dashboard:
//   - last run + status of every background housekeeping job
//   - per-target backup mirror sync state
//   - repos that failed git-fsck (needs_attention)
//   - trash list (soft-deleted repos/users/packages) with restore + purge timer
export default function StorageAdmin() {
  const t = useT()
  const toast = useToast()
  const [overview, setOverview] = useState<StorageOverview | null>(null)
  const [trash, setTrash] = useState<TrashItem[]>([])
  const [error, setError] = useState<string | null>(null)

  async function load() {
    try {
      const [o, tr] = await Promise.all([Storage.overview(), Storage.trash()])
      setOverview(o)
      setTrash(tr)
      setError(null)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'load failed')
    }
  }

  useEffect(() => { load() /* eslint-disable-next-line react-hooks/exhaustive-deps */ }, [])

  async function restore(kind: string, id: number) {
    try {
      await Storage.restore(kind, id)
      toast.success(t('storage.restored'))
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'restore failed')
    }
  }

  async function clearHealth(repoId: number) {
    try {
      await Storage.clearHealth(repoId)
      toast.success(t('storage.healthCleared'))
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'clear failed')
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex items-baseline justify-between">
        <h1 className="text-xl font-semibold">{t('storage.title')}</h1>
        <button onClick={load} className="btn-ghost text-xs">{t('common.refresh')}</button>
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}

      {/* Last-run for every job kind */}
      <div className="panel p-4">
        <div className="text-sm font-semibold mb-3">{t('storage.lastRun')}</div>
        <div className="grid grid-cols-2 md:grid-cols-4 gap-3 text-sm">
          {overview && Object.entries(overview.last_run).map(([kind, j]) => (
            <div key={kind} className="border border-line rounded p-2">
              <div className="font-mono text-xs text-fg-subtle">{kind}</div>
              {j ? (
                <>
                  <div className={'mt-1 ' + statusClass(j.status)}>{j.status}</div>
                  <div className="text-[11px] text-fg-subtle">{new Date(j.started_at).toLocaleString()}</div>
                  {j.notes && <div className="text-[11px] text-fg-subtle truncate" title={j.notes}>{j.notes}</div>}
                </>
              ) : (
                <div className="text-[11px] text-fg-subtle mt-1">never run</div>
              )}
            </div>
          ))}
        </div>
      </div>

      {/* Unhealthy repos */}
      {overview?.unhealthy_repos && overview.unhealthy_repos.length > 0 && (
        <div className="panel p-4 border-red-700/40 bg-red-950/10">
          <div className="text-sm font-semibold mb-2 text-red-400">{t('storage.unhealthy')}</div>
          <div className="rows-inset text-sm">
            {overview.unhealthy_repos.map((u) => (
              <div key={u.repo_id} className="py-2 flex items-center justify-between">
                <div>
                  <div className="font-mono text-xs">{u.owner}/{u.name}</div>
                  <div className="text-[11px] text-fg-subtle">
                    last fsck: {new Date(u.last_fsck_at).toLocaleString()} — {u.last_fsck_msg.slice(0, 80)}
                  </div>
                </div>
                <button onClick={() => clearHealth(u.repo_id)} className="btn-ghost text-xs">
                  {t('storage.clearFlag')}
                </button>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Trash */}
      <div className="panel p-4">
        <div className="text-sm font-semibold mb-2">{t('storage.trash')} ({trash.length})</div>
        {trash.length === 0 ? (
          <div className="text-xs text-fg-subtle">{t('storage.trashEmpty')}</div>
        ) : (
          <div className="rows-inset text-sm">
            {trash.map((it) => (
              <div key={`${it.kind}-${it.id}`} className="py-2 flex items-center gap-3">
                <span className="text-[10px] uppercase font-mono text-fg-subtle w-16">{it.kind}</span>
                <span className="font-mono">{it.owner}{it.name && '/'}{it.name}</span>
                <span className="text-[11px] text-fg-subtle ml-auto">
                  deleted {new Date(it.deleted_at).toLocaleDateString()} · purge {new Date(it.purge_at).toLocaleDateString()}
                </span>
                <button onClick={() => restore(it.kind, it.id)} className="btn-ghost text-xs">
                  {t('storage.restore')}
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Backup mirrors */}
      <div className="panel p-4">
        <div className="text-sm font-semibold mb-2">{t('storage.mirrors')}</div>
        {(!overview?.backup_mirrors || overview.backup_mirrors.length === 0) ? (
          <div className="text-xs text-fg-subtle break-words [overflow-wrap:anywhere]">{t('storage.mirrorsHelp')}</div>
        ) : (
          <div className="rows-inset text-sm">
            {overview.backup_mirrors.map((m) => (
              <div key={m.id} className="py-2 grid grid-cols-2 sm:grid-cols-12 gap-x-2 gap-y-1">
                <div className="col-span-2 sm:col-span-4 text-xs font-mono break-all">{m.target}</div>
                <div className="col-span-2 sm:col-span-3 text-xs break-all">{m.backup_file}</div>
                <div className={'col-span-1 sm:col-span-2 text-xs ' + statusClass(m.status)}>{m.status}</div>
                <div className="col-span-1 sm:col-span-3 text-xs text-fg-subtle">{new Date(m.started_at).toLocaleString()}</div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Recent jobs (raw log) */}
      <div className="panel p-4">
        <div className="text-sm font-semibold mb-2">{t('storage.recentJobs')}</div>
        {(!overview?.recent_jobs || overview.recent_jobs.length === 0) ? (
          <div className="text-xs text-fg-subtle">no runs yet</div>
        ) : (
          <div className="rows-inset text-sm">
            {overview.recent_jobs.slice(0, 30).map((j) => (
              <div key={j.id} className="py-1.5 grid grid-cols-2 sm:grid-cols-12 gap-x-2 gap-y-0.5 text-[12px]">
                <div className="col-span-1 sm:col-span-3 font-mono text-fg-subtle break-all">{j.kind}</div>
                <div className={'col-span-1 text-right sm:text-left ' + statusClass(j.status)}>{j.status}</div>
                <div className="col-span-1 sm:col-span-3 text-fg-subtle">{new Date(j.started_at).toLocaleString()}</div>
                <div className="col-span-1 sm:col-span-2 text-fg-subtle text-right sm:text-left">seen {j.items_seen} / acted {j.items_acted}</div>
                <div className="col-span-2 sm:col-span-3 text-fg-subtle truncate" title={j.notes}>{j.notes}</div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}

function statusClass(s: string) {
  switch (s) {
    case 'ok': return 'text-emerald-400'
    case 'failed': return 'text-red-400'
    case 'running': return 'text-amber-400'
    default: return 'text-fg-subtle'
  }
}
