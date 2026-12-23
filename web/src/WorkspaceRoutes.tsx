import { lazy } from 'react'
import { Navigate, NavLink, Route, Routes, useLocation } from 'react-router-dom'
import { TextLink, Toolbar } from 'minerva-design'
import { useT } from './i18n'
import type { User } from './api'
import { VerifyEmailPage } from './pages/Recovery'
import Layout from './components/Layout'
import Repos from './pages/Repos'
import NewRepoPage from './pages/NewRepo'
import RepoLayout, { TreeView, BlobView, CommitsView } from './pages/Repo'
import CommitView from './pages/Commit'
import PullRequests, { NewPullRequest } from './pages/PullRequests'
import IssueList, { NewIssue, IssueDetail } from './pages/Issues'
import { PipelineDetail } from './pages/Pipelines'
import ProfilePage from './pages/Profile'
import SearchResults from './pages/SearchResults'
import { FileHistoryView, BlameView } from './pages/FileViews'
import WikiList, { WikiPageView, WikiEdit } from './pages/Wiki'
import ComparePage from './pages/Compare'
import Branches from './pages/Branches'
import DiscoverPage from './pages/Discover'
import ImportRepoPage from './pages/ImportRepo'
import FileEdit from './pages/FileEdit'
import { NewOrgPage, OrgPage, OrgsListPage } from './pages/Orgs'
import CrossForkPRPage from './pages/CrossForkPR'
import ShortcutCheatsheet from './components/ShortcutCheatsheet'
import RepoRedirectToDefault from './components/RepoRedirect'

const InsightsView = lazy(() => import('./pages/Insights'))
const ApiDocsPage = lazy(() => import('./pages/ApiDocs'))
const ReleasesPage = lazy(() => import('./pages/Releases'))
const DeploymentsView = lazy(() => import('./pages/Deployments'))
const ArtifactsPage = lazy(() => import('./pages/Artifacts'))
const PipelineWorkspace = lazy(() => import('./pages/PipelineHistory'))
const PipelineList = lazy(() => import('./pages/PipelineHistory').then(module => ({ default: module.RepositoryPipelineHistory })))
const AdminPanel = lazy(() => import('./pages/Admin'))
const AccountPage = lazy(() => import('./pages/Account'))
const SSOAdminPage = lazy(() => import('./pages/SSOAdmin'))
const StorageAdminPage = lazy(() => import('./pages/StorageAdmin'))
const AlertsAdminPage = lazy(() => import('./pages/AlertsAdmin'))
const AuditLogPage = lazy(() => import('./pages/AuditLog'))
const PackagesPage = lazy(() => import('./pages/Packages'))
const RepoSettings = lazy(() => import('./pages/RepoSettings'))
const PullRequest = lazy(() => import('./pages/PullRequest'))

export default function WorkspaceRoutes({ user, onLogout }: { user: User | null; onLogout: () => void }) {
  const location = useLocation()
  if (!user) {
    if (/^\/discover\/?$/.test(location.pathname) || isAnonRepoPath(location.pathname)) {
      return (
        <Layout user={null} onLogout={onLogout}>
          <Routes>
            <Route path="/discover" element={<DiscoverPage />} />
            <Route path="/:owner/:name" element={<RepoLayout />}>
              <Route index element={<TreeView />} />
              <Route path="catalog" element={<Navigate to=".." replace />} />
              <Route path="tree/*" element={<TreeView />} />
              <Route path="blob/*" element={<BlobView />} />
              <Route path="history/*" element={<FileHistoryView />} />
              <Route path="blame/*" element={<BlameView />} />
              <Route path="commits" element={<RepoRedirectToDefault to="commits/branch" />} />
              <Route path="commits/branch/*" element={<CommitsView />} />
              <Route path="commits/:hash" element={<CommitView />} />
              <Route path="branches" element={<Branches />} />
              <Route path="prs" element={<PullRequests />} />
              <Route path="prs/:number" element={<PullRequest />} />
              <Route path="issues" element={<IssueList />} />
              <Route path="issues/:number" element={<IssueDetail />} />
              <Route path="releases" element={<ReleasesPage />} />
              <Route path="wiki" element={<WikiList />} />
              <Route path="wiki/:page" element={<WikiPageView />} />
              <Route path="insights" element={<InsightsView />} />
            </Route>
            <Route path="*" element={<Navigate to="/login" replace state={{ from: location }} />} />
          </Routes>
        </Layout>
      )
    }
    return <Navigate to="/login" replace state={{ from: location }} />
  }

  return (
    <Layout user={user} onLogout={onLogout}>
      <ShortcutCheatsheet />
      <Routes>
        <Route path="/" element={<Navigate to="/repos" replace />} />
        <Route path="/repos" element={<Repos user={user} />} />
        <Route path="/docs" element={<ApiDocsPage />} />
        <Route path="/pipelines" element={<PipelineWorkspace />} />
        <Route path="/repos/new" element={<NewRepoPage user={user} />} />
        <Route path="/settings/keys" element={<Navigate replace to="/account?tab=credentials" />} />
        <Route path="/account" element={<AccountPage />} />
        <Route path="/admin" element={<AdminGuard user={user}><AdminPanel /></AdminGuard>} />
        <Route path="/users/:username" element={<ProfilePage />} />
        <Route path="/search" element={<SearchResults />} />
        <Route path="/discover" element={<DiscoverPage />} />
        <Route path="/packages" element={<PackagesPage />} />
        <Route path="/admin/audit" element={<AdminGuard user={user}><AuditLogPage /></AdminGuard>} />
        <Route path="/admin/storage" element={<AdminGuard user={user}><StorageAdminPage /></AdminGuard>} />
        <Route path="/admin/sso" element={<AdminGuard user={user}><SSOAdminPage /></AdminGuard>} />
        <Route path="/admin/alerts" element={<AdminGuard user={user}><AlertsAdminPage /></AdminGuard>} />
        <Route path="/import" element={<ImportRepoPage />} />
        <Route path="/orgs" element={<OrgsListPage />} />
        <Route path="/orgs/new" element={<NewOrgPage />} />
        <Route path="/orgs/:name" element={<OrgPage user={user} />} />
        <Route path="/verify-email" element={<VerifyEmailPage inWorkspace />} />

        <Route path="/:owner/:name" element={<RepoLayout viewer={user} />}>
          <Route index element={<TreeView />} />
          <Route path="tree/*" element={<TreeView />} />
          <Route path="blob/*" element={<BlobView />} />
          <Route path="history/*" element={<FileHistoryView />} />
          <Route path="blame/*" element={<BlameView />} />
          <Route path="compare" element={<ComparePage />} />
          <Route path="commits" element={<RepoRedirectToDefault to="commits/branch" />} />
          <Route path="commits/branch/*" element={<CommitsView />} />
          <Route path="commits/:hash" element={<CommitView />} />
          <Route path="tree" element={<RepoRedirectToDefault to="tree" />} />
          <Route path="branches" element={<Branches />} />
          <Route path="edit/*" element={<FileEdit />} />
          <Route path="prs" element={<PullRequests />} />
          <Route path="prs/new" element={<NewPullRequest />} />
          <Route path="prs/:number" element={<PullRequest />} />
          <Route path="issues" element={<IssueList />} />
          <Route path="issues/new" element={<NewIssue />} />
          <Route path="issues/:number" element={<IssueDetail />} />
          <Route path="pipelines" element={<PipelineList />} />
          <Route path="artifacts" element={<ArtifactsPage />} />
          <Route path="pipelines/:id" element={<PipelineDetail />} />
          <Route path="releases" element={<ReleasesPage />} />
          <Route path="wiki" element={<WikiList />} />
          <Route path="wiki/edit/:page" element={<WikiEdit />} />
          <Route path="wiki/:page" element={<WikiPageView />} />
          <Route path="insights" element={<InsightsView />} />
          <Route path="deployments" element={<DeploymentsView />} />
          <Route path="catalog" element={<Navigate to=".." replace />} />
          <Route path="prs/from-fork" element={<CrossForkPRPage />} />
          <Route path="settings" element={<RepoSettings />} />
        </Route>

        <Route path="*" element={<Navigate to="/repos" replace />} />
      </Routes>
    </Layout>
  )
}

function AdminGuard({ user, children }: { user: User; children: React.ReactNode }) {
  const t = useT()
  if (!user.is_admin) {
    return <Navigate to="/repos" replace />
  }
  const links = [
    ['/admin', t('admin.title')], ['/admin/audit', t('audit.title')], ['/admin/storage', t('storage.title')],
    ['/admin/sso', 'SSO'], ['/admin/alerts', t('admin.alerts')],
  ]
  return <>
    <Toolbar asChild><nav className="admin-navigation" aria-label={t('admin.title')}>
      {links.map(([to, label]) => <TextLink asChild key={to}><NavLink end to={to}>{label}</NavLink></TextLink>)}
    </nav></Toolbar>
    {children}
  </>
}

function isAnonRepoPath(path: string): boolean {
  const parts = path.split('/').filter(Boolean)
  if (parts.length < 2) return false
  const [owner, repo, section, action] = parts
  if (owner === 'admin' && parts.length === 2 && ['audit', 'storage', 'sso', 'alerts'].includes(repo)) return false
  if (section === 'prs' && (action === 'new' || action === 'from-fork')) return false
  if (section === 'issues' && action === 'new') return false
  if (section === 'wiki' && action === 'edit') return false
  const reserved = new Set([
    'login', 'register', 'forgot', 'reset', 'verify-email',
    'repos', 'search', 'discover', 'packages', 'import',
    'settings', 'account', 'orgs', 'api', 'assets', 'docs',
  ])
  return !reserved.has(parts[0])
}
