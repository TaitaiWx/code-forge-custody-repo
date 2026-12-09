import { Button, IconButton, Tab, TabList, TabPanel, Tabs, TextLink } from 'minerva-design'
import { useState } from 'react'
import { Link } from 'react-router-dom'
import ForgeScene from '../components/ForgeScene'
import { ForgeMark, Icon, type IconName } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './Landing.module.css'

const stages = [
  { key: 'code', icon: 'branch' },
  { key: 'review', icon: 'pr' },
  { key: 'verify', icon: 'pipeline' },
  { key: 'ship', icon: 'packages' },
] as const satisfies ReadonlyArray<{ key: string; icon: IconName }>

export default function Landing() {
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()
  const [active, setActive] = useState('code')
  useDocumentTitle(t('landing.category'))

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <div className={styles.headerInner}>
          <Link to="/" className={styles.brand} aria-label="forged">
            <ForgeMark size={32} />
            <span>forged</span>
          </Link>
          <nav className={styles.nav} aria-label={t('landing.navigation')}>
            <TextLink href="#workflow">{t('landing.workflow')}</TextLink>
            <TextLink href="/api/docs">{t('landing.api')}</TextLink>
          </nav>
          <div className={styles.tools}>
            <Button variant="ghost" color="neutral" size="small" onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}>
              {t('lang.toggle')}
            </Button>
            <IconButton label={t(theme === 'dark' ? 'theme.light' : 'theme.dark')} showTooltip={false}
              icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />}
              variant="ghost" color="neutral" size="small" onClick={toggle} />
            <TextLink asChild className={styles.signIn}><Link to="/login">{t('nav.signin')}</Link></TextLink>
          </div>
        </div>
      </header>

      <main>
        <section className={styles.hero} aria-labelledby="landing-title">
          <div className={styles.intro}>
            <p className={styles.category}><Icon name="branch" size={17} />{t('landing.category')}</p>
            <h1 id="landing-title" className={styles.title}>
              <span>{t('landing.title.first')}</span>{' '}
              <em>{t('landing.title.second')}</em>
            </h1>
            <p className={styles.summary}>{t('landing.summary')}</p>
            <div className={styles.actions}>
              <TextLink asChild className={styles.enter}>
                <Link to="/login">{t('landing.workspace')}<Icon name="arrow" size={18} /></Link>
              </TextLink>
              <TextLink asChild className={styles.browse}>
                <Link to="/discover">{t('landing.browse')}</Link>
              </TextLink>
            </div>
          </div>
          <ForgeScene stage={stages.findIndex((stage) => stage.key === active)} />
        </section>

        <section id="workflow" className={styles.workflow} aria-labelledby="workflow-title">
          <Tabs value={active} onChange={setActive} variant="soft" color="neutral" className={styles.workflowInner}>
            <div className={styles.workflowHeader}>
              <h2 id="workflow-title">{t('landing.workflow')}</h2>
              <TabList aria-labelledby="workflow-title" className={styles.tabList}>
                {stages.map(({ key, icon }) => (
                  <Tab key={key} value={key}><Icon name={icon} size={16} />{t(`scene.tab.${key}`)}</Tab>
                ))}
              </TabList>
            </div>
            {stages.map(({ key }) => (
              <TabPanel key={key} value={key} className={styles.panel}>
                <h3>{t(`scene.${key}.title`)}</h3>
                <p>{t(`scene.${key}.body`)}</p>
              </TabPanel>
            ))}
          </Tabs>
        </section>
      </main>

      <footer className={styles.footer}>
        <span>forged</span>
        <div>
          <TextLink href="/api/docs">{t('landing.api')}</TextLink>
          <TextLink href="/api/health">{t('app.status')}</TextLink>
        </div>
      </footer>
    </div>
  )
}
