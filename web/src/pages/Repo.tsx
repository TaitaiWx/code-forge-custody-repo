import { Badge, Button, Card, Select, SelectItem } from 'minerva-design'
import { useEffect, useMemo, useState } from 'react'
import viewStyles from './Repo.module.css'
import { Link, NavLink, Outlet, useLocation, useNavigate, useParams } from 'react-router-dom'
import {
  ApiError,
  FileOps,
  Forks,
  Issues as IssueApi,
  PRs as PRApi,
  Repos as RepoApi,
  type Branch,
  type Commit,
  type Page,
  type Repo as RepoT,
} from '../api'
import LanguageBar from '../components/LanguageBar'
import StarButton from '../components/StarButton'
import { useToast } from '../components/Toast'
import { useT } from '../i18n'
import EmptyRepoOnboarding from '../components/EmptyRepoOnboarding'
import CloneURLBox from '../components/CloneURLBox'
import RepoMetaChips from '../components/RepoMetaChips'
import { RepoOnboard } from '../api'
import AskRepoAI from '../components/AskRepoAI'
import { Icon, type IconName } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { decodeRepositorySegment, repositoryFilePage, repositoryFileParams } from '../repoPaths'

// Layout component: tabs + outlet for nested routes (code/commits/prs/issues/pipelines/settings)
export default function RepoLayout({ showCatalog = false }: { showCatalog?: boolean }) {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  useDocumentTitle(`${owner}/${name}`)
  const [repo, setRepo] = useState<RepoT | null>(null)
  const [branches, setBranches] = useState<Branch[]>([])
  const [openPRs, setOpenPRs] = useState(0)
  const [openIssues, setOpenIssues] = useState(0)
  const [error, setError] = useState<string | null>(null)
  const t = useT()

  useEffect(() => {
    setError(null)
    RepoApi.get(owner, name)
      .then(setRepo)
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Repo not found'))
    RepoApi.branches(owner, name).then(setBranches).catch(() => setBranches([]))
    PRApi.list(owner, name, 'open').then((p) => setOpenPRs(p?.length || 0)).catch(() => {})
    IssueApi.list(owner, name, 'open').then((i) => setOpenIssues(i?.length || 0)).catch(() => {})
  }, [owner, name])

  if (error) return <div className="validation-message">{error}</div>
  if (!repo) return <div className="quiet-copy">Loading…</div>

  const cloneURL = `${window.location.origin}/${owner}/${name}.git`

  return (
    <div className={viewStyles['repo-layout-section']}>
      <header className={viewStyles['repo-layout-header']}>
        <div className={viewStyles['repo-layout-eyebrow']}><span>REPOSITORY</span><i />{repo.is_private ? 'PRIVATE REPOSITORY' : 'PUBLIC REPOSITORY'}</div>
        <div className={viewStyles['repo-layout-split']}>
          <div className={viewStyles['repo-layout-row']}>
            <span className={viewStyles['repo-layout-icon']}><Icon name="repos" size={22} /></span>
            <h1 className={viewStyles['repo-layout-heading']}>
              <Link to={`/users/${owner}`} className={viewStyles['repo-layout-link']}>{owner}</Link>
              <span className="secondary-copy">/</span>
              <span className={viewStyles['repo-layout-detail']}>{name}</span>
            </h1>
            {repo.is_private && <Badge variant="outline" color="neutral" size="small" icon={<Icon name="lock" size={10} />} content="private" />}
            {repo.is_archived && <Badge variant="subtle" color="warning" size="small" content="archived" />}
          </div>
          <div className="inline-controls">
            <ForkButton owner={owner} name={name} />
            <StarButton owner={owner} name={name} />
          </div>
        </div>
        {repo.parent_id && <ParentLink parentID={repo.parent_id} />}
        {repo.description && <p className={viewStyles['repo-layout-description']}>{repo.description}</p>}
        <RepoMetaChips owner={owner} name={name} />
        <div className={viewStyles['repo-layout-bottom']}>
          <CloneCommand value={cloneURL} />
          <div className={viewStyles['repo-layout-facts']}>
            <span><Icon name="branch" size={14} /><strong>{repo.default_branch}</strong><small>DEFAULT</small></span>
            <Link to={`/${owner}/${name}/branches`}><Icon name="fork" size={14} /><strong>{branches.length}</strong><small>BRANCHES</small></Link>
            <Link to={`/${owner}/${name}/prs`}><Icon name="pr" size={14} /><strong>{openPRs}</strong><small>OPEN PRS</small></Link>
            <Link to={`/${owner}/${name}/issues`}><Icon name="issue" size={14} /><strong>{openIssues}</strong><small>ISSUES</small></Link>
          </div>
        </div>
      </header>

      <nav className={`tabs ${viewStyles['repo-layout-nav']}`} aria-label="Repository sections">
        <RepoTab icon="code" to={repositoryFilePage(owner, name, 'tree', repo.default_branch)}>Code</RepoTab>
        <RepoTab icon="commit" to={`/${owner}/${name}/commits/branch/${repo.default_branch}`}>Commits</RepoTab>
        <RepoTab icon="pr" to={`/${owner}/${name}/prs`} count={openPRs}>Pull requests</RepoTab>
        <RepoTab icon="issue" to={`/${owner}/${name}/issues`} count={openIssues}>Issues</RepoTab>
        <RepoTab icon="pipeline" to={`/${owner}/${name}/pipelines`}>Pipelines</RepoTab>
        <RepoTab icon="release" to={`/${owner}/${name}/releases`}>Releases</RepoTab>
        <RepoTab icon="wiki" to={`/${owner}/${name}/wiki`}>Wiki</RepoTab>
        <RepoTab icon="deploy" to={`/${owner}/${name}/deployments`}>Deployments</RepoTab>
        {showCatalog && <RepoTab icon="catalog" to={`/${owner}/${name}/catalog`}>{t('nav.catalog')}</RepoTab>}
        <RepoTab icon="insights" to={`/${owner}/${name}/insights`}>Insights</RepoTab>
        <RepoTab icon="settings" to={`/${owner}/${name}/settings`}>Settings</RepoTab>
      </nav>

      <Outlet context={{ repo, branches, setRepo }} />
    </div>
  )
}

function CloneCommand({ value }: { value: string }) {
  const toast = useToast()
  const t = useT()
  const command = `git clone ${value}`
  return (
    <div className={viewStyles['repo-layout-clone']}>
      <span>$</span><code>{command}</code>
      <Button
        variant="ghost"
        color="neutral"
        size="small"
        onClick={() => { navigator.clipboard.writeText(command); toast.success(t('common.copied')) }}
        startIcon={<Icon name="copy" size={14} />}
      >
        {t('common.copy')}
      </Button>
    </div>
  )
}

function ForkButton({ owner, name }: { owner: string; name: string }) {
  const [busy, setBusy] = useState(false)
  const navigate = useNavigate()
  const toast = useToast()
  const t = useT()
  async function fork() {
    setBusy(true)
    try {
      const r = await Forks.fork(owner, name)
      navigate(`/${r.owner}/${r.name}`)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Fork failed')
    } finally {
      setBusy(false)
    }
  }
  return (
    <Button variant="outline" color="neutral" size="small" onClick={fork} disabled={busy} className={viewStyles['fork-button-action']}>
      {busy ? t('repo.forking') : t('repo.fork')}
    </Button>
  )
}

function ParentLink({ parentID }: { parentID: number }) {
  const [parent, setParent] = useState<{ owner: string; name: string } | null>(null)
  useEffect(() => {
    // We don't have a direct lookup-by-id API; cheat by hitting Admin.repos when admin,
    // otherwise leave a generic note. Improvement: dedicated /api/repos/by-id/{id}.
    fetch(`/api/admin/repos`, { credentials: 'include' })
      .then((r) => r.ok ? r.json() : [])
      .then((body: Page<RepoT> | RepoT[]) => {
        const rs = Array.isArray(body) ? body : body.items ?? []
        const m = rs.find((r) => r.id === parentID)
        if (m) setParent({ owner: m.owner, name: m.name })
      })
      .catch(() => {})
  }, [parentID])
  return (
    <div className="supporting-caption">
      forked from{' '}
      {parent ? (
        <Link to={`/${parent.owner}/${parent.name}`} className="accent-link">{parent.owner}/{parent.name}</Link>
      ) : (
        <span className="secondary-copy">parent repo</span>
      )}
    </div>
  )
}

function RepoTab({ to, count, icon, children }: { to: string; count?: number; icon: IconName; children: React.ReactNode }) {
  const loc = useLocation()
  // Active when current pathname starts with the tab's "category".
  const cat = to.split('/').slice(0, 4).join('/') // /<owner>/<name>/<section>
  const path2 = loc.pathname.split('/').slice(0, 4).join('/')
  // For Code tab, treat "/<owner>/<name>" without further segs as Code too.
  const repoRoot = to.split('/').slice(0, 3).join('/') // /<owner>/<name>
  const section = loc.pathname.split('/')[3] || ''
  const isCodeTab = cat.endsWith('/tree')
  const active = path2 === cat ||
    (isCodeTab && (loc.pathname === repoRoot || loc.pathname === repoRoot + '/')) ||
    (isCodeTab && ['blob', 'blame', 'history', 'edit'].includes(section))
  return (
    <NavLink
      to={to}
      className={
        'tab' + (active ? ' tab-active' : '')
      }
    >
      <Icon name={icon} size={14} />
      {children}
      {count !== undefined && count > 0 && (
        <Badge variant="subtle" color="neutral" size="small" className={viewStyles['repo-tab-caption']} content={count} />
      )}
    </NavLink>
  )
}

// --- Tree view (Code tab) ---

import type { TreeEntry } from '../api'
import Markdown from '../components/Markdown'
import Code from '../components/Code'

export function TreeView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const location = useLocation()
  const navigate = useNavigate()
  const [branches, setBranches] = useState<Branch[]>([])
  const [defaultBranch, setDefaultBranch] = useState('main')

  // Path: /<owner>/<name>/tree/<ref>/<...path>
  const { ref, path: subpath } = repositoryFileParams(location.pathname)

  const [entries, setEntries] = useState<TreeEntry[] | null>(null)
  const [readme, setReadme] = useState<{ name: string; text: string } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [isEmpty, setIsEmpty] = useState<boolean | null>(null)

  useEffect(() => {
    Promise.all([
      RepoApi.branches(owner, name),
      RepoApi.get(owner, name),
      RepoOnboard.emptyState(owner, name).catch(() => null),
    ]).then(([bs, repo, empty]) => {
      setBranches(bs)
      setDefaultBranch(repo.default_branch)
      setIsEmpty(empty?.empty ?? false)
      if (!ref && bs.length > 0) {
        navigate(repositoryFilePage(owner, name, 'tree', repo.default_branch), { replace: true })
      }
    })
  }, [owner, name])

  function reloadAfterInit() {
    // After Create README, the repo is no longer empty; force a refresh.
    setIsEmpty(false)
    setEntries(null)
    navigate(repositoryFilePage(owner, name, 'tree', defaultBranch), { replace: true })
    RepoApi.branches(owner, name).then(setBranches)
  }

  useEffect(() => {
    if (!ref) return
    setEntries(null)
    setReadme(null)
    setError(null)
    RepoApi.tree(owner, name, ref, subpath)
      .then((es) => {
        setEntries(es ?? [])
        // README auto-render at root
        if (!subpath && es) {
          const r = es.find((e) => e.Type === 'blob' && /^README(\.md|\.MD|\.markdown)?$/i.test(e.Name))
          if (r) {
            RepoApi.blobText(owner, name, ref, r.Name).then((text) => setReadme({ name: r.Name, text })).catch(() => {})
          }
        }
      })
      .catch((e) => {
        if (e instanceof ApiError && e.status === 404) {
          setEntries([])
          return
        }
        setError(e instanceof ApiError ? e.message : 'Failed')
      })
  }, [owner, name, ref, subpath])

  const breadcrumbs = useMemo(() => {
    const parts = subpath ? subpath.split('/') : []
    return parts.map((p, i) => ({
      label: p,
      to: repositoryFilePage(owner, name, 'tree', ref, parts.slice(0, i + 1).join('/')),
    }))
  }, [owner, name, ref, subpath])

  if (error) return <div className="validation-message">{error}</div>
  if (isEmpty) {
    return <EmptyRepoOnboarding owner={owner} name={name} onCreated={reloadAfterInit} />
  }
  if (!ref) return null

  return (
    <div className={viewStyles['tree-view-section']}>
      <div className="split-header">
        <div className={viewStyles['tree-view-detail']}>
          <Link to={repositoryFilePage(owner, name, 'tree', ref)} className={viewStyles['tree-view-link']}>{name}</Link>
          {breadcrumbs.map((b, i) => (
            <span key={i}>
              <span className="secondary-copy"> / </span>
              <Link to={b.to} className={viewStyles['tree-view-link']}>{b.label}</Link>
            </span>
          ))}
        </div>
        <div className="inline-controls">
          <Select size="small"
            value={ref}
            onChange={(value) => navigate(repositoryFilePage(owner, name, 'tree', value, subpath))}
            className={viewStyles['tree-view-choice']}
          >
            {branches.map((b) => (
              <SelectItem key={b.name} value={b.name}>{b.name}{b.name === defaultBranch ? ' (default)' : ''}</SelectItem>
            ))}
          </Select>
          <CloneURLBox owner={owner} name={name} />
        </div>
      </div>

      <Card padding="none" className="rows">
        {entries === null ? (
          <div className={viewStyles['tree-view-detail-small']}>Loading…</div>
        ) : entries.length === 0 ? (
          <div className={viewStyles['tree-view-detail-centered']}>
            <div>This branch is empty.</div>
            <div className={viewStyles['tree-view-detail-compact']}>git push origin {ref}</div>
          </div>
        ) : (
          entries.map((e) => {
            const child = subpath ? `${subpath}/${e.Name}` : e.Name
            const to = repositoryFilePage(owner, name, e.Type === 'tree' ? 'tree' : 'blob', ref, child)
            return (
              <Link key={e.Name} to={to} className={`row-hover ${viewStyles['tree-view-link-2']}`}>
                <span className={`${viewStyles['tree-view-caption']} ${e.Type === 'tree' ? viewStyles['tree-view-folder'] : ''}`}><Icon name={e.Type === 'tree' ? 'folder' : 'file'} size={16} /></span>
                <span className={`${viewStyles['tree-view-caption-small']} ` + (e.Type === 'tree' ? viewStyles['repo-layout-detail'] : viewStyles['tree-view-file'])}>{e.Name}</span>
                {e.Type === 'blob' && <span className={viewStyles['tree-view-identifier']}>{formatSize(e.Size)}</span>}
                <Icon name="chevron" size={13} className={viewStyles['tree-view-open']} />
              </Link>
            )
          })
        )}
      </Card>

      {!subpath && <LangBar owner={owner} name={name} />}
      {!subpath && <AskRepoAI owner={owner} name={name} />}

      {readme && (
        <Card padding="none" className={viewStyles['tree-view-content']}>
          <div className={viewStyles['tree-view-detail-muted']}>{readme.name}</div>
          <Markdown>{readme.text}</Markdown>
        </Card>
      )}
    </div>
  )
}

function humanBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`
  return `${(n / 1024 / 1024 / 1024).toFixed(1)} GB`
}

function LangBar({ owner, name }: { owner: string; name: string }) {
  const [data, setData] = useState<{ languages: Record<string, number>; total: number } | null>(null)
  useEffect(() => {
    FileOps.languages(owner, name).then(setData).catch(() => setData(null))
  }, [owner, name])
  if (!data || !data.total) return null
  return (
    <div className={viewStyles['lang-bar-section']}>
      <div className="quiet-caption">Languages ({humanBytes(data.total)} indexed)</div>
      <LanguageBar languages={data.languages} total={data.total} />
    </div>
  )
}

export function BlobView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const location = useLocation()
  const { ref, path } = repositoryFileParams(location.pathname)
  const [content, setContent] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const isMD = /\.(md|markdown|mdx)$/i.test(path)
  const isImage = /\.(png|jpe?g|gif|webp|svg)$/i.test(path)

  useEffect(() => {
    if (isImage) {
      setContent('')
      return
    }
    setContent(null)
    setError(null)
    RepoApi.blobText(owner, name, ref, path)
      .then(setContent)
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path, isImage])

  const parent = path.split('/').slice(0, -1).join('/')
  if (error) return <div className="validation-message">{error}</div>

  return (
    <div className={viewStyles['repo-layout-header']}>
      <div className="split-header">
        <div className="code-copy">
          <Link to={repositoryFilePage(owner, name, 'tree', ref, parent)} className={viewStyles['repo-layout-link']}>← back</Link>
          <span className="secondary-copy"> · </span>
          <span className={viewStyles['repo-layout-detail']}>{path}</span>
        </div>
        <div className={viewStyles['blob-view-row']}>
          <Link to={repositoryFilePage(owner, name, 'history', ref, path)} className="btn-ghost">History</Link>
          {!isImage && <Link to={repositoryFilePage(owner, name, 'blame', ref, path)} className="btn-ghost">Blame</Link>}
          {!isImage && <Link to={repositoryFilePage(owner, name, 'edit', ref, path)} className="btn-ghost">Edit</Link>}
          <a href={RepoApi.blobURL(owner, name, ref, path)} className="btn-ghost" download>Raw</a>
        </div>
      </div>
      {isImage ? (
        <Card padding="none" className={viewStyles['blob-view-content']}>
          <img src={RepoApi.blobURL(owner, name, ref, path)} alt={path} className={viewStyles['blob-view-image']} />
        </Card>
      ) : content === null ? (
        <div className="quiet-copy">Loading…</div>
      ) : isMD ? (
        <Card padding="none" className={viewStyles['blob-view-content-2']}>
          <Markdown>{content}</Markdown>
        </Card>
      ) : (
        <Code source={content} path={path} />
      )}
    </div>
  )
}

export function CommitsView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const location = useLocation()
  const segs = location.pathname.split('/').filter(Boolean)
  // /<owner>/<name>/commits/branch/<ref>
  const ref = decodeRepositorySegment(segs.slice(4).join('/'))
  const [commits, setCommits] = useState<Commit[] | null>(null)

  useEffect(() => {
    if (!ref) return
    RepoApi.commits(owner, name, ref, 50).then(setCommits).catch(() => setCommits([]))
  }, [owner, name, ref])

  if (!ref) {
    return <div className="quiet-copy">Pick a branch from the Code tab.</div>
  }
  return (
    <Card padding="none" className="rows">
      {commits === null ? (
        <div className={viewStyles['tree-view-detail-small']}>Loading…</div>
      ) : commits.length === 0 ? (
        <div className={viewStyles['commits-view-detail']}>No commits.</div>
      ) : (
        commits.map((c) => (
          <Link
            key={c.Hash}
            to={`/${owner}/${name}/commits/${c.Hash}`}
            className={`row-hover ${viewStyles['commits-view-link']}`}
          >
            <div className={viewStyles['commits-view-detail-small']}>{c.Subject}</div>
            <div className={viewStyles['commits-view-row']}>
              <span>{c.Hash.slice(0, 7)}</span>
              <span>{c.Author}</span>
              <span>{new Date(c.Timestamp).toLocaleString()}</span>
            </div>
          </Link>
        ))
      )}
    </Card>
  )
}

function formatSize(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}
