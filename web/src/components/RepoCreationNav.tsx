import { TextLink } from 'minerva-design'
import { NavLink } from 'react-router-dom'
import { useT } from '../i18n'
import { Icon } from './Icon'
import styles from './RepoCreationNav.module.css'

export default function RepoCreationNav() {
  const t = useT()
  return (
    <nav aria-label={t('nav.createMenu')} className={styles.nav}>
      <TextLink asChild className={styles.link}>
        <NavLink to="/repos/new"><Icon name="repos" size={15} />{t('repo.new.tab.create')}</NavLink>
      </TextLink>
      <TextLink asChild className={styles.link}>
        <NavLink to="/import"><Icon name="import" size={15} />{t('repo.new.tab.import')}</NavLink>
      </TextLink>
    </nav>
  )
}
