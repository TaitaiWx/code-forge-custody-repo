import { Badge, Button, IconButton } from 'minerva-design'
import { Link, useNavigate } from 'react-router-dom'
import ForgeScene from '../components/ForgeScene'
import { ForgeMark, Icon, type IconName } from '../components/Icon'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import styles from './Landing.module.css'

export default function Landing() {
  const t = useT()
  const navigate = useNavigate()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <Link to="/" className={styles.brand} aria-label="forged home">
          <ForgeMark size={31} />
          <span>forged<i>.</i></span>
        </Link>
        <nav className={styles.nav} aria-label="Main navigation">
          <Link to="/discover">{t('landing.cta.explore')}</Link>
          <a href="/api/docs" target="_blank" rel="noopener">API</a>
        </nav>
        <div className={styles.headerActions}>
          <Button variant="ghost" color="neutral" size="small" onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}>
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
          <Button variant="outline" color="neutral" size="small" onClick={() => navigate('/register')}>
            {t('landing.register')}
          </Button>
        </div>
      </header>

      <main className={styles.hero}>
        <section className={styles.intro}>
          <Badge variant="subtle" color="neutral" size="medium" content={t('landing.onepage.eyebrow')} />
          <h1>
            {t('landing.onepage.title1')}
            <span>{t('landing.onepage.title2')}</span>
          </h1>
          <p className={styles.subtitle}>{t('landing.onepage.subtitle')}</p>
          <div className={styles.actions}>
            <Button variant="solid" color="primary" size="large" onClick={() => navigate('/register')} endIcon={<Icon name="arrow" size={17} />}>
              {t('landing.cta.try')}
            </Button>
            <Button variant="outline" color="neutral" size="large" onClick={() => navigate('/discover')}>
              {t('landing.cta.explore')}
            </Button>
          </div>
          <div className={styles.capabilities}>
            <Capability icon="branch" title={t('landing.onepage.cap1')} detail={t('landing.onepage.cap1.detail')} />
            <Capability icon="pipeline" title={t('landing.onepage.cap2')} detail={t('landing.onepage.cap2.detail')} />
            <Capability icon="sparkles" title={t('landing.onepage.cap3')} detail={t('landing.onepage.cap3.detail')} />
          </div>
        </section>
        <ForgeScene />
      </main>

      <footer className={styles.footer}>
        <span>Rust · SQLite / PostgreSQL · Linux / macOS</span>
        <span><i />{t('landing.onepage.footer')}</span>
      </footer>
    </div>
  )
}

function Capability({ icon, title, detail }: { icon: IconName; title: string; detail: string }) {
  return (
    <div className={styles.capability}>
      <Icon name={icon} size={18} />
      <div><strong>{title}</strong><span>{detail}</span></div>
    </div>
  )
}
