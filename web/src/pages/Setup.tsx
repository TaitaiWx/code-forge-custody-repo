import { useEffect, useState } from 'react'
import { Setup, type User } from '../api'
import AuthLayout from '../components/AuthLayout'
import CreateAccountForm from '../components/CreateAccountForm'
import { useT } from '../i18n'

export default function SetupPage({ onLogin }: { onLogin: (user: User) => void }) {
  const t = useT()
  return (
    <AuthLayout setup title={t('setup.title')} description={t('setup.help')} icon="settings">
      <CreateAccountForm initialSetup onLogin={onLogin} />
    </AuthLayout>
  )
}

export function useNeedsSetup(): { loading: boolean; needs: boolean | null } {
  const [s, setS] = useState<{ loading: boolean; needs: boolean | null }>({ loading: true, needs: null })
  useEffect(() => {
    Setup.status()
      .then((r) => setS({ loading: false, needs: r.needs_setup }))
      .catch(() => setS({ loading: false, needs: false }))
  }, [])
  return s
}
