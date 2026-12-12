import { Page, PageHeader } from 'minerva-design'
import type { ReactNode } from 'react'
import { Link, NavLink, useSearchParams } from 'react-router-dom'
import { useT } from '../i18n'
import { Icon } from './Icon'
import styles from './RepoCreationNav.module.css'

export default function RepoCreationNav({ title, description, children }: { title: string; description: string; children: ReactNode }) {
  const t = useT()
  const [params] = useSearchParams()
  const backContext = params.get('owner')
  const suffix = backContext ? '?owner=' + encodeURIComponent(backContext) : ''
  return (
    <Page className={styles.page}>
      <Link className={styles.back} to="/repos"><Icon name="arrow" size={15} />{t('repos.title')}</Link>
      <div className={styles.columns}>
        <nav className={styles.nav} aria-label={t('nav.createMenu')}>
          <NavLink to={'/repos/new' + suffix}><Icon name="repos" size={17} /><span>{t('repo.new.tab.create')}</span></NavLink>
          <NavLink to={'/import' + suffix}><Icon name="import" size={17} /><span>{t('repo.new.tab.import')}</span></NavLink>
        </nav>
        <div className={styles.body}>
          <PageHeader title={title} description={description} />
          {children}
        </div>
      </div>
    </Page>
  )
}
