import { Button, Card, Input } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import {
  ApiError, Packages as PkgAPI, RegistryTokens, type Package, type RegistryToken,
} from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import viewStyles from './Packages.module.css'

// Combined Packages page: lists user's packages across all 4 registries +
// manages registry tokens (the things you paste into `docker login` / `npm config`).
export default function Packages() {
  const t = useT()
  const toast = useToast()
  const [params] = useSearchParams()
  const owner = params.get('owner') || ''
  const [pkgs, setPkgs] = useState<Package[] | null>(null)
  const [tokens, setTokens] = useState<RegistryToken[]>([])
  const [error, setError] = useState<string | null>(null)
  const [showCreateToken, setShowCreateToken] = useState(false)
  const [newTokenName, setNewTokenName] = useState('')
  const [createdToken, setCreatedToken] = useState<{ name: string; token: string } | null>(null)

  useEffect(() => {
    setPkgs(null)
    setError(null)
    let current = true
    const packages = owner ? PkgAPI.listOwner(owner) : PkgAPI.listMine()
    packages.then((items) => { if (current) setPkgs(items) })
      .catch((e) => { if (current) setError(e instanceof ApiError ? e.message : 'load failed') })
    return () => { current = false }
  }, [owner])

  useEffect(() => {
    RegistryTokens.list().then(setTokens).catch(() => {})
  }, [])

  async function createToken(e: React.FormEvent) {
    e.preventDefault()
    try {
      const r = await RegistryTokens.create(newTokenName)
      setCreatedToken({ name: r.name, token: r.token })
      setNewTokenName('')
      setShowCreateToken(false)
      RegistryTokens.list().then(setTokens)
      toast.success(t('packages.token.created'))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'create failed')
    }
  }

  async function deleteToken(id: number) {
    if (!confirm(t('packages.token.confirmDelete'))) return
    try {
      await RegistryTokens.delete(id)
      setTokens(tokens.filter((t) => t.id !== id))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'delete failed')
    }
  }

  function copy(s: string) {
    navigator.clipboard.writeText(s)
    toast.success(t('common.copied'))
  }

  return (
    <div className={viewStyles['section']}>
      <div>
        <h1 className={viewStyles['heading']}>{t('packages.title')}</h1>
        <p className={viewStyles['description']}>{t('packages.help')}</p>
      </div>

      {error && <div className="validation-message">{error}</div>}

      {/* Tokens panel */}
      <Card padding="none" className={viewStyles['section-2']}>
        <div className="split-header">
          <div>
            <div className={viewStyles['detail']}>{t('packages.token.section')}</div>
            <p className="supporting-caption">{t('packages.token.help')}</p>
          </div>
          <Button variant="solid" size="small" onClick={() => setShowCreateToken((v) => !v)} className={viewStyles['action']}>
            {t('packages.token.new')}
          </Button>
        </div>

        {showCreateToken && (
          <form onSubmit={createToken} className={viewStyles['form']}>
            <Input
              autoFocus required
              placeholder="token name (e.g. my-laptop)"
              value={newTokenName}
              onChange={(e) => setNewTokenName(e.target.value)}
              className={viewStyles['field']}
            />
            <Button type="submit" variant="solid" size="small" className={viewStyles['action-small']}>{t('common.create')}</Button>
          </form>
        )}

        {createdToken && (
          <div className={viewStyles['section-3']}>
            <div className={viewStyles['status']}>{t('packages.token.saveNow')}</div>
            <div className="inline-controls">
              <code className={viewStyles['code']}>
                {createdToken.token}
              </code>
              <Button variant="ghost" color="neutral" size="small" onClick={() => copy(createdToken.token)} className={viewStyles['action']}>copy</Button>
            </div>
            <Button variant="ghost" color="neutral" size="small" onClick={() => setCreatedToken(null)} className={viewStyles['action']}>{t('common.dismiss')}</Button>
          </div>
        )}

        <div className={`rows-inset ${viewStyles['action-small']}`}>
          {tokens.length === 0 && <div className={viewStyles['detail-muted']}>{t('packages.token.none')}</div>}
          {tokens.map((tk) => (
            <div key={tk.id} className={viewStyles['toolbar']}>
              <div>
                <div className={viewStyles['content']}>{tk.name}</div>
                <div className="quiet-caption">
                  {t('packages.token.created')}: {new Date(tk.created_at).toLocaleString()}
                  {tk.last_used_at && ` · ${t('packages.token.lastUsed')}: ${new Date(tk.last_used_at).toLocaleString()}`}
                </div>
              </div>
              <Button variant="ghost" color="neutral" size="small" onClick={() => deleteToken(tk.id)} className="validation-caption">
                {t('common.delete')}
              </Button>
            </div>
          ))}
        </div>
      </Card>

      {/* Quickstart */}
      <Card padding="none" className={viewStyles['section-4']}>
        <div className={viewStyles['detail']}>{t('packages.quickstart.title')}</div>
        <pre className={viewStyles['code-compact']}>
{`# Docker
docker login <forge-host>
docker tag myimage <forge-host>/<your-username>/myimage:v1
docker push <forge-host>/<your-username>/myimage:v1

# npm
npm config set //<forge-host>/api/registry/npm/:_authToken <your-token>
npm publish --registry https://<forge-host>/api/registry/npm/
# package.json name: @${owner || '<your-username>'}/my-package

# Maven (pom.xml)
<distributionManagement>
  <repository><url>https://<forge-host>/api/registry/maven/<your-username>/</url></repository>
</distributionManagement>

# PyPI (twine)
twine upload --repository-url https://<forge-host>/api/registry/pypi/ -u <username> -p <token> dist/*`}
        </pre>
      </Card>

      {/* Packages list */}
      <Card padding="none" className={viewStyles['section-2']}>
        <div className="split-controls">
          <div className={viewStyles['detail']}>{owner ? t('packages.list.owner', { owner }) : t('packages.list.title')}</div>
          {owner && <Link className={`btn-ghost ${viewStyles['action']}`} to="/packages">{t('packages.list.title')}</Link>}
        </div>
        {pkgs === null ? (
          <div className="quiet-caption">{t('common.loading')}</div>
        ) : pkgs.length === 0 ? (
          <div className="quiet-caption">{t('packages.list.empty')}</div>
        ) : (
          <div className="rows-inset">
            {pkgs.map((p) => (
              <div key={p.id} className={viewStyles['row']}>
                <span className={viewStyles['identifier']}>{p.registry}</span>
                <span className="code-copy">{p.scope ? `${p.scope}/` : ''}{p.name}</span>
                <span className={viewStyles['caption']}>
                  {p.version_count} {t('packages.versions')} · {new Date(p.updated_at).toLocaleDateString()}
                </span>
              </div>
            ))}
          </div>
        )}
      </Card>
    </div>
  )
}
