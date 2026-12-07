import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, Storage, type StorageOverview, type TrashItem } from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import viewStyles from './StorageAdmin.module.css'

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
    <div className={viewStyles['section']}>
      <div className={viewStyles['split']}>
        <h1 className={viewStyles['heading']}>{t('storage.title')}</h1>
        <Button variant="ghost" color="neutral" size="small" onClick={load} className={viewStyles['action']}>{t('common.refresh')}</Button>
      </div>
      {error && <div className="validation-message">{error}</div>}

      {/* Last-run for every job kind */}
      <Card padding="none" className={viewStyles['content']}>
        <div className={viewStyles['detail']}>{t('storage.lastRun')}</div>
        <div className={viewStyles['grid']}>
          {overview && Object.entries(overview.last_run).map(([kind, j]) => (
            <div key={kind} className={viewStyles['content-2']}>
              <div className={viewStyles['detail-compact']}>{kind}</div>
              {j ? (
                <>
                  <div className={`${viewStyles['content-flow']} ` + statusClass(j.status)}>{j.status}</div>
                  <div className={viewStyles['detail-muted']}>{new Date(j.started_at).toLocaleString()}</div>
                  {j.notes && <div className={viewStyles['title']} title={j.notes}>{j.notes}</div>}
                </>
              ) : (
                <div className={viewStyles['detail-flow']}>never run</div>
              )}
            </div>
          ))}
        </div>
      </Card>

      {/* Unhealthy repos */}
      {overview?.unhealthy_repos && overview.unhealthy_repos.length > 0 && (
        <Card padding="none" className={viewStyles['content-3']}>
          <div className={viewStyles['status']}>{t('storage.unhealthy')}</div>
          <div className={`rows-inset ${viewStyles['detail-small']}`}>
            {overview.unhealthy_repos.map((u) => (
              <div key={u.repo_id} className={viewStyles['toolbar']}>
                <div>
                  <div className="inline-code">{u.owner}/{u.name}</div>
                  <div className={viewStyles['detail-muted']}>
                    last fsck: {new Date(u.last_fsck_at).toLocaleString()} — {u.last_fsck_msg.slice(0, 80)}
                  </div>
                </div>
                <Button variant="ghost" color="neutral" size="small" onClick={() => clearHealth(u.repo_id)} className={viewStyles['action']}>
                  {t('storage.clearFlag')}
                </Button>
              </div>
            ))}
          </div>
        </Card>
      )}

      {/* Trash */}
      <Card padding="none" className={viewStyles['content']}>
        <div className={viewStyles['detail-2']}>{t('storage.trash')} ({trash.length})</div>
        {trash.length === 0 ? (
          <div className="quiet-caption">{t('storage.trashEmpty')}</div>
        ) : (
          <div className={`rows-inset ${viewStyles['detail-small']}`}>
            {trash.map((it) => (
              <div key={`${it.kind}-${it.id}`} className={viewStyles['row']}>
                <span className={viewStyles['identifier']}>{it.kind}</span>
                <span className={viewStyles['identifier-2']}>{it.owner}{it.name && '/'}{it.name}</span>
                <span className={viewStyles['caption']}>
                  deleted {new Date(it.deleted_at).toLocaleDateString()} · purge {new Date(it.purge_at).toLocaleDateString()}
                </span>
                <Button variant="ghost" color="neutral" size="small" onClick={() => restore(it.kind, it.id)} className={viewStyles['action']}>
                  {t('storage.restore')}
                </Button>
              </div>
            ))}
          </div>
        )}
      </Card>

      {/* Backup mirrors */}
      <Card padding="none" className={viewStyles['content']}>
        <div className={viewStyles['detail-2']}>{t('storage.mirrors')}</div>
        {(!overview?.backup_mirrors || overview.backup_mirrors.length === 0) ? (
          <div className={viewStyles['detail-3']}>{t('storage.mirrorsHelp')}</div>
        ) : (
          <div className={`rows-inset ${viewStyles['detail-small']}`}>
            {overview.backup_mirrors.map((m) => (
              <div key={m.id} className={viewStyles['grid-columns']}>
                <div className={viewStyles['detail-4']}>{m.target}</div>
                <div className={viewStyles['detail-5']}>{m.backup_file}</div>
                <div className={`${viewStyles['detail-6']} ` + statusClass(m.status)}>{m.status}</div>
                <div className={viewStyles['detail-7']}>{new Date(m.started_at).toLocaleString()}</div>
              </div>
            ))}
          </div>
        )}
      </Card>

      {/* Recent jobs (raw log) */}
      <Card padding="none" className={viewStyles['content']}>
        <div className={viewStyles['detail-2']}>{t('storage.recentJobs')}</div>
        {(!overview?.recent_jobs || overview.recent_jobs.length === 0) ? (
          <div className="quiet-caption">no runs yet</div>
        ) : (
          <div className={`rows-inset ${viewStyles['detail-small']}`}>
            {overview.recent_jobs.slice(0, 30).map((j) => (
              <div key={j.id} className={viewStyles['grid-2']}>
                <div className={viewStyles['detail-8']}>{j.kind}</div>
                <div className={`${viewStyles['content-right-aligned']} ` + statusClass(j.status)}>{j.status}</div>
                <div className={viewStyles['detail-9']}>{new Date(j.started_at).toLocaleString()}</div>
                <div className={viewStyles['detail-right-aligned']}>seen {j.items_seen} / acted {j.items_acted}</div>
                <div className={viewStyles['title-muted']} title={j.notes}>{j.notes}</div>
              </div>
            ))}
          </div>
        )}
      </Card>
    </div>
  )
}

function statusClass(s: string) {
  switch (s) {
    case 'ok': return viewStyles['status-class-ok']
    case 'failed': return viewStyles['status-class-failed']
    case 'running': return viewStyles['status-class-running']
    default: return "secondary-copy"
  }
}
