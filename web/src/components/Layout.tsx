import { AppShell, Avatar, Button, CommandDialog, IconButton, Menu, NavTree, type CommandItem, type MenuEntry, type NavTreeItem } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useLocation, useNavigate } from 'react-router-dom'
import { ApiError, Auth, Orgs, type Org, type User } from '../api'
import { useLang, useT } from '../i18n'
import { useGlobalShortcuts } from '../hooks/keyboard'
import { useTheme } from '../theme'
import { decodeRepositorySegment } from '../repoPaths'
import { ForgeMark, Icon, type IconName } from './Icon'
import NotificationsBell from './Notifications'
import { useToast } from './Toast'
import styles from './Layout.module.css'

type Props = { user: User | null; onLogout: () => void; children: React.ReactNode }

function destination(path: string, label: string, icon: IconName): NavTreeItem {
  return { id: path, href: path, label, icon: <Icon name={icon} size={17} /> }
}

export default function Layout({ user, onLogout, children }: Props) {
  const { pathname, search, hash, key } = useLocation()
  const navigate = useNavigate()
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle } = useTheme()
  const toast = useToast()
  const [commandOpen, setCommandOpen] = useState(false)
  const [organizations, setOrganizations] = useState<Org[]>([])
  const username = user?.username
  useGlobalShortcuts(username ? { '/': () => setCommandOpen(true) } : {}, [username])
  const organizationPath = pathname.startsWith('/orgs/') ? pathname : ''

  useEffect(() => {
    if (!username) return
    let current = true
    Orgs.mine().then(result => { if (current) setOrganizations(result ?? []) })
      .catch(() => { if (current) setOrganizations([]) })
    return () => { current = false }
  }, [username, organizationPath])

  async function signOut() {
    try { await Auth.logout() } catch (error) {
      if (!(error instanceof ApiError && error.status === 401)) {
        toast.error(error instanceof ApiError ? error.message : t('common.failed'))
        return
      }
    }
    onLogout()
    navigate('/login', { replace: true })
  }

  const discover = destination('/discover', t('nav.discover'), 'discover')
  const main = user ? [
    destination('/repos', t('nav.repos'), 'repos'),
    destination('/orgs', t('nav.orgs'), 'orgs'),
    destination('/pipelines', t('history.workspace'), 'pipeline'),
    discover,
    destination('/packages', t('packages.title'), 'packages'),
  ] : [discover]
  const teams = organizations.map(org =>
    destination('/orgs/' + encodeURIComponent(org.name), org.name, 'orgs'))
  const navSections = [
    { id: 'workspace', title: t(user ? 'history.source' : 'nav.workspace'), items: user ? main.filter(item => ['/repos', '/orgs', '/pipelines', '/packages'].includes(item.id)) : main },
    ...(user ? [{ id: 'directory', title: t('history.explore'), items: [discover] }] : []),
    ...(user && teams.length ? [{ id: 'organizations', title: t('nav.myOrgs'), items: teams }] : []),
  ]
  const create = [
    destination('/repos/new', t('repos.new'), 'repos'),
    destination('/import', t('nav.importRepo'), 'import'),
    destination('/orgs/new', t('nav.newOrg'), 'orgs'),
  ]
  const account = user ? [
    destination('/users/' + encodeURIComponent(user.username), t('nav.profile'), 'user'),
    destination('/account', t('nav.account'), 'settings'),
    destination('/settings/keys', t('nav.keys'), 'key'),
    ...(user.is_admin ? [destination('/admin', t('nav.siteAdmin'), 'admin')] : []),
  ] : []
  const menuItems = (items: NavTreeItem[]) => items.map(item => ({ key: item.id, label: item.label, icon: item.icon }))
  const preferences: MenuEntry[] = [
    { key: 'theme', label: t(theme === 'dark' ? 'theme.light' : 'theme.dark'), icon: <Icon name={theme === 'dark' ? 'sun' : 'moon'} size={16} /> },
    { key: 'language', label: lang === 'zh' ? 'English' : '简体中文', icon: <Icon name="globe" size={16} /> },
  ]

  const section = '/' + pathname.split('/')[1]
  const adminPage = ['/admin', '/admin/audit', '/admin/storage', '/admin/sso', '/admin/alerts'].includes(pathname.replace(/\/$/, ''))
  const accountPage = account.find(item => item.id === pathname || (adminPage && item.id === '/admin'))
  const active = teams.find(item => item.id === pathname)?.id
    ?? main.find(item => item.id === section)?.id
    ?? (!accountPage && section !== '/search' && !['/users', '/account', '/settings', '/verify-email'].includes(section) ? '/repos' : undefined)
  const parts = pathname.split('/').filter(Boolean)
  const repoScope = parts.length >= 2 && !adminPage && !['orgs', 'repos', 'users', 'account', 'settings', 'packages'].includes(parts[0])
    ? parts.slice(0, 2).map(decodeRepositorySegment).join('/') : null
  const currentArea = accountPage ?? main.find(item => item.id === active) ?? teams.find(item => item.id === active)
  const commands: CommandItem[] = [...main, ...teams, ...create, ...account].map(item => ({
    id: item.id, title: item.label, keywords: item.id, group: t('workbench.goTo'),
  }))
  return (
    <AppShell
      className={styles.shell}
      brand={<Link className={styles.brand} to={user ? '/repos' : '/'}>Forged<span>.</span></Link>}
      brandIcon={<ForgeMark size={29} />}
      navigationLabel={t('nav.workspace')}
      navigationKey={key}
      navigation={({ collapsed, closeNavigation }) => (
        <NavTree sections={navSections} activeId={active} collapsed={collapsed} aria-label={t('nav.workspace')}
          className={styles.navigation}
          renderLink={(item, content, state) => (
            <Link to={item.id} className={state.className} title={collapsed ? item.label : undefined}
              aria-label={item.label} aria-current={state.active ? 'page' : undefined}
              onClick={closeNavigation}>{content}</Link>
          )}
        />
      )}
      headerActions={<>
        <div className={styles.location}>
          <Link to={user ? '/repos' : '/'}>{t('nav.workspace')}</Link>
          {currentArea && <><Icon name="chevron" size={12} />
            <Link to={currentArea.id} aria-current={currentArea.id === pathname ? 'page' : undefined}>{currentArea.label}</Link></>}
        </div>
        <Link className={styles.mobileBrand} to={user ? '/repos' : '/'}>
          <ForgeMark size={21} /><span>Forged<b>.</b></span>
        </Link>
        {user && <>
          <Button className={styles.command} variant="outline" color="neutral" size="small"
            aria-label={t('workbench.search')} startIcon={<Icon name="search" size={15} />}
            onClick={() => setCommandOpen(true)}>
            <span className={styles.commandLabel}>{t('workbench.search')}</span><kbd>/</kbd>
          </Button>
          <Menu size="small" items={menuItems(create)} onSelect={item => navigate(item.key)}>
            <IconButton size="small" variant="ghost" color="neutral" label={t('nav.createMenu')} icon={<Icon name="plus" size={18} />} />
          </Menu>
          <NotificationsBell />
        </>}
        <Menu size="small" items={user ? [
          { type: 'group', key: 'account', label: user.username, items: menuItems(account) },
          { type: 'separator', key: 'preferences' }, ...preferences,
          { type: 'separator', key: 'session' }, { key: 'logout', label: t('nav.signout'), icon: <Icon name="logout" size={16} /> },
        ] : preferences} onSelect={item => {
          if (item.key === 'theme') toggle()
          else if (item.key === 'language') setLang(lang === 'zh' ? 'en' : 'zh')
          else if (item.key === 'logout') void signOut()
          else navigate(item.key)
        }}>
          {user ? (
            <Button variant="ghost" color="neutral" size="small" aria-label={user.username}
              className={styles.account} endIcon={<Icon name="chevronDown" size={12} />}>
              <Avatar name={user.username} size="small" shape="rounded" />
            </Button>
          ) : <IconButton size="small" variant="ghost" color="neutral" label={t('nav.settings')} icon={<Icon name="settings" size={16} />} />}
        </Menu>
        {!user && <Button size="small" onClick={() => navigate('/login', { state: { from: { pathname, search, hash } } })}>{t('nav.signin')}</Button>}
      </>}
    >
      {user && <CommandDialog open={commandOpen} onOpenChange={setCommandOpen}
        shortcut="mod+k" shortcutLabel="/" title={t('workbench.search')}
        placeholder={t('workbench.searchPrompt')} description={t('workbench.commandHint')}
        items={commands} maxResults={8}
        filter={(items, query) => [
          { id: '/search?q=' + encodeURIComponent(query), title: t('workbench.searchFor', { query }), group: t('nav.search.label') },
          ...(repoScope ? [{
            id: '/search?' + new URLSearchParams({ q: query, repo: repoScope, mode: 'semantic' }),
            title: t('workbench.searchRepo', { repo: repoScope }), group: t('workbench.semantic'),
          }] : []),
          ...items.filter(item => (item.title + ' ' + item.keywords).toLowerCase().includes(query.toLowerCase())),
        ]}
        onSelect={item => navigate(item.id)}
      />}
      <div className={styles.content}>{children}</div>
    </AppShell>
  )
}
