import { Button, Card, Checkbox, Input, Select, SelectItem } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, Alerts, type Alert } from '../api'
import { useToast } from '../components/Toast'
import viewStyles from './AlertsAdmin.module.css'

// Threshold-based alerts. Each rule fires a webhook on state transition
// (ok→firing) and again on recovery (firing→ok). Backed by a 30s evaluator
// goroutine on the server; admin only writes the rule.
//
// Available metrics (closed set, must match store.ValidAlertMetrics):
const METRICS = [
  { key: 'ci_queue_depth', label: 'CI queue depth' },
  { key: 'ci_active_jobs', label: 'CI active jobs' },
  { key: 'disk_pct', label: 'Disk usage %' },
  { key: 'webhook_pending', label: 'Webhook pending deliveries' },
  { key: 'failed_pushes_5m', label: 'Failed pushes in last 5 min' },
]

export default function AlertsAdminPage() {
  const toast = useToast()
  const [rows, setRows] = useState<Alert[]>([])
  const [error, setError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [draft, setDraft] = useState({
    name: '',
    metric: 'ci_queue_depth',
    op: '>' as '>' | '<',
    threshold: 50,
    webhook_url: '',
    transformer: 'slack' as 'raw' | 'slack',
    enabled: true,
  })

  async function load() {
    try {
      setRows((await Alerts.list()) ?? [])
      setError(null)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'load failed')
    }
  }
  useEffect(() => { load() }, [])

  async function submit() {
    try {
      await Alerts.upsert(draft)
      toast.success('alert saved')
      setCreating(false)
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'save failed')
    }
  }

  async function remove(id: number) {
    if (!confirm('Delete this alert? Future threshold breaches will not notify.')) return
    try {
      await Alerts.remove(id)
      toast.success('removed')
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'delete failed')
    }
  }

  async function test(id: number) {
    try {
      await Alerts.test(id)
      toast.success('test webhook delivered')
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'webhook delivery failed')
    }
  }

  return (
    <div className={viewStyles['alerts-admin-page-section']}>
      <div className={viewStyles['alerts-admin-page-split']}>
        <div>
          <h1 className={viewStyles['alerts-admin-page-heading']}>Alerts</h1>
          <div className={viewStyles['alerts-admin-page-detail']}>
            POST a webhook when a metric crosses a threshold. Re-fires on recovery. Evaluated every 30s.
          </div>
        </div>
        <Button variant="ghost" color="neutral" size="small" onClick={load} className={viewStyles['alerts-admin-page-action']}>refresh</Button>
      </div>
      {error && <div className="validation-message">{error}</div>}

      <Card padding="none" className={viewStyles['alerts-admin-page-content']}>
        <div className={viewStyles['alerts-admin-page-toolbar']}>
          <div className={viewStyles['alerts-admin-page-detail-small']}>Configured ({rows.length})</div>
          <Button variant="solid" size="small" onClick={() => setCreating(!creating)} className={viewStyles['alerts-admin-page-action']}>
            {creating ? 'cancel' : '+ add alert'}
          </Button>
        </div>

        {creating && (
          <div className={viewStyles['alerts-admin-page-section-2']}>
            <div className={viewStyles['alerts-admin-page-grid']}>
              <label className={viewStyles['alerts-admin-page-action']}>
                Name
                <Input
                  value={draft.name}
                  onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                  placeholder="prod-queue-jam"
                  className={viewStyles['alerts-admin-page-field']}
                />
              </label>
              <label className={viewStyles['alerts-admin-page-action']}>
                Metric
                <Select size="small"
                  value={draft.metric}
                  onChange={(value) => setDraft({ ...draft, metric: value })}
                  className={viewStyles['alerts-admin-page-field']}
                >
                  {METRICS.map((m) => (
                    <SelectItem key={m.key} value={m.key}>{m.label}</SelectItem>
                  ))}
                </Select>
              </label>
              <label className={viewStyles['alerts-admin-page-action']}>
                Operator
                <Select size="small"
                  value={draft.op}
                  onChange={(value) => setDraft({ ...draft, op: value as '>' | '<' })}
                  className={viewStyles['alerts-admin-page-field']}
                >
                  <SelectItem value=">">{'>'}</SelectItem>
                  <SelectItem value="<">{'<'}</SelectItem>
                </Select>
              </label>
              <label className={viewStyles['alerts-admin-page-action']}>
                Threshold
                <Input
                  type="number"
                  value={draft.threshold}
                  onChange={(e) => setDraft({ ...draft, threshold: parseFloat(e.target.value) })}
                  className={viewStyles['alerts-admin-page-field']}
                />
              </label>
              <label className={viewStyles['alerts-admin-page-field-label']}>
                Webhook URL
                <Input
                  value={draft.webhook_url}
                  onChange={(e) => setDraft({ ...draft, webhook_url: e.target.value })}
                  placeholder="https://hooks.slack.com/services/..."
                  className={viewStyles['alerts-admin-page-field']}
                />
              </label>
              <label className={viewStyles['alerts-admin-page-action']}>
                Transformer
                <Select size="small"
                  value={draft.transformer}
                  onChange={(value) => setDraft({ ...draft, transformer: value as 'raw' | 'slack' })}
                  className={viewStyles['alerts-admin-page-field']}
                >
                  <SelectItem value="slack">slack ({`{text:...}`})</SelectItem>
                  <SelectItem value="raw">raw JSON payload</SelectItem>
                </Select>
              </label>
              <div className={viewStyles['alerts-admin-page-field-label-compact']}><Checkbox checked={draft.enabled} onChange={(checked) => setDraft({ ...draft, enabled: checked })} className={viewStyles['alerts-admin-page-field-2']}><span className={viewStyles['alerts-admin-page-field-2']}>enabled</span></Checkbox></div>
            </div>
            <div className={viewStyles['alerts-admin-page-row']}>
              <Button variant="ghost" color="neutral" size="small" onClick={() => setCreating(false)} className={viewStyles['alerts-admin-page-action']}>cancel</Button>
              <Button variant="solid" size="small" onClick={submit} disabled={!draft.name || !draft.webhook_url} className={viewStyles['alerts-admin-page-action']}>
                save
              </Button>
            </div>
          </div>
        )}

        {rows.length === 0 ? (
          <div className="quiet-copy">No alerts configured.</div>
        ) : (
          <table className={viewStyles['alerts-admin-page-table']}>
            <thead className="quiet-caption">
              <tr>
                <th className={viewStyles['alerts-admin-page-column-heading']}>Name</th>
                <th className={viewStyles['alerts-admin-page-column-heading']}>Rule</th>
                <th className={viewStyles['alerts-admin-page-column-heading']}>State</th>
                <th className={viewStyles['alerts-admin-page-column-heading']}>Last value</th>
                <th />
              </tr>
            </thead>
            <tbody className="rows-table">
              {rows.map((a) => (
                <tr key={a.id}>
                  <td className={viewStyles['alerts-admin-page-cell']}>{a.name}</td>
                  <td className={viewStyles['alerts-admin-page-cell-compact']}>
                    {a.metric} {a.op} {a.threshold}
                  </td>
                  <td className={viewStyles['alerts-admin-page-cell-2']}>
                    <span
                      className={
                        a.state === 'firing'
                          ? viewStyles['alerts-admin-page-error']
                          : viewStyles['alerts-admin-page-success']
                      }
                    >
                      {a.state}
                    </span>
                  </td>
                  <td className={viewStyles['alerts-admin-page-cell-compact']}>{a.last_value.toFixed(2)}</td>
                  <td className={viewStyles['alerts-admin-page-cell-right-aligned']}>
                    <Button variant="ghost" color="neutral" size="small" onClick={() => test(a.id)} className={viewStyles['alerts-admin-page-action']}>test</Button>
                    <Button variant="ghost" color="neutral" size="small" onClick={() => remove(a.id)} className={viewStyles['alerts-admin-page-action']}>delete</Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </div>
  )
}
