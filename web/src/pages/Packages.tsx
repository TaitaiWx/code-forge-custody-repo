import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import {
  ApiError, Packages as PkgAPI, RegistryTokens, type Package, type RegistryToken,
} from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'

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
    <div className="space-y-6">
      <div>
        <h1 className="text-xl font-semibold">{t('packages.title')}</h1>
        <p className="text-sm text-fg-muted mt-1">{t('packages.help')}</p>
      </div>

      {error && <div className="text-sm text-red-400">{error}</div>}

      {/* Tokens panel */}
      <div className="panel p-4 space-y-3">
        <div className="flex items-center justify-between">
          <div>
            <div className="text-sm font-semibold">{t('packages.token.section')}</div>
            <p className="text-xs text-fg-muted">{t('packages.token.help')}</p>
          </div>
          <button onClick={() => setShowCreateToken((v) => !v)} className="btn-primary text-xs">
            {t('packages.token.new')}
          </button>
        </div>

        {showCreateToken && (
          <form onSubmit={createToken} className="flex gap-2 items-end">
            <input
              autoFocus required
              placeholder="token name (e.g. my-laptop)"
              value={newTokenName}
              onChange={(e) => setNewTokenName(e.target.value)}
              className="input flex-1 text-sm"
            />
            <button className="btn-primary text-sm">{t('common.create')}</button>
          </form>
        )}

        {createdToken && (
          <div className="border border-amber-700/50 bg-amber-950/20 rounded p-3 space-y-2">
            <div className="text-xs text-amber-400">{t('packages.token.saveNow')}</div>
            <div className="flex items-center gap-2">
              <code className="font-mono text-xs flex-1 break-all bg-bg-subtle border border-line rounded px-2 py-1">
                {createdToken.token}
              </code>
              <button onClick={() => copy(createdToken.token)} className="btn-ghost text-xs">copy</button>
            </div>
            <button onClick={() => setCreatedToken(null)} className="btn-ghost text-xs">{t('common.dismiss')}</button>
          </div>
        )}

        <div className="rows-inset text-sm">
          {tokens.length === 0 && <div className="text-fg-subtle text-xs py-2">{t('packages.token.none')}</div>}
          {tokens.map((tk) => (
            <div key={tk.id} className="flex items-center justify-between py-2">
              <div>
                <div className="font-mono">{tk.name}</div>
                <div className="text-xs text-fg-subtle">
                  {t('packages.token.created')}: {new Date(tk.created_at).toLocaleString()}
                  {tk.last_used_at && ` · ${t('packages.token.lastUsed')}: ${new Date(tk.last_used_at).toLocaleString()}`}
                </div>
              </div>
              <button onClick={() => deleteToken(tk.id)} className="btn-ghost text-xs text-red-400">
                {t('common.delete')}
              </button>
            </div>
          ))}
        </div>
      </div>

      {/* Quickstart */}
      <div className="panel p-4 space-y-2">
        <div className="text-sm font-semibold">{t('packages.quickstart.title')}</div>
        <pre className="bg-bg-subtle border border-line rounded p-2 text-xs font-mono whitespace-pre-wrap">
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
      </div>

      {/* Packages list */}
      <div className="panel p-4 space-y-3">
        <div className="flex items-center justify-between gap-2">
          <div className="text-sm font-semibold">{owner ? t('packages.list.owner', { owner }) : t('packages.list.title')}</div>
          {owner && <Link className="btn-ghost text-xs" to="/packages">{t('packages.list.title')}</Link>}
        </div>
        {pkgs === null ? (
          <div className="text-xs text-fg-subtle">{t('common.loading')}</div>
        ) : pkgs.length === 0 ? (
          <div className="text-xs text-fg-subtle">{t('packages.list.empty')}</div>
        ) : (
          <div className="rows-inset">
            {pkgs.map((p) => (
              <div key={p.id} className="flex items-center gap-3 py-2">
                <span className="text-[10px] uppercase font-mono text-accent w-16">{p.registry}</span>
                <span className="text-sm font-mono">{p.scope ? `${p.scope}/` : ''}{p.name}</span>
                <span className="ml-auto text-xs text-fg-subtle">
                  {p.version_count} {t('packages.versions')} · {new Date(p.updated_at).toLocaleDateString()}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
