import { Alert, Button, Card, Empty, Input, SegmentedControl, Tab as MinervaTab, TabList, Tabs } from 'minerva-design'
import { FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import {
  ApiError, Packages as PkgAPI, RegistryTokens,
  type Package, type PackageVersion, type RegistryToken,
} from '../api'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import styles from './Packages.module.css'

type MainTab = 'artifacts' | 'tokens' | 'guide'
type RegistryFilter = 'all' | 'oci' | 'npm' | 'maven' | 'pypi'
type GuideKind = 'oci' | 'npm' | 'maven' | 'pypi'

function normalizeRegistry(registry: string): GuideKind {
  const r = registry.toLowerCase()
  if (r === 'docker' || r === 'oci' || r === 'container') return 'oci'
  if (r === 'npm') return 'npm'
  if (r === 'maven') return 'maven'
  return 'pypi'
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  let val = bytes
  let i = 0
  while (val >= 1024 && i < units.length - 1) {
    val /= 1024
    i += 1
  }
  return `${val >= 10 || i === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[i]}`
}

export default function Packages() {
  const t = useT()
  const toast = useToast()
  const [params] = useSearchParams()
  const owner = params.get('owner') || ''
  useDocumentTitle(t('packages.title'))

  const [tab, setTab] = useState<MainTab>('artifacts')
  const [registryFilter, setRegistryFilter] = useState<RegistryFilter>('all')
  const [guideKind, setGuideKind] = useState<GuideKind>('oci')
  const [query, setQuery] = useState('')
  const [pkgs, setPkgs] = useState<Package[] | null>(null)
  const [tokens, setTokens] = useState<RegistryToken[]>([])
  const [error, setError] = useState<string | null>(null)
  const [showCreateToken, setShowCreateToken] = useState(false)
  const [newTokenName, setNewTokenName] = useState('')
  const [createdToken, setCreatedToken] = useState<{ name: string; token: string } | null>(null)
  const [expandedId, setExpandedId] = useState<number | null>(null)
  const [versionsByPkg, setVersionsByPkg] = useState<Record<number, PackageVersion[] | 'loading'>>({})

  useEffect(() => {
    setPkgs(null)
    setError(null)
    setExpandedId(null)
    let current = true
    const req = owner ? PkgAPI.listOwner(owner) : PkgAPI.listMine()
    req.then((items) => { if (current) setPkgs(items ?? []) })
      .catch((e) => { if (current) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, t])

  useEffect(() => {
    RegistryTokens.list().then(setTokens).catch(() => {})
  }, [])

  const host = typeof window !== 'undefined' ? window.location.host : 'forge.local'
  const origin = typeof window !== 'undefined' ? window.location.origin : 'https://forge.local'
  const ns = owner || '<your-username>'

  const filteredPkgs = useMemo(() => {
    const q = query.trim().toLowerCase()
    return (pkgs ?? []).filter((p) => {
      const kind = normalizeRegistry(p.registry)
      const matchesKind = registryFilter === 'all' || kind === registryFilter
      const fullName = `${p.scope ? `${p.scope}/` : ''}${p.name} ${p.owner}`.toLowerCase()
      return matchesKind && (!q || fullName.includes(q))
    })
  }, [pkgs, registryFilter, query])

  const counts = useMemo(() => {
    const c = { all: 0, oci: 0, npm: 0, maven: 0, pypi: 0 }
    for (const p of pkgs ?? []) {
      c.all += 1
      c[normalizeRegistry(p.registry)] += 1
    }
    return c
  }, [pkgs])

  async function togglePackage(p: Package) {
    if (expandedId === p.id) {
      setExpandedId(null)
      return
    }
    setExpandedId(p.id)
    if (versionsByPkg[p.id]) return
    setVersionsByPkg((prev) => ({ ...prev, [p.id]: 'loading' }))
    try {
      const detail = await PkgAPI.get(p.owner || owner, p.registry, p.name, p.scope || undefined)
      setVersionsByPkg((prev) => ({ ...prev, [p.id]: detail.versions ?? [] }))
    } catch {
      setVersionsByPkg((prev) => ({ ...prev, [p.id]: [] }))
    }
  }

  async function createToken(e: FormEvent) {
    e.preventDefault()
    try {
      const r = await RegistryTokens.create(newTokenName.trim())
      setCreatedToken({ name: r.name, token: r.token })
      setNewTokenName('')
      setShowCreateToken(false)
      RegistryTokens.list().then(setTokens).catch(() => {})
      toast.success(t('packages.token.created'))
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }

  async function deleteToken(id: number) {
    if (!confirm(t('packages.token.confirmDelete'))) return
    try {
      await RegistryTokens.delete(id)
      setTokens((prev) => prev.filter((item) => item.id !== id))
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }

  function copy(value: string) {
    navigator.clipboard.writeText(value)
    toast.success(t('common.copied'))
  }

  function pullCommand(p: Package, version?: string): string {
    const kind = normalizeRegistry(p.registry)
    const ver = version || 'latest'
    if (kind === 'oci') {
      const repoPath = p.scope ? `${p.scope}/${p.name}` : `${p.owner || ns}/${p.name}`
      return `docker pull ${host}/${repoPath}:${ver}`
    }
    if (kind === 'npm') {
      const full = p.scope ? `${p.scope}/${p.name}` : p.name
      return `npm install ${full}@${ver} --registry=${origin}/api/registry/npm/`
    }
    if (kind === 'pypi') {
      return `pip install --index-url ${origin}/api/registry/pypi/simple/ ${p.name}==${ver}`
    }
    return `mvn dependency:get -Dartifact=${p.scope || p.owner}:${p.name}:${ver}`
  }

  const guideSnippets: Record<GuideKind, string> = {
    oci: `# Login with registry token
docker login ${host} -u ${ns}

# Tag & push image
docker tag my-app:latest ${host}/${ns}/my-app:v1.0.0
docker push ${host}/${ns}/my-app:v1.0.0

# Pull image
docker pull ${host}/${ns}/my-app:v1.0.0`,
    npm: `# Configure registry token
npm config set //${host}/api/registry/npm/:_authToken <your-token>

# Publish scoped package (@${ns}/my-pkg in package.json)
npm publish --registry ${origin}/api/registry/npm/`,
    maven: `<!-- Add to pom.xml -->
<distributionManagement>
  <repository>
    <id>forged</id>
    <url>${origin}/api/registry/maven/${ns}/</url>
  </repository>
</distributionManagement>`,
    pypi: `# Upload distributions via twine
twine upload \\
  --repository-url ${origin}/api/registry/pypi/ \\
  -u ${ns} -p <your-token> dist/*`,
  }

  return (
    <div className={styles.page}>
      <header className={styles.pageHeader}>
        <div className={styles.titleBlock}>
          <div className={styles.titleRow}>
            <h1>{owner ? t('packages.list.owner', { owner }) : t('packages.title')}</h1>
            <span className={styles.count}>{pkgs?.length ?? 0}</span>
          </div>
          <p className={styles.subtitle}>{t('packages.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          {owner && (
            <Link className={styles.scopeReset} to="/packages">
              {t('packages.allNamespaces')}
            </Link>
          )}
          <Button
            variant="outline"
            color="neutral"
            size="small"
            onClick={() => setTab('guide')}
            startIcon={<Icon name="terminal" size={14} />}
          >
            {t('packages.tab.guide')}
          </Button>
          <Button
            variant="solid"
            size="small"
            onClick={() => { setTab('tokens'); setShowCreateToken(true) }}
            startIcon={<Icon name="key" size={14} />}
          >
            {t('packages.token.new')}
          </Button>
        </div>
      </header>

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <Tabs value={tab} onChange={(value) => setTab(value as MainTab)} variant="soft" color="primary">
        <TabList>
          <MinervaTab value="artifacts">{t('packages.tab.artifacts')} ({counts.all})</MinervaTab>
          <MinervaTab value="tokens">{t('packages.tab.tokens')} ({tokens.length})</MinervaTab>
          <MinervaTab value="guide">{t('packages.tab.guide')}</MinervaTab>
        </TabList>
      </Tabs>

      {tab === 'artifacts' && (
        <div className={styles.stack}>
          <div className={styles.toolbar}>
            <Input
              size="small"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={t('packages.search')}
              prefix={<Icon name="search" size={14} />}
              className={styles.searchInput}
            />
            <SegmentedControl<RegistryFilter>
              size="small"
              value={registryFilter}
              onChange={setRegistryFilter}
              options={[
                { value: 'all', label: `${t('packages.filter.all')} (${counts.all})` },
                { value: 'oci', label: `OCI / Docker (${counts.oci})` },
                { value: 'npm', label: `npm (${counts.npm})` },
                { value: 'maven', label: `Maven (${counts.maven})` },
                { value: 'pypi', label: `PyPI (${counts.pypi})` },
              ]}
            />
          </div>

          <Card padding="none" className={styles.listCard}>
            {pkgs === null ? (
              <div className={styles.emptyPad}><span className="quiet-copy">{t('common.loading')}</span></div>
            ) : pkgs.length === 0 ? (
              <div className={styles.emptyPad}>
                <Empty
                  size="small"
                  icon={<Icon name="packages" size={26} />}
                  description={t('packages.list.empty')}
                  action={
                    <Button variant="solid" size="small" onClick={() => setTab('guide')}>
                      {t('packages.empty.cta')}
                    </Button>
                  }
                />
              </div>
            ) : filteredPkgs.length === 0 ? (
              <div className={styles.emptyPad}>
                <Empty
                  size="small"
                  icon={<Icon name="search" size={22} />}
                  description={t('dashboard.noResults')}
                  action={
                    <Button variant="link" color="primary" size="small" onClick={() => { setQuery(''); setRegistryFilter('all') }}>
                      {t('dashboard.reset')}
                    </Button>
                  }
                />
              </div>
            ) : (
              filteredPkgs.map((p) => {
                const kind = normalizeRegistry(p.registry)
                const isOpen = expandedId === p.id
                const versions = versionsByPkg[p.id]
                const fullName = `${p.scope ? `${p.scope}/` : ''}${p.name}`
                const latestVersion = Array.isArray(versions) && versions[0] ? versions[0].version : undefined
                return (
                  <div key={p.id} className={styles.pkgBlock}>
                    <button
                      type="button"
                      className={styles.pkgRow}
                      onClick={() => void togglePackage(p)}
                      aria-expanded={isOpen}
                    >
                      <span className={`${styles.protoBadge} ${styles[`proto_${kind}`]}`}>
                        {kind === 'oci' ? 'OCI' : p.registry}
                      </span>
                      <span className={styles.pkgName}>{fullName}</span>
                      <span className={styles.pkgMeta}>
                        {p.version_count} {t('packages.versions')} · {new Date(p.updated_at).toLocaleDateString()}
                      </span>
                      <Icon name={isOpen ? 'chevronDown' : 'chevron'} size={15} className={styles.chevron} />
                    </button>

                    {isOpen && (
                      <div className={styles.pkgDetail}>
                        <div className={styles.pullBar}>
                          <span className={styles.pullLabel}>{t('packages.versions.pullCmd')}</span>
                          <code className={styles.pullCode}>{pullCommand(p, latestVersion)}</code>
                          <Button variant="ghost" color="neutral" size="small" onClick={() => copy(pullCommand(p, latestVersion))} startIcon={<Icon name="copy" size={13} />}>
                            {t('common.copy')}
                          </Button>
                        </div>

                        {versions === 'loading' ? (
                          <div className="quiet-caption">{t('packages.versions.loading')}</div>
                        ) : !versions || versions.length === 0 ? (
                          <div className="quiet-caption">{t('packages.versions.empty')}</div>
                        ) : (
                          <div className={styles.versionTable}>
                            <div className={styles.versionHead}>
                              <span>{t('packages.versions.tag')}</span>
                              <span>{t('packages.versions.digest')}</span>
                              <span>{t('packages.versions.size')}</span>
                              <span>{t('packages.versions.uploaded')}</span>
                            </div>
                            {versions.map((v) => (
                              <div key={v.id} className={styles.versionRow}>
                                <code className={styles.versionTag}>{v.version}</code>
                                <code className={styles.versionDigest}>{v.digest ? v.digest.slice(0, 19) : '—'}</code>
                                <span className={styles.versionSize}>{formatBytes(v.size)}</span>
                                <span className={styles.versionDate}>{new Date(v.uploaded_at).toLocaleDateString()}</span>
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                )
              })
            )}
          </Card>
        </div>
      )}

      {tab === 'tokens' && (
        <Card padding="none" className={styles.panelCard}>
          <div className={styles.panelHead}>
            <div>
              <h2 className={styles.panelTitle}>{t('packages.token.section')}</h2>
              <p className={styles.panelDesc}>{t('packages.token.help')}</p>
            </div>
            <Button variant="solid" size="small" onClick={() => setShowCreateToken((v) => !v)} startIcon={<Icon name="plus" size={14} />}>
              {t('packages.token.new')}
            </Button>
          </div>

          {showCreateToken && (
            <form onSubmit={createToken} className={styles.tokenForm} autoComplete="off">
              <Input
                size="small"
                autoFocus
                required
                name="registry-token-label"
                autoComplete="off"
                placeholder="ci-runner / my-laptop"
                value={newTokenName}
                onChange={(e) => setNewTokenName(e.target.value)}
                className={styles.tokenInput}
              />
              <Button type="submit" variant="solid" size="small" disabled={!newTokenName.trim()}>
                {t('common.create')}
              </Button>
              <Button type="button" variant="ghost" color="neutral" size="small" onClick={() => setShowCreateToken(false)}>
                {t('common.cancel')}
              </Button>
            </form>
          )}

          {createdToken && (
            <div className={styles.createdBox}>
              <div className={styles.createdNotice}>{t('packages.token.saveNow')}</div>
              <div className={styles.createdRow}>
                <code className={styles.createdCode}>{createdToken.token}</code>
                <Button variant="outline" color="neutral" size="small" onClick={() => copy(createdToken.token)} startIcon={<Icon name="copy" size={13} />}>
                  {t('common.copy')}
                </Button>
                <Button variant="ghost" color="neutral" size="small" onClick={() => setCreatedToken(null)}>
                  {t('common.dismiss')}
                </Button>
              </div>
            </div>
          )}

          <div className={styles.tokenList}>
            {tokens.length === 0 ? (
              <div className={styles.mutedRow}>{t('packages.token.none')}</div>
            ) : (
              tokens.map((tk) => (
                <div key={tk.id} className={styles.tokenRow}>
                  <div>
                    <div className={styles.tokenName}>{tk.name}</div>
                    <div className={styles.tokenMeta}>
                      {t('packages.token.created')}: {new Date(tk.created_at).toLocaleString()}
                      {tk.last_used_at && ` · ${t('packages.token.lastUsed')}: ${new Date(tk.last_used_at).toLocaleString()}`}
                    </div>
                  </div>
                  <Button variant="ghost" color="neutral" size="small" className="validation-caption" onClick={() => deleteToken(tk.id)}>
                    {t('common.delete')}
                  </Button>
                </div>
              ))
            )}
          </div>
        </Card>
      )}

      {tab === 'guide' && (
        <Card padding="none" className={styles.panelCard}>
          <div className={styles.panelHead}>
            <SegmentedControl<GuideKind>
              size="small"
              value={guideKind}
              onChange={setGuideKind}
              options={[
                { value: 'oci', label: 'Docker / OCI' },
                { value: 'npm', label: 'npm' },
                { value: 'maven', label: 'Maven' },
                { value: 'pypi', label: 'PyPI' },
              ]}
            />
            <Button
              variant="outline"
              color="neutral"
              size="small"
              onClick={() => copy(guideSnippets[guideKind])}
              startIcon={<Icon name="copy" size={13} />}
            >
              {t('common.copy')}
            </Button>
          </div>
          <pre className={styles.guidePre}>{guideSnippets[guideKind]}</pre>
        </Card>
      )}
    </div>
  )
}
