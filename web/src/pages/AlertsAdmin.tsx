import { useEffect, useState } from 'react'
import { ApiError, Alerts, type Alert } from '../api'
import { useToast } from '../components/Toast'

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
    <div className="space-y-6">
      <div className="flex items-baseline justify-between">
        <div>
          <h1 className="text-xl font-semibold">Alerts</h1>
          <div className="text-xs text-fg-subtle mt-1">
            POST a webhook when a metric crosses a threshold. Re-fires on recovery. Evaluated every 30s.
          </div>
        </div>
        <button onClick={load} className="btn-ghost text-xs">refresh</button>
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="panel p-4">
        <div className="flex items-center justify-between mb-3">
          <div className="text-sm font-semibold">Configured ({rows.length})</div>
          <button onClick={() => setCreating(!creating)} className="btn-primary text-xs">
            {creating ? 'cancel' : '+ add alert'}
          </button>
        </div>

        {creating && (
          <div className="border border-line rounded p-3 mb-4 space-y-3 bg-bg-elevated">
            <div className="grid grid-cols-2 gap-3">
              <label className="text-xs">
                Name
                <input
                  value={draft.name}
                  onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                  placeholder="prod-queue-jam"
                  className="block input text-sm mt-1 w-full"
                />
              </label>
              <label className="text-xs">
                Metric
                <select
                  value={draft.metric}
                  onChange={(e) => setDraft({ ...draft, metric: e.target.value })}
                  className="block input text-sm mt-1 w-full"
                >
                  {METRICS.map((m) => (
                    <option key={m.key} value={m.key}>{m.label}</option>
                  ))}
                </select>
              </label>
              <label className="text-xs">
                Operator
                <select
                  value={draft.op}
                  onChange={(e) => setDraft({ ...draft, op: e.target.value as '>' | '<' })}
                  className="block input text-sm mt-1 w-full"
                >
                  <option value=">">{'>'}</option>
                  <option value="<">{'<'}</option>
                </select>
              </label>
              <label className="text-xs">
                Threshold
                <input
                  type="number"
                  value={draft.threshold}
                  onChange={(e) => setDraft({ ...draft, threshold: parseFloat(e.target.value) })}
                  className="block input text-sm mt-1 w-full"
                />
              </label>
              <label className="text-xs col-span-2">
                Webhook URL
                <input
                  value={draft.webhook_url}
                  onChange={(e) => setDraft({ ...draft, webhook_url: e.target.value })}
                  placeholder="https://hooks.slack.com/services/..."
                  className="block input text-sm mt-1 w-full"
                />
              </label>
              <label className="text-xs">
                Transformer
                <select
                  value={draft.transformer}
                  onChange={(e) => setDraft({ ...draft, transformer: e.target.value as 'raw' | 'slack' })}
                  className="block input text-sm mt-1 w-full"
                >
                  <option value="slack">slack ({`{text:...}`})</option>
                  <option value="raw">raw JSON payload</option>
                </select>
              </label>
              <label className="text-xs flex items-end gap-2">
                <input
                  type="checkbox"
                  checked={draft.enabled}
                  onChange={(e) => setDraft({ ...draft, enabled: e.target.checked })}
                  className="mb-1"
                />
                <span className="mb-1">enabled</span>
              </label>
            </div>
            <div className="flex justify-end gap-2">
              <button onClick={() => setCreating(false)} className="btn-ghost text-xs">cancel</button>
              <button onClick={submit} disabled={!draft.name || !draft.webhook_url} className="btn-primary text-xs">
                save
              </button>
            </div>
          </div>
        )}

        {rows.length === 0 ? (
          <div className="text-sm text-fg-subtle">No alerts configured.</div>
        ) : (
          <table className="w-full text-sm">
            <thead className="text-xs text-fg-subtle">
              <tr>
                <th className="text-left py-1">Name</th>
                <th className="text-left py-1">Rule</th>
                <th className="text-left py-1">State</th>
                <th className="text-left py-1">Last value</th>
                <th />
              </tr>
            </thead>
            <tbody className="rows-table">
              {rows.map((a) => (
                <tr key={a.id}>
                  <td className="py-2 font-mono">{a.name}</td>
                  <td className="py-2 text-xs font-mono">
                    {a.metric} {a.op} {a.threshold}
                  </td>
                  <td className="py-2">
                    <span
                      className={
                        a.state === 'firing'
                          ? 'text-[11px] px-1.5 py-0.5 rounded bg-red-900/40 text-red-200'
                          : 'text-[11px] px-1.5 py-0.5 rounded bg-emerald-900/40 text-emerald-200'
                      }
                    >
                      {a.state}
                    </span>
                  </td>
                  <td className="py-2 font-mono text-xs">{a.last_value.toFixed(2)}</td>
                  <td className="py-2 text-right space-x-2">
                    <button onClick={() => test(a.id)} className="btn-ghost text-xs">test</button>
                    <button onClick={() => remove(a.id)} className="btn-ghost text-xs">delete</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  )
}
