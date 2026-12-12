import { Button, IconButton, TextLink } from 'minerva-design'
import { useRef, type PointerEvent as ReactPointerEvent, type ReactNode } from 'react'
import { Link, useLocation } from 'react-router-dom'
import { useDocumentTitle } from '../hooks'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import { ForgeMark, Icon, type IconName } from './Icon'
import styles from './AuthLayout.module.css'

export function PublicHeader({ landing, setup }: { landing?: boolean; setup?: boolean }) {
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()
  const t = useT()
  const { pathname } = useLocation()
  const brand = <><ForgeMark size={30} /><span>forged</span></>
  const onDocs = pathname === '/docs'

  return (
    <header className={styles.header}>
      <div className={styles.bar}>
        {setup ? <span className={styles.brand}>{brand}</span> :
          <Link className={styles.brand} to="/" aria-label={t('auth.home')}>{brand}</Link>}
        <div className={styles.rightCluster}>
          {landing && (
            <>
              <nav aria-label={t('landing.navigation')} className={styles.navigation}>
                <Link to="/docs" className={styles.navLink} aria-current={onDocs ? 'page' : undefined}>
                  {t('landing.api')}
                </Link>
              </nav>
              <span className={styles.headerDivider} aria-hidden="true" />
            </>
          )}
          <div className={styles.tools}>
            <Button variant="ghost" color="neutral" size="small" title={lang === 'zh' ? 'English' : '中文'}
              onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}>{t('lang.toggle')}</Button>
            <IconButton variant="ghost" color="neutral" size="small" showTooltip={false}
              label={t(theme === 'dark' ? 'theme.light' : 'theme.dark')} onClick={toggle}
              icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />} />
          </div>
        </div>
      </div>
    </header>
  )
}

const fiberPaths = [
  'M-24 75 H94 C143 75 150 28 202 37 S254 77 308 75 H426',
  'M-24 74 H94 C145 74 157 43 209 52 S257 79 308 75 H426',
  'M-24 75 H94 C145 75 168 88 215 81 S267 71 308 75 H426',
  'M-24 76 H94 C147 76 158 110 210 101 S267 69 308 75 H426',
  'M-24 75 H94 C142 75 150 124 201 114 S262 70 308 75 H426',
]

export default function AuthLayout({ title, description, icon, children, setup }: {
  title: string
  description?: string
  icon: IconName
  children: ReactNode
  setup?: boolean
}) {
  useDocumentTitle(title)
  const opticsRef = useRef<HTMLDivElement>(null)

  function handlePointerMove(e: ReactPointerEvent<HTMLDivElement>) {
    const el = opticsRef.current
    if (!el) return
    const box = el.getBoundingClientRect()
    if (!box.width || !box.height) return
    el.style.setProperty('--ox', `${(((e.clientX - box.left) / box.width) * 100).toFixed(1)}%`)
    el.style.setProperty('--oy', `${(((e.clientY - box.top) / box.height) * 100).toFixed(1)}%`)
  }

  return (
    <div className={styles.page}>
      <PublicHeader setup={setup} />
      <main className={styles.main}>
        <div className={styles.entry} onPointerMove={handlePointerMove}>
          <div className={styles.optics} ref={opticsRef} aria-hidden="true">
            <div className={styles.opticsGrid} />
            <div className={styles.path}>
              <svg className={styles.strands} viewBox="0 0 400 150" preserveAspectRatio="none" focusable="false">
                {fiberPaths.map((d, idx) => <path key={idx} d={d} />)}
                <path d={fiberPaths[2]} pathLength="100" className={styles.pulsePrimary} />
                <path d={fiberPaths[1]} pathLength="100" className={styles.pulseSecondary} />
              </svg>
              <span className={styles.origin}><ForgeMark size={30} /></span>
              <span className={styles.identity}><Icon name={icon} size={24} /></span>
            </div>
          </div>
          <div className={styles.sheet}>
            <h1>{title}</h1>
            {description && <p className={styles.description}>{description}</p>}
            <div className={styles.content}>{children}</div>
          </div>
        </div>
      </main>
    </div>
  )
}

export function BackToLogin() {
  const t = useT()
  return <TextLink asChild className={styles.back}><Link to="/login"><Icon name="arrow" size={15} />{t('forgot.back')}</Link></TextLink>
}
