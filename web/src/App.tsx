import { LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Navigate, Route, Routes, useLocation } from 'react-router-dom'
import { Auth, type User } from './api'
import Layout from './components/Layout'
import Login from './pages/Login'
import Repos from './pages/Repos'
import NewRepoPage from './pages/NewRepo'
import Settings from './pages/Settings'
import RepoLayout, { TreeView, BlobView, CommitsView } from './pages/Repo'
import CommitView from './pages/Commit'
import PullRequests, { NewPullRequest } from './pages/PullRequests'
import PullRequest from './pages/PullRequest'
import IssueList, { NewIssue, IssueDetail } from './pages/Issues'
import PipelineList, { PipelineDetail } from './pages/Pipelines'
import RepoSettings from './pages/RepoSettings'
import ReleasesPage from './pages/Releases'
import ProfilePage from './pages/Profile'
import SearchResults from './pages/SearchResults'
import { FileHistoryView, BlameView } from './pages/FileViews'
import WikiList, { WikiPageView, WikiEdit } from './pages/Wiki'
import ComparePage from './pages/Compare'
import AdminPanel from './pages/Admin'
import AccountPage from './pages/Account'
import Branches from './pages/Branches'
import DiscoverPage from './pages/Discover'
import ImportRepoPage from './pages/ImportRepo'
import FileEdit from './pages/FileEdit'
import { NewOrgPage, OrgPage, OrgsListPage } from './pages/Orgs'
import { ForgotPasswordPage, ResetPasswordPage, VerifyEmailPage } from './pages/Recovery'
import SetupPage, { useNeedsSetup } from './pages/Setup'
import RegisterPage from './pages/Register'
import PackagesPage from './pages/Packages'
import AuditLogPage from './pages/AuditLog'
import StorageAdminPage from './pages/StorageAdmin'
import SSOAdminPage from './pages/SSOAdmin'
import AlertsAdminPage from './pages/AlertsAdmin'
import InsightsView from './pages/Insights'
import CrossForkPRPage from './pages/CrossForkPR'
import ShortcutCheatsheet from './components/ShortcutCheatsheet'
import RepoRedirectToDefault from './components/RepoRedirect'
import Landing from './pages/Landing'
import DeploymentsView from './pages/Deployments'
import { RepoServiceCatalog, ServiceCatalogPage } from './pages/ServiceCatalog'
import viewStyles from './App.module.css'

export default function App() {
  const [user, setUser] = useState<User | null | undefined>(undefined)
  const location = useLocation()
  const setup = useNeedsSetup()

  useEffect(() => {
    Auth.me().then(setUser).catch(() => setUser(null))
  }, [])

  if (user === undefined || setup.loading) {
    return <div className={viewStyles['detail']}><LoadingState size="medium" /></div>
  }
  if (setup.needs && !user) {
    return <SetupPage onLogin={setUser} />
  }
  if (!user) {
    if (location.pathname === '/') return <Landing />
    if (location.pathname === '/login') return <Login onLogin={setUser} />
    if (location.pathname === '/register') return <RegisterPage onLogin={setUser} />
    if (location.pathname === '/forgot') return <ForgotPasswordPage />
    if (location.pathname === '/reset') return <ResetPasswordPage />
    if (location.pathname === '/verify-email') return <VerifyEmailPage />
    // Allow anonymous browsing of public repository routes; private repos degrade via 401.
    if (isAnonRepoPath(location.pathname)) {
      return (
        <Layout user={null} onLogout={() => setUser(null)}>
          <Routes>
            <Route path="/:owner/:name" element={<RepoLayout />}>
              <Route index element={<TreeView />} />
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
    <Layout user={user} onLogout={() => setUser(null)}>
      <ShortcutCheatsheet />
      <Routes>
        <Route path="/" element={<Navigate to="/repos" replace />} />
        <Route path="/repos" element={<Repos user={user} />} />
        <Route path="/repos/new" element={<NewRepoPage user={user} />} />
        <Route path="/settings/keys" element={<Settings />} />
        <Route path="/account" element={<AccountPage />} />
        <Route path="/admin" element={<AdminGuard user={user}><AdminPanel /></AdminGuard>} />
        <Route path="/users/:username" element={<ProfilePage />} />
        <Route path="/search" element={<SearchResults />} />
        <Route path="/discover" element={<DiscoverPage />} />
        <Route path="/packages" element={<PackagesPage />} />
        <Route path="/catalog" element={<ServiceCatalogPage />} />
        <Route path="/admin/audit" element={<AdminGuard user={user}><AuditLogPage /></AdminGuard>} />
        <Route path="/admin/storage" element={<AdminGuard user={user}><StorageAdminPage /></AdminGuard>} />
        <Route path="/admin/sso" element={<AdminGuard user={user}><SSOAdminPage /></AdminGuard>} />
        <Route path="/admin/alerts" element={<AdminGuard user={user}><AlertsAdminPage /></AdminGuard>} />
        <Route path="/import" element={<ImportRepoPage />} />
        <Route path="/orgs" element={<OrgsListPage />} />
        <Route path="/orgs/new" element={<NewOrgPage />} />
        <Route path="/orgs/:name" element={<OrgPage user={user} />} />
        <Route path="/verify-email" element={<VerifyEmailPage />} />

        <Route path="/:owner/:name" element={<RepoLayout showCatalog />}>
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
          <Route path="pipelines/:id" element={<PipelineDetail />} />
          <Route path="releases" element={<ReleasesPage />} />
          <Route path="wiki" element={<WikiList />} />
          <Route path="wiki/edit/:page" element={<WikiEdit />} />
          <Route path="wiki/:page" element={<WikiPageView />} />
          <Route path="insights" element={<InsightsView />} />
          <Route path="deployments" element={<DeploymentsView />} />
          <Route path="catalog" element={<RepoServiceCatalog />} />
          <Route path="prs/from-fork" element={<CrossForkPRPage />} />
          <Route path="settings" element={<RepoSettings />} />
        </Route>

        <Route path="*" element={<Navigate to="/repos" replace />} />
      </Routes>
    </Layout>
  )
}

function AdminGuard({ user, children }: { user: User; children: React.ReactNode }) {
  if (!user.is_admin) {
    return <Navigate to="/repos" replace />
  }
  return <>{children}</>
}

function isAnonRepoPath(path: string): boolean {
  const parts = path.split('/').filter(Boolean)
  if (parts.length < 2) return false
  const reserved = new Set([
    'login', 'register', 'forgot', 'reset', 'verify-email',
    'repos', 'search', 'discover', 'packages', 'import',
    'settings', 'account', 'orgs', 'catalog', 'api', 'assets',
  ])
  return !reserved.has(parts[0])
}
