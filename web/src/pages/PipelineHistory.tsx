import { Alert, Button, DataTable, Empty, FormField, Input, List, ListItem, LoadingState, Modal, ModalBody, ModalFooter, PageHeader, SegmentedControl, Select, SelectItem, TextLink, Toolbar } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { Link, useNavigate, useOutletContext, useSearchParams } from 'react-router-dom'
import { Dispatch, Pipelines, RepoCI, type PipelineHistoryEntry, type Repo } from '../api'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import { PipelineStatusBadge } from '../components/StatusBadge'
import { useBranchOptions } from '../components/usePagedRows'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { parseRepositoryPath, repositoryFilePage, repositoryPage } from '../repoPaths'
import styles from './PipelineHistory.module.css'

type Scope = { repo: Repo; canWrite: boolean }
const filters = { '': 'history.all', active: 'history.active', failure: 'history.failed', success: 'history.success', canceled: 'history.canceled' }
const triggerLabels: Record<string, string> = { manual: 'history.trigger.manual', dispatch: 'history.trigger.manual', workflow_dispatch: 'history.trigger.manual', push: 'history.trigger.push', merge_queue: 'history.trigger.merge_queue', schedule: 'history.trigger.schedule', redeploy: 'history.trigger.redeploy' }

export function RepositoryPipelineHistory() {
  const { repo } = useOutletContext<Omit<Scope, 'canWrite'>>()
  const { canWrite } = useRepositoryAccess()
  return <History scope={{ repo, canWrite }} />
}

export default function PipelineWorkspace() { return <History /> }

function History({ scope }: { scope?: Scope }) {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const owner = scope?.repo.owner ?? params.get('owner') ?? ''
  const repository = scope?.repo.name ?? params.get('repository') ?? ''
  const commit = params.get('commit') ?? ''
  const status = params.get('status') ?? ''
  const cursor = Number(params.get('before'))
  const before = Number.isSafeInteger(cursor) && cursor > 0 ? cursor : undefined
  const title = t(scope ? 'pipelines.title' : 'history.workspace')
  useDocumentTitle(scope ? title + ' · ' + owner + '/' + repository : title)
  const scopeValue = [owner, repository].filter(Boolean).join('/')
  const [draft, setDraft] = useState(scopeValue)
  const [invalid, setInvalid] = useState(false)
  useEffect(() => { setDraft(scopeValue); setInvalid(false) }, [scopeValue])

  function change(values: Record<string, string>) {
    const next = new URLSearchParams(params)
    next.delete('before')
    for (const [key, value] of Object.entries(values)) {
      if (value) next.set(key, value)
      else next.delete(key)
    }
    setParams(next)
  }
  function filterRepository(event: FormEvent) {
    event.preventDefault()
    const path = draft.trim()
    const parsed = parseRepositoryPath(path)
    if (path && !parsed) {
      setInvalid(true); return
    }
    setInvalid(false)
    change({ owner: parsed?.owner ?? '', repository: parsed?.name ?? '', commit: '' })
  }

  const [revision, setRevision] = useState(0)
  const [page, setPage] = useState<Awaited<ReturnType<typeof Pipelines.history>> | null>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    let current = true
    let timer: ReturnType<typeof setTimeout>
    setPage(null)
    setError('')
    async function load() {
      try {
        const result = await Pipelines.history({ owner, repository, commit, status, before, limit: 25 })
        if (current) { setPage(result); setError('') }
      } catch (err) { if (current) setError(err instanceof Error ? err.message : t('common.failed')) }
      if (current && !before) timer = setTimeout(() => {
        if (document.hidden) { document.addEventListener('visibilitychange', resume); return }
        void load()
      }, 6000)
    }
    function resume() {
      if (document.hidden) return
      document.removeEventListener('visibilitychange', resume)
      void load()
    }
    void load()
    return () => { current = false; clearTimeout(timer); document.removeEventListener('visibilitychange', resume) }
  }, [owner, repository, commit, status, before, revision, t])
  const filtered = Boolean(status || commit || before || (!scope && scopeValue))
  const reset = () => setParams({})
  const rows = page?.items ?? []
  return <div className={styles.page}>
    <PageHeader title={title}
      actions={scope?.canWrite && <RunActions scope={scope} mode="dispatch" />} />
    <div className={styles.filters}>
      <SegmentedControl size="small" value={status} aria-label={t('work.status')}
        onChange={value => change({ status: value })}
        options={Object.entries(filters).map(([value, label]) => ({ value, label: t(label) }))} />
      {!scope && <form className={styles.search} onSubmit={filterRepository}>
        <Input aria-label={t('history.repository')} value={draft} size="small" placeholder={t('history.scopeHint')}
          prefix={<Icon name="repos" size={15} />} onChange={event => { setDraft(event.target.value); setInvalid(false) }} />
        <Button type="submit" size="small" color="neutral" variant="outline">{t('history.filter')}</Button>
      </form>}
    </div>
    {invalid && <Alert color="warning">{t('history.invalidScope')}</Alert>}
    {commit && <div className={styles.filters}><code>{t('history.scopeCommit', { sha: commit.slice(0, 12) })}</code>
      <Button size="small" variant="link" onClick={() => change({ commit: '' })}>{t('history.clear')}</Button></div>}
    {error && <Alert color="danger" action={<Button size="small" onClick={() => setRevision(n => n + 1)}>{t('common.refresh')}</Button>}>{error}</Alert>}
    {!page && !error && <LoadingState label={t('common.loading')} />}
    {page && !rows.length && <Empty icon={<Icon name="pipeline" size={32} />}
      title={t(filtered ? 'history.noMatch' : 'work.noRuns')} description={filtered ? undefined : t('history.noRunsHelp')}
      action={filtered ? <Button variant="outline" onClick={reset}>{t('history.clear')}</Button> :
        scope ? (scope.canWrite && <RunActions scope={scope} mode="setup" />) :
          <TextLink asChild><Link to="/repos">{t('history.chooseRepo')}</Link></TextLink>} />}
    {!!rows.length && <RunList rows={rows} showRepo={!scope} />}
    {page && (before || page.next) && <Toolbar className={styles.pager}>
      {before && <Button variant="outline" color="neutral" onClick={() => change({ before: '' })}>{t('history.first')}</Button>}
      {page.next && <Button variant="outline" color="neutral" onClick={() => change({ before: String(page.next) })}>{t('history.next')}</Button>}
    </Toolbar>}
  </div>
}

function RunList({ rows, showRepo }: { rows: PipelineHistoryEntry[]; showRepo: boolean }) {
  const t = useT()
  function link(run: PipelineHistoryEntry) { return repositoryPage(run.owner, run.repository) + '/pipelines/' + run.id }
  function title(run: PipelineHistoryEntry) {
    const trigger = triggerLabels[run.trigger] ? t(triggerLabels[run.trigger]) : run.trigger
    return <div className={styles.name}>
      <TextLink asChild><Link to={link(run)}><strong>{run.workflow.split('/').pop() || run.workflow}</strong> <span>#{run.id}</span></Link></TextLink>
      <small>{showRepo && <>{run.owner}/{run.repository} · </>}{trigger}</small>
    </div>
  }
  function source(run: PipelineHistoryEntry) {
    return <div className={styles.source}>
      <span><Icon name="branch" size={14} />{run.ref.replace(/^refs\/(heads|tags)\//, '')}</span>
      <TextLink asChild><Link to={repositoryPage(run.owner, run.repository) + '/commits/' + run.commit_sha}>
        <Icon name="commit" size={13} /><code>{run.commit_sha.slice(0, 8)}</code>
      </Link></TextLink>
    </div>
  }
  function jobs(run: PipelineHistoryEntry) {
    return <div className={styles.jobs}>
      <span>{run.jobs_total ? t('history.progress', { finished: run.jobs_finished, total: run.jobs_total }) : t('history.noJobs')}</span>
      {run.focus_job_id && <TextLink asChild><Link to={link(run) + '?job=' + run.focus_job_id}>{run.focus_job_name}</Link></TextLink>}
    </div>
  }
  return <>
    <div className={styles.desktop}><DataTable aria-label={t('history.newest')} data={rows} rowKey={row => row.id} variant="simple" size="small"
      columns={[
        { key: 'status', header: t('work.status'), render: row => <PipelineStatusBadge status={row.status} showIcon /> },
        { key: 'workflow', header: t('history.run'), render: title },
        { key: 'source', header: 'Git', render: source },
        { key: 'nodes', header: t('history.jobs'), render: jobs },
        { key: 'created_at', header: t('history.created'), render: row => <RelativeTime date={row.created_at} /> },
      ]} /></div>
    <List bordered dividers={false} className={styles.mobile} aria-label={t('history.run')}>
      {rows.map(row => <ListItem key={row.id} primary={title(row)} secondary={<div className={styles.mobileFacts}>
        {source(row)}{jobs(row)}<RelativeTime date={row.created_at} />
      </div>} actions={<PipelineStatusBadge status={row.status} showIcon />} />)}
    </List>
  </>
}

function RunActions({ scope: { repo }, mode }: { scope: Scope; mode: 'dispatch' | 'setup' }) {
  const t = useT()
  const navigate = useNavigate()
  const setup = mode === 'setup'
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [branch, setBranch] = useState('')
  const [created, setCreated] = useState<{ branch: string; file: string; sha: string } | null>(null)
  const { branches, branchesError, refreshBranches, branchPager } =
    useBranchOptions(repo.owner, repo.name, branch || repo.default_branch, open)
  const selectedBranch = branches?.find(item => item.name === (branch || repo.default_branch)) ?? branches?.[0]
  function start() {
    setError(''); setCreated(null)
    setBranch('')
    setOpen(true)
  }
  async function submit() {
    if (busy || !selectedBranch) return
    setBusy(true); setError('')
    try {
      if (setup && !created) setCreated(await RepoCI.scaffold(repo.owner, repo.name))
      else {
        const result = await Dispatch.trigger(repo.owner, repo.name, created?.branch ?? selectedBranch.name)
        navigate(repositoryPage(repo.owner, repo.name) + '/pipelines/' + result.pipeline_id)
      }
    } catch (err) { setError(err instanceof Error ? err.message : t('common.failed')) }
    finally { setBusy(false) }
  }
  return <>
    <Button size="small" variant={setup ? 'outline' : 'solid'} onClick={start} startIcon={<Icon name={setup ? 'file' : 'pipeline'} size={16} />}>
      {t(setup ? 'history.newConfig' : 'work.runWorkflow')}
    </Button>
    <Modal open={open} onOpenChange={value => { if (!busy) setOpen(value) }} title={t(setup ? 'history.newConfig' : 'work.runWorkflow')} closeLabel={t('common.close')} size="small">
      <ModalBody><div className={styles.dialog}>
        {created ? <><Alert color="success">{t('history.ready')} · {created.sha.slice(0, 8)}</Alert>
          <TextLink asChild><Link to={repositoryFilePage(repo.owner, repo.name, 'blob', created.sha, created.file)}>{t('history.viewConfig')}</Link></TextLink></> :
          branchesError ? <Alert color="danger" action={<Button size="small" onClick={refreshBranches}>{t('common.refresh')}</Button>}>{branchesError}</Alert> :
          !branches ? <LoadingState size="small" label={t('common.loading')} /> :
          !branches.length ? <><p>{t('work.branchNeeded')}</p><TextLink asChild><Link to={repositoryPage(repo.owner, repo.name)}>{t('work.code')}</Link></TextLink></> :
          setup ? <p>{t('history.configCopy', { branch: repo.default_branch })}</p> : <>
            <p>{t('history.dispatchHelp')}</p>
            <FormField label={t('work.branch')}><Select aria-label={t('work.branch')} value={selectedBranch?.name ?? ''} onChange={setBranch}>
              {branches.map(item => <SelectItem key={item.name} value={item.name}>{item.name}{item.name === repo.default_branch && ' · ' + t('history.default')}</SelectItem>)}
            </Select></FormField>
            {branchPager}
            {selectedBranch && <code>{selectedBranch.commit.slice(0, 12)}</code>}
          </>}
        {error && <Alert color="danger">{error}</Alert>}
      </div></ModalBody>
      <ModalFooter>
        <Button variant="ghost" color="neutral" disabled={busy} onClick={() => setOpen(false)}>{t(created ? 'common.close' : 'common.cancel')}</Button>
        {selectedBranch && <Button loading={busy} onClick={() => void submit()}>{t(setup && !created ? 'history.commitConfig' : 'work.run')}</Button>}
      </ModalFooter>
    </Modal>
  </>
}
