import { Alert, Button, Empty, LoadingState } from 'minerva-design'
import { useEffect, useState, type ReactNode } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { ApiError, discussionPage } from '../api'
import { useT } from '../i18n'
import { Icon, type IconName } from './Icon'
import StatusBadge from './StatusBadge'
import styles from './WorkflowList.module.css'

export function useDiscussionPage(owner: string, name: string, kind: 'issues' | 'prs', states: string[]) {
  const t = useT()
  const [search, setSearch] = useSearchParams()
  const requested = search.get('state') || 'open'
  const state = states.includes(requested) ? requested : 'open'
  const cursor = Number(search.get('before'))
  const before = Number.isSafeInteger(cursor) && cursor > 0 ? cursor : undefined
  const [page, setPage] = useState<Awaited<ReturnType<typeof discussionPage>> | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)

  useEffect(() => {
    let current = true
    setPage(null)
    setError(null)
    discussionPage(owner, name, kind, state, before)
      .then(result => { if (current) setPage(result) })
      .catch(err => { if (current) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, kind, state, before, attempt, t])

  const pager = page && (before || page.next) && <div className={styles.actions}>
    {before && <Button variant="outline" color="neutral" onClick={() => setSearch({ state })}>{t('common.first')}</Button>}
    {page.next && <Button variant="outline" color="neutral" onClick={() => setSearch({ state, before: String(page.next) })}>{t('common.next')}</Button>}
  </div>
  return { state, setSearch, pager, items: page?.items ?? null, error, onRetry: () => setAttempt(n => n + 1) }
}

export function WorkflowList({ title, actions, pager, filters, description, error, onRetry, loading, empty, icon, emptyTitle, emptyHelp, emptyAction, children }: {
  title: string; actions: ReactNode; pager?: ReactNode; filters?: ReactNode; description?: string
  error: string | null; onRetry: () => void; loading: boolean; empty: boolean
  icon: IconName; emptyTitle: string; emptyHelp?: string; emptyAction?: ReactNode; children: ReactNode
}) {
  const t = useT()
  return (
    <section className={styles.section} aria-label={title}>
      <header className={styles.header}>
        <div><h2>{title}</h2>{description && <p>{description}</p>}</div>
        <div className={styles.actions}>{actions}</div>
      </header>
      {filters}
      {error && <Alert color="danger" variant="subtle" size="small">
        {error} <Button size="small" variant="ghost" color="neutral" onClick={onRetry}>{t('common.refresh')}</Button>
      </Alert>}
      {loading ? (!error && <LoadingState size="small" label={t('common.loading')} />) : empty ? (
        !error && <Empty size="medium" icon={<Icon name={icon} size={27} />} title={emptyTitle} description={emptyHelp ?? null} action={emptyAction} />
      ) : <ul className={styles.list}>{children}</ul>}
      {pager}
    </section>
  )
}

export function WorkflowRow({ to, number, title, state, meta, context }: {
  to: string; number: number; title: string; state: string; meta: ReactNode; context?: ReactNode
}) {
  return (
    <li>
      <Link to={to} className={styles.row}>
        <span className={styles.number}>#{number}</span>
        <span className={styles.content}>
          <strong>{title}</strong>
          <span className={styles.meta}>{meta}</span>
        </span>
        {context && <span className={styles.context}>{context}</span>}
        <span className={styles.state}><StatusBadge status={state} /></span>
      </Link>
    </li>
  )
}
