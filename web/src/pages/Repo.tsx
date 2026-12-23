import { Alert, Badge, Button, Card, Empty, List, ListItem, LoadingState, NavTree, Select, SelectItem, TextLink, Tooltip, type NavTreeItem } from 'minerva-design'
import { ArrowLeftIcon, DownloadIcon, EditIcon, FileTextIcon, HistoryIcon, ListOrderedIcon } from 'minerva-design/icons'
import { lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react'
import { useBranchOptions, usePagedRows } from '../components/usePagedRows'
import viewStyles from './Repo.module.css'
import { Link, Outlet, useLocation, useNavigate, useOutletContext, useParams } from 'react-router-dom'
import {
  Admin,
  ApiError,
  FileOps,
  Forks,
  Repos as RepoApi,
  type User,
  type TreeEntry,
  type Commit,
  type Repo as RepoT,
} from '../api'
import { useRepositoryAccess } from '../repoAccess'
import Code from '../components/Code'
import LanguageBar, { humanBytes } from '../components/LanguageBar'
import StarButton from '../components/StarButton'
import { useToast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import RelativeTime from '../components/RelativeTime'
import EmptyRepoOnboarding from '../components/EmptyRepoOnboarding'
import CloneURLBox from '../components/CloneURLBox'
import RepoMetaChips from '../components/RepoMetaChips'
import { RepoOnboard } from '../api'
import AskRepoAI from '../components/AskRepoAI'
import { Icon, type IconName } from '../components/Icon'
import RevisionRuns from '../components/RevisionRuns'
import { useDocumentTitle } from '../hooks'
import { decodeRepositorySegment, repositoryFilePage, repositoryFileParams, repositoryPage } from '../repoPaths'

const RepositoryMarkdown = lazy(() => import('../components/RepositoryMarkdown'))

export default function RepoLayout({ viewer }: { viewer?: User }) {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const { pathname } = useLocation()
  const section = pathname.split('/')[3]
  const showSummary = !section || section === 'tree'
  useDocumentTitle(`${owner}/${name}`)
  const [repo, setRepo] = useState<RepoT | null>(null)
  const [error, setError] = useState<string | null>(null)
  const t = useT()

  useEffect(() => {
    let current = true
    setError(null)
    setRepo(null)
    RepoApi.get(owner, name)
      .then((data) => { if (current) setRepo(data) })
      .catch((e) => { if (current) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, viewer?.id, viewer?.is_admin])

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!repo) return <LoadingState size="medium" label={t('common.loading')} />

  const signedIn = !!viewer
  const canAdmin = signedIn && repo.can_admin === true
  let content = <Outlet context={{ repo, setRepo, signedIn, viewer, canAdmin }} />
  if (section === 'settings' && !canAdmin) {
    content = <Alert variant="subtle" color="info" size="small">{t('work.adminRequired')}</Alert>
  }
  if (section === 'edit' && (!repo.can_write || repo.is_archived)) {
    content = <Alert color="info" variant="subtle" size="small">{t('work.writeRequired')}</Alert>
  }

  return (
    <div className={viewStyles.workspace}>
      <header className={viewStyles.repoHeader}>
        <div className={viewStyles.identityBar}>
          <div className={viewStyles.identity}>
            <span className={viewStyles.repoMark}><Icon name={repo.parent_id ? 'fork' : 'repos'} size={20} /></span>
            <h1>
              <Link to={`/${repo.org_id ? 'orgs' : 'users'}/${encodeURIComponent(owner)}`}>{owner}</Link>
              <span aria-hidden="true">/</span>
              <strong><Link to={repositoryPage(owner, name)}>{name}</Link></strong>
            </h1>
            <Badge variant="outline" color="neutral" size="small" content={t(repo.is_private ? 'repo.private' : 'repo.public')} />
            {repo.is_archived && <Badge variant="subtle" color="warning" size="small" content={t('repo.archived')} />}
          </div>
          {showSummary && <div className={viewStyles.actions}>
            {signedIn && <ForkButton owner={owner} name={name} />}
            <StarButton owner={owner} name={name} />
          </div>}
        </div>
        {showSummary && !!repo.parent_id && <Upstream parentID={repo.parent_id} canInspect={!!viewer?.is_admin} />}
        <RepoNavigation owner={owner} name={name} branch={repo.default_branch} signedIn={signedIn} canAdmin={canAdmin} />
      </header>
      {content}
    </div>
  )
}

function RepoNavigation({ owner, name, branch, signedIn, canAdmin }: {
  owner: string; name: string; branch: string; signedIn: boolean; canAdmin: boolean
}) {
  const t = useT()
  const { pathname } = useLocation()
  const base = repositoryPage(owner, name)
  const section = pathname.split('/')[3] || 'tree'
  const active = ['blob', 'edit', 'history', 'blame', 'compare'].includes(section) ? 'tree' : section
  const activeLink = useRef<HTMLAnchorElement>(null)
  let currentBranch = branch
  if (['tree', 'blob', 'history', 'blame', 'edit'].includes(section)) {
    currentBranch = repositoryFileParams(pathname).ref || branch
  } else if (pathname.startsWith(base + '/commits/branch/')) {
    currentBranch = decodeRepositorySegment(pathname.slice((base + '/commits/branch/').length)) || branch
  }
  useEffect(() => {
    const link = activeLink.current
    const group = link?.closest<HTMLElement>('[data-part="group"]')
    if (!link || !group) return
    const reveal = () => {
      const target = link.getBoundingClientRect()
      const frame = group.getBoundingClientRect()
      if (target.left < frame.left) group.scrollLeft += target.left - frame.left
      else if (target.right > frame.right) group.scrollLeft += target.right - frame.right
    }
    reveal()
    const observer = new ResizeObserver(reveal)
    observer.observe(group)
    return () => observer.disconnect()
  }, [active, canAdmin, signedIn])

  const item = (id: string, label: string, icon: IconName, href = `${base}/${id}`): NavTreeItem => (
    { id, label, icon: <Icon name={icon} size={15} />, href }
  )
  const primary = [
    item('tree', t('work.code'), 'code', repositoryFilePage(owner, name, 'tree', currentBranch)),
    item('prs', t('prs.title'), 'pr'),
    item('issues', t('issues.title'), 'issue'),
    ...(signedIn ? [item('pipelines', t('pipelines.title'), 'pipeline'), item('artifacts', t('work.artifacts'), 'packages')] : []),
    item('releases', t('releases.title'), 'release'),
  ]
  const secondary = [
    item('commits', t('pr.tab.commits'), 'commit', `${base}/commits/branch/${encodeURIComponent(currentBranch)}`),
    item('branches', t('work.branches'), 'branch'),
    item('wiki', 'Wiki', 'wiki'),
    item('insights', t('work.insights'), 'insights'),
    ...(signedIn ? [item('deployments', t('deploy.title'), 'deploy')] : []),
    ...(canAdmin ? [item('settings', t('nav.settings'), 'settings')] : []),
  ]
  return <NavTree aria-label={t('work.sections')} activeId={active} className={viewStyles.navigation}
    sections={[{ id: 'work', items: primary }, { id: 'tools', items: secondary }]}
    renderLink={(entry, content, state) => (
      <Link to={entry.href!} className={state.className} ref={state.active ? activeLink : undefined}
        aria-current={state.active ? 'page' : undefined}>{content}</Link>
    )} />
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
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Button variant="outline" color="neutral" size="small" onClick={fork} disabled={busy} startIcon={<Icon name="fork" size={14} />}>
      {busy ? t('repo.forking') : t('repo.fork')}
    </Button>
  )
}

function Upstream({ parentID, canInspect }: { parentID: number; canInspect: boolean }) {
  const t = useT()
  const [parent, setParent] = useState<{ owner: string; name: string } | null>(null)
  useEffect(() => {
    let current = true
    setParent(null)
    if (!canInspect) return
    Admin.repos(50, 0).then(page => {
      const match = page.items.find(repo => repo.id === parentID)
      if (current && match) setParent(match)
    }).catch(() => {})
    return () => { current = false }
  }, [parentID, canInspect])
  return <p className="supporting-caption">{parent
    ? <>{t('work.from')} <TextLink asChild><Link to={repositoryPage(parent.owner, parent.name)}>{parent.owner}/{parent.name}</Link></TextLink></>
    : t('revision.fork')}</p>
}

export function TreeView() {
  const [lang] = useLang()
  const { canWrite, viewer } = useRepositoryAccess()
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const location = useLocation()
  const navigate = useNavigate()
  const { repo } = useOutletContext<{ repo: RepoT }>()
  const defaultBranch = repo.default_branch

  const { ref, path: subpath } = repositoryFileParams(location.pathname)
  const needsDefaultBranch = !ref
  const { branches, branchesError, refreshBranches, branchPager } = useBranchOptions(owner, name, ref, !!ref)

  const [listing, setListing] = useState<{ key: string; entries: TreeEntry[]; total: number } | null>(null)
  const [readmeResult, setReadme] = useState<{ key: string; name: string; text: string } | null>(null)
  const files = usePagedRows(listing?.total)
  const listingKey = location.pathname + '?page=' + files.page
  const entries = listing?.key === listingKey ? listing.entries : null
  const readme = readmeResult?.key === listingKey ? readmeResult : null
  const [error, setError] = useState<string | null>(null)
  const [isEmpty, setIsEmpty] = useState<boolean | null>(null)

  useEffect(() => {
    let current = true
    RepoOnboard.emptyState(owner, name).then((empty) => {
      if (!current) return
      setIsEmpty(empty.empty)
      if (needsDefaultBranch && !empty.empty) navigate(repositoryFilePage(owner, name, 'tree', defaultBranch), { replace: true })
    }).catch((e) => { if (current) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, defaultBranch, needsDefaultBranch])

  function reloadAfterInit() {
    setIsEmpty(false)
    setListing(null)
    navigate(repositoryFilePage(owner, name, 'tree', defaultBranch), { replace: true })
    refreshBranches()
  }

  useEffect(() => {
    if (!ref || isEmpty !== false) return
    let current = true
    setListing(null)
    setReadme(null)
    setError(null)
    RepoApi.treePage(owner, name, ref, subpath, files.page)
      .then(({ items, total, focus }) => {
        if (!current) return
        setListing({ key: listingKey, entries: items, total })
        if (!subpath && focus?.Type === 'blob') {
          RepoApi.blobText(owner, name, ref, focus.Name).then((text) => { if (current) setReadme({ key: listingKey, name: focus.Name, text }) }).catch(() => {})
        }
      })
      .catch((e) => {
        if (!current) return
        if (e instanceof ApiError && e.status === 404) {
          setListing({ key: listingKey, entries: [], total: 0 })
          return
        }
        setError(e instanceof ApiError ? e.message : t('common.failed'))
      })
    return () => { current = false }
  }, [owner, name, ref, subpath, isEmpty, listingKey])

  const breadcrumbs = useMemo(() => {
    const parts = subpath ? subpath.split('/') : []
    return parts.map((p, i) => ({
      label: p,
      to: repositoryFilePage(owner, name, 'tree', ref, parts.slice(0, i + 1).join('/')),
    }))
  }, [owner, name, ref, subpath])

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (isEmpty) {
    if (!canWrite) return <Empty size="medium" title={t('emptyrepo.title')} description={null}
      icon={<Icon name="folder" size={26} />} action={<CloneURLBox owner={owner} name={name} />} />
    return <EmptyRepoOnboarding owner={owner} name={name} onCreated={reloadAfterInit} />
  }
  if (!ref) return <LoadingState size="small" label={t('common.loading')} />

  const branchHead = branches?.find(branch => branch.name === ref)?.commit
  const atRoot = !subpath
  return (
    <div className={viewStyles['tree-view-section']}>
      <div className={atRoot ? viewStyles.sourceOverview : undefined}>
        <div className={viewStyles.sourceColumn}>
          <div className={viewStyles.sourceTools}>
            <div className={viewStyles.sourceScope}>
              {branchesError ? <Alert color="danger" size="small" action={<Button size="small" variant="ghost" onClick={refreshBranches}>{t('common.refresh')}</Button>}>{branchesError}</Alert>
                : !branches ? <LoadingState size="small" label={t('common.loading')} />
                : <Select size="small" aria-label={t('work.branch')}
                value={ref}
                onChange={(value) => navigate(repositoryFilePage(owner, name, 'tree', value, subpath))}
                className={viewStyles['tree-view-choice']}
              >
                {ref && !branches.some(b => b.name === ref) && <SelectItem value={ref} disabled>{ref}</SelectItem>}
                {branches.map((b) => (
                  <SelectItem key={b.name} value={b.name}>{b.name}{b.name === defaultBranch ? ` (${t('work.default')})` : ''}</SelectItem>
                ))}
              </Select>}
              {branchPager}
              {subpath && <nav className={viewStyles['tree-view-detail']} aria-label={t('work.files')}>
                <Link to={repositoryFilePage(owner, name, 'tree', ref)}>{name}</Link>
                {breadcrumbs.map(b => <span key={b.to}> / <Link to={b.to}>{b.label}</Link></span>)}
              </nav>}
            </div>
            <div className={viewStyles.sourceCommands}>
              {canWrite && branchHead && <TextLink asChild><Link to={repositoryFilePage(owner, name, 'edit', ref) + (subpath ? '?dir=' + encodeURIComponent(subpath) : '')}>
                {t('file.new')}
              </Link></TextLink>}
              <TextLink asChild className={viewStyles.historyLink}><Link to={repositoryPage(owner, name) + '/commits/branch/' + encodeURIComponent(ref)}>
                <Icon name="clock" size={14} />{t('work.history')}
              </Link></TextLink>
              <CloneURLBox owner={owner} name={name} />
            </div>
          </div>
          <section className={viewStyles.files} aria-label={t('work.files')}>
            {atRoot && branchHead && <HeadCommit key={branchHead} owner={owner} name={name} sha={branchHead} />}
            <header><span>{t('work.files')}</span>
              {entries && <small>{t('work.filesCount', { count: listing?.total ?? 0 })}</small>}
            </header>
            {files.pagination}
            {entries === null ? (
              <LoadingState size="small" label={t('common.loading')} />
            ) : entries.length === 0 ? (
              <div className={viewStyles['tree-view-detail-centered']}>
                <div>{t('work.emptyBranch')}</div>
                <div className={viewStyles['tree-view-detail-compact']}>git push origin {ref}</div>
              </div>
            ) : (
              <List density="compact" dividers={false} aria-label={t('work.files')} className={viewStyles.fileList}>
                {entries.map(entry => {
                  const folder = entry.Type === 'tree'
                  const child = subpath ? `${subpath}/${entry.Name}` : entry.Name
                  return <ListItem key={entry.Name}
                    icon={<Icon name={folder ? 'folder' : 'file'} size={16} className={folder ? viewStyles.folder : undefined} />}
                    primary={<TextLink asChild><Link to={repositoryFilePage(owner, name, folder ? 'tree' : 'blob', ref, child)}>{entry.Name}</Link></TextLink>}
                    actions={entry.Type === 'blob' ? <small>{formatSize(entry.Size)}</small> : undefined} />
                })}
              </List>
            )}
          </section>

          {readme && (
            <Card padding="none" className={viewStyles['tree-view-content']}>
              <Link className={viewStyles.readmeSource} to={repositoryFilePage(owner, name, 'blob', ref, readme.name)}>
                <Icon name="wiki" size={16} />{readme.name}<Icon name="arrow" size={14} />
              </Link>
              <Suspense fallback={<LoadingState size="small" label={t('common.loading')} />}>
                <RepositoryMarkdown owner={owner} name={name} revision={ref} path={readme.name}>{readme.text}</RepositoryMarkdown>
              </Suspense>
            </Card>
          )}
          {atRoot && <AskRepoAI key={repositoryFilePage(owner, name, 'tree', ref)} owner={owner} name={name} branch={ref} />}
        </div>
        {atRoot && <aside className={viewStyles.sourceAside}>
          <section className={viewStyles.about}>
            <h2>{lang === 'zh' ? '关于仓库' : 'About this repository'}</h2>
            {repo.description && <p>{repo.description}</p>}
            <RepoMetaChips owner={owner} name={name} />
            <LangBar owner={owner} name={name} />
          </section>
          {viewer && branchHead && <RevisionRuns owner={owner} name={name} sha={branchHead} context="branch" />}
        </aside>}
      </div>
    </div>
  )
}

function HeadCommit({ owner, name, sha }: { owner: string; name: string; sha: string }) {
  const [lang] = useLang()
  const [commit, setCommit] = useState<Commit | null>(null)
  useEffect(() => {
    let current = true
    RepoApi.commits(owner, name, sha, 1)
      .then(items => { if (current && items?.[0]?.Hash === sha) setCommit(items[0]) })
      .catch(() => {})
    return () => { current = false }
  }, [owner, name, sha])
  const href = repositoryPage(owner, name) + '/commits/' + sha
  return <div className={viewStyles.headCommit}>
    <Icon name="commit" size={18} />
    <div>
      <div className={viewStyles.commitLabel}>{lang === 'zh' ? '最新提交' : 'Latest commit'}
        {commit && <><span aria-hidden="true">·</span><RelativeTime date={commit.Timestamp} /></>}
      </div>
      <TextLink asChild className={viewStyles.commitSubject}>
        <Link to={href}>{commit?.Subject || sha.slice(0, 8)}</Link>
      </TextLink>
    </div>
    {commit && <span className={viewStyles.commitBy}>
      <span>{commit.Author}</span><TextLink asChild><Link to={href}><code>{sha.slice(0, 8)}</code></Link></TextLink>
    </span>}
  </div>
}

function LangBar({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const [data, setData] = useState<{ languages: Record<string, number>; total: number } | null>(null)
  useEffect(() => {
    FileOps.languages(owner, name).then(setData).catch(() => setData(null))
  }, [owner, name])
  if (!data || !data.total) return null
  return (
    <div className={viewStyles['lang-bar-section']}>
      <div className="quiet-caption">{t('work.languages', { size: humanBytes(data.total) })}</div>
      <LanguageBar languages={data.languages} total={data.total} />
    </div>
  )
}

export function BlobView() {
  const { canWrite } = useRepositoryAccess()
  const t = useT()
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
      .catch((e) => setError(e instanceof ApiError ? e.message : t('common.failed')))
  }, [owner, name, ref, path, isImage])

  const filenameStart = path.lastIndexOf('/') + 1
  const directory = path.slice(0, filenameStart)
  if (error) return <div className="validation-message">{error}</div>

  return (
    <div className={viewStyles.blobView}>
      <div className={viewStyles.fileToolbar}>
        <div className={viewStyles.fileIdentity}>
          <Tooltip asChild content={t('work.back')}>
            <Link className={viewStyles.backLink} aria-label={t('work.back')}
              to={repositoryFilePage(owner, name, 'tree', ref, directory.slice(0, -1))}>
              <ArrowLeftIcon size={17} />
            </Link>
          </Tooltip>
          <FileTextIcon size={16} />
          <span className={viewStyles.filePath}>{directory}<strong>{path.slice(filenameStart)}</strong></span>
        </div>
        <div className={viewStyles.fileActions}>
          <TextLink asChild><Link to={repositoryFilePage(owner, name, 'history', ref, path)}>
            <HistoryIcon size={15} />{t('work.history')}
          </Link></TextLink>
          {!isImage && <TextLink asChild><Link to={repositoryFilePage(owner, name, 'blame', ref, path)}>
            <ListOrderedIcon size={15} />{t('work.blame')}
          </Link></TextLink>}
          <TextLink href={RepoApi.blobURL(owner, name, ref, path)} download>
            <DownloadIcon size={15} />{t('work.raw')}
          </TextLink>
          {canWrite && !isImage && <TextLink asChild className={viewStyles.editFile}>
            <Link to={repositoryFilePage(owner, name, 'edit', ref, path)}><EditIcon size={15} />{t('common.edit')}</Link>
          </TextLink>}
        </div>
      </div>
      {isImage ? (
        <Card padding="none" className={viewStyles['blob-view-content']}>
          <img src={RepoApi.blobURL(owner, name, ref, path)} alt={path} className={viewStyles['blob-view-image']} />
        </Card>
      ) : content === null ? (
        <LoadingState size="small" />
      ) : isMD ? (
        <Card padding="none" className={viewStyles['blob-view-markdown']}>
          <Suspense fallback={<LoadingState size="small" label={t('common.loading')} />}>
            <RepositoryMarkdown owner={owner} name={name} revision={ref} path={path}>{content}</RepositoryMarkdown>
          </Suspense>
        </Card>
      ) : (
        <Code source={content} path={path} />
      )}
    </div>
  )
}

export function CommitsView() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const location = useLocation()
  const segs = location.pathname.split('/').filter(Boolean)
  const ref = decodeRepositorySegment(segs.slice(4).join('/'))
  const [commits, setCommits] = useState<Commit[] | null>(null)

  useEffect(() => {
    if (!ref) return
    RepoApi.commits(owner, name, ref, 50).then(setCommits).catch(() => setCommits([]))
  }, [owner, name, ref])

  if (!ref) {
    return <div className="quiet-copy">{t('work.chooseBranch')}</div>
  }
  return (
    <Card padding="none" className="rows">
      {commits === null ? (
        <div className={viewStyles['tree-view-detail-small']}>{t('common.loading')}</div>
      ) : commits.length === 0 ? (
        <Empty size="small" title={t('work.noCommits')} description={null} icon={<Icon name="commit" />} />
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
