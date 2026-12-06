import { FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { AI, ApiError, type AIPRNudge, AutoMerge, csrfHeader, Labels, PRDrafts, PRs as PRApi, Reviewers, Reviews as ReviewApi, type BatchReview, type Comment, type CompareDetail, type FileDiff, type Label, type MergeStyle, type PR, type Reviewer, type ReviewComment } from '../api'
import StatusBadge from '../components/StatusBadge'
import SASTReports from '../components/SASTReports'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import Diff from '../components/Diff'
import ReactionsPicker from '../components/ReactionsPicker'
import SavedReplyMenu from '../components/SavedReplyMenu'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import { useLang } from '../i18n'
import { CrossForkPR, MergeQueue, type MergeQueueEntry } from '../api'
import { useT } from '../i18n'

export default function PullRequest() {
  const { owner = '', name = '', number = '' } = useParams<{ owner: string; name: string; number: string }>()
  const num = parseInt(number, 10)
  const navigate = useNavigate()
  const [pr, setPr] = useState<PR | null>(null)
  const [diff, setDiff] = useState<CompareDetail | null>(null)
  const [comments, setComments] = useState<Comment[] | null>(null)
  const [reviews, setReviews] = useState<ReviewComment[]>([])
  const [reviewers, setReviewers] = useState<Reviewer[]>([])
  const [labels, setLabels] = useState<Label[]>([])
  const [allLabels, setAllLabels] = useState<Label[]>([])
  const [aiBusy, setAIBusy] = useState(false)
  const [aiEnabled, setAIEnabled] = useState(false)
  const [nudgeBusy, setNudgeBusy] = useState(false)
  const [nudge, setNudge] = useState<AIPRNudge | null>(null)
  const [lang] = useLang()
  const t = useT()
  const [error, setError] = useState<string | null>(null)
  const [tab, setTab] = useState<'conversation' | 'commits' | 'diff'>('conversation')
  const [body, setBody] = useState('')
  const [actionInProgress, setAction] = useState(false)

  // Batch review (migration 0020): when batchOpen is true, inline comments on
  // the diff land in `pending` (client-side only) instead of posting to the
  // server immediately. Clicking "Submit review" sends the whole batch with
  // a verdict + body in one atomic call — exactly like GitHub's flow.
  const [batchOpen, setBatchOpen] = useState(false)
  const [batchHeadSHA, setBatchHeadSHA] = useState<string>()
  const [batchBody, setBatchBody] = useState('')
  const [batchVerdict, setBatchVerdict] = useState<'approve' | 'request_changes' | 'comment'>('comment')
  const [pending, setPending] = useState<PendingReviewComment[]>([])
  const [submitting, setSubmitting] = useState(false)
  // Chronological log of past batch submissions for the history section.
  const [submittedReviews, setSubmittedReviews] = useState<BatchReview[]>([])

  async function refresh() {
    try {
      const [p, d, c, r, rev, lab, all, ai, sub] = await Promise.all([
        PRApi.get(owner, name, num),
        PRApi.diff(owner, name, num),
        PRApi.comments(owner, name, num),
        ReviewApi.list(owner, name, num),
        Reviewers.list(owner, name, num),
        // For now fetch via the labels list (per-repo) and filter client-side later;
        // a `/prs/{n}/labels` GET would be cleaner.
        Labels.list(owner, name).catch(() => [] as Label[]),
        Labels.list(owner, name).catch(() => [] as Label[]),
        AI.status().catch(() => ({ enabled: false, model: '' })),
        // listSubmitted is new in migration 0020; older builds 404 — tolerate
        // it so this page still renders on un-upgraded servers.
        ReviewApi.listSubmitted(owner, name, num).catch(() => [] as BatchReview[]),
      ])
      setPr(p); setDiff(d); setComments(c ?? []); setReviews(r ?? []); setReviewers(rev ?? [])
      setLabels(lab ?? []); setAllLabels(all ?? [])
      setAIEnabled(ai.enabled)
      setSubmittedReviews(sub ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load PR')
    }
  }

  function addPending(file: string, line: number, body: string) {
    setPending((p) => [...p, { file, line, side: 'new', body, tempId: cryptoRandomID() }])
  }
  function removePending(tempId: string) {
    setPending((p) => p.filter((c) => c.tempId !== tempId))
  }
  function startBatchReview() {
    setBatchHeadSHA(diff?.head_sha)
    setBatchOpen(true)
    setTab('diff') // jump to the diff so the user knows where to leave comments
  }
  async function cancelBatchReview() {
    if (pending.length > 0 && !confirm(`Discard ${pending.length} pending comment(s)?`)) return
    setBatchOpen(false)
    setPending([])
    setBatchBody('')
    setBatchVerdict('comment')
  }
  async function submitBatchReview() {
    if (submitting) return
    if (pending.length === 0 && !batchBody.trim() && batchVerdict === 'comment') {
      toast.error('Empty review — pick a verdict, write a body, or leave inline comments')
      return
    }
    setSubmitting(true)
    try {
      await ReviewApi.submit(owner, name, num, {
        verdict: batchVerdict,
        head_sha: batchHeadSHA,
        body: batchBody,
        comments: pending.map((c) => ({ file: c.file, line: c.line, side: c.side, body: c.body })),
      })
      // Reset and reload.
      setBatchOpen(false)
      setPending([])
      setBatchBody('')
      setBatchVerdict('comment')
      await refresh()
      toast.success('Review submitted')
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed to submit review')
    } finally {
      setSubmitting(false)
    }
  }

  // Thread resolve / unresolve handlers. (file, line) identifies the thread.
  async function resolveThread(file: string, line: number) {
    try {
      await ReviewApi.resolveThread(owner, name, num, { file, line })
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed to resolve thread')
    }
  }
  async function unresolveThread(file: string, line: number) {
    try {
      await ReviewApi.unresolveThread(owner, name, num, { file, line })
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed to unresolve thread')
    }
  }

  async function runAIReview() {
    setAIBusy(true)
    try {
      await AI.reviewPR(owner, name, num)
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'AI review failed')
    } finally {
      setAIBusy(false)
    }
  }

  async function runAINudge() {
    setNudgeBusy(true)
    try {
      setNudge(await AI.nudgePR(owner, name, num, lang))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'AI nudge failed')
    } finally {
      setNudgeBusy(false)
    }
  }

  async function postNudgeComment(text: string) {
    try {
      await PRApi.addComment(owner, name, num, text)
      setNudge(null)
      await refresh()
      toast.success('Comment posted')
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Comment failed')
    }
  }
  useEffect(() => {
    if (!isNaN(num)) refresh()
  }, [owner, name, num])

  const queueActive = pr?.merge_queue_entry?.status === 'queued' || pr?.merge_queue_entry?.status === 'checking'
  useEffect(() => {
    if (!queueActive) return
    let stopped = false
    const timer = setInterval(async () => {
      try {
        const latest = await PRApi.get(owner, name, num)
        if (!stopped) setPr(latest)
      } catch {
        // Keep the last visible state through a transient connection loss.
      }
    }, 2000)
    return () => { stopped = true; clearInterval(timer) }
  }, [owner, name, num, queueActive])

  async function postComment(e: FormEvent) {
    e.preventDefault()
    if (!body.trim()) return
    try {
      await PRApi.addComment(owner, name, num, body.trim())
      setBody('')
      refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Comment failed')
    }
  }

  const [mergeStyle, setMergeStyle] = useState<MergeStyle>('ff')
  async function updateMergeQueue() {
    setAction(true)
    try {
      if (queueActive) {
        await MergeQueue.remove(owner, name, num)
      } else {
        await MergeQueue.add(owner, name, num)
      }
      await refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setAction(false)
    }
  }

  async function refreshFork() {
    setAction(true)
    try {
      await CrossForkPR.refresh(owner, name, num)
      await refresh()
      toast.success(t('pull_request.fork_refreshed'))
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setAction(false)
    }
  }

  async function doAction(a: 'merge' | 'close' | 'reopen') {
    setAction(true)
    try {
      if (a === 'merge') {
        const r = await fetch(`/api/repos/${owner}/${name}/prs/${num}/action`, {
          method: 'POST', credentials: 'include',
          headers: { 'Content-Type': 'application/json', ...(await csrfHeader()) },
          body: JSON.stringify({ action: 'merge', style: mergeStyle, title: '', body: '' }),
        })
        if (!r.ok) throw new ApiError(r.status, await r.text())
      } else {
        await PRApi.action(owner, name, num, a)
      }
      refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Action failed')
    } finally {
      setAction(false)
    }
  }

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!pr) return <div className="text-sm text-fg-subtle">Loading…</div>

  return (
    <div className="space-y-5">
      <div className="space-y-2">
        <div className="flex items-baseline gap-3">
          <h2 className="text-xl font-semibold">{pr.title}</h2>
          <span className="text-fg-subtle">#{pr.number}</span>
        </div>
        <div className="flex items-center gap-3 text-sm">
          <StatusBadge status={pr.state} />
          {pr.is_draft && <span className="text-[10px] uppercase tracking-wider text-amber-400 border border-amber-900/50 rounded px-1.5 py-0.5">draft</span>}
          <span className="text-fg-muted">
            <strong className="text-fg">{pr.author}</strong> wants to merge{' '}
            <span className="font-mono text-accent">{pr.source_branch_name ?? pr.source_branch}</span> into{' '}
            <span className="font-mono">{pr.target_branch}</span>
          </span>
          <span className="text-fg-subtle">·</span>
          <RelativeTime date={pr.created_at} />
          {pr.state === 'open' && (
            <button
              onClick={async () => { await PRDrafts.setDraft(owner, name, num, !pr.is_draft); refresh() }}
              className="btn-ghost text-xs ml-auto"
            >
              {pr.is_draft ? 'Mark ready for review' : 'Convert to draft'}
            </button>
          )}
        </div>
      </div>

      <nav className="flex flex-wrap items-center gap-2">
        <div className="tabs">
          <Tab active={tab === 'conversation'} onClick={() => setTab('conversation')}>
            Conversation {comments && comments.length > 0 && <span className="text-fg-subtle ml-1">{comments.length}</span>}
          </Tab>
          <Tab active={tab === 'commits'} onClick={() => setTab('commits')}>
            Commits {diff && <span className="text-fg-subtle ml-1">{diff.ahead}</span>}
          </Tab>
          <Tab active={tab === 'diff'} onClick={() => setTab('diff')}>
            Files {diff && <span className="text-fg-subtle ml-1">{diff.files.length}</span>}
          </Tab>
        </div>
        <div className="ml-auto flex items-center gap-2">
          {pr.state === 'open' && !batchOpen && (
            <button onClick={startBatchReview} className="btn-secondary text-xs">
              Start review
            </button>
          )}
          {batchOpen && (
            <span className="text-xs text-amber-400">
              Review in progress · {pending.length} pending comment{pending.length === 1 ? '' : 's'}
            </span>
          )}
          {aiEnabled && pr.state === 'open' && (
            <button onClick={runAIReview} disabled={aiBusy} className="btn-secondary text-xs">
              {aiBusy ? 'Reviewing…' : '✨ AI review'}
            </button>
          )}
          {aiEnabled && pr.state === 'open' && (
            <button
              onClick={runAINudge}
              disabled={nudgeBusy}
              className="btn-secondary text-xs"
              title="Ask AI why this PR is stuck and draft a nudge for the blocker"
            >
              {nudgeBusy ? 'Analyzing…' : '✨ Unblock'}
            </button>
          )}
        </div>
      </nav>

      {nudge && (
        <NudgePanel
          nudge={nudge}
          onPost={() => postNudgeComment(nudge.review_comment)}
          onClose={() => setNudge(null)}
        />
      )}

      <ReviewersPanel owner={owner} name={name} num={num} reviewers={reviewers} onChange={refresh} />
      {pr.organization_approvals && (
        <p className="text-sm text-fg-muted" role="status">
          {t('group_approvals.progress', pr.organization_approvals)}
        </p>
      )}
      <LabelsPanel owner={owner} name={name} num={num} kind="pr" labels={labels} all={allLabels} onChange={refresh} />

      {tab === 'conversation' && (
        <div className="space-y-4">
          {pr.description && (
            <div className="panel p-5">
              <div className="text-xs text-fg-subtle mb-2">{pr.author} opened this PR</div>
              <Markdown>{pr.description}</Markdown>
              <ReactionsPicker body="pr" owner={owner} repo={name} num={num} />
            </div>
          )}
          {!pr.description && (
            <div className="panel p-5">
              <div className="text-xs text-fg-subtle mb-1">{pr.author} opened this PR (no description)</div>
              <ReactionsPicker body="pr" owner={owner} repo={name} num={num} />
            </div>
          )}
          {comments && comments.map((c) => (
            <div key={c.id} className="panel p-5">
              <div className="text-xs text-fg-subtle mb-2">
                <strong className="text-fg">{c.author}</strong> commented{' '}
                <RelativeTime date={c.created_at} />
              </div>
              <Markdown>{c.body}</Markdown>
              <ReactionsPicker kind="pr" id={c.id} />
            </div>
          ))}

          {submittedReviews.length > 0 && (
            <div className="panel p-5">
              <div className="text-xs text-fg-subtle mb-3 uppercase tracking-wider">Review history</div>
              <ul className="space-y-3">
                {submittedReviews.map((r) => (
                  <li key={r.id} className="rounded-md border bg-bg-subtle px-3 py-2 text-sm" style={{ borderColor: verdictColor(r.verdict) }}>
                    <div className="text-xs text-fg-subtle mb-1">
                      <strong className="text-fg">{r.author}</strong>{' '}
                      <span style={{ color: verdictColor(r.verdict) }}>{verdictLabel(r.verdict)}</span>{' '}
                      <RelativeTime date={r.submitted_at} />
                      {r.head_sha && <span className="ml-2 font-mono text-fg-muted">@{r.head_sha.slice(0, 7)}</span>}
                    </div>
                    {r.body && <Markdown>{r.body}</Markdown>}
                  </li>
                ))}
              </ul>
            </div>
          )}

          {pr.state === 'open' && (
            <div className="panel p-5 space-y-3">
              <form onSubmit={postComment} className="space-y-3">
                <textarea
                  value={body}
                  onChange={(e) => setBody(e.target.value)}
                  className="input h-28"
                  placeholder="Add a comment (Markdown supported)"
                />
                <div className="flex justify-end -mt-2">
                  <SavedReplyMenu onInsert={(t) => setBody((prev) => (prev ? prev + '\n\n' + t : t))} />
                </div>
                <div className="flex flex-wrap justify-between items-center gap-2">
                  <div className="flex flex-wrap gap-2 items-center">
                    <button
                      type="button"
                      className="btn-secondary whitespace-nowrap"
                      disabled={actionInProgress}
                      onClick={() => doAction('close')}
                    >
                      Close PR
                    </button>
                    {pr.can_refresh_fork && (
                      <button className="btn-secondary" type="button"
                        disabled={actionInProgress} onClick={refreshFork}>
                        {t('pull_request.refresh_fork')}
                      </button>
                    )}
                    {pr.merge_queue_required ? (
                      pr.can_manage_merge_queue && !pr.is_draft && (
                        <button className={queueActive ? 'btn-secondary' : 'btn-primary'} type="button"
                          disabled={actionInProgress} onClick={updateMergeQueue}>
                          {t(queueActive ? 'merge_queue.remove' : 'merge_queue.add')}
                        </button>
                      )
                    ) : (
                    <>
                    <select
                      value={mergeStyle}
                      onChange={(e) => setMergeStyle(e.target.value as MergeStyle)}
                      className="input py-1 text-xs w-auto"
                    >
                      <option value="ff">Fast-forward</option>
                      <option value="squash">Squash + merge</option>
                      <option value="rebase">Rebase + merge</option>
                    </select>
                    <button
                      type="button"
                      className="btn-primary"
                      disabled={actionInProgress}
                      onClick={() => doAction('merge')}
                    >
                      {actionInProgress ? 'Working…' : 'Merge'}
                    </button>
                    {!pr.is_draft && (
                      <AutoMergeButton
                        owner={owner}
                        name={name}
                        num={num}
                        armed={pr.auto_merge}
                        style={mergeStyle}
                        headSHA={diff?.head_sha}
                        onChange={refresh}
                      />
                    )}
                    </>
                    )}
                  </div>
                  <button type="submit" className="btn-secondary ml-auto" disabled={!body.trim()}>
                    Comment
                  </button>
                </div>
              </form>
            </div>
          )}

          {(pr.merge_queue_required || pr.merge_queue_entry) && (
            <MergeQueuePanel owner={owner} name={name} branch={pr.target_branch} entry={pr.merge_queue_entry} />
          )}

          {pr.state === 'open' && pr.auto_merge && !pr.merge_queue_required && (
            <div className="panel p-3 border-amber-500/60 bg-amber-950/20 text-sm flex justify-between items-center">
              <span>
                <strong className="text-amber-400">
                  {pr.auto_merge.requires_confirmation ? 'Auto-merge awaiting confirmation' : 'Auto-merge armed'}
                </strong>{' '}
                <span className="text-fg-subtle">
                  · style <span className="font-mono">{pr.auto_merge.style}</span>
                  {pr.auto_merge.armed_by && <> · by <strong className="text-fg">{pr.auto_merge.armed_by}</strong></>}
                  {pr.auto_merge.head_sha && (
                    <> · at <span className="font-mono">{pr.auto_merge.head_sha.slice(0, 7)}</span></>
                  )}
                </span>
              </span>
              <span className="text-xs text-fg-subtle">
                {pr.auto_merge.requires_confirmation
                  ? 'Review the current changes before confirming the source commit.'
                  : 'Will merge automatically when CI and merge requirements pass.'}
              </span>
            </div>
          )}

          {pr.state !== 'open' && (
            <div className="panel p-5 text-sm">
              {pr.state === 'merged' ? (
                <div>
                  Merged at <span className="font-mono text-accent">{pr.merge_commit?.slice(0, 7)}</span>
                  {pr.closed_at && <> · <RelativeTime date={pr.closed_at} /></>}
                </div>
              ) : (
                <div>
                  Closed{pr.closed_at && <> · <RelativeTime date={pr.closed_at} /></>}
                  <button className="btn-ghost ml-3" onClick={() => doAction('reopen')}>
                    Reopen
                  </button>
                </div>
              )}
            </div>
          )}
        </div>
      )}

      {tab === 'commits' && diff && (
        <div className="panel rows">
          {diff.commits.length === 0 ? (
            <div className="p-6 text-sm text-fg-muted">No commits to compare.</div>
          ) : (
            diff.commits.map((c) => (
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
      )}

      {tab === 'diff' && diff && (
        <div className="space-y-3">
          {batchOpen && (
            <BatchSubmitBar
              pending={pending}
              verdict={batchVerdict}
              setVerdict={setBatchVerdict}
              body={batchBody}
              setBody={setBatchBody}
              onSubmit={submitBatchReview}
              onCancel={cancelBatchReview}
              submitting={submitting}
            />
          )}
          <ReviewableDiff
            files={diff.files}
            reviews={reviews}
            pending={pending}
            batchOpen={batchOpen}
            onAddReview={async (file, line, body) => {
              try {
                await ReviewApi.add(owner, name, num, { file, line, side: 'new', body })
                const r = await ReviewApi.list(owner, name, num)
                setReviews(r ?? [])
              } catch (e) {
                toast.error(e instanceof ApiError ? e.message : 'Failed')
              }
            }}
            onAddPending={addPending}
            onRemovePending={removePending}
            onResolveThread={resolveThread}
            onUnresolveThread={unresolveThread}
          />
        </div>
      )}
    </div>
  )
}

function MergeQueuePanel({ owner, name, branch, entry }: {
  owner: string
  name: string
  branch: string
  entry?: MergeQueueEntry
}) {
  const t = useT()
  const [rows, setRows] = useState<MergeQueueEntry[] | null>(null)
  const [error, setError] = useState('')
  async function load() {
    setError('')
    try {
      setRows(await MergeQueue.history(owner, name, branch))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }
  const path = `/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`
  return (
    <section className="panel space-y-3 p-5 text-sm" aria-label={t('merge_queue.title')}>
      <div className="flex flex-wrap items-center gap-3">
        <h2 className="font-semibold">{t('merge_queue.title')}</h2>
        <span className="font-mono text-xs text-fg-muted">{branch}</span>
        {entry && <span role="status">{t(`merge_queue.status.${entry.status}`)}</span>}
        {entry?.pipeline_id && (
          <Link className="link" to={`${path}/pipelines/${entry.pipeline_id}`}>{t('merge_queue.pipeline')}</Link>
        )}
      </div>
      {entry?.reason && <p className="text-fg-muted">{entry.reason}</p>}
      {!!entry?.pipeline_id && (
        <SASTReports key={entry.pipeline_id} owner={owner} name={name} pipelineID={entry.pipeline_id} status={entry.status} />
      )}
      <details onToggle={(e) => { if (e.currentTarget.open) void load() }}>
        <summary className="cursor-pointer text-fg-muted">{t('merge_queue.history')}</summary>
        {error && <p role="alert">{error}</p>}
        {rows?.length === 0 && <p className="mt-2 text-fg-muted">{t('merge_queue.empty')}</p>}
        {rows && rows.length > 0 && (
          <ul className="mt-2 space-y-2">
            {rows.map((row) => (
              <li key={row.id} className="flex items-baseline gap-3">
                <Link className="link font-mono" to={`${path}/prs/${row.pr_number}`}>#{row.pr_number}</Link>
                <span>{t(`merge_queue.status.${row.status}`)}</span>
              </li>
            ))}
          </ul>
        )}
      </details>
    </section>
  )
}

function ReviewableDiff({
  files,
  reviews,
  pending,
  batchOpen,
  onAddReview,
  onAddPending,
  onRemovePending,
  onResolveThread,
  onUnresolveThread,
}: {
  files: FileDiff[]
  reviews: ReviewComment[]
  pending: PendingReviewComment[]
  batchOpen: boolean
  onAddReview: (file: string, line: number, body: string) => Promise<void>
  onAddPending: (file: string, line: number, body: string) => void
  onRemovePending: (tempId: string) => void
  onResolveThread: (file: string, line: number) => Promise<void>
  onUnresolveThread: (file: string, line: number) => Promise<void>
}) {
  const byFile = useMemo(() => {
    const m = new Map<string, ReviewComment[]>()
    for (const r of reviews) {
      const arr = m.get(r.file) || []
      arr.push(r)
      m.set(r.file, arr)
    }
    return m
  }, [reviews])
  const pendingByFile = useMemo(() => {
    const m = new Map<string, PendingReviewComment[]>()
    for (const c of pending) {
      const arr = m.get(c.file) || []
      arr.push(c)
      m.set(c.file, arr)
    }
    return m
  }, [pending])

  if (!files || files.length === 0) {
    return <div className="text-sm text-fg-subtle">No file changes.</div>
  }
  return (
    <div className="space-y-3">
      <div className="text-xs text-fg-muted">
        {files.length} file{files.length === 1 ? '' : 's'} changed · click any line to{' '}
        {batchOpen ? 'add a pending review comment' : 'add a review comment'}
      </div>
      {files.map((f, i) => {
        const path = f.to || f.from
        return (
          <ReviewableFile
            key={i}
            file={f}
            comments={byFile.get(path) || []}
            pending={pendingByFile.get(path) || []}
            batchOpen={batchOpen}
            onAddReview={onAddReview}
            onAddPending={onAddPending}
            onRemovePending={onRemovePending}
            onResolveThread={onResolveThread}
            onUnresolveThread={onUnresolveThread}
          />
        )
      })}
    </div>
  )
}

function ReviewableFile({
  file, comments, pending, batchOpen,
  onAddReview, onAddPending, onRemovePending,
  onResolveThread, onUnresolveThread,
}: {
  file: FileDiff
  comments: ReviewComment[]
  pending: PendingReviewComment[]
  batchOpen: boolean
  onAddReview: (file: string, line: number, body: string) => Promise<void>
  onAddPending: (file: string, line: number, body: string) => void
  onRemovePending: (tempId: string) => void
  onResolveThread: (file: string, line: number) => Promise<void>
  onUnresolveThread: (file: string, line: number) => Promise<void>
}) {
  const [open, setOpen] = useState(true)
  const [composing, setComposing] = useState<number | null>(null)
  const [draft, setDraft] = useState('')
  const path = file.to || file.from

  const lines = useMemo(() => parsePatchLines(file.patch), [file.patch])
  const byLine = useMemo(() => {
    const m = new Map<number, ReviewComment[]>()
    for (const c of comments) {
      if (c.side !== 'new') continue
      const arr = m.get(c.line) || []
      arr.push(c)
      m.set(c.line, arr)
    }
    return m
  }, [comments])
  const pendingByLine = useMemo(() => {
    const m = new Map<number, PendingReviewComment[]>()
    for (const c of pending) {
      const arr = m.get(c.line) || []
      arr.push(c)
      m.set(c.line, arr)
    }
    return m
  }, [pending])

  return (
    <div className="rounded-md border border-line overflow-hidden bg-bg-subtle">
      <button onClick={() => setOpen((v) => !v)} className="w-full flex items-center gap-2 px-3 py-2 text-left text-sm row-hover bg-bg-panel">
        <span className="text-fg-subtle text-xs">{open ? '▾' : '▸'}</span>
        <span className="font-mono text-sm text-fg">{path}</span>
        {comments.length > 0 && (
          <span className="ml-auto text-[10px] uppercase tracking-wider text-amber-400">
            {comments.length} comment{comments.length === 1 ? '' : 's'}
          </span>
        )}
      </button>
      {open && (
        <div>
          <pre className="overflow-x-auto text-xs font-mono leading-relaxed">
            {lines.map((l, i) => (
              <div key={i}>
                <div
                  onClick={() => l.newLineNo && setComposing(l.newLineNo)}
                  className={
                    'flex px-2 cursor-pointer hover:bg-bg-hover/50 ' +
                    (l.kind === 'add' ? 'bg-emerald-950/30 text-emerald-200' :
                     l.kind === 'del' ? 'bg-red-950/30 text-red-200' :
                     l.kind === 'hunk' ? 'bg-bg-hover text-accent' :
                     l.kind === 'meta' ? 'text-fg-subtle italic' : 'text-fg')
                  }
                >
                  <span className="select-none text-fg-subtle inline-block w-10 text-right pr-2">{l.newLineNo || ''}</span>
                  <span className="select-none text-fg-subtle inline-block w-4">
                    {l.kind === 'add' ? '+' : l.kind === 'del' ? '-' : ' '}
                  </span>
                  <span className="flex-1">{l.text}</span>
                </div>
                {!!l.newLineNo && byLine.has(l.newLineNo) && (
                  <ThreadCluster
                    comments={byLine.get(l.newLineNo)!}
                    onResolve={() => onResolveThread(path, l.newLineNo!)}
                    onUnresolve={() => onUnresolveThread(path, l.newLineNo!)}
                  />
                )}
                {!!l.newLineNo && pendingByLine.has(l.newLineNo) && (
                  <div className="m-2 p-1 space-y-1 rounded-md border border-amber-500/60 bg-amber-950/30">
                    {pendingByLine.get(l.newLineNo)!.map((p) => (
                      <div key={p.tempId} className="rounded px-3 py-2 text-xs even:bg-amber-900/20">
                        <div className="text-amber-400 flex justify-between">
                          <span>Pending · will be sent on Submit review</span>
                          <button
                            className="text-amber-300 hover:text-amber-100 text-[10px] uppercase tracking-wider"
                            onClick={() => onRemovePending(p.tempId)}
                          >
                            Discard
                          </button>
                        </div>
                        <div className="text-fg mt-1 whitespace-pre-wrap">{p.body}</div>
                      </div>
                    ))}
                  </div>
                )}
                {l.newLineNo === composing && (
                  <div className={'m-2 rounded-md border p-3 space-y-2 ' + (batchOpen ? 'bg-amber-950/30 border-amber-500/60' : 'bg-bg-panel border-accent/60')}>
                    <textarea
                      value={draft}
                      onChange={(e) => setDraft(e.target.value)}
                      autoFocus
                      placeholder={batchOpen ? `Add pending comment on line ${l.newLineNo}…` : `Add a comment on line ${l.newLineNo}…`}
                      className="input h-20 text-xs"
                    />
                    <div className="flex justify-end gap-2">
                      <button className="btn-ghost text-xs" onClick={() => { setComposing(null); setDraft('') }}>Cancel</button>
                      <button
                        className="btn-primary text-xs"
                        disabled={!draft.trim()}
                        onClick={async () => {
                          if (batchOpen) {
                            onAddPending(path, l.newLineNo!, draft.trim())
                          } else {
                            await onAddReview(path, l.newLineNo!, draft.trim())
                          }
                          setComposing(null)
                          setDraft('')
                        }}
                      >
                        {batchOpen ? 'Add to review' : 'Submit'}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            ))}
          </pre>
        </div>
      )}
    </div>
  )
}

type DLine = { kind: 'add' | 'del' | 'ctx' | 'hunk' | 'meta'; text: string; newLineNo?: number; oldLineNo?: number }

function parsePatchLines(patch: string): DLine[] {
  const out: DLine[] = []
  if (!patch) return out
  let oldNo = 0, newNo = 0
  let inHunk = false
  for (const raw of patch.split('\n')) {
    // Everything before the first @@ (diff --git, index, mode, ---/+++) is
    // file-header metadata; the file header row already shows the path.
    if (raw.startsWith('diff --git')) inHunk = false
    if (!inHunk && !raw.startsWith('@@')) continue
    // A bare empty string only appears as the trailing newline of the patch;
    // real blank context lines carry a leading space.
    if (raw === '') continue
    if (raw.startsWith('\\')) {
      out.push({ kind: 'meta', text: raw })
      continue
    }
    if (raw.startsWith('@@')) {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(raw)
      if (m) { oldNo = parseInt(m[1], 10); newNo = parseInt(m[2], 10) }
      inHunk = true
      out.push({ kind: 'hunk', text: raw })
      continue
    }
    if (raw.startsWith('+')) {
      out.push({ kind: 'add', text: raw.slice(1), newLineNo: newNo++ })
      continue
    }
    if (raw.startsWith('-')) {
      out.push({ kind: 'del', text: raw.slice(1), oldLineNo: oldNo++ })
      continue
    }
    out.push({ kind: 'ctx', text: raw.startsWith(' ') ? raw.slice(1) : raw, newLineNo: newNo++, oldLineNo: oldNo++ })
  }
  return out
}

function ReviewersPanel({ owner, name, num, reviewers, onChange }: { owner: string; name: string; num: number; reviewers: Reviewer[]; onChange: () => void }) {
  const [adding, setAdding] = useState(false)
  const [username, setUsername] = useState('')
  if (reviewers.length === 0 && !adding) {
    return (
      <div className="text-xs text-fg-subtle flex items-center gap-2">
        <span>No reviewers</span>
        <button onClick={() => setAdding(true)} className="btn-ghost text-xs">+ Request review</button>
      </div>
    )
  }
  return (
    <div className="flex items-center gap-2 flex-wrap text-xs">
      <span className="text-fg-muted">Reviewers:</span>
      {reviewers.map((r) => (
        <span key={r.user_id} className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-bg-panel border border-line">
          <strong className="text-fg">{r.username}</strong>
          <span className={
            r.state === 'approved' ? 'text-emerald-400' :
            r.state === 'changes_requested' ? 'text-red-400' : 'text-fg-subtle'
          }>· {r.stale ? 'review required for current commit' : r.state.replace('_', ' ')}</span>
          <button
            onClick={async () => { await Reviewers.remove(owner, name, num, r.user_id); onChange() }}
            className="text-red-400 hover:text-red-300 ml-1">×</button>
        </span>
      ))}
      {adding ? (
        <form
          className="flex items-center gap-1"
          onSubmit={async (e) => {
            e.preventDefault()
            if (!username.trim()) return
            try { await Reviewers.request(owner, name, num, username.trim()); setUsername(''); setAdding(false); onChange() }
            catch (e) { toast.error((e instanceof Error ? e.message : String(e)) || 'failed') }
          }}
        >
          <div className="w-48"><UserPicker value={username} onChange={setUsername} placeholder="username" autoFocus /></div>
          <button type="submit" className="btn-ghost text-xs">Add</button>
          <button type="button" onClick={() => setAdding(false)} className="btn-ghost text-xs">Cancel</button>
        </form>
      ) : (
        <button onClick={() => setAdding(true)} className="btn-ghost text-xs">+ Request</button>
      )}
    </div>
  )
}

function LabelsPanel({ owner, name, num, kind, labels, all, onChange }: {
  owner: string; name: string; num: number; kind: 'pr' | 'issue'; labels: Label[]; all: Label[]; onChange: () => void
}) {
  const [picking, setPicking] = useState(false)
  // For now we treat labels as if the API attached them to PR/issue when picking;
  // the reads-back filter is applied by the backend in a future iteration.
  const setIds = async (ids: number[]) => {
    if (kind === 'pr') await Labels.setPR(owner, name, num, ids)
    else await Labels.setIssue(owner, name, num, ids)
    onChange()
  }
  return (
    <div className="flex items-center gap-2 flex-wrap text-xs mt-2">
      <span className="text-fg-muted">Labels:</span>
      {labels.length === 0 && <span className="text-fg-subtle">none</span>}
      {labels.map((l) => (
        <span key={l.id} style={{ backgroundColor: l.color + '33', color: l.color, border: `1px solid ${l.color}66` }}
              className="px-2 py-0.5 rounded text-xs font-medium">{l.name}</span>
      ))}
      <button onClick={() => setPicking((v) => !v)} className="btn-ghost text-xs">+</button>
      {picking && (
        <div className="absolute mt-8 panel p-2 z-50 max-w-xs">
          {all.length === 0 ? (
            <div className="text-fg-subtle text-xs p-2">No labels defined yet (create in repo Settings).</div>
          ) : all.map((l) => (
            <button
              key={l.id}
              onClick={async () => {
                const next = labels.find((x) => x.id === l.id)
                  ? labels.filter((x) => x.id !== l.id).map((x) => x.id)
                  : [...labels.map((x) => x.id), l.id]
                await setIds(next)
              }}
              className="block w-full text-left px-2 py-1 rounded hover:bg-bg-hover text-xs"
            >
              <span style={{ color: l.color }}>●</span> {l.name}
            </button>
          ))}
        </div>
      )}
    </div>
  )
}

function Tab({ active, onClick, children }: { active: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      onClick={onClick}
      className={
        'tab' + (active ? ' tab-active' : '')
      }
    >
      {children}
    </button>
  )
}

// PendingReviewComment is a client-side draft that hasn't been sent to the
// server yet. tempId is just a UUID so React can key it without persisting.
type PendingReviewComment = {
  file: string
  line: number
  side: 'old' | 'new'
  body: string
  tempId: string
}

function cryptoRandomID(): string {
  // crypto.randomUUID is available in every modern browser + Node 19+. The
  // typeof guard is for older Node environments only used by tests.
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return (crypto as Crypto & { randomUUID: () => string }).randomUUID()
  }
  return 'tmp-' + Math.random().toString(36).slice(2)
}

// BatchSubmitBar is the floating panel that appears at the top of the diff
// tab when batchOpen is true. Verdict + body + pending count + Submit/Cancel.
function BatchSubmitBar({
  pending, verdict, setVerdict, body, setBody, onSubmit, onCancel, submitting,
}: {
  pending: PendingReviewComment[]
  verdict: 'approve' | 'request_changes' | 'comment'
  setVerdict: (v: 'approve' | 'request_changes' | 'comment') => void
  body: string
  setBody: (s: string) => void
  onSubmit: () => Promise<void>
  onCancel: () => void
  submitting: boolean
}) {
  return (
    <div className="panel p-4 border-amber-500/60 bg-amber-950/20 space-y-3">
      <div className="flex items-center justify-between">
        <div className="text-sm">
          <strong className="text-amber-400">Review in progress</strong>
          <span className="ml-2 text-fg-subtle">
            {pending.length} pending inline comment{pending.length === 1 ? '' : 's'}
          </span>
        </div>
        <button className="btn-ghost text-xs" onClick={onCancel}>
          Discard review
        </button>
      </div>
      <textarea
        value={body}
        onChange={(e) => setBody(e.target.value)}
        placeholder="Overall review body (Markdown supported, optional)"
        className="input h-20 text-sm"
      />
      <div className="flex items-center justify-between gap-3">
        <label className="text-xs text-fg-subtle">
          Verdict:{' '}
          <select
            className="input py-1 text-xs w-auto"
            value={verdict}
            onChange={(e) => setVerdict(e.target.value as BatchReview['verdict'])}
          >
            <option value="comment">Comment</option>
            <option value="approve">Approve</option>
            <option value="request_changes">Request changes</option>
          </select>
        </label>
        <button
          className="btn-primary text-sm"
          onClick={onSubmit}
          disabled={submitting}
        >
          {submitting ? 'Submitting…' : 'Submit review'}
        </button>
      </div>
    </div>
  )
}

// ThreadCluster renders one (file, line) thread — all comments on that line
// — plus a Resolve / Unresolve toggle. A thread is resolved when ANY of its
// comments has resolved_at set (matches GitHub's "first to resolve wins"
// semantics; backend computes via UnresolvedThreadCount the same way).
function ThreadCluster({
  comments, onResolve, onUnresolve,
}: {
  comments: ReviewComment[]
  onResolve: () => Promise<void>
  onUnresolve: () => Promise<void>
}) {
  const resolved = comments.some((c) => c.resolved_at)
  return (
    <div className={'m-2 p-1 space-y-1 rounded-md border font-sans whitespace-normal ' + (resolved ? 'bg-bg-subtle border-emerald-600/60' : 'bg-bg-panel border-accent/60')}>
      {comments.map((c) => (
        <div key={c.id} className="rounded px-3 py-2 text-xs even:bg-bg-hover/50">
          <div className="text-fg-subtle">
            <strong className="text-fg">{c.author}</strong> commented
            {c.resolved_at && <span className="ml-2 text-emerald-400">· resolved</span>}
          </div>
          <div className="text-fg mt-1 text-sm"><Markdown>{c.body}</Markdown></div>
        </div>
      ))}
      <div className="px-3 py-1 flex justify-end">
        <button
          className="text-[10px] uppercase tracking-wider text-fg-subtle hover:text-fg"
          onClick={resolved ? onUnresolve : onResolve}
        >
          {resolved ? 'Unresolve' : 'Resolve conversation'}
        </button>
      </div>
    </div>
  )
}

function verdictLabel(v: 'approve' | 'request_changes' | 'comment'): string {
  switch (v) {
    case 'approve': return 'approved'
    case 'request_changes': return 'requested changes'
    case 'comment': return 'commented'
  }
}

function verdictColor(v: 'approve' | 'request_changes' | 'comment'): string {
  switch (v) {
    case 'approve': return '#10b981' // emerald-500
    case 'request_changes': return '#ef4444' // red-500
    case 'comment': return '#64748b' // slate-500
  }
}

// AutoMergeButton arms / disarms auto-merge on a PR. When armed, the engine
// fires the merge as soon as the next pipeline goes green AND the merge gate
// passes — no need for someone to come back and click Merge manually.
function AutoMergeButton({
  owner, name, num, armed, style, headSHA, onChange,
}: {
  owner: string
  name: string
  num: number
  armed: PR['auto_merge'] | undefined
  style: MergeStyle
  headSHA?: string
  onChange: () => Promise<void> | void
}) {
  const [busy, setBusy] = useState(false)
  async function update(confirmLegacy: boolean) {
    if (confirmLegacy && !headSHA) return
    setBusy(true)
    try {
      if (confirmLegacy) {
        await AutoMerge.enable(owner, name, num, { confirm: true, head_sha: headSHA })
      } else if (armed) {
        await AutoMerge.disable(owner, name, num)
      } else {
        await AutoMerge.enable(owner, name, num, { style, head_sha: headSHA })
      }
      await onChange()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'auto-merge update failed')
    } finally {
      setBusy(false)
    }
  }
  return (
    <>
      {armed?.requires_confirmation && (
        <button
          type="button"
          onClick={() => update(true)}
          disabled={busy || !headSHA}
          className="btn-secondary text-xs whitespace-nowrap"
        >
          {headSHA ? `Confirm auto-merge for ${headSHA.slice(0, 7)}` : 'Confirm auto-merge'}
        </button>
      )}
      <button
        type="button"
        onClick={() => update(false)}
        disabled={busy}
        className={(armed ? 'btn-ghost' : 'btn-secondary') + ' text-xs whitespace-nowrap'}
        title={armed ? 'Cancel auto-merge' : 'Auto-merge using the selected merge style'}
      >
        {busy ? '…' : armed ? 'Cancel auto-merge' : '⚡ Auto-merge when ready'}
      </button>
    </>
  )
}

// NudgePanel shows the AI stale-PR analysis: why it is stuck, a review
// comment the user can post, and a chat message to paste into IM.
function NudgePanel({ nudge, onPost, onClose }: { nudge: AIPRNudge; onPost: () => void; onClose: () => void }) {
  const s = nudge.stats
  function copy(text: string) {
    navigator.clipboard.writeText(text).then(
      () => toast.success('Copied'),
      () => toast.error('Copy failed'),
    )
  }
  return (
    <div className="panel p-4 space-y-3">
      <div className="flex items-start gap-3">
        <div className="space-y-1">
          <div className="text-sm font-semibold">{nudge.headline}</div>
          <div className="text-xs text-fg-subtle">
            open {s.days_open}d · idle {s.days_idle}d · blocked on <span className="text-fg">{nudge.blocked_on}</span>
            {' '}· {s.files_changed} files (+{s.additions} −{s.deletions})
            {s.pipeline_state && <> · CI {s.pipeline_state}</>}
            {' '}· {nudge.model}
          </div>
        </div>
        <button onClick={onClose} className="btn-ghost text-xs ml-auto">Dismiss</button>
      </div>
      {nudge.next_action && <div className="text-sm text-fg-muted">→ {nudge.next_action}</div>}
      {nudge.review_comment && (
        <div className="rounded-md border border-line bg-bg-subtle p-3 space-y-2">
          <div className="flex items-center gap-2">
            <span className="text-xs text-fg-subtle uppercase tracking-wider">Suggested review comment</span>
            <button onClick={() => copy(nudge.review_comment)} className="btn-ghost text-xs ml-auto">copy</button>
            <button onClick={onPost} className="btn-secondary text-xs">Post as comment</button>
          </div>
          <Markdown>{nudge.review_comment}</Markdown>
        </div>
      )}
      {nudge.nudge_message && (
        <div className="rounded-md border border-line bg-bg-subtle p-3 space-y-2">
          <div className="flex items-center gap-2">
            <span className="text-xs text-fg-subtle uppercase tracking-wider">Chat nudge (DingTalk / Feishu / Slack)</span>
            <button onClick={() => copy(nudge.nudge_message)} className="btn-ghost text-xs ml-auto">copy</button>
          </div>
          <div className="text-sm whitespace-pre-wrap">{nudge.nudge_message}</div>
        </div>
      )}
    </div>
  )
}
