import { Alert, Button, LoadingState, SegmentedControl, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, Issues as IssueApi, type Comment, type Issue } from '../api'
import StatusBadge from '../components/StatusBadge'
import { GitHubDiscussion, ThreadEntry, ThreadStream } from '../components/ThreadTimeline'
import ReplyComposer from '../components/ReplyComposer'
import { useDiscussionPage, WorkflowList, WorkflowRow } from '../components/WorkflowList'
import { useRepositoryAccess } from '../repoAccess'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import ReactionsPicker from '../components/ReactionsPicker'
import { toast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import { IssueWork, WorkReport } from './IssuesWork'
import { repositoryPage } from '../repoPaths'
import viewStyles from './Issues.module.css'

export default function IssueList() {
  const [params] = useSearchParams()
  const { viewer } = useRepositoryAccess()
  const { owner = '', name = '' } = useParams()
  if (viewer && params.get('view') === 'work') {
    return <WorkReport key={`${owner}/${name}`} owner={owner} name={name} />
  }
  return <DiscussionList />
}

function DiscussionList() {
  const { canContribute, viewer } = useRepositoryAccess()
  const [lang] = useLang()
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const states = ['open', 'closed', 'all']
  const { state, setSearch, items, error, onRetry, pager } = useDiscussionPage(owner, name, 'issues', states)
  const navigate = useNavigate()
  const path = `${repositoryPage(owner, name)}/issues`

  return (
    <WorkflowList title={t('issues.title')} icon="issue" loading={items === null} empty={!items?.length}
      error={error} onRetry={onRetry} pager={pager} emptyTitle={t('issues.empty')}
      filters={<SegmentedControl size="small" aria-label={t('work.status')} value={state}
        onChange={(value) => setSearch({ state: value })}
        options={states.map((value) => ({ value, label: t(`issues.tab.${value}`) }))} />}
      actions={<>
        {viewer && <Button variant="outline" color="neutral" size="small" startIcon={<Icon name="clock" size={14} />}
          onClick={() => setSearch({ view: 'work' })}>{lang === 'zh' ? 'Epic 与工时报表' : 'Epics & time report'}</Button>}
        {canContribute && <Button variant="solid" size="small" startIcon={<Icon name="plus" size={14} />}
          onClick={() => navigate(`${path}/new`)}>{t('issues.new')}</Button>}
      </>}>
      {items?.map((item) => (
        <WorkflowRow key={item.id} to={`${path}/${item.number}`} number={item.number} title={item.title} state={item.state}
          meta={<>{t('work.startedBy', { author: item.author })} · <RelativeTime date={item.created_at} /></>} />
      ))}
    </WorkflowList>
  )
}

export function NewIssue() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const navigate = useNavigate()
  const [title, setTitle] = useState('')
  const [description, setDescription] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const i = await IssueApi.create(owner, name, { title: title.trim(), description: description.trim() })
      navigate(`/${owner}/${name}/issues/${i.number}`)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={handleSubmit} className={`panel ${viewStyles['new-issue-form']}`}>
      <h2 className={viewStyles['issue-list-subheading']}>{t('issues.new')}</h2>
      <div>
        <label htmlFor="issue-title" className="label">{t('issues.field.title')}</label>
        <Input id="issue-title" value={title} onChange={(e) => setTitle(e.target.value)} required />
      </div>
      <div>
        <label htmlFor="issue-description" className="label">{t('issues.field.description')}</label>
        <Textarea id="issue-description" value={description} onChange={(e) => setDescription(e.target.value)} className={viewStyles['new-issue-editor']} />
      </div>
      {error && (
        <Alert color="danger" variant="subtle" size="small">{error}</Alert>
      )}
      <div className={viewStyles['new-issue-row']}>
        <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => navigate(`/${owner}/${name}/issues`)}>
          {t('common.cancel')}
        </Button>
        <Button variant="solid" size="small" type="submit" disabled={submitting || !title.trim()}>
          {submitting ? t('issues.creating') : t('issues.submit')}
        </Button>
      </div>
    </form>
  )
}

export function IssueDetail() {
  const { owner = '', name = '', number = '' } = useParams<{ owner: string; name: string; number: string }>()
  return <IssueThread key={`${owner}/${name}/${number}`} owner={owner} name={name} num={Number(number)} />
}

function IssueThread({ owner, name, num }: { owner: string; name: string; num: number }) {
  const t = useT()
  const [lang] = useLang()
  const { canContribute, canWrite, viewer } = useRepositoryAccess()
  const [busy, setBusy] = useState(false)
  const [assignee, setAssignee] = useState('')
  const [issue, setIssue] = useState<Issue | null>(null)
  const [comments, setComments] = useState<Comment[] | null>(null)
  const [body, setBody] = useState('')
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      const [i, c] = await Promise.all([IssueApi.get(owner, name, num), IssueApi.comments(owner, name, num)])
      setError(null)
      setIssue(i)
      setComments(c ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }
  useEffect(() => {
    if (Number.isFinite(num)) void refresh()
    else setError(t('common.failed'))
  }, [owner, name, num])

  async function postComment(e: FormEvent) {
    e.preventDefault()
    if (!body.trim() || busy) return
    setBusy(true)
    try {
      await IssueApi.addComment(owner, name, num, body.trim())
      setBody('')
      await refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  async function assign(username: string | null) {
    if (busy || username === '') return
    setBusy(true)
    try {
      setIssue(await IssueApi.assign(owner, name, num, username))
      setAssignee('')
    } catch (e) {
      toast.error(e instanceof ApiError && e.status === 404
        ? (lang === 'zh' ? '找不到有仓库写权限的用户' : 'No matching repository writer')
        : t('common.failed'))
    } finally { setBusy(false) }
  }

  async function toggleState() {
    setBusy(true)
    try {
      await IssueApi.action(owner, name, num, issue?.state === 'open' ? 'close' : 'reopen')
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!issue) return <LoadingState size="small" label={t('common.loading')} />

  const authorBadge = lang === 'zh' ? '作者' : 'Author'

  return (
    <div className={viewStyles['issue-detail-section']}>
      <div className={viewStyles['issue-detail-header']}>
        <div className={viewStyles['issue-detail-row']}>
          <h2 className={viewStyles['issue-detail-subheading']}>{issue.title}</h2>
          <span className={viewStyles.issueNumber}>#{issue.number}</span>
          <GitHubDiscussion source={issue.github_key} kind="issues" />
        </div>
        <div className={viewStyles['issue-detail-row-small']}>
          <StatusBadge status={issue.state} />
          <span className="muted-copy">
            {t('work.startedBy', { author: issue.author })}
          </span>
          <span className="secondary-copy">·</span>
          <RelativeTime date={issue.created_at} />
          {comments && comments.length > 0 && (
            <>
              <span className="secondary-copy">·</span>
              <span className="muted-copy">
                {lang === 'zh' ? `${comments.length} 条回复` : `${comments.length} ${comments.length === 1 ? 'reply' : 'replies'}`}
              </span>
            </>
          )}
        </div>
        <div className={viewStyles['issue-detail-row-small']}>
          <span className="muted-copy">{lang === 'zh' ? '负责人' : 'Assignee'}</span>
          {issue.assignee ? <strong>@{issue.assignee}</strong> : (lang === 'zh' ? '未指派' : 'Unassigned')}
          {canWrite && (
            <form className={viewStyles['issue-detail-row-small']} onSubmit={(event) => { event.preventDefault(); void assign(assignee.trim()) }}>
              <Input size="small" aria-label={lang === 'zh' ? '负责人用户名' : 'Assignee username'}
                value={assignee} onChange={(event) => setAssignee(event.target.value)}
                placeholder={lang === 'zh' ? '用户名' : 'Username'} />
              <Button type="submit" size="small" disabled={busy || !assignee.trim()}>
                {lang === 'zh' ? '指派' : 'Assign'}
              </Button>
              {issue.assignee && (
                <Button type="button" size="small" variant="ghost" disabled={busy} onClick={() => void assign(null)}>
                  {lang === 'zh' ? '取消指派' : 'Unassign'}
                </Button>
              )}
            </form>
          )}
        </div>
        {viewer && <IssueWork owner={owner} name={name} number={issue.number} />}
      </div>

      <div className={viewStyles.headerDivider} aria-hidden="true" />

      <ThreadStream>
        <ThreadEntry
          author={issue.author}
          tone="opening"
          roleLabel={authorBadge}
          roleTone="accent"
          meta={<RelativeTime date={issue.created_at} />}
          indexLabel="#0"
          footer={<ReactionsPicker body="issue" owner={owner} repo={name} num={num} />}
        >
          {issue.description ? (
            <Markdown>{issue.description}</Markdown>
          ) : (
            <div className={viewStyles['issue-detail-detail-small']}>{t('issues.no_description')}</div>
          )}
        </ThreadEntry>

        {comments && comments.map((c, idx) => (
          <ThreadEntry
            key={c.id}
            author={c.author}
            tone="reply"
            roleLabel={c.author === issue.author ? authorBadge : undefined}
            roleTone={c.author === issue.author ? 'accent' : undefined}
            meta={<RelativeTime date={c.created_at} />}
            indexLabel={`#${idx + 1}`}
            footer={<ReactionsPicker kind="issue" id={c.id} />}
          >
            <Markdown>{c.body}</Markdown>
          </ThreadEntry>
        ))}

        {canContribute && (
          <ThreadEntry
            author={viewer?.username ?? issue.author}
            tone="composer"
            roleLabel={t('issues.comment.submit')}
            flushBody
          >
            <ReplyComposer
              value={body}
              onChange={setBody}
              onSubmit={postComment}
              label={t('issues.comment.submit')}
              placeholder={t('issues.comment.placeholder')}
              submitLabel={t('issues.comment.submit')}
              submitting={busy}
              leadingActions={(canWrite || viewer?.username === issue.author) ? (
                <Button variant="outline" color="neutral" size="small" type="button" disabled={busy} onClick={toggleState}>
                  {issue.state === 'open' ? t('issues.close') : t('issues.reopen')}
                </Button>
              ) : undefined}
            />
          </ThreadEntry>
        )}
      </ThreadStream>
    </div>
  )
}
