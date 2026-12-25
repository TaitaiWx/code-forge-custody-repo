import { Alert, Badge, Button, Card, DataTable, PageHeader, Empty, Input, LoadingState, SegmentedControl, Tab as MinervaTab, TabList, TabPanel, Tabs } from 'minerva-design'
import { confirm } from '../components/Confirm'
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

function packageName(p: Package): string {
  const prefix = normalizeRegistry(p.registry) === 'oci' ? p.owner : p.scope
  return prefix ? `${prefix}/${p.name}` : p.name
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
  const [params, setParams] = useSearchParams()
  const owner = params.get('owner') || ''
  useDocumentTitle(t('packages.title'))

  const tab = (['artifacts', 'tokens', 'guide'] as const).find((key) => key === params.get('tab')) ?? 'artifacts'
  function setTab(value: MainTab) {
    setParams((current) => {
      const next = new URLSearchParams(current)
      if (value === 'artifacts') next.delete('tab')
      else next.set('tab', value)
      return next
    })
  }
  const image = params.get('image') || ''
  const [registryFilter, setRegistryFilter] = useState<RegistryFilter>(image ? 'oci' : 'all')
  const [guideKind, setGuideKind] = useState<GuideKind>('oci')
  const [query, setQuery] = useState(image)
  const [pkgs, setPkgs] = useState<Package[] | null>(null)
  const [tokens, setTokens] = useState<RegistryToken[] | null>(null)
  const [tokenError, setTokenError] = useState('')
  const [tokenRevision, setTokenRevision] = useState(0)
  const [creatingToken, setCreatingToken] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [showCreateToken, setShowCreateToken] = useState(false)
  const [tokenWrite, setTokenWrite] = useState(false)
  const [tokenRepo, setTokenRepo] = useState('')
  function openTokenForm() {
    setTokenRepo(owner && image ? `${owner}/${image}` : '')
    setTokenWrite(false)
    setTab('tokens')
    setShowCreateToken(true)
  }
  const [newTokenName, setNewTokenName] = useState('')
  const [createdToken, setCreatedToken] = useState<{ name: string; token: string } | null>(null)
  const [expandedId, setExpandedId] = useState<number | null>(null)
  const [versionsByPkg, setVersionsByPkg] = useState<Record<number, PackageVersion[] | 'loading' | 'failed'>>({})

  useEffect(() => {
    setQuery(image)
    setRegistryFilter(image ? 'oci' : 'all')
  }, [owner, image])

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
    if (tab !== 'tokens') return
    let current = true
    setTokenError('')
    RegistryTokens.list().then((items) => { if (current) setTokens(items ?? []) }).catch((err: unknown) => {
      if (current) setTokenError(err instanceof Error ? err.message : t('common.failed'))
    })
    return () => { current = false }
  }, [tab, tokenRevision, t])

  const host = typeof window !== 'undefined' ? window.location.host : 'forge.local'
  const origin = typeof window !== 'undefined' ? window.location.origin : 'https://forge.local'
  const ns = owner || '<your-username>'

  const filteredPkgs = useMemo(() => {
    const q = query.trim().toLowerCase()
    return (pkgs ?? []).filter((p) => {
      const kind = normalizeRegistry(p.registry)
      const matchesKind = registryFilter === 'all' || kind === registryFilter
      const fullName = `${packageName(p)} ${p.owner}`.toLowerCase()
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
    if (versionsByPkg[p.id] && versionsByPkg[p.id] !== 'failed') return
    await loadVersions(p)
  }

  async function loadVersions(p: Package) {
    setVersionsByPkg((prev) => ({ ...prev, [p.id]: 'loading' }))
    try {
      const detail = await PkgAPI.get(p.owner || owner, p.registry, p.name, p.scope || undefined)
      setVersionsByPkg((prev) => ({ ...prev, [p.id]: detail.versions ?? [] }))
    } catch {
      setVersionsByPkg((prev) => ({ ...prev, [p.id]: 'failed' }))
    }
  }

  async function createToken(e: FormEvent) {
    e.preventDefault()
    if (creatingToken || (tokenRepo && !tokenRepo.trim())) return
    setCreatingToken(true)
    try {
      const image = tokenRepo.trim()
      const scope = image
        ? `repository:${image}:${tokenWrite ? 'pull,push' : 'pull'}`
        : tokenWrite ? 'write:packages' : 'read:packages'
      const r = await RegistryTokens.create(newTokenName.trim(), scope)
      setCreatedToken({ name: r.name, token: r.token })
      setNewTokenName('')
      setTokenWrite(false)
      setTokenRepo('')
      setShowCreateToken(false)
      setTokenRevision((current) => current + 1)
      toast.success(t('packages.token.created'))
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setCreatingToken(false) }
  }

  async function deleteToken(id: number) {
    if (!(await confirm(t('packages.token.confirmDelete')))) return
    try {
      await RegistryTokens.delete(id)
      setTokens((prev) => prev?.filter((item) => item.id !== id) ?? null)
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }

  async function copy(value: string) {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('common.copied'))
    } catch {
      toast.error(t('common.failed'))
    }
  }

  function pullCommand(p: Package, version?: string): string {
    const kind = normalizeRegistry(p.registry)
    const ver = version || 'latest'
    if (kind === 'oci') {
      return `docker pull ${host}/${packageName(p)}${ver.startsWith('sha256:') ? '@' : ':'}${ver}`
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
      <PageHeader title={owner ? t('packages.list.owner', { owner }) : t('packages.title')} description={t('packages.subtitle')}
        actions={<div className={styles.headerActions}>
          {owner && <Link className={styles.scopeReset} to="/packages">{t('packages.allNamespaces')}</Link>}
          {tab !== 'tokens' && <Button variant="solid" onClick={openTokenForm}
            startIcon={<Icon name="key" size={16} />}>{t('packages.token.new')}</Button>}
        </div>} />

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <Tabs activationMode="manual" value={tab} onChange={(value) => setTab(value as MainTab)} variant="soft" color="primary">
        <TabList aria-label={t('packages.title')}>
          <MinervaTab value="artifacts">{t('packages.tab.artifacts')}{pkgs && ` (${counts.all})`}</MinervaTab>
          <MinervaTab value="tokens">{t('packages.tab.tokens')}{tokens && ` (${tokens.length})`}</MinervaTab>
          <MinervaTab value="guide">{t('packages.tab.guide')}</MinervaTab>
        </TabList>
        <TabPanel value="artifacts">
          <div className={styles.stack}>
            <div className={styles.toolbar}>
              <Input
                size="small"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t('packages.search')}
                aria-label={t('packages.search')}
                prefix={<Icon name="search" size={14} />}
                className={styles.searchInput}
              />
              <SegmentedControl<RegistryFilter>
                size="small"
                aria-label={t('packages.filter.all')}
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

            {(!error || pkgs) && <Card padding="none" className={styles.listCard}>
              {pkgs === null ? (
                <div className={styles.emptyPad}><LoadingState size="small" label={t('common.loading')} /></div>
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
                  const fullName = packageName(p)
                  const latestVersion = Array.isArray(versions) && versions[0] ? versions[0].version : undefined
                  return (
                    <div key={p.id} className={styles.pkgBlock}>
                      <Button
                        variant="ghost" color="neutral" fullWidth
                        className={styles.pkgRow}
                        onClick={() => void togglePackage(p)}
                        aria-expanded={isOpen}
                        aria-controls={isOpen ? `package-versions-${p.id}` : undefined}
                        endIcon={<span className={styles.pkgTail}>
                          <span className={styles.pkgMeta}>
                            {p.version_count} {t('packages.versions')} · {new Date(p.updated_at).toLocaleDateString()}
                          </span>
                          <Icon name={isOpen ? 'chevronDown' : 'chevron'} size={15} />
                        </span>}
                      >
                        <span className={styles.pkgHead}>
                          <Badge variant="outline" color="neutral" size="small" content={kind === 'oci' ? 'OCI' : p.registry} />
                          <span className={styles.pkgName}>{fullName}</span>
                        </span>
                      </Button>

                      {isOpen && (
                        <div id={`package-versions-${p.id}`} className={styles.pkgDetail}>
                          {latestVersion && <div className={styles.pullBar}>
                            <span className={styles.pullLabel}>{t('packages.versions.pullCmd')}</span>
                            <code className={styles.pullCode}>{pullCommand(p, latestVersion)}</code>
                            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(pullCommand(p, latestVersion))} startIcon={<Icon name="copy" size={13} />}>
                              {t('common.copy')}
                            </Button>
                          </div>}

                          {versions === 'loading' ? (
                            <div className="quiet-caption">{t('packages.versions.loading')}</div>
                          ) : versions === 'failed' ? (
                            <Alert color="danger" action={<Button size="small" onClick={() => void loadVersions(p)}>{t('workspace.retry')}</Button>}>{t('common.failed')}</Alert>
                          ) : !versions || versions.length === 0 ? (
                            <div className="quiet-caption">{t('packages.versions.empty')}</div>
                          ) : (
                            <DataTable<PackageVersion> size="small" variant="striped" scroll={{ x: 520 }}
                              aria-label={`${fullName} · ${t('packages.versions')}`} rowKey={(version) => version.id} data={versions}
                              columns={[
                                { key: 'version', header: t('packages.versions.tag'), render: (v) => <code>{v.version}</code> },
                                { key: 'digest', header: t('packages.versions.digest'), render: (v) => <code title={v.digest}>{v.digest?.slice(0, 19) || '—'}</code> },
                                ...(kind === 'oci' ? [{ key: 'pull', header: t('packages.versions.pullCmd'), render: (v: PackageVersion) =>
                                  <Button variant="ghost" size="small" color="neutral" onClick={() => copy(pullCommand(p, v.digest))}
                                    startIcon={<Icon name="copy" size={13} />}>{t('packages.versions.byDigest')}</Button> }] : []),
                                { key: 'size', header: t('packages.versions.size'), render: (v) => formatBytes(v.size) },
                                { key: 'uploaded_at', header: t('packages.versions.uploaded'), render: (v) => new Date(v.uploaded_at).toLocaleDateString() },
                              ]} />
                          )}
                        </div>
                      )}
                    </div>
                  )
                })
              )}
            </Card>}
          </div>
        </TabPanel>

        <TabPanel value="tokens">
          <Card padding="none" className={styles.panelCard}>
            <div className={styles.panelHead}>
              <div>
                <h2 className={styles.panelTitle}>{t('packages.token.section')}</h2>
                <p className={styles.panelDesc}>{t('packages.token.help')}</p>
              </div>
              <Button variant="solid" size="small" onClick={() => showCreateToken ? setShowCreateToken(false) : openTokenForm()} startIcon={<Icon name="plus" size={14} />}>
                {t('packages.token.new')}
              </Button>
            </div>

            {showCreateToken && (
              <form onSubmit={createToken} className={styles.tokenForm} autoComplete="off">
                <SegmentedControl<'pull' | 'push'>
                  aria-label={t('packages.token.access')}
                  size="small"
                  value={tokenWrite ? 'push' : 'pull'}
                  onChange={value => setTokenWrite(value === 'push')}
                  options={[
                    { value: 'pull', label: t('packages.token.pull') },
                    { value: 'push', label: t('packages.token.push') },
                  ]}
                />
                <Input
                  size="small"
                  autoFocus
                  required
                  name="registry-token-label"
                  aria-label={t('repos.field.name')}
                  autoComplete="off"
                  placeholder="ci-runner / my-laptop"
                  value={newTokenName}
                  onChange={(e) => setNewTokenName(e.target.value)}
                  className={styles.tokenInput}
                />
                <Input
                  size="small"
                  name="registry-token-image"
                  autoComplete="off"
                  aria-label={t('packages.token.image')}
                  placeholder={t('packages.token.image')}
                  value={tokenRepo}
                  onChange={(event) => setTokenRepo(event.target.value)}
                  className={styles.tokenInput}
                />
                <Button type="submit" variant="solid" size="small" disabled={creatingToken || !newTokenName.trim() || (tokenRepo.length > 0 && !tokenRepo.trim())}>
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
              {tokenError ? <Alert color="danger" action={<Button size="small" onClick={() => setTokenRevision(tokenRevision + 1)}>{t('workspace.retry')}</Button>}>{tokenError}</Alert>
                : tokens === null ? <LoadingState label={t('common.loading')} /> : tokens.length === 0 ? (
                <div className={styles.mutedRow}>{t('packages.token.none')}</div>
              ) : (
                tokens.map((tk) => (
                  <div key={tk.id} className={styles.tokenRow}>
                    <div>
                      <div className={styles.tokenName}>{tk.name}</div>
                      <code>{tk.scope}</code>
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
        </TabPanel>

        <TabPanel value="guide">
          <Card padding="none" className={styles.panelCard}>
            <div className={styles.panelHead}>
              <SegmentedControl<GuideKind>
                size="small"
                aria-label={t('packages.tab.guide')}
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
        </TabPanel>
      </Tabs>
    </div>
  )
}
