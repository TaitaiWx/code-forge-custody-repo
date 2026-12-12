import { LoadingState } from 'minerva-design'
import { lazy, Suspense, useEffect, useState } from 'react'
import { Navigate, useLocation } from 'react-router-dom'
import { Auth, type User } from './api'
import Login from './pages/Login'
import { ForgotPasswordPage, ResetPasswordPage, VerifyEmailPage } from './pages/Recovery'
import SetupPage, { useNeedsSetup } from './pages/Setup'
import RegisterPage from './pages/Register'
import viewStyles from './App.module.css'

const Landing = lazy(() => import('./pages/Landing'))
const ApiDocs = lazy(() => import('./pages/ApiDocs'))
const WorkspaceRoutes = lazy(() => import('./WorkspaceRoutes'))

function workspaceDestination(state: { from?: { pathname?: string; search?: string; hash?: string } } | null) {
  const from = state?.from
  if (!from?.pathname || !/^\/(?!\/)/.test(from.pathname) || from.pathname.includes('\\')) return '/repos'
  return from.pathname + (from.search || '') + (from.hash || '')
}

export default function App() {
  const [user, setUser] = useState<User | null | undefined>(undefined)
  const location = useLocation()
  const setup = useNeedsSetup()

  useEffect(() => {
    Auth.me().then(setUser).catch(() => setUser(null))
  }, [])

  const loading = <div className={viewStyles.detail}><LoadingState size="medium" /></div>
  if (user === undefined || setup.loading) return loading
  if (setup.needs && !user) {
    return <SetupPage onLogin={setUser} />
  }
  if (location.pathname === '/login') {
    const destination = workspaceDestination(location.state)
    return user ? <Navigate to={destination} replace /> : <Login onLogin={setUser} returnTo={destination} />
  }
  if (!user) {
    if (location.pathname === '/') return <Suspense fallback={loading}><Landing /></Suspense>
    if (location.pathname === '/docs') return <Suspense fallback={loading}><ApiDocs standalone /></Suspense>
    if (location.pathname === '/register') return <RegisterPage onLogin={setUser} />
    if (location.pathname === '/forgot') return <ForgotPasswordPage />
    if (location.pathname === '/reset') return <ResetPasswordPage />
    if (location.pathname === '/verify-email') return <VerifyEmailPage />
  }

  return (
    <Suspense fallback={loading}>
      <WorkspaceRoutes user={user} onLogout={() => setUser(null)} />
    </Suspense>
  )
}
