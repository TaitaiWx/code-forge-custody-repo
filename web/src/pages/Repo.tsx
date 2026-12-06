import { useEffect, useMemo, useState } from 'react'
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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!repo) return <div className="text-sm text-fg-subtle">Loading…</div>

  const cloneURL = `${window.location.origin}/${owner}/${name}.git`

  return (
    <div className="space-y-5">
      <header className="space-y-3">
        <div className="flex items-baseline justify-between gap-3">
          <div className="flex items-baseline gap-2">
            <h1 className="text-xl font-semibold tracking-tight">
              <Link to={`/${owner}/${name}`} className="text-fg-muted hover:text-fg">{owner}</Link>
              <span className="text-fg-subtle">/</span>
              <span className="text-fg">{name}</span>
            </h1>
            {repo.is_private && (
              <span className="text-[10px] uppercase tracking-wider text-fg-subtle border border-line rounded px-1.5 py-0.5">
                private
              </span>
            )}
            {repo.is_archived && (
              <span className="text-[10px] uppercase tracking-wider text-amber-400 border border-amber-900/50 rounded px-1.5 py-0.5">
                archived
              </span>
            )}
          </div>
          <div className="flex items-center gap-2">
            <ForkButton owner={owner} name={name} />
            <StarButton owner={owner} name={name} />
          </div>
        </div>
        {repo.parent_id && <ParentLink parentID={repo.parent_id} />}
        {repo.description && <p className="text-sm text-fg-muted">{repo.description}</p>}
        <RepoMetaChips owner={owner} name={name} />
        <div className="flex items-center gap-2 text-xs">
          <code className="font-mono bg-bg-panel border border-line rounded px-2 py-1 text-fg-muted overflow-x-auto whitespace-nowrap max-w-full">
            git clone {cloneURL}
          </code>
        </div>
      </header>

      <nav className="tabs overflow-x-auto">
        <RepoTab to={repositoryFilePage(owner, name, 'tree', repo.default_branch)}>Code</RepoTab>
        <RepoTab to={`/${owner}/${name}/commits/branch/${repo.default_branch}`}>Commits</RepoTab>
        <RepoTab to={`/${owner}/${name}/prs`} count={openPRs}>Pull requests</RepoTab>
        <RepoTab to={`/${owner}/${name}/issues`} count={openIssues}>Issues</RepoTab>
        <RepoTab to={`/${owner}/${name}/pipelines`}>Pipelines</RepoTab>
        <RepoTab to={`/${owner}/${name}/releases`}>Releases</RepoTab>
        <RepoTab to={`/${owner}/${name}/wiki`}>Wiki</RepoTab>
        <RepoTab to={`/${owner}/${name}/deployments`}>Deployments</RepoTab>
        {showCatalog && <RepoTab to={`/${owner}/${name}/catalog`}>{t('nav.catalog')}</RepoTab>}
        <RepoTab to={`/${owner}/${name}/insights`}>Insights</RepoTab>
        <RepoTab to={`/${owner}/${name}/settings`}>Settings</RepoTab>
      </nav>

      <Outlet context={{ repo, branches, setRepo }} />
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
    <button onClick={fork} disabled={busy} className="btn-secondary text-xs">
      {busy ? t('repo.forking') : t('repo.fork')}
    </button>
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
    <div className="text-xs text-fg-muted">
      forked from{' '}
      {parent ? (
        <Link to={`/${parent.owner}/${parent.name}`} className="text-accent hover:underline">{parent.owner}/{parent.name}</Link>
      ) : (
        <span className="text-fg-subtle">parent repo</span>
      )}
    </div>
  )
}

function RepoTab({ to, count, children }: { to: string; count?: number; children: React.ReactNode }) {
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
      {children}
      {count !== undefined && count > 0 && (
        <span className="ml-1.5 text-[10px] bg-bg-hover rounded-full px-1.5 py-0.5 text-fg-subtle">
          {count}
        </span>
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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (isEmpty) {
    return <EmptyRepoOnboarding owner={owner} name={name} onCreated={reloadAfterInit} />
  }
  if (!ref) return null

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div className="text-sm text-fg-muted font-mono">
          <Link to={repositoryFilePage(owner, name, 'tree', ref)} className="hover:text-fg">{name}</Link>
          {breadcrumbs.map((b, i) => (
            <span key={i}>
              <span className="text-fg-subtle"> / </span>
              <Link to={b.to} className="hover:text-fg">{b.label}</Link>
            </span>
          ))}
        </div>
        <div className="flex items-center gap-2">
          <select
            value={ref}
            onChange={(e) => navigate(repositoryFilePage(owner, name, 'tree', e.target.value, subpath))}
            className="input py-1 text-xs w-auto"
          >
            {branches.map((b) => (
              <option key={b.name} value={b.name}>{b.name}{b.name === defaultBranch ? ' (default)' : ''}</option>
            ))}
          </select>
          <CloneURLBox owner={owner} name={name} />
        </div>
      </div>

      <div className="panel rows">
        {entries === null ? (
          <div className="p-4 text-sm text-fg-subtle">Loading…</div>
        ) : entries.length === 0 ? (
          <div className="p-8 text-center text-sm text-fg-muted">
            <div>This branch is empty.</div>
            <div className="text-xs text-fg-subtle mt-2 font-mono">git push origin {ref}</div>
          </div>
        ) : (
          entries.map((e) => {
            const child = subpath ? `${subpath}/${e.Name}` : e.Name
            const to = repositoryFilePage(owner, name, e.Type === 'tree' ? 'tree' : 'blob', ref, child)
            return (
              <Link key={e.Name} to={to} className="flex items-center gap-3 px-4 py-2 row-hover">
                <span className="text-fg-subtle text-xs w-4 text-center">{e.Type === 'tree' ? '▸' : '·'}</span>
                <span className={'text-sm ' + (e.Type === 'tree' ? 'text-fg' : 'text-fg-muted')}>{e.Name}</span>
                {e.Type === 'blob' && (
                  <span className="ml-auto text-xs text-fg-subtle font-mono">{formatSize(e.Size)}</span>
                )}
              </Link>
            )
          })
        )}
      </div>

      {!subpath && <LangBar owner={owner} name={name} />}
      {!subpath && <AskRepoAI owner={owner} name={name} />}

      {readme && (
        <div className="panel p-6 mt-6">
          <div className="text-xs text-fg-subtle mb-3 font-mono">{readme.name}</div>
          <Markdown>{readme.text}</Markdown>
        </div>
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
    <div className="space-y-2">
      <div className="text-xs text-fg-subtle">Languages ({humanBytes(data.total)} indexed)</div>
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
  if (error) return <div className="text-sm text-red-400">{error}</div>

  return (
    <div className="space-y-3">
      <div className="flex items-center justify-between">
        <div className="text-sm font-mono">
          <Link to={repositoryFilePage(owner, name, 'tree', ref, parent)} className="text-fg-muted hover:text-fg">← back</Link>
          <span className="text-fg-subtle"> · </span>
          <span className="text-fg">{path}</span>
        </div>
        <div className="flex gap-1 text-xs">
          <Link to={repositoryFilePage(owner, name, 'history', ref, path)} className="btn-ghost">History</Link>
          {!isImage && <Link to={repositoryFilePage(owner, name, 'blame', ref, path)} className="btn-ghost">Blame</Link>}
          {!isImage && <Link to={repositoryFilePage(owner, name, 'edit', ref, path)} className="btn-ghost">Edit</Link>}
          <a href={RepoApi.blobURL(owner, name, ref, path)} className="btn-ghost" download>Raw</a>
        </div>
      </div>
      {isImage ? (
        <div className="panel p-6 flex justify-center bg-bg-subtle">
          <img src={RepoApi.blobURL(owner, name, ref, path)} alt={path} className="max-w-full max-h-[70vh] object-contain" />
        </div>
      ) : content === null ? (
        <div className="text-sm text-fg-subtle">Loading…</div>
      ) : isMD ? (
        <div className="panel p-6">
          <Markdown>{content}</Markdown>
        </div>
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
    return <div className="text-sm text-fg-subtle">Pick a branch from the Code tab.</div>
  }
  return (
    <div className="panel rows">
      {commits === null ? (
        <div className="p-4 text-sm text-fg-subtle">Loading…</div>
      ) : commits.length === 0 ? (
        <div className="p-6 text-sm text-fg-muted">No commits.</div>
      ) : (
        commits.map((c) => (
          <Link
            key={c.Hash}
            to={`/${owner}/${name}/commits/${c.Hash}`}
            className="block px-4 py-3 row-hover"
          >
            <div className="text-sm text-fg">{c.Subject}</div>
            <div className="text-xs text-fg-subtle mt-1 font-mono flex gap-3">
              <span>{c.Hash.slice(0, 7)}</span>
              <span>{c.Author}</span>
              <span>{new Date(c.Timestamp).toLocaleString()}</span>
            </div>
          </Link>
        ))
      )}
    </div>
  )
}

function formatSize(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}
