import { TextLink } from 'minerva-design'
import type { ReactNode } from 'react'
import { Icon, type IconName } from './Icon'
import { usePointerGlow } from './SpotlightSurface'
import styles from './ThreadTimeline.module.css'

export type ThreadTone = 'opening' | 'reply' | 'approve' | 'request_changes' | 'comment' | 'composer'

function initials(name?: string): string {
  const clean = (name || '?').trim()
  if (!clean) return '?'
  const parts = clean.split(/[\s._-]+/).filter(Boolean)
  if (parts.length >= 2) return (parts[0][0] + parts[1][0]).toUpperCase()
  return clean.slice(0, 2).toUpperCase()
}

export function GitHubDiscussion({ source, kind }: { source?: string; kind: 'pull' | 'issues' }) {
  if (!source) return null
  const [repo, number] = source.split('#')
  return <TextLink href={`https://github.com/${repo}/${kind}/${number}`} target="_blank" rel="noopener noreferrer">GitHub #{number}</TextLink>
}

export function ThreadStream({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={className ? `${styles.stream} ${className}` : styles.stream}>{children}</div>
}

export function ThreadEntry({
  author,
  tone = 'reply',
  roleLabel,
  roleTone,
  meta,
  indexLabel,
  avatarIcon,
  flushBody = false,
  children,
  footer,
}: {
  author: string
  tone?: ThreadTone
  roleLabel?: string
  roleTone?: 'accent' | 'success' | 'danger'
  meta?: ReactNode
  indexLabel?: string
  avatarIcon?: IconName
  flushBody?: boolean
  children: ReactNode
  footer?: ReactNode
}) {
  const glow = usePointerGlow<HTMLDivElement>()
  return (
    <article className={styles.entry} data-tone={tone}>
      <div className={styles.gutter} aria-hidden="true">
        <span className={styles.avatar}>
          {avatarIcon ? <Icon name={avatarIcon} size={15} /> : initials(author)}
        </span>
      </div>
      <div className={styles.connector} aria-hidden="true" />
      <div
        ref={glow.ref}
        onPointerMove={glow.onPointerMove}
        onPointerLeave={glow.onPointerLeave}
        className={styles.card}
      >
        <div className={styles.cardGlow} aria-hidden="true" />
        <header className={styles.head}>
          <div className={styles.headMain}>
            <strong className={styles.author}>{author}</strong>
            {roleLabel && (
              <span className={styles.roleTag} data-tone={roleTone}>
                {roleLabel}
              </span>
            )}
            {meta && (
              <>
                <span className={styles.headPipe} aria-hidden="true" />
                <span className={styles.headMeta}>{meta}</span>
              </>
            )}
          </div>
          {indexLabel && <span className={styles.indexTag}>{indexLabel}</span>}
        </header>
        <div className={styles.divider} aria-hidden="true" />
        <div className={flushBody ? styles.bodyFlush : styles.body}>{children}</div>
        {footer && (
          <>
            <div className={styles.divider} aria-hidden="true" />
            <div className={styles.footer}>{footer}</div>
          </>
        )}
      </div>
    </article>
  )
}

export function ThreadMilestone({
  icon,
  tone,
  children,
}: {
  icon: IconName
  tone?: 'success' | 'warning'
  children: ReactNode
}) {
  return (
    <div className={styles.milestone} data-tone={tone}>
      <span className={styles.milestoneDot} aria-hidden="true">
        <Icon name={icon} size={13} />
      </span>
      <span className={styles.milestoneLine} aria-hidden="true" />
      <div className={styles.milestoneCard}>{children}</div>
    </div>
  )
}
