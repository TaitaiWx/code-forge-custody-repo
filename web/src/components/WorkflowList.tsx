import { Alert, Button, Empty, LoadingState } from 'minerva-design'
import type { ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { useT } from '../i18n'
import { Icon, type IconName } from './Icon'
import StatusBadge from './StatusBadge'
import styles from './WorkflowList.module.css'

export function WorkflowList({ title, actions, filters, description, error, onRetry, loading, empty, icon, emptyTitle, emptyHelp, emptyAction, children }: {
  title: string; actions: ReactNode; filters?: ReactNode; description?: string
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
