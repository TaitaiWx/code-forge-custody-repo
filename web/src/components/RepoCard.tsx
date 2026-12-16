import { Badge, Tooltip } from 'minerva-design'
import type { CSSProperties } from 'react'
import { Link } from 'react-router-dom'
import type { Repo } from '../api'
import { useT } from '../i18n'
import { repositoryPage } from '../repoPaths'
import { Icon } from './Icon'
import RelativeTime from './RelativeTime'
import styles from './RepoCard.module.css'

export default function RepoCard({ repo, starCount, index = 0, showPipelines = false }: { repo: Repo; starCount?: number; index?: number; showPipelines?: boolean }) {
  const t = useT()
  const path = repositoryPage(repo.owner, repo.name)
  return (
    <div className={styles.entry} style={{ '--rise': index } as CSSProperties}>
      <Link to={path} className={styles.link}>
        <span className={styles.symbol}><Icon name={repo.parent_id ? 'fork' : 'repos'} size={20} /></span>
        <div className={styles.identity}>
          <div className={styles.heading}>
            <span className={styles.title}><span>{repo.owner}/</span><strong>{repo.name}</strong></span>
            <Badge size="small" variant="outline" color="neutral" content={t(repo.is_private ? 'repo.private' : 'repo.public')}
              icon={<Icon name={repo.is_private ? 'lock' : 'globe'} size={11} />} />
            {repo.is_archived && <Badge size="small" color="warning" content={t('repo.archived')} />}
            {repo.parent_id && <Badge size="small" color="neutral" content={t('repo.fork.chip')} />}
          </div>
          {repo.description && <p className={styles.description}>{repo.description}</p>}
        </div>
        <div className={styles.metadata}>
          <Tooltip asChild content={t('insights.defaultBranch')}>
            <span><Icon name="branch" size={13} /><code>{repo.default_branch}</code></span>
          </Tooltip>
          <span><Icon name="clock" size={13} /><RelativeTime date={repo.updated_at} /></span>
          {typeof starCount === 'number' && starCount > 0 && <span><Icon name="star" size={13} />{starCount}</span>}
        </div>
        {!showPipelines && <Icon className={styles.arrow} name="chevron" size={16} />}
      </Link>
      {showPipelines && <Tooltip asChild content={t('workbench.openPipelines', { repo: repo.name })}>
        <Link className={styles.pipeline} to={path + '/pipelines'} aria-label={t('workbench.openPipelines', { repo: repo.name })}>
          <Icon name="pipeline" size={15} /><span>{t('pipelines.title')}</span>
        </Link>
      </Tooltip>}
    </div>
  )
}
