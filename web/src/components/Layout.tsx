import { Avatar, Button, IconButton, Input } from 'minerva-design'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { Link, useLocation, useNavigate } from 'react-router-dom'
import { Auth, Orgs, type Org, type User } from '../api'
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
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)
  const [userMenuOpen, setUserMenuOpen] = useState(false)
  const [myOrgs, setMyOrgs] = useState<Org[]>([])
  const searchRef = useRef<HTMLInputElement>(null)
  const createRef = useRef<HTMLDivElement>(null)
  const userMenuRef = useRef<HTMLDivElement>(null)

  useGlobalKey(
    (e) => e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey,
    (e) => { e.preventDefault(); searchRef.current?.focus(); searchRef.current?.select() },
  )

  useEffect(() => {
    setDrawerOpen(false)
    setCreateOpen(false)
    setUserMenuOpen(false)
  }, [loc.pathname])

  useEffect(() => {
    if (!user) { setMyOrgs([]); return }
    let active = true
    Orgs.mine()
      .then((list) => { if (active) setMyOrgs(list ?? []) })
      .catch(() => { if (active) setMyOrgs([]) })
    return () => { active = false }
  }, [user, loc.pathname])

  useEffect(() => {
    function onDocClick(e: MouseEvent) {
      const target = e.target as Node
      if (createRef.current && !createRef.current.contains(target)) setCreateOpen(false)
      if (userMenuRef.current && !userMenuRef.current.contains(target)) setUserMenuOpen(false)
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === 'Escape') {
        setCreateOpen(false)
        setUserMenuOpen(false)
        setDrawerOpen(false)
      }
    }
    document.addEventListener('mousedown', onDocClick)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDocClick)
      document.removeEventListener('keydown', onKey)
    }
  }, [])

  async function handleLogout() {
    setUserMenuOpen(false)
    try { await Auth.logout() } catch {}
    onLogout()
    navigate('/login', { replace: true })
  }

  function handleSearch(e: FormEvent) {
    e.preventDefault()
    if (!q.trim()) return
    navigate(`/search?q=${encodeURIComponent(q.trim())}`)
    setDrawerOpen(false)
  }

  const isAdminPath = loc.pathname === '/admin' || ['/admin/audit', '/admin/storage', '/admin/sso', '/admin/alerts'].some((path) => loc.pathname.startsWith(path))
  const pathParts = loc.pathname.split('/').filter(Boolean)
  const reserved = new Set(['login', 'register', 'forgot', 'reset', 'verify-email', 'repos', 'search', 'discover', 'packages', 'import', 'settings', 'account', 'users', 'catalog', 'orgs', 'api', 'assets'])
  const isRepoPath = !isAdminPath && pathParts.length >= 2 && !reserved.has(pathParts[0])

  const navItems: NavEntry[] = [
    { to: '/repos', label: t('nav.repos'), icon: 'repos', active: loc.pathname === '/repos' || loc.pathname === '/repos/new' || loc.pathname === '/' || isRepoPath },
    { to: '/orgs', label: t('nav.orgs'), icon: 'orgs', active: loc.pathname.startsWith('/orgs') },
    { to: '/discover', label: t('nav.discover'), icon: 'discover' },
    { to: '/packages', label: t('packages.title'), icon: 'packages' },
    ...(user ? [{ to: '/catalog', label: t('nav.catalog'), icon: 'catalog' as IconName }] : []),
  ]

  function isActive(item: NavEntry) {
    return item.active ?? (item.to === '/repos'
      ? loc.pathname === '/repos' || loc.pathname === '/'
      : loc.pathname.startsWith(item.to))
  }

  const breadcrumb = (() => {
    if (isRepoPath) return `${decodeURIComponent(pathParts[0])} / ${decodeURIComponent(pathParts[1])}`
    if (loc.pathname === '/repos/new') return `${t('nav.repos')} / ${t('repos.new')}`
    if (loc.pathname.startsWith('/orgs/new')) return `${t('nav.orgs')} / ${t('orgs.new')}`
    if (loc.pathname.startsWith('/orgs/') && pathParts[1]) return `${t('nav.orgs')} / ${decodeURIComponent(pathParts[1])}`
    if (loc.pathname === '/orgs') return t('orgs.title')
    if (loc.pathname.startsWith('/packages')) return t('packages.title')
    if (loc.pathname.startsWith('/catalog')) return t('nav.catalog')
    if (loc.pathname.startsWith('/discover')) return t('nav.discover')
    if (loc.pathname.startsWith('/import')) return t('import.title')
    if (loc.pathname.startsWith('/users/') && pathParts[1]) return `@${decodeURIComponent(pathParts[1])}`
    if (loc.pathname.startsWith('/settings') || loc.pathname.startsWith('/account')) return t('nav.settings')
    if (isAdminPath) return t('nav.siteAdmin')
    if (loc.pathname.startsWith('/search')) return t('nav.search.label')
    return t('nav.repos')
  })()

  return (
    <div className={styles.shell}>
      <aside className={`${styles.sidebar} ${drawerOpen ? styles.sidebarOpen : ''}`} aria-label="Primary navigation">
        <div className={styles.sidebarHeader}>
          <Link to="/repos" className={styles.brand} aria-label="forged home">
            <ForgeMark size={24} />
            <span className={styles.brandWord}>forged<span className={styles.brandDot}>.</span></span>
          </Link>
          <IconButton
            icon={<Icon name="close" size={16} />}
            label="close"
            showTooltip={false}
            variant="ghost"
            color="neutral"
            size="small"
            className={styles.mobileClose}
            onClick={() => setDrawerOpen(false)}
          />
        </div>

        <div className={styles.sidebarBody}>
          <div className={styles.navSection}>
            <div className={styles.sectionLabel}>{t('nav.workspace')}</div>
            <nav className={styles.navList}>
              {navItems.map((item) => (
                <Link
                  key={item.to}
                  to={item.to}
                  className={`${styles.navLink} ${isActive(item) ? styles.navLinkActive : ''}`}
                >
                  <Icon name={item.icon} size={16} className={styles.navIcon} />
                  <span>{item.label}</span>
                </Link>
              ))}
            </nav>
          </div>

          {user && (
            <div className={styles.navSection}>
              <div className={styles.sectionHeader}>
                <span className={styles.sectionLabel}>{t('nav.myOrgs')}</span>
                <Link to="/orgs/new" className={styles.sectionAction} title={t('nav.newOrg')} aria-label={t('nav.newOrg')}>
                  <Icon name="plus" size={13} />
                </Link>
              </div>
              {myOrgs.length === 0 ? (
                <Link to="/orgs/new" className={styles.orgEmpty}>
                  <Icon name="plus" size={13} />
                  <span>{t('nav.newOrg')}</span>
                </Link>
              ) : (
                <div className={styles.orgList}>
                  {myOrgs.slice(0, 6).map((org) => {
                    const orgPath = `/orgs/${encodeURIComponent(org.name)}`
                    const activeOrg = loc.pathname === orgPath
                    return (
                      <Link
                        key={org.id}
                        to={orgPath}
                        className={`${styles.orgLink} ${activeOrg ? styles.navLinkActive : ''}`}
                        title={org.name}
                      >
                        <span className={styles.orgBadge}>{org.name.slice(0, 1).toUpperCase()}</span>
                        <span className={styles.orgName}>{org.name}</span>
                      </Link>
                    )
                  })}
                  {myOrgs.length > 6 && (
                    <Link to="/orgs" className={styles.orgMore}>
                      {t('orgs.title')} ({myOrgs.length})
                    </Link>
                  )}
                </div>
              )}
            </div>
          )}
        </div>

        {user && (
          <div className={styles.sidebarFooter}>
            <Link to={`/users/${user.username}`} className={styles.sidebarUser}>
              <Avatar name={user.username} size="small" shape="rounded" />
              <div className={styles.sidebarUserMeta}>
                <span className={styles.sidebarUsername}>{user.username}</span>
                <span className={styles.sidebarRole}>
                  {user.is_admin ? t('nav.superAdminBadge') : t('nav.profile')}
                </span>
              </div>
            </Link>
            <IconButton
              icon={<Icon name="settings" size={15} />}
              label={t('nav.settings')}
              showTooltip={false}
              variant="ghost"
              color="neutral"
              size="small"
              className={styles.iconAction}
              onClick={() => navigate('/settings/keys')}
            />
          </div>
        )}
      </aside>

      {drawerOpen && <div className={styles.backdrop} onClick={() => setDrawerOpen(false)} aria-hidden="true" />}

      <div className={styles.workspace}>
        <header className={styles.topbar}>
          <div className={styles.topbarInner}>
            <div className={styles.topbarLeft}>
              <IconButton
                icon={<Icon name="menu" size={18} />}
                label="menu"
                showTooltip={false}
                variant="ghost"
                color="neutral"
                size="small"
                className={styles.menuButton}
                aria-expanded={drawerOpen}
                onClick={() => setDrawerOpen((v) => !v)}
              />
              <span className={styles.breadcrumb}>{breadcrumb}</span>
            </div>

            <div className={styles.topbarRight}>
              <form onSubmit={handleSearch} className={styles.search}>
                <Input
                  ref={searchRef}
                  size="small"
                  value={q}
                  onChange={(e) => setQ(e.target.value)}
                  placeholder={t('nav.search.placeholder')}
                  aria-label={t('nav.search.label')}
                  prefix={<Icon name="search" size={14} />}
                  suffix={<kbd className={styles.searchKbd}>/</kbd>}
                  className={styles.searchField}
                />
              </form>

              <div className={styles.actions}>
                {user && (
                  <div className={styles.dropdownWrap} ref={createRef}>
                    <button
                      type="button"
                      className={styles.createTrigger}
                      aria-label={t('nav.createMenu')}
                      aria-expanded={createOpen}
                      onClick={() => { setCreateOpen((v) => !v); setUserMenuOpen(false) }}
                    >
                      <Icon name="plus" size={15} />
                      <Icon name="chevronDown" size={12} />
                    </button>
                    {createOpen && (
                      <div className={styles.dropdownMenu} role="menu">
                        <Link to="/repos/new" className={styles.dropdownItem} role="menuitem" onClick={() => setCreateOpen(false)}>
                          <Icon name="repos" size={15} />
                          <span>{t('repos.new')}</span>
                        </Link>
                        <Link to="/import" className={styles.dropdownItem} role="menuitem" onClick={() => setCreateOpen(false)}>
                          <Icon name="import" size={15} />
                          <span>{t('nav.importRepo')}</span>
                        </Link>
                        <Link to="/orgs/new" className={styles.dropdownItem} role="menuitem" onClick={() => setCreateOpen(false)}>
                          <Icon name="orgs" size={15} />
                          <span>{t('nav.newOrg')}</span>
                        </Link>
                      </div>
                    )}
                  </div>
                )}

                <IconButton
                  icon={<Icon name={theme === 'dark' ? 'sun' : 'moon'} size={15} />}
                  label={theme === 'dark' ? t('theme.light') : t('theme.dark')}
                  showTooltip={false}
                  variant="ghost"
                  color="neutral"
                  size="small"
                  className={styles.iconAction}
                  onClick={toggleTheme}
                />

                <Button
                  variant="ghost"
                  color="neutral"
                  size="small"
                  onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}
                  className={styles.langAction}
                  title="Language"
                >
                  {t('lang.toggle')}
                </Button>

                {user && <NotificationsBell />}

                {user ? (
                  <div className={styles.dropdownWrap} ref={userMenuRef}>
                    <button
                      type="button"
                      className={styles.userTrigger}
                      aria-expanded={userMenuOpen}
                      onClick={() => { setUserMenuOpen((v) => !v); setCreateOpen(false) }}
                    >
                      <Avatar name={user.username} size="small" shape="rounded" />
                      <span className={styles.userTriggerName}>{user.username}</span>
                      <Icon name="chevronDown" size={12} />
                    </button>
                    {userMenuOpen && (
                      <div className={`${styles.dropdownMenu} ${styles.userDropdown}`} role="menu">
                        <div className={styles.dropdownHeader}>
                          <span className={styles.dropdownUser}>{user.username}</span>
                          {user.is_admin && <span className={styles.superBadge}>{t('nav.superAdminBadge')}</span>}
                        </div>
                        <Link to={`/users/${user.username}`} className={styles.dropdownItem} role="menuitem" onClick={() => setUserMenuOpen(false)}>
                          <Icon name="user" size={15} />
                          <span>{t('nav.profile')}</span>
                        </Link>
                        <Link to="/account" className={styles.dropdownItem} role="menuitem" onClick={() => setUserMenuOpen(false)}>
                          <Icon name="settings" size={15} />
                          <span>{t('nav.account')}</span>
                        </Link>
                        <Link to="/settings/keys" className={styles.dropdownItem} role="menuitem" onClick={() => setUserMenuOpen(false)}>
                          <Icon name="key" size={15} />
                          <span>{t('nav.keys')}</span>
                        </Link>
                        {user.is_admin && (
                          <div className={styles.dropdownSection}>
                            <Link to="/admin" className={styles.dropdownItem} role="menuitem" onClick={() => setUserMenuOpen(false)}>
                              <Icon name="admin" size={15} />
                              <span>{t('nav.siteAdmin')}</span>
                            </Link>
                          </div>
                        )}
                        <div className={styles.dropdownSection}>
                          <button type="button" className={`${styles.dropdownItem} ${styles.dropdownDanger}`} role="menuitem" onClick={handleLogout}>
                            <Icon name="logout" size={15} />
                            <span>{t('nav.signout')}</span>
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                ) : (
                  <Button variant="solid" color="primary" size="small" onClick={() => navigate('/login')}>
                    {t('nav.signin')}
                  </Button>
                )}
              </div>
            </div>
          </div>
        </header>

        <main className={styles.main}>
          <div className={styles.content}>{children}</div>
        </main>
      </div>
    </div>
  )
}
