import { Alert, Button, DataTable, FormField, Input, LoadingState, Pagination, ProgressIndicator, Select, SelectItem } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { api, ApiError } from '../api'
import { confirm } from '../components/Confirm'
import { Icon } from '../components/Icon'
import StatusBadge from '../components/StatusBadge'
import { toast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { parseRepositoryPath, repositoryPage } from '../repoPaths'
import styles from './IssuesWork.module.css'

type Project = { owner: string; name: string }
type IssueRef = Project & { number: number }
type Epic = Project & { id: number; title: string }
type Minutes = { estimate_minutes: number; spent_minutes: number }
type TimeEntry = { id: number; author: string; minutes: number; worked_on: string; note: string }
type IssueTime = Minutes & { epics: Epic[]; entries: TimeEntry[] }
type ReportRow = IssueRef & Minutes & { title: string; state: string; can_write: boolean }
type Report = Minutes & {
  issue_count: number
  closed_count: number
  contributors: { author: string; spent_minutes: number }[]
  issues: ReportRow[]
}

function duration(minutes: number) {
  const h = Math.floor(minutes / 60)
  const m = minutes % 60
  return h ? (m ? `${h}h ${m}m` : `${h}h`) : `${m}m`
}

function localDate() {
  const now = new Date()
  return new Date(now.getTime() - now.getTimezoneOffset() * 60000).toISOString().slice(0, 10)
}

function useWorkData<T>(path: string) {
  const t = useT()
  const [revision, setRevision] = useState(0)
  const [result, setResult] = useState<{ path: string; data?: T; error?: string }>()
  const [busy, setBusy] = useState(false)
  const refresh = () => setRevision(n => n + 1)
  useEffect(() => {
    let current = true
    api.get<T>(path)
      .then(data => { if (current) setResult({ path, data }) })
      .catch(error => { if (current) setResult({ path, error: error instanceof ApiError ? error.message : t('common.failed') }) })
    return () => { current = false }
  }, [path, revision, t])

  async function update(action: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await action()
      refresh()
    } catch (error) {
      toast.error(error instanceof ApiError ? error.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  const data = result?.path === path ? result.data : undefined
  const status = !data && (result?.path === path && result.error
    ? <Alert color="danger" variant="subtle" size="small">{result.error}
      <Button size="small" variant="ghost" onClick={refresh}>{t('common.refresh')}</Button></Alert>
    : <LoadingState size="small" label={t('common.loading')} />)
  return { data, status, busy, update }
}

export function IssueWork({ owner, name, number }: IssueRef) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const { canWrite, viewer } = useRepositoryAccess()
  const project = repositoryPage(owner, name)
  const base = `/api/repos${project}/issues/${number}`
  const { data, status, busy, update } = useWorkData<IssueTime>(base + '/time')
  const [expanded, setExpanded] = useState(false)
  const [estimate, setEstimate] = useState<string>()
  const [minutes, setMinutes] = useState('')
  const [day, setDay] = useState(localDate)
  const [note, setNote] = useState('')
  if (!data) return status

  return <section className={styles.issue}>
    <div className={styles.line}>
      <Button size="small" variant="ghost" color="neutral" aria-expanded={expanded}
        startIcon={<Icon name="clock" size={15} />} onClick={() => setExpanded(!expanded)}>
        {zh ? '工时记录' : 'Time tracking'}
      </Button>
      <span>{zh ? '已用' : 'Logged'} <strong>{duration(data.spent_minutes)}</strong></span>
      <span>{zh ? '预估' : 'Estimate'} <strong>{data.estimate_minutes ? duration(data.estimate_minutes) : '—'}</strong></span>
      {data.epics.map(epic => <Link key={epic.id} to={`${repositoryPage(epic.owner, epic.name)}/issues?view=work&epic_id=${epic.id}`}>
        Epic · {epic.title}
      </Link>)}
    </div>
    {expanded && <div className={styles.expanded}>
      {canWrite && <>
        <form className={styles.controls} onSubmit={event => {
          event.preventDefault()
          void update(async () => {
            await api.put(base + '/estimate', { minutes: Number(estimate) })
            setEstimate(undefined)
          })
        }}>
          <FormField className={styles.amount} label={zh ? '预估工时（分钟，填 0 清除）' : 'Estimate in minutes (0 clears)'}>
            <Input size="small" type="number" required min={0} max={5256000} disabled={busy}
              value={estimate ?? String(data.estimate_minutes)} onChange={e => setEstimate(e.target.value)} />
          </FormField>
          <Button type="submit" size="small" disabled={busy || !estimate || Number(estimate) === data.estimate_minutes}>
            {zh ? '保存预估' : 'Save estimate'}
          </Button>
        </form>
        <form className={styles.controls} onSubmit={event => {
          event.preventDefault()
          void update(async () => {
            await api.post(base + '/time', { minutes: Number(minutes), worked_on: day, note })
            setMinutes('')
            setNote('')
          })
        }}>
          <FormField className={styles.amount} label={zh ? '实际用时（分钟）' : 'Minutes spent'}>
            <Input size="small" type="number" required min={1} max={1440} disabled={busy}
              value={minutes} onChange={e => setMinutes(e.target.value)} />
          </FormField>
          <FormField className={styles.date} label={zh ? '工作日期' : 'Work date'}>
            <Input size="small" type="date" required value={day} max={localDate()} disabled={busy} onChange={e => setDay(e.target.value)} />
          </FormField>
          <FormField className={styles.stretch} label={zh ? '备注（仓库读者可见）' : 'Note (visible to repository readers)'}>
            <Input size="small" maxLength={500} disabled={busy} value={note} onChange={e => setNote(e.target.value)} />
          </FormField>
          <Button size="small" type="submit" variant="solid" disabled={busy || !minutes || !day}>{zh ? '登记工时' : 'Log time'}</Button>
        </form>
      </>}
      <Link to={project + '/issues?view=work'}>{zh ? '管理 Epic 与查看工时报表' : 'Manage epics and view time report'}</Link>
      {data.entries.length > 0 && <ul className={styles.entries}>
        {data.entries.map(entry => <li className={styles.line} key={entry.id}>
          <time dateTime={entry.worked_on}>{entry.worked_on}</time>
          <strong>{duration(entry.minutes)}</strong>
          <span>@{entry.author}</span>
          <span className={styles.stretch}>{entry.note}</span>
          {canWrite && entry.author === viewer?.username && <Button size="small" variant="ghost" color="danger" disabled={busy}
            onClick={async () => {
              if (await confirm({ title: zh ? '删除这条工时记录？' : 'Delete this time entry?', body: `${entry.worked_on} · ${duration(entry.minutes)}`, danger: true })) {
                void update(() => api.delete<void>(base + '/time/' + entry.id))
              }
            }}>{t('common.delete')}</Button>}
        </li>)}
      </ul>}
    </div>}
  </section>
}

function issueReference(value: string, current: Project): IssueRef | null {
  const match = /^(?:(.+)#|#)?([1-9]\d*)$/.exec(value.trim())
  if (!match) return null
  const project = match[1] ? parseRepositoryPath(match[1]) : current
  const number = Number(match[2])
  return project && Number.isSafeInteger(number) ? { ...project, number } : null
}

export function WorkReport({ owner, name }: Project) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const { canWrite } = useRepositoryAccess()
  const [params, setParams] = useSearchParams()
  const base = '/api/repos' + repositoryPage(owner, name)
  const epics = useWorkData<Epic[]>(base + '/epics')
  const selected = params.get('epic_id') || ''
  const [title, setTitle] = useState('')
  const [adding, setAdding] = useState(false)
  const [ref, setRef] = useState('')
  const [from, setFrom] = useState('')
  const [until, setUntil] = useState('')
  const [page, setPage] = useState(1)
  const query = new URLSearchParams({ offset: String((page - 1) * 50) })
  if (selected) query.set('epic_id', selected)
  if (from) query.set('from', from)
  if (until) query.set('until', until)
  const report = useWorkData<Report>(base + '/time-report?' + query)
  const data = report.data
  const busy = epics.busy || report.busy
  const target = issueReference(ref, { owner, name })
  const epic = epics.data?.find(e => String(e.id) === selected)
  function choose(id: string) {
    setPage(1)
    setRef('')
    setParams(id ? { view: 'work', epic_id: id } : { view: 'work' })
  }
  function link({ owner, name, number }: IssueRef, linked: boolean) {
    void report.update(async () => {
      await api.put(base + '/epics/' + selected + '/issues', { owner, name, number, linked })
      if (linked) setRef('')
      setPage(1)
      toast.success(zh ? (linked ? '已关联 Issue' : '已解除关联') : (linked ? 'Issue linked' : 'Issue unlinked'))
    })
  }

  return <section className={styles.report}>
    <header className={styles.line}>
      <h2 className={styles.stretch}>{zh ? 'Epic 与工时报表' : 'Epics & time report'}</h2>
      <Button size="small" variant="ghost" color="neutral" onClick={() => setParams({})}>{zh ? '返回 Issue 列表' : 'Back to issues'}</Button>
      {canWrite && <Button size="small" startIcon={<Icon name="plus" size={14} />} onClick={() => setAdding(!adding)}>
        {zh ? '新建 Epic' : 'New epic'}
      </Button>}
    </header>
    {canWrite && adding && <form className={styles.controls} onSubmit={event => {
      event.preventDefault()
      void epics.update(async () => {
        const result = await api.post<{ id: number }>(base + '/epics', { title: title.trim() })
        setAdding(false)
        setTitle('')
        choose(String(result.id))
      })
    }}>
      <FormField className={styles.stretch} label={zh ? 'Epic 标题' : 'Epic title'}>
        <Input autoFocus size="small" maxLength={200} required disabled={busy} value={title} onChange={e => setTitle(e.target.value)} />
      </FormField>
      <Button size="small" type="submit" disabled={busy || !title.trim()}>{t('common.create')}</Button>
      <Button size="small" type="button" variant="ghost" onClick={() => setAdding(false)}>{t('common.cancel')}</Button>
    </form>}
    {epics.status}
    <div className={styles.controls}>
      <FormField className={styles.stretch} label={zh ? '统计范围' : 'Scope'}>
        <Select size="small" value={selected || 'all'} disabled={!epics.data || busy}
          onChange={value => choose(value === 'all' ? '' : value)}>
          <SelectItem value="all">{zh ? '本仓库全部 Issue' : 'All issues in this repository'}</SelectItem>
          {epics.data?.map(item => <SelectItem key={item.id} value={String(item.id)}>Epic · {item.title}</SelectItem>)}
        </Select>
      </FormField>
      <FormField className={styles.date} label={zh ? '工时开始日期' : 'Logged from'}>
        <Input size="small" type="date" value={from} max={until || undefined} onChange={e => { setFrom(e.target.value); setPage(1) }} />
      </FormField>
      <FormField className={styles.date} label={zh ? '工时结束日期' : 'Logged through'}>
        <Input size="small" type="date" value={until} min={from || undefined} onChange={e => { setUntil(e.target.value); setPage(1) }} />
      </FormField>
      {(from || until) && <Button size="small" variant="ghost" onClick={() => { setFrom(''); setUntil(''); setPage(1) }}>
        {zh ? '全部日期' : 'All dates'}</Button>}
    </div>
    {epic && canWrite && <form className={styles.controls} onSubmit={event => { event.preventDefault(); if (target) link(target, true) }}>
      <FormField className={styles.stretch} label={zh ? '关联本仓库或其他仓库的 Issue' : 'Link an issue from this or another repository'}>
        <Input size="small" value={ref} disabled={busy} maxLength={512} onChange={event => setRef(event.target.value)}
          placeholder={zh ? '#12 或 owner/repo#12' : '#12 or owner/repo#12'} />
      </FormField>
      <Button type="submit" size="small" disabled={busy || !target}>{zh ? '关联 Issue' : 'Link issue'}</Button>
    </form>}
    {report.status}
    {data && <>
      <div className={styles.metrics} aria-live="polite">
        <div><span>{zh ? '已关闭 / 可见 Issue' : 'Closed / visible issues'}</span>
          <strong>{data.closed_count} / {data.issue_count}</strong>
          <ProgressIndicator variant="bar" size="xsmall" decorative full value={data.closed_count} max={Math.max(data.issue_count, 1)} />
        </div>
        <div><span>{zh ? '预估总工时' : 'Total estimate'}</span><strong>{duration(data.estimate_minutes)}</strong></div>
        <div><span>{zh ? '实际用时' : 'Time logged'}</span><strong>{duration(data.spent_minutes)}</strong></div>
      </div>
      {data.contributors.length > 0 && <div className={styles.line}>
        <strong>{zh ? '成员工时' : 'Time by contributor'}</strong>
        {data.contributors.map(c => <span key={c.author}>@{c.author} · {duration(c.spent_minutes)}</span>)}
      </div>}
      <DataTable<ReportRow> aria-label={zh ? 'Issue 工时' : 'Time by issue'} size="small" scroll={{ x: 650 }}
        data={data.issues} rowKey={row => `${row.owner}/${row.name}#${row.number}`}
        emptyText={zh ? '此范围内暂无可见的 Issue' : 'No visible issues in this scope'}
        columns={[
          { key: 'issue', header: 'Issue', render: row => <Link className={styles.title} to={repositoryPage(row.owner, row.name) + '/issues/' + row.number}>
            {row.title}<small>{row.owner}/{row.name}#{row.number}</small>
          </Link> },
          { key: 'state', header: t('work.status'), render: row => <StatusBadge status={row.state} /> },
          { key: 'estimate', header: zh ? '预估' : 'Estimate', render: row => row.estimate_minutes ? duration(row.estimate_minutes) : '—' },
          { key: 'logged', header: zh ? '已用' : 'Logged', render: row => duration(row.spent_minutes) },
          ...(epic && canWrite ? [{ key: 'unlink', header: '', render: (row: ReportRow) => row.can_write && <Button variant="ghost" size="small" color="neutral"
            disabled={busy} onClick={() => link(row, false)}>{zh ? '解除关联' : 'Unlink'}</Button> }] : []),
        ]} />
      {data.issue_count > 50 && <Pagination size="small" current={page} pageSize={50} total={data.issue_count}
        showSizeChanger={false} onChange={setPage} />}
    </>}
  </section>
}
