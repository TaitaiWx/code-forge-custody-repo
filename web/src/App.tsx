import { LoadingState } from 'minerva-design'
import { lazy, Suspense, useEffect, useState } from 'react'
import { useLocation } from 'react-router-dom'
import { Auth, type User } from './api'
import Login from './pages/Login'
import { ForgotPasswordPage, ResetPasswordPage, VerifyEmailPage } from './pages/Recovery'
import SetupPage, { useNeedsSetup } from './pages/Setup'
import RegisterPage from './pages/Register'
import Landing from './pages/Landing'
import viewStyles from './App.module.css'

const WorkspaceRoutes = lazy(() => import('./WorkspaceRoutes'))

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
  if (!user) {
    if (location.pathname === '/') return <Landing />
    if (location.pathname === '/login') return <Login onLogin={setUser} />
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
