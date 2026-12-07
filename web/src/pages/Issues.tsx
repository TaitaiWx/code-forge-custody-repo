import { Button, Card, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, Issues as IssueApi, type Comment, type Issue } from '../api'
import StatusBadge from '../components/StatusBadge'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import ReactionsPicker from '../components/ReactionsPicker'
import SavedReplyMenu from '../components/SavedReplyMenu'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import viewStyles from './Issues.module.css'

export default function IssueList() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [search] = useSearchParams()
  const state = search.get('state') || 'open'
  const [issues, setIssues] = useState<Issue[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const navigate = useNavigate()

  async function refresh() {
    try {
      setIssues(await IssueApi.list(owner, name, state))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load issues')
    }
  }
  useEffect(() => {
    refresh()
  }, [owner, name, state])

  return (
    <div className={viewStyles['issue-list-section']}>
      <header className={viewStyles['issue-list-split']}>
        <h2 className={viewStyles['issue-list-subheading']}>{t('issues.title')}</h2>
        <Button variant="outline" color="neutral" size="small"  onClick={() => navigate(`/${owner}/${name}/issues/new`)}>
          {t('issues.new')}
        </Button>
      </header>

      <div className={viewStyles['issue-list-row']}>
        {(['open', 'closed', 'all'] as const).map((s) => (
          <Link
            key={s}
            to={`/${owner}/${name}/issues?state=${s}`}
            className={
              `${viewStyles['issue-list-link']} ` +
              (state === s ? viewStyles['issue-list-selected'] : viewStyles['issue-list-muted'])
            }
          >
            {t('issues.tab.' + s)}
          </Link>
        ))}
      </div>

      {error && <div className="validation-message">{error}</div>}

      <Card padding="none" className="rows">
        {issues === null ? (
          <div className={viewStyles['issue-list-detail']}>{t('common.loading')}</div>
        ) : issues.length === 0 ? (
          <div className={viewStyles['issue-list-detail-centered']}>{t('issues.empty')}</div>
        ) : (
          issues.map((i) => (
            <Link key={i.id} to={`/${owner}/${name}/issues/${i.number}`} className={`row-hover ${viewStyles['issue-list-link-2']}`}>
              <div className="inline-controls">
                <StatusBadge status={i.state} />
                <span className={viewStyles['issue-list-detail-2']}>{i.title}</span>
              </div>
              <div className={viewStyles['issue-list-detail-compact']}>
                #{i.number} · opened by {i.author} · <RelativeTime date={i.created_at} />
              </div>
            </Link>
          ))
        )}
      </Card>
    </div>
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
      setError(e instanceof ApiError ? e.message : 'Create failed')
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={handleSubmit} className={viewStyles['new-issue-form']}>
      <h2 className={viewStyles['issue-list-subheading']}>{t('issues.new')}</h2>
      <div>
        <label className="label">{t('issues.field.title')}</label>
        <Input value={title} onChange={(e) => setTitle(e.target.value)}  required />
      </div>
      <div>
        <label className="label">{t('issues.field.description')}</label>
        <Textarea value={description} onChange={(e) => setDescription(e.target.value)} className={viewStyles['new-issue-editor']} />
      </div>
      {error && (
        <div className={viewStyles['new-issue-status']}>{error}</div>
      )}
      <div className={viewStyles['new-issue-row']}>
        <Button variant="ghost" color="neutral" size="small" type="button"  onClick={() => navigate(`/${owner}/${name}/issues`)}>
          {t('common.cancel')}
        </Button>
        <Button variant="solid" size="small" type="submit"  disabled={submitting || !title.trim()}>
          {submitting ? t('issues.creating') : t('issues.submit')}
        </Button>
      </div>
    </form>
  )
}

export function IssueDetail() {
  const t = useT()
  const { owner = '', name = '', number = '' } = useParams<{ owner: string; name: string; number: string }>()
  const num = parseInt(number, 10)
  const [issue, setIssue] = useState<Issue | null>(null)
  const [comments, setComments] = useState<Comment[] | null>(null)
  const [body, setBody] = useState('')
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      const [i, c] = await Promise.all([IssueApi.get(owner, name, num), IssueApi.comments(owner, name, num)])
      setIssue(i)
      setComments(c ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  useEffect(() => {
    if (!isNaN(num)) refresh()
  }, [owner, name, num])

  async function postComment(e: FormEvent) {
    e.preventDefault()
    if (!body.trim()) return
    try {
      await IssueApi.addComment(owner, name, num, body.trim())
      setBody('')
      refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : 'Comment failed')
    }
  }

  async function toggleState() {
    try {
      await IssueApi.action(owner, name, num, issue?.state === 'open' ? 'close' : 'reopen')
      refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Action failed')
    }
  }

  if (error) return <div className="validation-message">{error}</div>
  if (!issue) return <div className="quiet-copy">Loading…</div>

  return (
    <div className={viewStyles['issue-detail-section']}>
      <div className={viewStyles['issue-detail-section-2']}>
        <div className={viewStyles['issue-detail-row']}>
          <h2 className={viewStyles['issue-detail-subheading']}>{issue.title}</h2>
          <span className="secondary-copy">#{issue.number}</span>
        </div>
        <div className={viewStyles['issue-detail-row-small']}>
          <StatusBadge status={issue.state} />
          <span className="muted-copy">
            opened by <strong className={viewStyles['issue-detail-emphasis']}>{issue.author}</strong>
          </span>
          <span className="secondary-copy">·</span>
          <RelativeTime date={issue.created_at} />
        </div>
      </div>

      <Card padding="none" className={viewStyles['issue-detail-content']}>
        <div className={viewStyles['issue-detail-detail']}>{t('issues.opened_by', { author: issue.author })}</div>
        {issue.description ? (
          <Markdown>{issue.description}</Markdown>
        ) : (
          <div className={viewStyles['issue-detail-detail-small']}>{t('issues.no_description')}</div>
        )}
        <ReactionsPicker body="issue" owner={owner} repo={name} num={num} />
      </Card>

      {comments && comments.map((c) => (
        <Card padding="none" key={c.id} className={viewStyles['issue-detail-content']}>
          <div className={viewStyles['issue-detail-detail']}>
            <strong className={viewStyles['issue-detail-emphasis']}>{c.author}</strong> {t('issues.commented_by', { author: '' }).replace('  ', ' ')}{' '}
            <RelativeTime date={c.created_at} />
          </div>
          <Markdown>{c.body}</Markdown>
          <ReactionsPicker kind="issue" id={c.id} />
        </Card>
      ))}

      <form onSubmit={postComment} className={`panel ${viewStyles['issue-detail-form']}`}>
        <Textarea
          value={body}
          onChange={(e) => setBody(e.target.value)}
          className={viewStyles['issue-detail-editor']}
          placeholder={t('issues.comment.placeholder')}
        />
        <div className={viewStyles['issue-detail-content-2']}>
          <SavedReplyMenu onInsert={(s) => setBody((prev) => (prev ? prev + '\n\n' + s : s))} />
        </div>
        <div className={viewStyles['issue-detail-split']}>
          <Button variant="outline" color="neutral" size="small" type="button"  onClick={toggleState}>
            {issue.state === 'open' ? t('issues.close') : t('issues.reopen')}
          </Button>
          <Button variant="solid" size="small" type="submit"  disabled={!body.trim()}>
            {t('issues.comment.submit')}
          </Button>
        </div>
      </form>
    </div>
  )
}
