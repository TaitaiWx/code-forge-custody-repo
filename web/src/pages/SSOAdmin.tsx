import { Button, Card, Input, Select, SelectItem, Textarea } from 'minerva-design'
import { confirm } from '../components/Confirm'
import { useEffect, useState } from 'react'
import { ApiError, SSOAdmin, type SSOProviderRow } from '../api'
import { useToast } from '../components/Toast'
import viewStyles from './SSOAdmin.module.css'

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
    if (!(await confirm(`Delete ${kind} provider "${name}"? Users currently mid-login via this IdP will be kicked.`))) {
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
    <div className={viewStyles['sso-admin-page-section']}>
      <div className={viewStyles['sso-admin-page-split']}>
        <div>
          <h1 className={viewStyles['sso-admin-page-heading']}>SSO Providers</h1>
          <div className={viewStyles['sso-admin-page-detail']}>
            Add SAML / OIDC identity providers without restarting forged. Env-defined providers (FORGED_*_PROVIDERS) are read-only here.
          </div>
        </div>
        <Button variant="ghost" color="neutral" size="small" onClick={load} className={viewStyles['sso-admin-page-action']}>refresh</Button>
      </div>
      {error && <div className="validation-message">{error}</div>}

      <Card padding="none" className={viewStyles['sso-admin-page-content']}>
        <div className={viewStyles['sso-admin-page-toolbar']}>
          <div className={viewStyles['sso-admin-page-detail-small']}>Configured providers ({rows.length})</div>
          <Button variant="solid" size="small" onClick={() => setCreating(!creating)} className={viewStyles['sso-admin-page-action']}>
            {creating ? 'cancel' : '+ add provider'}
          </Button>
        </div>

        {creating && (
          <div className={viewStyles['sso-admin-page-section-2']}>
            <div className={viewStyles['sso-admin-page-row']}>
              <label className={viewStyles['sso-admin-page-action']}>
                Kind
                <Select size="small"
                  value={draftKind}
                  onChange={(value) => {
                    const k = value as Kind
                    setDraftKind(k)
                    setDraftJSON(k === 'oidc' ? oidcSample() : samlSample())
                  }}
                  className={viewStyles['sso-admin-page-choice']}
                >
                  <SelectItem value="oidc">OIDC</SelectItem>
                  <SelectItem value="saml">SAML</SelectItem>
                </Select>
              </label>
              <label className={viewStyles['sso-admin-page-field-label']}>
                Name (slug, [a-z0-9_-])
                <Input
                  value={draftName}
                  onChange={(e) => setDraftName(e.target.value)}
                  placeholder="okta"
                  className={viewStyles['sso-admin-page-field']}
                />
              </label>
              <label className={viewStyles['sso-admin-page-field-label']}>
                Display name (button label)
                <Input
                  value={draftDisplay}
                  onChange={(e) => setDraftDisplay(e.target.value)}
                  placeholder="Sign in with Okta"
                  className={viewStyles['sso-admin-page-field']}
                />
              </label>
            </div>
            <label className={viewStyles['sso-admin-page-field-label-compact']}>
              Config (JSON)
              <Textarea
                value={draftJSON}
                onChange={(e) => setDraftJSON(e.target.value)}
                rows={draftKind === 'saml' ? 12 : 6}
                spellCheck={false}
                className={viewStyles['sso-admin-page-editor']}
              />
            </label>
            <div className={viewStyles['sso-admin-page-row-spaced']}>
              <Button variant="ghost" color="neutral" size="small" onClick={() => setCreating(false)} className={viewStyles['sso-admin-page-action']}>cancel</Button>
              <Button variant="solid" size="small" onClick={submit} disabled={submitting || !draftName} className={viewStyles['sso-admin-page-action']}>
                {submitting ? 'validating with IdP…' : 'save'}
              </Button>
            </div>
          </div>
        )}

        {rows.length === 0 ? (
          <div className="quiet-copy">No providers configured.</div>
        ) : (
          <table className={viewStyles['sso-admin-page-table']}>
            <thead className="quiet-caption">
              <tr>
                <th className={viewStyles['sso-admin-page-column-heading']}>Kind</th>
                <th className={viewStyles['sso-admin-page-column-heading']}>Name</th>
                <th className={viewStyles['sso-admin-page-column-heading']}>Display</th>
                <th className={viewStyles['sso-admin-page-column-heading']}>Source</th>
                <th />
              </tr>
            </thead>
            <tbody className="rows-table">
              {rows.map((p) => (
                <tr key={`${p.kind}/${p.name}`}>
                  <td className={viewStyles['sso-admin-page-cell']}>{p.kind}</td>
                  <td className={viewStyles['sso-admin-page-cell-2']}>{p.name}</td>
                  <td className={viewStyles['sso-admin-page-cell-3']}>{p.display_name}</td>
                  <td className={viewStyles['sso-admin-page-cell-3']}>
                    <span
                      className={
                        p.source === 'env'
                          ? viewStyles['sso-admin-page-warning']
                          : viewStyles['sso-admin-page-success']
                      }
                    >
                      {p.source}
                    </span>
                  </td>
                  <td className={viewStyles['sso-admin-page-cell-right-aligned']}>
                    {p.source === 'db' && (
                      <Button variant="ghost" color="neutral" size="small" onClick={() => remove(p.kind, p.name)} className={viewStyles['sso-admin-page-action']}>
                        delete
                      </Button>
                    )}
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
