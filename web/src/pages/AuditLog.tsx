import { Alert, Button, Card, Empty, Input, LoadingState, Select, SelectItem, TextLink } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Audit, type AuditEvent } from '../api'
import { useT } from '../i18n'
import viewStyles from './AuditLog.module.css'

const ALL_TARGETS = '__all__'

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
    <div className={viewStyles['section']}>
      <div>
        <h1 className={viewStyles['heading']}>{t('audit.title')}</h1>
        <p className={viewStyles['description']}>{t('audit.help')}</p>
      </div>
      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <div className={viewStyles['row']}>
        <div>
          <label className={viewStyles['field-label']} htmlFor="audit-action">action</label>
          <Input id="audit-action" className={viewStyles['audit-action-field']} placeholder="e.g. repo.delete"
            value={filter.action} onChange={(e) => setFilter({ ...filter, action: e.target.value })} />
        </div>
        <div>
          <label id="audit-target-label" className={viewStyles['field-label']} htmlFor="audit-target">target_type</label>
          <Select
            id="audit-target"
            aria-label="target_type"
            aria-labelledby="audit-target-label"
            size="small"
            className={viewStyles['audit-target-choice']}
            value={filter.target_type || ALL_TARGETS}
            onChange={(value) => setFilter({ ...filter, target_type: value === ALL_TARGETS ? '' : value })}
          >
            <SelectItem value={ALL_TARGETS}>{t('audit.allTargets')}</SelectItem>
            <SelectItem value="org">org</SelectItem>
            <SelectItem value="repo">repo</SelectItem>
            <SelectItem value="user">user</SelectItem>
            <SelectItem value="secret">secret</SelectItem>
          </Select>
        </div>
        <Button variant="solid" size="small" className={viewStyles['action']} disabled={loading} onClick={load}>{t('audit.refresh')}</Button>
        <TextLink className={viewStyles['action']} href={Audit.exportCSV(appliedQuery)}>{t('audit.exportCSV')}</TextLink>
      </div>

      <Card padding="none" className={`rows ${viewStyles['detail']}`}>
        {loading && <LoadingState size="small" label={t('common.loading')} />}
        {rows.length === 0 && !loading && <Empty size="small" description={t('audit.empty')} />}
        {rows.map((ev) => (
          <div key={ev.id} className={viewStyles['grid']}>
            <div className={viewStyles['detail-muted']}>
              {new Date(ev.ts).toLocaleString()}
            </div>
            <div className={viewStyles['detail-2']}>{ev.actor_name || '(system)'}</div>
            <div className={viewStyles['detail-3']}>{ev.action}</div>
            <div className={viewStyles['detail-4']}>{ev.target_type}: {ev.target_name || ev.target_id}</div>
            <div className={viewStyles['title']} title={ev.detail}>
              {ev.detail.slice(0, 30)}
            </div>
          </div>
        ))}
      </Card>
    </div>
  )
}
