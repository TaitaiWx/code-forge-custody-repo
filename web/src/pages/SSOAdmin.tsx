import { useEffect, useState } from 'react'
import { ApiError, SSOAdmin, type SSOProviderRow } from '../api'
import { useToast } from '../components/Toast'

// Admin-only SSO provider config — add/remove SAML and OIDC IdPs at runtime
// without restarting the server. Providers added via env vars
// (FORGED_OIDC_PROVIDERS / FORGED_SAML_PROVIDERS) show up tagged "env" and
// can't be deleted from the UI; everything else is "db" and CRUD-able.
//
// On submit we POST the provider config; the backend dials the IdP's discovery
// / metadata endpoint synchronously, so a typo'd issuer URL or unreachable
// metadata host fails loudly here, not silently on the next user login.

type Kind = 'oidc' | 'saml'

export default function SSOAdminPage() {
  const toast = useToast()
  const [rows, setRows] = useState<SSOProviderRow[]>([])
  const [error, setError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [draftKind, setDraftKind] = useState<Kind>('oidc')
  const [draftName, setDraftName] = useState('')
  const [draftDisplay, setDraftDisplay] = useState('')
  const [draftJSON, setDraftJSON] = useState(oidcSample())
  const [submitting, setSubmitting] = useState(false)

  async function load() {
    try {
      setRows(await SSOAdmin.list())
      setError(null)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'load failed')
    }
  }

  useEffect(() => {
    load()
  }, [])

  async function submit() {
    let config: Record<string, unknown>
    try {
      config = JSON.parse(draftJSON)
    } catch (e) {
      toast.error('config is not valid JSON')
      return
    }
    setSubmitting(true)
    try {
      await SSOAdmin.upsert({
        kind: draftKind,
        name: draftName.trim(),
        display_name: draftDisplay.trim(),
        config,
      })
      toast.success(`provider ${draftName} saved`)
      setCreating(false)
      setDraftName('')
      setDraftDisplay('')
      setDraftJSON(draftKind === 'oidc' ? oidcSample() : samlSample())
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'save failed')
    } finally {
      setSubmitting(false)
    }
  }

  async function remove(kind: string, name: string) {
    if (!confirm(`Delete ${kind} provider "${name}"? Users currently mid-login via this IdP will be kicked.`)) {
      return
    }
    try {
      await SSOAdmin.remove(kind, name)
      toast.success('provider removed')
      load()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'delete failed')
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex items-baseline justify-between">
        <div>
          <h1 className="text-xl font-semibold">SSO Providers</h1>
          <div className="text-xs text-fg-subtle mt-1">
            Add SAML / OIDC identity providers without restarting forged. Env-defined providers (FORGED_*_PROVIDERS) are read-only here.
          </div>
        </div>
        <button onClick={load} className="btn-ghost text-xs">refresh</button>
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="panel p-4">
        <div className="flex items-center justify-between mb-3">
          <div className="text-sm font-semibold">Configured providers ({rows.length})</div>
          <button onClick={() => setCreating(!creating)} className="btn-primary text-xs">
            {creating ? 'cancel' : '+ add provider'}
          </button>
        </div>

        {creating && (
          <div className="border border-line rounded p-3 mb-4 space-y-3 bg-bg-elevated">
            <div className="flex gap-3">
              <label className="text-xs">
                Kind
                <select
                  value={draftKind}
                  onChange={(e) => {
                    const k = e.target.value as Kind
                    setDraftKind(k)
                    setDraftJSON(k === 'oidc' ? oidcSample() : samlSample())
                  }}
                  className="block input text-sm mt-1"
                >
                  <option value="oidc">OIDC</option>
                  <option value="saml">SAML</option>
                </select>
              </label>
              <label className="text-xs flex-1">
                Name (slug, [a-z0-9_-])
                <input
                  value={draftName}
                  onChange={(e) => setDraftName(e.target.value)}
                  placeholder="okta"
                  className="block input text-sm mt-1 w-full"
                />
              </label>
              <label className="text-xs flex-1">
                Display name (button label)
                <input
                  value={draftDisplay}
                  onChange={(e) => setDraftDisplay(e.target.value)}
                  placeholder="Sign in with Okta"
                  className="block input text-sm mt-1 w-full"
                />
              </label>
            </div>
            <label className="text-xs block">
              Config (JSON)
              <textarea
                value={draftJSON}
                onChange={(e) => setDraftJSON(e.target.value)}
                rows={draftKind === 'saml' ? 12 : 6}
                spellCheck={false}
                className="block input text-xs font-mono mt-1 w-full"
              />
            </label>
            <div className="flex justify-end gap-2">
              <button onClick={() => setCreating(false)} className="btn-ghost text-xs">cancel</button>
              <button onClick={submit} disabled={submitting || !draftName} className="btn-primary text-xs">
                {submitting ? 'validating with IdP…' : 'save'}
              </button>
            </div>
          </div>
        )}

        {rows.length === 0 ? (
          <div className="text-sm text-fg-subtle">No providers configured.</div>
        ) : (
          <table className="w-full text-sm">
            <thead className="text-xs text-fg-subtle">
              <tr>
                <th className="text-left py-1">Kind</th>
                <th className="text-left py-1">Name</th>
                <th className="text-left py-1">Display</th>
                <th className="text-left py-1">Source</th>
                <th />
              </tr>
            </thead>
            <tbody className="rows-table">
              {rows.map((p) => (
                <tr key={`${p.kind}/${p.name}`}>
                  <td className="py-2 font-mono text-xs uppercase">{p.kind}</td>
                  <td className="py-2 font-mono">{p.name}</td>
                  <td className="py-2">{p.display_name}</td>
                  <td className="py-2">
                    <span
                      className={
                        p.source === 'env'
                          ? 'text-[11px] px-1.5 py-0.5 rounded bg-amber-900/40 text-amber-200'
                          : 'text-[11px] px-1.5 py-0.5 rounded bg-emerald-900/40 text-emerald-200'
                      }
                    >
                      {p.source}
                    </span>
                  </td>
                  <td className="py-2 text-right">
                    {p.source === 'db' && (
                      <button onClick={() => remove(p.kind, p.name)} className="btn-ghost text-xs">
                        delete
                      </button>
                    )}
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

function oidcSample(): string {
  return JSON.stringify(
    {
      issuer: 'https://accounts.example.com',
      client_id: 'forged-prod',
      client_secret: '••••',
      scopes: ['openid', 'profile', 'email'],
    },
    null,
    2,
  )
}

function samlSample(): string {
  return JSON.stringify(
    {
      entity_id: '',
      idp_metadata_url: 'https://idp.example.com/saml/metadata',
      idp_metadata_xml: '',
      sp_cert_pem: '-----BEGIN CERTIFICATE-----\\n...\\n-----END CERTIFICATE-----',
      sp_key_pem: '-----BEGIN PRIVATE KEY-----\\n...\\n-----END PRIVATE KEY-----',
    },
    null,
    2,
  )
}
