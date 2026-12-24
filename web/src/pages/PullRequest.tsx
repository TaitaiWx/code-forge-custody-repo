import { Alert, Badge, Button, Card, Empty, LoadingState, Popover, PopoverContent, PopoverTrigger, SegmentedControl, Tab as MinervaTab, TabList, TabPanel, Tabs, Textarea, TextLink } from 'minerva-design'
import { confirm } from '../components/Confirm'
import { FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useParams, useSearchParams } from 'react-router-dom'
import { AI, ApiError, type AIPRNudge, AutoMerge, csrfHeader, Labels, PRDrafts, PRs as PRApi, Reviewers, Reviews as ReviewApi, type BatchReview, type Comment, type CompareDetail, type FileDiff, type Label, type MergeStyle, type PR, type PullRequestDetail, type Reviewer, type ReviewComment } from '../api'
import { DiffFile, DiffToolbar, useDiffMode, type DiffMode, type DiffSide } from '../components/Diff'
import ReviewPreview, { useReviewPreview } from '../components/ReviewPreview'
import RevisionRuns from '../components/RevisionRuns'
import { repositoryPage } from '../repoPaths'
import StatusBadge from '../components/StatusBadge'
import { GitHubDiscussion, ThreadEntry, ThreadMilestone, ThreadStream } from '../components/ThreadTimeline'
import ReplyComposer from '../components/ReplyComposer'
import SASTReports from '../components/SASTReports'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import { useRepositoryAccess } from '../repoAccess'
import { Icon } from '../components/Icon'
import ReactionsPicker from '../components/ReactionsPicker'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import { useLang } from '../i18n'
import { CrossForkPR, MergeQueue, type MergeQueueEntry } from '../api'
import { useT } from '../i18n'
import viewStyles from './PullRequest.module.css'

export default function PullRequest() {
  const { owner = '', name = '', number = '' } = useParams<{ owner: string; name: string; number: string }>()
  return <ReviewWorkspace key={`${owner}/${name}/${number}`} owner={owner} name={name} num={Number(number)} />
}

function ReviewWorkspace({ owner, name, num }: { owner: string; name: string; num: number }) {
  const { canWrite, canContribute, viewer } = useRepositoryAccess()
  const [pr, setPr] = useState<PullRequestDetail | null>(null)
  const [diff, setDiff] = useState<CompareDetail | null>(null)
  const [comments, setComments] = useState<Comment[] | null>(null)
  const [reviews, setReviews] = useState<ReviewComment[]>([])
  const [reviewers, setReviewers] = useState<Reviewer[]>([])
  const [allLabels, setAllLabels] = useState<Label[]>([])
  const [aiBusy, setAIBusy] = useState(false)
  const [aiEnabled, setAIEnabled] = useState(false)
  const [nudgeBusy, setNudgeBusy] = useState(false)
  const [nudge, setNudge] = useState<AIPRNudge | null>(null)
  const [lang] = useLang()
  const t = useT()
  const [error, setError] = useState<string | null>(null)
  const [search, setSearch] = useSearchParams()
  const preview = useReviewPreview(owner, name, num, viewer && pr?.state === 'open' ? pr.source_branch : undefined, diff?.head_sha)
  const ready = preview?.state === 'success'
  const tab = ['diff', 'commits', ...(ready ? ['preview'] : []), ...(viewer ? ['checks'] : [])].find(value => value === search.get('view')) ?? 'conversation'
  function setTab(value: string) {
    setSearch(current => {
      const next = new URLSearchParams(current)
      if (value === 'conversation') next.delete('view')
      else next.set('view', value)
      return next
    })
  }
  const [posting, setPosting] = useState(false)
  const [body, setBody] = useState('')
  const [actionInProgress, setAction] = useState(false)

  const [batchOpen, setBatchOpen] = useState(false)
  const [batchHeadSHA, setBatchHeadSHA] = useState<string>()
  const [batchBody, setBatchBody] = useState('')
  const [batchVerdict, setBatchVerdict] = useState<'approve' | 'request_changes' | 'comment'>('comment')
  const [pending, setPending] = useState<PendingReviewComment[]>([])
  const [submitting, setSubmitting] = useState(false)
  const [submittedReviews, setSubmittedReviews] = useState<BatchReview[]>([])

  async function refresh() {
    try {
      const [p, d, c, r, rev, all, ai, sub] = await Promise.all([
        PRApi.get(owner, name, num),
        PRApi.diff(owner, name, num).catch(() => null),
        PRApi.comments(owner, name, num),
        ReviewApi.list(owner, name, num),
        Reviewers.list(owner, name, num),
        canWrite ? Labels.list(owner, name) : Promise.resolve([]),
        AI.status().catch(() => ({ enabled: false, model: '' })),
        ReviewApi.listSubmitted(owner, name, num).catch(() => [] as BatchReview[]),
      ])
      setError(null)
      setPr(p); setDiff(d); setComments(c ?? []); setReviews(r ?? []); setReviewers(rev ?? [])
      setAllLabels(all ?? [])
      setAIEnabled(ai.enabled)
      setSubmittedReviews(sub ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  function addPending(file: string, line: number, side: DiffSide, body: string) {
    setPending((p) => [...p, { file, line, side, body, tempId: cryptoRandomID() }])
  }
  function removePending(tempId: string) {
    setPending((p) => p.filter((c) => c.tempId !== tempId))
  }
  function startBatchReview() {
    setBatchHeadSHA(diff?.head_sha)
    setBatchOpen(true)
    setTab('diff')
  }
  async function cancelBatchReview() {
    if (pending.length > 0 && !(await confirm(t('work.discardConfirm', { count: pending.length })))) return
    setBatchOpen(false)
    setPending([])
    setBatchBody('')
    setBatchVerdict('comment')
  }
  async function submitBatchReview() {
    if (submitting) return
    if (pending.length === 0 && !batchBody.trim() && batchVerdict === 'comment') {
      toast.error(t('work.emptyReview'))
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
      setBatchOpen(false)
      setPending([])
      setBatchBody('')
      setBatchVerdict('comment')
      await refresh()
      toast.success(t('work.reviewSubmitted'))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setSubmitting(false)
    }
  }

  async function resolveThread(file: string, line: number, side: DiffSide) {
    try {
      await ReviewApi.resolveThread(owner, name, num, { file, line, side })
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }
  async function unresolveThread(file: string, line: number, side: DiffSide) {
    try {
      await ReviewApi.unresolveThread(owner, name, num, { file, line, side })
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  async function runAIReview() {
    setAIBusy(true)
    try {
      await AI.reviewPR(owner, name, num)
      await refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setAIBusy(false)
    }
  }

  async function runAINudge() {
    setNudgeBusy(true)
    try {
      setNudge(await AI.nudgePR(owner, name, num, lang))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setNudgeBusy(false)
    }
  }

  async function postNudgeComment(text: string) {
    try {
      await PRApi.addComment(owner, name, num, text)
      setNudge(null)
      await refresh()
      toast.success(t('work.commentPosted'))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }
  useEffect(() => {
    if (Number.isFinite(num)) void refresh()
    else setError(t('common.failed'))
  }, [owner, name, num])

  const queueActive = pr?.merge_queue_entry?.status === 'queued' || pr?.merge_queue_entry?.status === 'checking'
  useEffect(() => {
    if (!queueActive) return
    let stopped = false
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const latest = await PRApi.get(owner, name, num)
        if (stopped) return
        if (latest.state === 'merged' && latest.merge_queue_entry?.status === 'merged') {
          const snapshot = await PRApi.diff(owner, name, num).catch(() => null)
          if (stopped) return
          setDiff(snapshot)
        }
        setPr(latest)
      } catch {
        // Keep the last visible state through a transient connection loss.
      }
      if (!stopped) timer = setTimeout(poll, 2000)
    }
    timer = setTimeout(poll, 2000)
    return () => { stopped = true; clearTimeout(timer) }
  }, [owner, name, num, queueActive])

  async function postComment(e: FormEvent) {
    e.preventDefault()
    if (!body.trim() || posting) return
    setPosting(true)
    try {
      await PRApi.addComment(owner, name, num, body.trim())
      setBody('')
      refresh()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setPosting(false) }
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
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setAction(false)
    }
  }

  if (error) return <Alert color="danger" variant="subtle" size="small">{error} <Button size="small" variant="ghost" onClick={refresh}>{t('common.refresh')}</Button></Alert>
  if (!pr) return <LoadingState size="small" label={t('common.loading')} />

  const canUpdate = canContribute && (canWrite || viewer?.username === pr.author)
  return (
    <div className={viewStyles['section']}>
      <div className={viewStyles['section-header']}>
        <div className={viewStyles['row']}>
          <h2 className={viewStyles['subheading']}>{pr.title}</h2>
          <span className={viewStyles.prNumber}>#{pr.number}</span>
          <GitHubDiscussion source={pr.github_key} kind="pull" />
        </div>
        <div className={viewStyles['row-small']}>
          <StatusBadge status={pr.state} />
          {pr.is_draft && <Badge color="neutral" variant="outline" size="small">{t('work.draft')}</Badge>}
          <span className="muted-copy">
            {t('work.startedBy', { author: pr.author })} ·{' '}
            <span className={viewStyles['identifier']}>{pr.source_branch_name ?? pr.source_branch}</span> →{' '}
            <span className={viewStyles['identifier-mono']}>{pr.target_branch}</span>
          </span>
          <span className="secondary-copy">·</span>
          <RelativeTime date={pr.created_at} />
          {canUpdate && pr.state === 'open' && (
            <Button variant="ghost" color="neutral" size="small"
              disabled={actionInProgress}
              onClick={async () => {
                setAction(true)
                try { await PRDrafts.setDraft(owner, name, num, !pr.is_draft); await refresh() }
                catch (e) { toast.error(e instanceof ApiError ? e.message : t('common.failed')) }
                finally { setAction(false) }
              }}
              className={viewStyles['action']}
            >
              {t(pr.is_draft ? 'pr.draft.mark_ready' : 'pr.draft.convert')}
            </Button>
          )}
        </div>
      </div>

      <div className={viewStyles.reviewMeta}>
      <ReviewersPanel owner={owner} name={name} num={num} reviewers={reviewers} onChange={refresh} />
      {pr.organization_approvals && (
        <p className="supporting-copy" role="status">
          {t('group_approvals.progress', pr.organization_approvals)}
        </p>
      )}
      <LabelsPanel owner={owner} name={name} num={num} labels={pr.labels} all={allLabels} onChange={refresh} />
      </div>

      <Tabs value={tab} activationMode="manual" onChange={setTab} variant="line" color="primary">
        <div className={viewStyles.nav}>
          <TabList aria-label={t('revision.reviewNav')}>
            <MinervaTab value="conversation">
              {t('pr.tab.conversation')} {comments && comments.length > 0 && <Badge variant="subtle" color="neutral" size="small" content={comments.length} />}
            </MinervaTab>
            <MinervaTab value="commits">
              {t('pr.tab.commits')} {diff && <Badge variant="subtle" color="neutral" size="small" content={diff.ahead} />}
            </MinervaTab>
            <MinervaTab value="diff">
              {t('pr.tab.diff')} {diff && <Badge variant="subtle" color="neutral" size="small" content={diff.files.length} />}
            </MinervaTab>
            {ready && <MinervaTab value="preview">{lang === 'zh' ? '预览' : 'Preview'}</MinervaTab>}
            {viewer && <MinervaTab value="checks"><Icon name="pipeline" size={15} />{t('revision.checks')}</MinervaTab>}
          </TabList>
        <div className={viewStyles['row-spaced']}>
          {canContribute && pr.state === 'open' && diff && !batchOpen && (
            <Button variant="solid" size="small" onClick={startBatchReview} className={viewStyles['action-compact']}>
              {t('work.startReview')}
            </Button>
          )}
          {batchOpen && (
            <span className={viewStyles['status-compact']}>
              {t('work.pendingComments', { count: pending.length })}
            </span>
          )}
          {canContribute && diff && aiEnabled && pr.state === 'open' && (
            <Button variant="outline" color="neutral" size="small" onClick={runAIReview} disabled={aiBusy} className={viewStyles['action-compact']}>
              {t(aiBusy ? 'work.aiReviewing' : 'work.aiReview')}
            </Button>
          )}
          {canContribute && diff && aiEnabled && pr.state === 'open' && (
            <Button variant="outline" color="neutral" size="small"
              onClick={runAINudge}
              disabled={nudgeBusy}
              className={viewStyles['action-compact']}
            >
              {t(nudgeBusy ? 'work.analyzing' : 'work.unblock')}
            </Button>
          )}
        </div>
      </div>

      {!diff && (
        <Alert color="warning" variant="subtle" size="small">
          {t('pr.diffUnavailable')} <Button size="small" variant="ghost" onClick={refresh}>{t('common.refresh')}</Button>
        </Alert>
      )}

      {nudge && (
        <NudgePanel
          nudge={nudge}
          onPost={() => postNudgeComment(nudge.review_comment)}
          onClose={() => setNudge(null)}
        />
      )}

      <TabPanel value="conversation" className={viewStyles['conversation-panel']}>
          <ThreadStream>
            <ThreadEntry
              author={pr.author}
              tone="opening"
              roleLabel={lang === 'zh' ? '作者' : 'Author'}
              roleTone="accent"
              meta={<RelativeTime date={pr.created_at} />}
              indexLabel="#0"
              footer={<ReactionsPicker body="pr" owner={owner} repo={name} num={num} />}
            >
              <h3 className={viewStyles.conversationHeading}>{t('issues.field.description')}</h3>
              {pr.description ? <Markdown>{pr.description}</Markdown> : <p className="muted-copy">{t('issues.no_description')}</p>}
            </ThreadEntry>

            {comments && comments.map((c, idx) => (
              <ThreadEntry
                key={c.id}
                author={c.author}
                tone="reply"
                roleLabel={c.author === pr.author ? (lang === 'zh' ? '作者' : 'Author') : undefined}
                roleTone={c.author === pr.author ? 'accent' : undefined}
                meta={<RelativeTime date={c.created_at} />}
                indexLabel={`#${idx + 1}`}
                footer={<ReactionsPicker kind="pr" id={c.id} />}
              >
                <Markdown>{c.body}</Markdown>
              </ThreadEntry>
            ))}

            {submittedReviews.map((r) => (
              <ThreadEntry
                key={`review-${r.id}`}
                author={r.author}
                tone={r.verdict}
                roleLabel={t(r.verdict === 'approve' ? 'work.approved' : r.verdict === 'request_changes' ? 'work.changes_requested' : 'work.commented')}
                roleTone={r.verdict === 'approve' ? 'success' : r.verdict === 'request_changes' ? 'danger' : undefined}
                avatarIcon={r.verdict === 'approve' ? 'check' : r.verdict === 'request_changes' ? 'close' : 'pr'}
                meta={
                  <>
                    <RelativeTime date={r.submitted_at} />
                    {r.head_sha && <span className={viewStyles['identifier-muted']}>@{r.head_sha.slice(0, 7)}</span>}
                  </>
                }
              >
                {r.body ? <Markdown>{r.body}</Markdown> : (
                  <p className="quiet-copy">
                    {t(r.verdict === 'approve' ? 'work.approved' : r.verdict === 'request_changes' ? 'work.changes_requested' : 'work.commented')}
                  </p>
                )}
              </ThreadEntry>
            ))}

            {pr.state !== 'open' && (
              <ThreadMilestone icon={pr.state === 'merged' ? 'pr' : 'close'} tone={pr.state === 'merged' ? 'success' : 'warning'}>
                {pr.state === 'merged' ? (
                  <div>
                    {t('work.mergeCommit')} {pr.merge_commit && <TextLink asChild>
                      <Link to={repositoryPage(owner, name) + '/commits/' + pr.merge_commit}><code>{pr.merge_commit.slice(0, 8)}</code></Link>
                    </TextLink>}
                    {pr.closed_at && <> · <RelativeTime date={pr.closed_at} /></>}
                  </div>
                ) : (
                  <div>
                    {t('prs.closed')}{pr.closed_at && <> · <RelativeTime date={pr.closed_at} /></>}
                    {canUpdate && <Button variant="ghost" color="neutral" size="small" className={viewStyles['action-reopen']} onClick={() => doAction('reopen')}>
                      {t('pr.action.reopen')}
                    </Button>}
                  </div>
                )}
              </ThreadMilestone>
            )}

            {canContribute && pr.state === 'open' && (
              <ThreadEntry
                author={viewer?.username ?? pr.author}
                tone="composer"
                roleLabel={t('issues.comment.submit')}
                flushBody
              >
                <ReplyComposer
                  id="pr-comment"
                  value={body}
                  onChange={setBody}
                  onSubmit={postComment}
                  label={t('issues.comment.submit')}
                  placeholder={t('issues.comment.placeholder')}
                  submitLabel={posting ? t('work.submitting') : t('issues.comment.submit')}
                  submitting={posting}
                />
              </ThreadEntry>
            )}
          </ThreadStream>

          {canContribute && pr.state === 'open' && (canUpdate || pr.can_refresh_fork) && (
            <section className={`panel ${viewStyles.mergeActions}`} aria-label={t('work.mergeSection')}>
              <div className={viewStyles.mergeHead}>
                <Icon name="pr" size={16} />
                <h3>{t('work.mergeSection')}</h3>
              </div>
              <div className={viewStyles.mergeDivider} aria-hidden="true" />
              <div className={viewStyles.mergeControls}>
                {canUpdate && <Button variant="outline" color="neutral" size="small"
                  type="button"
                  className={viewStyles['action-close']}
                  disabled={actionInProgress}
                  onClick={() => doAction('close')}
                >
                  {t('pr.action.close')}
                </Button>}
                {pr.can_refresh_fork && (
                  <Button variant="outline" color="neutral" size="small" type="button"
                    disabled={actionInProgress} onClick={refreshFork}>
                    {t('pull_request.refresh_fork')}
                  </Button>
                )}
                {pr.merge_queue_required ? (
                  pr.can_manage_merge_queue && (diff || queueActive) && !pr.is_draft && (
                    <Button variant={queueActive ? 'outline' : 'solid'} color={queueActive ? 'neutral' : 'primary'} size="small" type="button"
                      disabled={actionInProgress} onClick={updateMergeQueue}>
                      {t(queueActive ? 'merge_queue.remove' : 'merge_queue.add')}
                    </Button>
                  )
                ) : canWrite && diff && (
                  <>
                    <SegmentedControl<MergeStyle> size="small" aria-label={t('work.mergeMethod')}
                      value={mergeStyle} onChange={setMergeStyle} className={viewStyles.choice}
                      options={[
                        { value: 'ff', label: t('pr.merge.ff') },
                        { value: 'squash', label: t('pr.merge.squash') },
                        { value: 'rebase', label: t('pr.merge.rebase') },
                      ]} />
                    <Button variant="solid" size="small"
                      type="button"
                      disabled={actionInProgress}
                      onClick={() => doAction('merge')}
                    >
                      {t(actionInProgress ? 'pr.action.working' : 'pr.action.merge')}
                    </Button>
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
            </section>
          )}

          {tab === 'conversation' && (pr.merge_queue_required || pr.merge_queue_entry) && (
            <MergeQueuePanel owner={owner} name={name} branch={pr.target_branch} entry={pr.merge_queue_entry} />
          )}

          {pr.state === 'open' && pr.auto_merge && !pr.merge_queue_required && (
            <Card padding="none" className={viewStyles['toolbar-small']}>
              <span>
                <strong className={viewStyles['emphasis-warning']}>
                  {t(pr.auto_merge.requires_confirmation ? 'work.autoAwaiting' : 'work.autoArmed')}
                </strong>{' '}
                <span className="secondary-copy">
                  · <span className={viewStyles['identifier-mono']}>{pr.auto_merge.style}</span>
                  {pr.auto_merge.armed_by && <> · <strong className={viewStyles['emphasis']}>{pr.auto_merge.armed_by}</strong></>}
                  {pr.auto_merge.head_sha && (
                    <> · <span className={viewStyles['identifier-mono']}>{pr.auto_merge.head_sha.slice(0, 7)}</span></>
                  )}
                </span>
              </span>
              <span className="quiet-caption">
                {t(pr.auto_merge.requires_confirmation ? 'work.autoConfirmHelp' : 'work.autoArmedHelp')}
              </span>
            </Card>
          )}
      </TabPanel>

      <TabPanel value="commits">
        {diff && <Card padding="none" className="rows">
          {diff.commits.length === 0 ? (
            <div className={viewStyles['commits-empty']}>{t('work.noCommits')}</div>
          ) : (
            diff.commits.map((c) => (
              <Link
                key={c.Hash}
                to={`/${owner}/${name}/commits/${c.Hash}`}
                className={`row-hover ${viewStyles['link']}`}
              >
                <div className={viewStyles['commit-subject']}>{c.Subject}</div>
                <div className={viewStyles['row-compact']}>
                  <span>{c.Hash.slice(0, 7)}</span>
                  <span>{c.Author}</span>
                  <span>{new Date(c.Timestamp).toLocaleString()}</span>
                </div>
              </Link>
            ))
          )}
        </Card>}
      </TabPanel>

      <TabPanel value="diff">
        {diff && <div className={viewStyles['list']}>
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
            canComment={canContribute}
            reviews={reviews}
            pending={pending}
            batchOpen={batchOpen}
            onAddReview={async (file, line, side, body) => {
              await ReviewApi.add(owner, name, num, { file, line, side, body, head_sha: diff.head_sha })
              const r = await ReviewApi.list(owner, name, num)
              setReviews(r ?? [])
            }}
            onAddPending={addPending}
            onRemovePending={removePending}
            onResolveThread={resolveThread}
            onUnresolveThread={unresolveThread}
          />
        </div>}
      </TabPanel>
      {ready && <TabPanel value="preview">{tab === 'preview' && <ReviewPreview key={preview.id} owner={owner} name={name} run={preview} />}</TabPanel>}
      {viewer && <TabPanel value="checks">
        <div className={viewStyles.checks}>
          {diff?.head_sha && <RevisionRuns owner={owner} name={name} sha={diff.head_sha} context="review" />}
          {tab === 'checks' && (pr.merge_queue_entry || pr.merge_queue_required) && <MergeQueuePanel owner={owner} name={name}
            branch={pr.target_branch} entry={pr.merge_queue_entry} />}
        </div>
      </TabPanel>}
      </Tabs>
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
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    let active = true
    setFailed(false)
    setRows(null)
    MergeQueue.history(owner, name, branch).then(
      history => { if (active) setRows(history.filter(row => row.id !== entry?.id)) },
      () => { if (active) setFailed(true) },
    )
    return () => { active = false }
  }, [owner, name, branch, entry?.id, entry?.status])
  const path = `/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`
  return (
    <Card as="section" padding="none" className={viewStyles['merge-queue-panel-title-section']} aria-label={t('merge_queue.title')}>
      <div className={viewStyles['merge-queue-panel-row']}>
        <h2 className={viewStyles['merge-queue-panel-subheading']}>{t('merge_queue.title')}</h2>
        <span className={viewStyles['merge-queue-panel-identifier']}>{branch}</span>
        {entry && <span role="status" aria-label={t('work.queueStatus')}>{t(`merge_queue.status.${entry.status}`)}</span>}
        {entry?.pipeline_id && <TextLink asChild>
          <Link to={`${path}/pipelines/${entry.pipeline_id}`}>{t('merge_queue.pipeline')} #{entry.pipeline_id}</Link>
        </TextLink>}
      </div>
      {entry?.candidate_sha && <p className="supporting-caption">{t('revision.candidate')} · <code>{entry.candidate_sha.slice(0, 8)}</code></p>}
      {entry?.reason && <p className="muted-copy">{entry.reason}</p>}
      {!!entry?.pipeline_id && (
        <SASTReports key={entry.pipeline_id} owner={owner} name={name} pipelineID={entry.pipeline_id} status={entry.status} />
      )}
      {failed && <p role="alert">{t('common.failed')}</p>}
      {!entry && rows?.length === 0 && <p className="muted-copy">{t('merge_queue.empty')}</p>}
      {rows && rows.length > 0 && (
        <div>
          <h3 className="supporting-caption">{t('merge_queue.history')}</h3>
          <ul className={`record-pairs ${viewStyles['merge-queue-panel-list']}`}>
            {rows.map(row => (
              <li key={row.id}>
                <TextLink asChild><Link to={`${path}/prs/${row.pr_number}`}>#{row.pr_number}</Link></TextLink>
                <span>{t(`merge_queue.status.${row.status}`)}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
    </Card>
  )
}

function ReviewableDiff({
  files, canComment,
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
  canComment: boolean
  reviews: ReviewComment[]
  pending: PendingReviewComment[]
  batchOpen: boolean
  onAddReview: (file: string, line: number, side: DiffSide, body: string) => Promise<void>
  onAddPending: (file: string, line: number, side: DiffSide, body: string) => void
  onRemovePending: (tempId: string) => void
  onResolveThread: (file: string, line: number, side: DiffSide) => Promise<void>
  onUnresolveThread: (file: string, line: number, side: DiffSide) => Promise<void>
}) {
  const t = useT()
  const [mode, choose] = useDiffMode()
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
    return <Empty size="small" title={t('work.noChanges')} description={null} icon={<Icon name="file" />} />
  }
  return (
    <div className={viewStyles['list']}>
      <DiffToolbar count={files.length} mode={mode} onChange={choose} reviewable={canComment} />
      {files.map((f) => {
        const path = f.to || f.from
        return (
          <ReviewableFile
            key={path}
            file={f}
            mode={mode}
            canComment={canComment}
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
  file, mode, canComment, comments, pending, batchOpen,
  onAddReview, onAddPending, onRemovePending,
  onResolveThread, onUnresolveThread,
}: {
  file: FileDiff
  mode: DiffMode
  canComment: boolean
  comments: ReviewComment[]
  pending: PendingReviewComment[]
  batchOpen: boolean
  onAddReview: (file: string, line: number, side: DiffSide, body: string) => Promise<void>
  onAddPending: (file: string, line: number, side: DiffSide, body: string) => void
  onRemovePending: (tempId: string) => void
  onResolveThread: (file: string, line: number, side: DiffSide) => Promise<void>
  onUnresolveThread: (file: string, line: number, side: DiffSide) => Promise<void>
}) {
  const t = useT()
  const [composing, setComposing] = useState<string | null>(null)
  const [draft, setDraft] = useState('')
  const [posting, setPosting] = useState(false)
  const path = file.to || file.from
  const byLine = useMemo(() => groupByAnchor(comments), [comments])
  const pendingByLine = useMemo(() => groupByAnchor(pending), [pending])

  function select(side: DiffSide, line: number) {
    const key = side + line
    if (composing === key || posting) return
    setDraft('')
    setComposing(key)
  }

  async function post(side: DiffSide, line: number) {
    if (!draft.trim() || posting) return
    if (batchOpen) {
      onAddPending(path, line, side, draft.trim())
    } else {
      setPosting(true)
      try { await onAddReview(path, line, side, draft.trim()) }
      catch (error) { toast.error(error instanceof ApiError ? error.message : t('common.failed')); return }
      finally { setPosting(false) }
    }
    setComposing(null)
    setDraft('')
  }

  function renderAnnotation(side: DiffSide, line: number) {
    const key = side + line
    const thread = byLine.get(key), queued = pendingByLine.get(key)
    const editing = canComment && composing === key
    if (!thread && !queued && !editing) return null
    return <>
      {thread && <ThreadCluster comments={thread} canResolve={canComment}
        onResolve={() => onResolveThread(path, line, side)} onUnresolve={() => onUnresolveThread(path, line, side)} />}
      {queued && <div className={viewStyles['reviewable-file-section']}>
        {queued.map(comment => <div key={comment.tempId} className={viewStyles['reviewable-file-detail-compact']}>
          <div className={viewStyles['reviewable-file-split']}>
            <span>{t('work.pendingComment')}</span>
            <Button variant="ghost" color="neutral" size="small" onClick={() => onRemovePending(comment.tempId)}>{t('work.discard')}</Button>
          </div>
          <div className={viewStyles['reviewable-file-content-flow']}>{comment.body}</div>
        </div>)}
      </div>}
      {editing && <form className={viewStyles['reviewable-file-comment-form']} onSubmit={event => { event.preventDefault(); void post(side, line) }}>
        <Textarea value={draft} onChange={event => setDraft(event.target.value)} autoFocus
          aria-label={t('work.lineComment', { line })} placeholder={t('work.lineComment', { line })}
          className={viewStyles['reviewable-file-editor']} />
        <div className={viewStyles['reviewable-file-row']}>
          <Button type="button" variant="ghost" color="neutral" size="small" disabled={posting} onClick={() => setComposing(null)}>{t('common.cancel')}</Button>
          <Button type="submit" variant="solid" size="small" disabled={posting || !draft.trim()}>
            {t(batchOpen ? 'work.addToReview' : 'issues.submit')}
          </Button>
        </div>
      </form>}
    </>
  }

  return <DiffFile file={file} mode={mode} reviewCount={comments.length} renderAnnotation={renderAnnotation} onSelect={canComment ? select : undefined} />
}

function groupByAnchor<T extends { side: DiffSide; line: number }>(comments: T[]) {
  const groups = new Map<string, T[]>()
  for (const comment of comments) {
    const key = comment.side + comment.line
    const group = groups.get(key)
    if (group) group.push(comment)
    else groups.set(key, [comment])
  }
  return groups
}

function ReviewersPanel({ owner, name, num, reviewers, onChange }: { owner: string; name: string; num: number; reviewers: Reviewer[]; onChange: () => void }) {
  const t = useT()
  const { canWrite } = useRepositoryAccess()
  const [adding, setAdding] = useState(false)
  const [username, setUsername] = useState('')
  if (reviewers.length === 0 && !adding) {
    return (
      <div className={viewStyles['reviewers-panel-row']}>
        <span>{t('work.noReviewers')}</span>
        {canWrite && <Button variant="ghost" color="neutral" size="small" onClick={() => setAdding(true)} className={viewStyles['action-compact']}>{t('work.requestReview')}</Button>}
      </div>
    )
  }
  return (
    <div className={viewStyles['reviewers-panel-row-spaced']}>
      <span className="muted-copy">{t('work.reviewers')}</span>
      {reviewers.length > 0 && <ul className="record-list">
        {reviewers.map((r) => (
          <li key={r.user_id} className={viewStyles['reviewers-panel-detail']}>
            <strong className={viewStyles['emphasis']}>{r.username}</strong>
            <span className={
              r.state === 'approved' ? viewStyles['reviewers-panel-success'] :
              r.state === 'changes_requested' ? viewStyles['reviewers-panel-error'] : "secondary-copy"
            }>· {r.stale ? t('work.reviewRequired') : t(r.state === 'pending' ? 'work.requested' : `work.${r.state}`)}</span>
            {canWrite && <Button variant="ghost" color="neutral" size="small"
              aria-label={t('work.removeReviewer', { name: r.username })}
              onClick={async () => {
                try { await Reviewers.remove(owner, name, num, r.user_id); onChange() }
                catch (e) { toast.error(e instanceof ApiError ? e.message : t('common.failed')) }
              }}
              className={viewStyles['reviewers-panel-action']}>×</Button>}
          </li>
        ))}
      </ul>}
      {canWrite && (adding ? (
        <form
          className={viewStyles['reviewers-panel-form']}
          onSubmit={async (e) => {
            e.preventDefault()
            if (!username.trim()) return
            try { await Reviewers.request(owner, name, num, username.trim()); setUsername(''); setAdding(false); onChange() }
            catch (e) { toast.error((e instanceof Error ? e.message : String(e)) || 'failed') }
          }}
        >
          <div className={viewStyles['reviewers-panel-content']}><UserPicker value={username} onChange={setUsername} placeholder={t('login.username')} autoFocus /></div>
          <Button variant="ghost" color="neutral" size="small" type="submit" className={viewStyles['action-compact']}>{t('work.add')}</Button>
          <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => setAdding(false)} className={viewStyles['action-compact']}>{t('common.cancel')}</Button>
        </form>
      ) : (
        <Button variant="ghost" color="neutral" size="small" onClick={() => setAdding(true)} className={viewStyles['action-compact']}>{t('work.requestReview')}</Button>
      ))}
    </div>
  )
}

function LabelsPanel({ owner, name, num, labels, all, onChange }: {
  owner: string; name: string; num: number; labels: Label[]; all: Label[]; onChange: () => void
}) {
  const t = useT()
  const { canWrite } = useRepositoryAccess()
  const setIds = async (ids: number[]) => {
    await Labels.setPR(owner, name, num, ids)
    onChange()
  }
  return (
    <div className={viewStyles['labels-panel-row']}>
      <span className="muted-copy">{t('work.labels')}</span>
      {labels.length === 0 && <span className="secondary-copy">{t('work.noLabels')}</span>}
      {labels.map((l) => (
        <Badge key={l.id} variant="subtle" color="neutral" size="small" role="none" content={l.name}
          icon={<span aria-hidden="true" className={viewStyles.labelDot} style={{ backgroundColor: l.color }} />} />
      ))}
      {canWrite && <Popover>
        <PopoverTrigger asChild><Button variant="ghost" color="neutral" size="small" aria-label={t('work.editLabels')}><Icon name="plus" size={14} /></Button></PopoverTrigger>
        <PopoverContent align="start" aria-label={t('work.editLabels')}>
          {all.length === 0 ? (
            <div className={viewStyles['labels-panel-detail']}>{t('work.defineLabels')}</div>
          ) : all.map((l) => (
            <Button variant="ghost" color="neutral" size="small"
              key={l.id}
              aria-pressed={labels.some(label => label.id === l.id)}
              onClick={async () => {
                const next = labels.find((x) => x.id === l.id)
                  ? labels.filter((x) => x.id !== l.id).map((x) => x.id)
                  : [...labels.map((x) => x.id), l.id]
                try { await setIds(next) } catch (e) { toast.error(e instanceof ApiError ? e.message : t('common.failed')) }
              }}
              className={viewStyles['labels-panel-action']}
            >
              <span style={{ color: l.color }}>●</span> {l.name}
            </Button>
          ))}
        </PopoverContent>
      </Popover>}
    </div>
  )
}

type PendingReviewComment = {
  file: string
  line: number
  side: 'old' | 'new'
  body: string
  tempId: string
}

function cryptoRandomID(): string {
  // The fallback also supports self-hosted HTTP origins without randomUUID.
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return (crypto as Crypto & { randomUUID: () => string }).randomUUID()
  }
  return 'tmp-' + Math.random().toString(36).slice(2)
}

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
  const t = useT()
  return (
    <Card padding="none" className={viewStyles['batch-submit-bar-section']}>
      <div className="split-header">
        <div className={viewStyles['batch-submit-bar-detail']}>
          <strong className={viewStyles['emphasis-warning']}>{t('work.reviewInProgress')}</strong>
          <span className={viewStyles['batch-submit-bar-caption']}>
            {t('work.pendingComments', { count: pending.length })}
          </span>
        </div>
        <Button variant="ghost" color="neutral" size="small" className={viewStyles['action-compact']} onClick={onCancel}>
          {t('work.discardReview')}
        </Button>
      </div>
      <Textarea
        value={body}
        onChange={(e) => setBody(e.target.value)}
        aria-label={t('work.reviewBody')} placeholder={t('work.reviewBody')}
        className={viewStyles['batch-submit-bar-editor']}
      />
      <div className={viewStyles['batch-submit-bar-toolbar']}>
        <SegmentedControl<BatchReview['verdict']> size="small" aria-label={t('work.verdict')}
          className={viewStyles.choice} value={verdict} onChange={setVerdict}
          options={[
            { value: 'comment', label: t('issues.comment.submit') },
            { value: 'approve', label: t('work.approve') },
            { value: 'request_changes', label: t('work.changes') },
          ]} />
        <Button variant="solid" size="small"
          className={viewStyles['batch-submit-bar-detail']}
          onClick={onSubmit}
          disabled={submitting || (!pending.length && !body.trim() && verdict === 'comment')}
        >
          {t(submitting ? 'work.submitting' : 'work.submitReview')}
        </Button>
      </div>
    </Card>
  )
}

function ThreadCluster({
  comments, canResolve, onResolve, onUnresolve,
}: {
  comments: ReviewComment[]
  canResolve: boolean
  onResolve: () => Promise<void>
  onUnresolve: () => Promise<void>
}) {
  const t = useT()
  const resolved = comments.some((c) => c.resolved_at)
  return (
    <div className={`${viewStyles['thread-cluster-section']} ` + (resolved ? viewStyles['thread-cluster-variant'] : viewStyles['reviewable-file-variant'])}>
      <div className={viewStyles['thread-cluster-list']}>
        {comments.map((c, idx) => (
          <div key={c.id} className={viewStyles['thread-cluster-item']}>
            {idx > 0 && <div className={viewStyles['thread-cluster-divider']} aria-hidden="true" />}
            <div className={viewStyles['thread-cluster-detail']}>
              <span className={viewStyles['thread-cluster-node']} aria-hidden="true" />
              <div className={viewStyles['thread-cluster-body']}>
                <div className={viewStyles['thread-cluster-meta']}>
                  <span className={viewStyles['thread-cluster-author']}>{t('issues.commented_by', { author: c.author })}</span>
                  {c.resolved_at && <span className={viewStyles['thread-cluster-status']}>· {t('work.resolved')}</span>}
                  <span className={viewStyles['thread-cluster-idx']}>#{idx + 1}</span>
                </div>
                <div className={viewStyles['thread-cluster-meta-divider']} aria-hidden="true" />
                <div className={viewStyles['thread-cluster-detail-flow']}><Markdown>{c.body}</Markdown></div>
              </div>
            </div>
          </div>
        ))}
      </div>
      {canResolve && (
        <>
          <div className={viewStyles['thread-cluster-divider']} aria-hidden="true" />
          <div className={viewStyles['thread-cluster-content']}>
            <Button variant="ghost" color="neutral" size="small"
              className={viewStyles['thread-cluster-action']}
              onClick={resolved ? onUnresolve : onResolve}
            >
              {t(resolved ? 'work.unresolve' : 'work.resolve')}
            </Button>
          </div>
        </>
      )}
    </div>
  )
}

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
  const t = useT()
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
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <>
      {armed?.requires_confirmation && (
        <Button variant="outline" color="neutral" size="small"
          type="button"
          onClick={() => update(true)}
          disabled={busy || !headSHA}
          className={viewStyles['auto-merge-button-action']}
        >
          {t('work.confirmAuto')}{headSHA && ` · ${headSHA.slice(0, 7)}`}
        </Button>
      )}
      <Button variant={armed ? 'ghost' : 'outline'} color="neutral" size="small"
        type="button"
        onClick={() => update(false)}
        disabled={busy}
        className={viewStyles['auto-merge-button-action']}
      >
        {busy ? t('pr.action.working') : t(armed ? 'work.cancelAuto' : 'work.enableAuto')}
      </Button>
    </>
  )
}

function NudgePanel({ nudge, onPost, onClose }: { nudge: AIPRNudge; onPost: () => void; onClose: () => void }) {
  const t = useT()
  const s = nudge.stats
  function copy(text: string) {
    navigator.clipboard.writeText(text).then(
      () => toast.success(t('common.copied')),
      () => toast.error(t('work.copyFailed')),
    )
  }
  return (
    <Card padding="none" className={viewStyles['nudge-panel-section']}>
      <div className={viewStyles['nudge-panel-row']}>
        <div className={viewStyles['nudge-panel-header']}>
          <div className={viewStyles['nudge-panel-detail']}>{nudge.headline}</div>
          <div className="quiet-caption">
            {t('work.blockerStats', { days: s.days_open, idle: s.days_idle, blocker: nudge.blocked_on, files: s.files_changed })} (+{s.additions} −{s.deletions})
            {s.pipeline_state && <> · CI {s.pipeline_state}</>}
            {' '}· {nudge.model}
          </div>
        </div>
        <Button variant="ghost" color="neutral" size="small" onClick={onClose} className={viewStyles['action']}>{t('common.dismiss')}</Button>
      </div>
      {nudge.next_action && <div className="supporting-copy">→ {nudge.next_action}</div>}
      {nudge.review_comment && (
        <div className={viewStyles['nudge-panel-message']}>
          <div className="inline-controls">
            <span className={viewStyles['nudge-panel-caption']}>{t('work.suggestedComment')}</span>
            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(nudge.review_comment)} className={viewStyles['action']}>{t('common.copy')}</Button>
            <Button variant="outline" color="neutral" size="small" onClick={onPost} className={viewStyles['action-compact']}>{t('work.postComment')}</Button>
          </div>
          <Markdown>{nudge.review_comment}</Markdown>
        </div>
      )}
      {nudge.nudge_message && (
        <div className={viewStyles['nudge-panel-message']}>
          <div className="inline-controls">
            <span className={viewStyles['nudge-panel-caption']}>{t('work.chatNudge')}</span>
            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(nudge.nudge_message)} className={viewStyles['action']}>{t('common.copy')}</Button>
          </div>
          <div className={viewStyles['nudge-panel-detail-small']}>{nudge.nudge_message}</div>
        </div>
      )}
    </Card>
  )
}
