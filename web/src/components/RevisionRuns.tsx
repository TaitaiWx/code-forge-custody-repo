import { Alert, IconButton, List, ListItem, LoadingState, TextLink } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { Pipelines, type PipelineHistoryEntry } from '../api'
import { useT } from '../i18n'
import { repositoryPage } from '../repoPaths'
import { Icon } from './Icon'
import { PipelineStatusBadge } from './StatusBadge'
import { pipelineStatusPresentation } from '../pipelineStatus'
import styles from './RevisionRuns.module.css'

type Revision = { owner: string; name: string; sha: string; context: 'branch' | 'commit' | 'review' }

export default function RevisionRuns(props: Revision) {
  return <RunsAtCommit key={JSON.stringify([props.owner, props.name, props.sha])} {...props} />
}

function RunsAtCommit({ owner, name, sha, context }: Revision) {
  const t = useT()
  const [runs, setRuns] = useState<PipelineHistoryEntry[] | null>(null)
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    let timer: number | undefined
    async function load() {
      try {
        const page = await Pipelines.history({ owner, repository: name, commit: sha, limit: 3 })
        if (!current) return
        setError('')
        setRuns(page.items)
        if (page.items.some((run) => ['pending', 'running', 'awaiting_approval'].includes(run.status))) {
          timer = window.setTimeout(load, 5000)
        }
      } catch (err) {
        if (current) setError(err instanceof Error ? err.message : t('common.failed'))
      }
    }
    void load()
    return () => { current = false; window.clearTimeout(timer) }
  }, [owner, name, sha, attempt, t])
  const base = repositoryPage(owner, name)
  const history = '/pipelines?' + new URLSearchParams({ owner, repository: name, commit: sha })
  const title = t(context === 'review' ? 'revision.sourceRuns' : 'revision.runs')
  return (
    <section aria-label={title} className={styles.panel}>
      <header className={styles.header}>
        <h3><Icon name="pipeline" size={17} />{title}</h3>
        <IconButton size="small" color="neutral" variant="ghost" label={t('common.refresh')}
          icon={<Icon name="refresh" size={14} />} onClick={() => setAttempt(value => value + 1)} />
      </header>
      <p className={styles.ref}>
        <Icon name="commit" size={14} />
        {context === 'commit' ? <code>{sha.slice(0, 8)}</code> :
          <TextLink asChild><Link to={base + '/commits/' + sha}><code>{sha.slice(0, 8)}</code></Link></TextLink>}
      </p>
      {error ? <Alert size="small" variant="subtle" color="danger">{error}</Alert>
        : runs === null ? <LoadingState size="small" label={t('common.loading')} />
        : runs.length === 0 ? <p className={styles.empty}>{t('revision.empty')}</p>
        : <List density="compact" dividers={false} className={styles.list}>
            {runs.map(run => <ListItem key={run.id} data-tone={pipelineStatusPresentation(run.status).color} primary={<TextLink asChild>
              <Link to={base + '/pipelines/' + run.id} className={styles.runLink}>
                <span className={styles.number}>#{run.id}</span>
                <span>{run.workflow.split('/').pop() || run.workflow}</span>
              </Link>
            </TextLink>}
            secondary={<span className={styles.runInfo}>
              {run.ref.replace(/^refs\/heads\//, '')} · {t('revision.jobs', { done: run.jobs_finished, total: run.jobs_total })}
            </span>}
            actions={<PipelineStatusBadge status={run.status} />} />)}
          </List>}
      <TextLink asChild className={styles.all}><Link to={history}>{t('revision.all')}<Icon name="arrow" size={14} /></Link></TextLink>
    </section>
  )
}
