import { useEffect, useState } from 'react'
import { Audit, type AuditEvent } from '../api'
import { useT } from '../i18n'

// Admin-only audit log viewer.
export default function AuditLog() {
  const t = useT()
  const [rows, setRows] = useState<AuditEvent[]>([])
  const [filter, setFilter] = useState({ action: '', target_type: '' })
  const [appliedQuery, setAppliedQuery] = useState({ ...filter, limit: 200 })
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const query = { ...filter, limit: 200 }

  async function load() {
    setLoading(true)
    try {
      const r = await Audit.list(query)
      setRows(r)
      setAppliedQuery(query)
      setError(null)
    } catch (e) {
      setError(String(e))
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => { load() /* eslint-disable-next-line react-hooks/exhaustive-deps */ }, [])

  return (
    <div className="space-y-4">
      <div>
        <h1 className="text-xl font-semibold">{t('audit.title')}</h1>
        <p className="text-sm text-fg-muted mt-1">{t('audit.help')}</p>
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="flex flex-wrap gap-2 items-end">
        <div>
          <label className="block text-xs text-fg-subtle mb-1" htmlFor="audit-action">action</label>
          <input id="audit-action" className="input text-xs w-48" placeholder="e.g. repo.delete"
            value={filter.action} onChange={(e) => setFilter({ ...filter, action: e.target.value })} />
        </div>
        <div>
          <label className="block text-xs text-fg-subtle mb-1" htmlFor="audit-target">target_type</label>
          <select id="audit-target" className="input text-xs w-40"
            value={filter.target_type} onChange={(e) => setFilter({ ...filter, target_type: e.target.value })}>
            <option value="">{t('audit.allTargets')}</option>
            <option value="org">org</option>
            <option value="repo">repo</option>
            <option value="user">user</option>
            <option value="secret">secret</option>
          </select>
        </div>
        <button className="btn-primary text-xs" disabled={loading} onClick={load}>{t('audit.refresh')}</button>
        <a className="btn-secondary text-xs" href={Audit.exportCSV(appliedQuery)}>{t('audit.exportCSV')}</a>
      </div>

      <div className="panel rows text-sm">
        {loading && <div className="p-3 text-xs text-fg-subtle">{t('common.loading')}</div>}
        {rows.length === 0 && !loading && <div className="p-3 text-xs text-fg-subtle">{t('audit.empty')}</div>}
        {rows.map((ev) => (
          <div key={ev.id} className="px-3 py-2 grid grid-cols-2 sm:grid-cols-12 gap-x-2 gap-y-1">
            <div className="col-span-2 sm:col-span-3 text-xs text-fg-subtle font-mono">
              {new Date(ev.ts).toLocaleString()}
            </div>
            <div className="col-span-1 sm:col-span-2 text-xs">{ev.actor_name || '(system)'}</div>
            <div className="col-span-1 sm:col-span-2 text-xs font-mono break-all">{ev.action}</div>
            <div className="col-span-2 sm:col-span-3 text-xs text-fg-muted break-all">{ev.target_type}: {ev.target_name || ev.target_id}</div>
            <div className="col-span-2 text-xs text-fg-subtle font-mono truncate" title={ev.detail}>
              {ev.detail.slice(0, 30)}
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}
