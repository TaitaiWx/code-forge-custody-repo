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
    <div className="space-y-6">
      <header className="flex items-baseline justify-between flex-wrap gap-2">
        <h2 className="text-lg font-semibold">{t('issues.title')}</h2>
        <button className="btn-secondary" onClick={() => navigate(`/${owner}/${name}/issues/new`)}>
          {t('issues.new')}
        </button>
      </header>

      <div className="flex gap-2 text-sm">
        {(['open', 'closed', 'all'] as const).map((s) => (
          <Link
            key={s}
            to={`/${owner}/${name}/issues?state=${s}`}
            className={
              'rounded-md px-2.5 py-1 text-sm transition-colors ' +
              (state === s ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg hover:bg-bg-hover')
            }
          >
            {t('issues.tab.' + s)}
          </Link>
        ))}
      </div>

      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="panel rows">
        {issues === null ? (
          <div className="p-4 text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : issues.length === 0 ? (
          <div className="p-8 text-center text-sm text-fg-muted">{t('issues.empty')}</div>
        ) : (
          issues.map((i) => (
            <Link key={i.id} to={`/${owner}/${name}/issues/${i.number}`} className="block p-4 row-hover">
              <div className="flex items-center gap-2">
                <StatusBadge status={i.state} />
                <span className="font-medium text-fg">{i.title}</span>
              </div>
              <div className="text-xs text-fg-subtle mt-1">
                #{i.number} · opened by {i.author} · <RelativeTime date={i.created_at} />
              </div>
            </Link>
          ))
        )}
      </div>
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
    <form onSubmit={handleSubmit} className="space-y-4 max-w-2xl">
      <h2 className="text-lg font-semibold">{t('issues.new')}</h2>
      <div>
        <label className="label">{t('issues.field.title')}</label>
        <input value={title} onChange={(e) => setTitle(e.target.value)} className="input" required />
      </div>
      <div>
        <label className="label">{t('issues.field.description')}</label>
        <textarea value={description} onChange={(e) => setDescription(e.target.value)} className="input h-40" />
      </div>
      {error && (
        <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">{error}</div>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" className="btn-ghost" onClick={() => navigate(`/${owner}/${name}/issues`)}>
          {t('common.cancel')}
        </button>
        <button type="submit" className="btn-primary" disabled={submitting || !title.trim()}>
          {submitting ? t('issues.creating') : t('issues.submit')}
        </button>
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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!issue) return <div className="text-sm text-fg-subtle">Loading…</div>

  return (
    <div className="space-y-5">
      <div className="space-y-2">
        <div className="flex items-baseline gap-3">
          <h2 className="text-xl font-semibold">{issue.title}</h2>
          <span className="text-fg-subtle">#{issue.number}</span>
        </div>
        <div className="flex items-center gap-3 text-sm">
          <StatusBadge status={issue.state} />
          <span className="text-fg-muted">
            opened by <strong className="text-fg">{issue.author}</strong>
          </span>
          <span className="text-fg-subtle">·</span>
          <RelativeTime date={issue.created_at} />
        </div>
      </div>

      <div className="panel p-5">
        <div className="text-xs text-fg-subtle mb-2">{t('issues.opened_by', { author: issue.author })}</div>
        {issue.description ? (
          <Markdown>{issue.description}</Markdown>
        ) : (
          <div className="text-sm text-fg-subtle italic">{t('issues.no_description')}</div>
        )}
        <ReactionsPicker body="issue" owner={owner} repo={name} num={num} />
      </div>

      {comments && comments.map((c) => (
        <div key={c.id} className="panel p-5">
          <div className="text-xs text-fg-subtle mb-2">
            <strong className="text-fg">{c.author}</strong> {t('issues.commented_by', { author: '' }).replace('  ', ' ')}{' '}
            <RelativeTime date={c.created_at} />
          </div>
          <Markdown>{c.body}</Markdown>
          <ReactionsPicker kind="issue" id={c.id} />
        </div>
      ))}

      <form onSubmit={postComment} className="panel p-5 space-y-3">
        <textarea
          value={body}
          onChange={(e) => setBody(e.target.value)}
          className="input h-28"
          placeholder={t('issues.comment.placeholder')}
        />
        <div className="flex justify-end -mt-2">
          <SavedReplyMenu onInsert={(s) => setBody((prev) => (prev ? prev + '\n\n' + s : s))} />
        </div>
        <div className="flex justify-between gap-2">
          <button type="button" className="btn-secondary" onClick={toggleState}>
            {issue.state === 'open' ? t('issues.close') : t('issues.reopen')}
          </button>
          <button type="submit" className="btn-primary" disabled={!body.trim()}>
            {t('issues.comment.submit')}
          </button>
        </div>
      </form>
    </div>
  )
}
