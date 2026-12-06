import { FormEvent, useRef, useState } from 'react'
import { Link, useLocation, useNavigate } from 'react-router-dom'
import { Auth, type User } from '../api'
import NotificationsBell from './Notifications'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import { useGlobalKey } from '../hooks'

type Props = {
  // Nullable so anonymous visitors can browse public repo pages. The
  // backend serves public repo data without auth; rendering an "anon"
  // shell here lets the SPA show that data instead of forcing a login
  // bounce on `/:owner/:name`.
  user: User | null
  onLogout: () => void
  children: React.ReactNode
}

export default function Layout({ user, onLogout, children }: Props) {
  const navigate = useNavigate()
  const loc = useLocation()
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle: toggleTheme } = useTheme()
  const [q, setQ] = useState('')
  const [menuOpen, setMenuOpen] = useState(false)
  const searchRef = useRef<HTMLInputElement>(null)

  // Press "/" anywhere to focus the search box (skip when already in a field).
  useGlobalKey(
    (e) => e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey,
    (e) => { e.preventDefault(); searchRef.current?.focus(); searchRef.current?.select() },
  )

  async function handleLogout() {
    try {
      await Auth.logout()
    } catch {}
    onLogout()
    navigate('/login', { replace: true })
  }

  function handleSearch(e: FormEvent) {
    e.preventDefault()
    if (!q.trim()) return
    navigate(`/search?q=${encodeURIComponent(q.trim())}`)
    setMenuOpen(false)
  }

  const navItem = (to: string, label: string) => {
    const active =
      to === '/repos' ? loc.pathname === '/repos' || loc.pathname === '/' : loc.pathname.startsWith(to)
    return (
      <Link
        key={to}
        to={to}
        onClick={() => setMenuOpen(false)}
        className={
          'rounded-md px-2.5 py-1 text-sm whitespace-nowrap transition-colors ' +
          (active ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg hover:bg-bg-hover')
        }
      >
        {label}
      </Link>
    )
  }

  const isOrgsActive = loc.pathname.startsWith('/orgs')
  const orgsItem = (
    <Link
      key="/orgs/new"
      to="/orgs/new"
      onClick={() => setMenuOpen(false)}
      className={
        'rounded-md px-2.5 py-1 text-sm whitespace-nowrap transition-colors ' +
        (isOrgsActive ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg hover:bg-bg-hover')
      }
    >
      {t('nav.orgs')}
    </Link>
  )

  const navItems = [
    navItem('/repos', t('nav.repos')),
    orgsItem,
    navItem('/discover', t('nav.discover')),
    navItem('/packages', t('nav.packages')),
    user ? navItem('/catalog', t('nav.catalog')) : null,
    navItem('/import', t('nav.import')),
    navItem('/settings/keys', t('nav.settings')),
    user?.is_admin ? navItem('/admin', t('nav.admin')) : null,
  ]

  return (
    <div className="min-h-screen flex flex-col">
      <header className="bg-bg-subtle shadow-sm">
        <div className="mx-auto max-w-6xl px-4 sm:px-6 h-12 flex items-center gap-3 sm:gap-4">
          <Link to="/repos" className="font-semibold tracking-tight text-fg">
            forged
          </Link>
          <span className="hidden sm:inline lg:hidden xl:inline text-fg-subtle">/</span>
          {/* Desktop nav */}
          <nav className="hidden lg:flex items-center gap-1">{navItems}</nav>
          <form onSubmit={handleSearch} className="hidden lg:block ml-auto">
            <input
              ref={searchRef}
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder={t('nav.search.placeholder')}
              className="input py-1 text-xs w-32 xl:w-48"
            />
          </form>
          <div className="hidden lg:flex shrink-0 items-center gap-2 text-sm whitespace-nowrap">
            <button
              onClick={toggleTheme}
              className="btn-ghost text-xs px-2"
              title={theme === 'dark' ? t('theme.light') : t('theme.dark')}
            >
              {theme === 'dark' ? '☼' : '☾'}
            </button>
            <button
              onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}
              className="btn-ghost text-xs px-2"
              title="Language"
            >
              {t('lang.toggle')}
            </button>
            {user ? <NotificationsBell /> : null}
            {user ? (
              <>
                <Link to={`/users/${user.username}`} className="text-fg-muted hover:text-fg">{user.username}</Link>
                <button onClick={handleLogout} className="btn-ghost">{t('nav.signout')}</button>
              </>
            ) : (
              <Link to="/login" className="btn-ghost">{t('nav.signin') || 'sign in'}</Link>
            )}
          </div>
          {/* Mobile burger */}
          <button
            className="lg:hidden ml-auto btn-ghost px-2"
            aria-label="menu"
            onClick={() => setMenuOpen((v) => !v)}
          >
            {menuOpen ? '✕' : '≡'}
          </button>
        </div>
        {/* Mobile menu drawer */}
        {menuOpen && (
          <div className="lg:hidden bg-bg-panel">
            <div className="mx-auto max-w-6xl px-4 py-3 flex flex-col gap-2">
              <form onSubmit={handleSearch}>
                <input
                  value={q}
                  onChange={(e) => setQ(e.target.value)}
                  placeholder={t('nav.search.placeholder')}
                  className="input py-1 text-xs w-full"
                />
              </form>
              <nav className="flex flex-wrap gap-1">{navItems}</nav>
              <div className="flex items-center gap-2 text-sm mt-1 rounded-md bg-bg-subtle px-2 py-1">
                <button onClick={toggleTheme} className="btn-ghost text-xs px-2">
                  {theme === 'dark' ? '☼' : '☾'}
                </button>
                <button onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')} className="btn-ghost text-xs px-2">
                  {t('lang.toggle')}
                </button>
                {user ? <NotificationsBell /> : null}
                {user ? (
                  <>
                    <Link to={`/users/${user.username}`} className="text-fg-muted hover:text-fg ml-auto">{user.username}</Link>
                    <button onClick={handleLogout} className="btn-ghost">{t('nav.signout')}</button>
                  </>
                ) : (
                  <Link to="/login" className="btn-ghost ml-auto">{t('nav.signin') || 'sign in'}</Link>
                )}
              </div>
            </div>
          </div>
        )}
      </header>
      <main className="flex-1">
        <div className="mx-auto max-w-6xl px-4 sm:px-6 py-6 sm:py-8">{children}</div>
      </main>
      <footer className="bg-bg-subtle text-xs text-fg-subtle">
        <div className="mx-auto max-w-6xl px-4 sm:px-6 h-10 flex items-center justify-between gap-3">
          <span className="truncate">{t('app.tagline')}</span>
          <div className="flex items-center gap-3">
            <a href="/api/docs" target="_blank" rel="noopener" className="hover:text-fg-muted">API</a>
            <a href="/api/health" target="_blank" rel="noopener" className="hover:text-fg-muted">{t('app.status')}</a>
          </div>
        </div>
      </footer>
    </div>
  )
}
