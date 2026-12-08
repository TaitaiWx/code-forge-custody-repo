import { Avatar, Button, IconButton, Input, Tag } from 'minerva-design'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { Link, useLocation, useNavigate } from 'react-router-dom'
import { Auth, type User } from '../api'
import NotificationsBell from './Notifications'
import { ForgeMark, Icon, type IconName } from './Icon'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import { useGlobalKey } from '../hooks'
import styles from './Layout.module.css'

type Props = {
  user: User | null
  onLogout: () => void
  children: React.ReactNode
}

type NavEntry = { to: string; label: string; icon: IconName; active?: boolean }

export default function Layout({ user, onLogout, children }: Props) {
  const navigate = useNavigate()
  const loc = useLocation()
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle: toggleTheme } = useTheme()
  const [q, setQ] = useState('')
  const [menuOpen, setMenuOpen] = useState(false)
  const searchRef = useRef<HTMLInputElement>(null)

  useGlobalKey(
    (e) => e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey,
    (e) => { e.preventDefault(); searchRef.current?.focus(); searchRef.current?.select() },
  )

  useEffect(() => { setMenuOpen(false) }, [loc.pathname])

  async function handleLogout() {
    try { await Auth.logout() } catch {}
    onLogout()
    navigate('/login', { replace: true })
  }

  function handleSearch(e: FormEvent) {
    e.preventDefault()
    if (!q.trim()) return
    navigate(`/search?q=${encodeURIComponent(q.trim())}`)
    setMenuOpen(false)
  }

  const isAdminPath = loc.pathname === '/admin' || ['/admin/audit', '/admin/storage', '/admin/sso', '/admin/alerts'].some((path) => loc.pathname.startsWith(path))
  const pathParts = loc.pathname.split('/').filter(Boolean)
  const reserved = new Set(['login', 'register', 'forgot', 'reset', 'verify-email', 'repos', 'search', 'discover', 'packages', 'import', 'settings', 'account', 'users', 'catalog', 'orgs', 'api', 'assets'])
  const isRepoPath = !isAdminPath && pathParts.length >= 2 && !reserved.has(pathParts[0])
  const entries: NavEntry[] = [
    { to: '/repos', label: t('nav.repos'), icon: 'repos', active: loc.pathname === '/repos' || loc.pathname === '/' || isRepoPath },
    { to: '/orgs/new', label: t('nav.orgs'), icon: 'orgs', active: loc.pathname.startsWith('/orgs') },
    { to: '/discover', label: t('nav.discover'), icon: 'discover' },
    { to: '/packages', label: t('nav.packages'), icon: 'packages' },
    ...(user ? [{ to: '/catalog', label: t('nav.catalog'), icon: 'catalog' as IconName }] : []),
  ]
  const utilities: NavEntry[] = [
    { to: '/import', label: t('nav.import'), icon: 'import' },
    { to: '/settings/keys', label: t('nav.settings'), icon: 'settings' },
    ...(user?.is_admin ? [{ to: '/admin', label: t('nav.admin'), icon: 'admin' as IconName, active: isAdminPath }] : []),
  ]

  function navLink(item: NavEntry) {
    const active = item.active ?? (item.to === '/repos'
      ? loc.pathname === '/repos' || loc.pathname === '/'
      : loc.pathname.startsWith(item.to))
    return (
      <Link key={item.to} to={item.to} className={`${styles.navItem} ${active ? styles.navActive : ''}`} title={item.label}>
        <Icon name={item.icon} size={18} />
        <span className={styles.navLabel}>{item.label}</span>
        {active && <span className={styles.activeDot} />}
      </Link>
    )
  }

  const navigation = (
    <>
      <nav className={styles.nav} aria-label="Workspace">
        <span className={styles.navSection}>WORKSPACE</span>
        {entries.map(navLink)}
      </nav>
      <nav className={`${styles.nav} ${styles.utilities}`} aria-label="Tools">
        <span className={styles.navSection}>TOOLS</span>
        {utilities.map(navLink)}
      </nav>
    </>
  )

  const pageName = loc.pathname === '/repos' ? t('repos.title')
    : loc.pathname.startsWith('/discover') ? t('nav.discover')
    : loc.pathname.startsWith('/packages') ? t('nav.packages')
    : loc.pathname.startsWith('/settings') ? t('nav.settings')
    : isAdminPath ? t('nav.admin')
    : loc.pathname.split('/').filter(Boolean).slice(0, 2).join(' / ') || 'forged'

  return (
    <div className={styles.shell} onPointerMove={(e) => {
      e.currentTarget.style.setProperty('--pointer-x', `${e.clientX}px`)
      e.currentTarget.style.setProperty('--pointer-y', `${e.clientY}px`)
    }}>
      <div className={styles.ambient} aria-hidden="true" />
      <aside className={styles.sidebar}>
        <div className={styles.brandRow}>
          <Link to="/repos" className={styles.brand} aria-label="forged home">
            <ForgeMark size={32} />
            <span className={styles.brandWord}>forged<span className={styles.brandDot}>.</span></span>
          </Link>
          <Tag variant="subtle" color="neutral" size="small" className={styles.edition}>CORE</Tag>
        </div>
        {user && (
          <Button
            variant="solid"
            color="primary"
            size="medium"
            fullWidth
            startIcon={<Icon name="plus" size={16} />}
            className={styles.createButton}
            onClick={() => navigate('/repos?create=1')}
          >
            <span className={styles.createLabel}>{t('repos.new')}</span>
          </Button>
        )}
        {navigation}
        <div className={styles.sidebarFooter}>
          {user ? (
            <>
              <Link to={`/users/${user.username}`} className={styles.profile}>
                <Avatar name={user.username} size="small" shape="rounded" />
                <span className={styles.profileText}>
                  <strong>{user.username}</strong>
                  <span><i /> {t('app.online')}</span>
                </span>
                <Icon name="chevron" size={14} />
              </Link>
              <Button variant="ghost" color="neutral" size="small" onClick={handleLogout} className={styles.signout}>
                {t('nav.signout')}
              </Button>
            </>
          ) : (
            <Button
              variant="outline"
              color="primary"
              size="small"
              fullWidth
              endIcon={<Icon name="arrow" size={15} />}
              onClick={() => navigate('/login')}
            >
              {t('nav.signin')}
            </Button>
          )}
        </div>
      </aside>

      <div className={styles.workspace}>
        <header className={styles.topbar}>
          <div className={styles.mobileBrand}>
            <Link to="/repos" className={styles.brand}><ForgeMark size={28} /><span className={styles.brandWord}>forged<span className={styles.brandDot}>.</span></span></Link>
          </div>
          <div className={styles.breadcrumb}>
            <span className={styles.breadcrumbRoot}>FORGE</span>
            <span>/</span>
            <strong>{pageName}</strong>
          </div>
          <form onSubmit={handleSearch} className={styles.search}>
            <Icon name="search" size={16} />
            <Input
              ref={searchRef}
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder={t('nav.search.placeholder')}
              aria-label={t('nav.search.label')}
              className={styles.searchField}
            />
            <kbd>/</kbd>
          </form>
          <div className={styles.actions}>
            <IconButton
              icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />}
              label={theme === 'dark' ? t('theme.light') : t('theme.dark')}
              showTooltip={false}
              variant="ghost"
              color="neutral"
              size="small"
              className={styles.iconAction}
              onClick={toggleTheme}
            />
            <Button variant="ghost" color="neutral" size="small" onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')} className={styles.langAction} title="Language">
              {t('lang.toggle')}
            </Button>
            {user && <NotificationsBell />}
            {!user && (
              <Button variant="solid" color="primary" size="small" onClick={() => navigate('/login')}>
                {t('nav.signin')}
              </Button>
            )}
          </div>
          <IconButton
            icon={<Icon name={menuOpen ? 'close' : 'menu'} size={21} />}
            label="menu"
            showTooltip={false}
            variant="ghost"
            color="neutral"
            size="small"
            className={styles.menuAction}
            aria-expanded={menuOpen}
            onClick={() => setMenuOpen((v) => !v)}
          />
        </header>

        {menuOpen && (
          <div className={styles.mobileMenu}>
            <form onSubmit={handleSearch} className={styles.mobileSearch}>
              <Icon name="search" size={17} />
              <Input value={q} onChange={(e) => setQ(e.target.value)} placeholder={t('nav.search.placeholder')} aria-label={t('nav.search.label')} />
            </form>
            <div className={styles.mobileNav}>{navigation}</div>
            <div className={styles.mobileUtilities}>
              <IconButton icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={17} />} label={theme === 'dark' ? t('theme.light') : t('theme.dark')} showTooltip={false} variant="ghost" color="neutral" size="small" onClick={toggleTheme} />
              <Button variant="ghost" color="neutral" size="small" onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}>{t('lang.toggle')}</Button>
              {user && <NotificationsBell />}
              {user ? (
                <Button variant="ghost" color="neutral" size="small" onClick={handleLogout}>{t('nav.signout')}</Button>
              ) : (
                <Button variant="solid" color="primary" size="small" onClick={() => navigate('/login')}>{t('nav.signin')}</Button>
              )}
            </div>
          </div>
        )}

        <main className={styles.main}>
          <div className={styles.content}>{children}</div>
        </main>
        <footer className={styles.footer}>
          <span><i className={styles.statusDot} /> {t('app.tagline')}</span>
          <div><a href="/api/docs" target="_blank" rel="noopener">API</a><a href="/api/health" target="_blank" rel="noopener">{t('app.status')}</a><span>Rust + React</span></div>
        </footer>
      </div>
    </div>
  )
}
