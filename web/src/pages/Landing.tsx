import { Button, IconButton } from 'minerva-design'
import { Link, useNavigate } from 'react-router-dom'
import ForgeScene from '../components/ForgeScene'
import { ForgeMark, Icon, type IconName } from '../components/Icon'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './Landing.module.css'

type Capability = {
  icon: IconName
  title: string
  body: string
}

export default function Landing() {
  const t = useT()
  const navigate = useNavigate()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()

  const capabilities: Capability[] = [
    { icon: 'branch', title: t('landing.simple.c1.title'), body: t('landing.simple.c1.body') },
    { icon: 'pr', title: t('landing.simple.c2.title'), body: t('landing.simple.c2.body') },
    { icon: 'pipeline', title: t('landing.simple.c3.title'), body: t('landing.simple.c3.body') },
    { icon: 'packages', title: t('landing.simple.c4.title'), body: t('landing.simple.c4.body') },
  ]

  return (
    <div
      className={styles.page}
      onPointerMove={(e) => {
        e.currentTarget.style.setProperty('--mx', `${e.clientX}px`)
        e.currentTarget.style.setProperty('--my', `${e.clientY}px`)
      }}
    >
      <div className={styles.atmosphere} aria-hidden="true" />
      <div className={styles.gridLines} aria-hidden="true" />

      <header className={styles.headerWrap}>
        <div className={styles.header}>
          <Link to="/" className={styles.brand} aria-label="forged home">
            <ForgeMark size={28} />
            <span>forged<i>.</i></span>
          </Link>
          <nav className={styles.nav} aria-label="Main navigation">
            <Link to="/discover">{t('nav.discover')}</Link>
            <a href="/api/docs" target="_blank" rel="noopener">API</a>
          </nav>
          <div className={styles.headerActions}>
            <Button
              variant="ghost"
              color="neutral"
              size="small"
              onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}
            >
              {t('lang.toggle')}
            </Button>
            <IconButton
              icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />}
              label={theme === 'dark' ? t('theme.light') : t('theme.dark')}
              showTooltip={false}
              variant="ghost"
              color="neutral"
              size="small"
              onClick={toggle}
            />
            <Button variant="ghost" color="neutral" size="small" onClick={() => navigate('/login')}>
              {t('landing.signin')}
            </Button>
            <Button variant="solid" color="primary" size="small" onClick={() => navigate('/register')}>
              {t('landing.register')}
            </Button>
          </div>
        </div>
      </header>

      <main className={styles.main}>
        <section className={styles.hero}>
          <div className={styles.intro}>
            <h1 className={styles.headline}>
              {t('landing.onepage.title1')}
              <span>{t('landing.onepage.title2')}</span>
            </h1>
            <p className={styles.subtitle}>{t('landing.simple.subtitle')}</p>

            <div className={styles.actions}>
              <Button
                variant="solid"
                color="primary"
                size="large"
                onClick={() => navigate('/register')}
                endIcon={<Icon name="arrow" size={16} />}
              >
                {t('landing.cta.try')}
              </Button>
              <Button
                variant="outline"
                color="neutral"
                size="large"
                onClick={() => navigate('/discover')}
              >
                {t('landing.cta.explore')}
              </Button>
            </div>
          </div>

          <ForgeScene />
        </section>

        <section className={styles.capabilities} aria-label="Capabilities">
          {capabilities.map((item) => (
            <div key={item.title} className={styles.capability}>
              <Icon name={item.icon} size={18} className={styles.capabilityIcon} />
              <h2>{item.title}</h2>
              <p>{item.body}</p>
            </div>
          ))}
        </section>
      </main>

      <footer className={styles.footer}>
        <span>forged</span>
        <div>
          <a href="/api/docs" target="_blank" rel="noopener">API</a>
          <a href="/api/health" target="_blank" rel="noopener">{t('app.status')}</a>
        </div>
      </footer>
    </div>
  )
}
