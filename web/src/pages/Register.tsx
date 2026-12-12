import { Alert, LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { SiteInfo, type User } from '../api'
import AuthLayout, { BackToLogin } from '../components/AuthLayout'
import CreateAccountForm from '../components/CreateAccountForm'
import { useT } from '../i18n'

export default function RegisterPage({ onLogin }: { onLogin: (user: User) => void }) {
  const t = useT()
  const [status, setStatus] = useState<'loading' | 'open' | 'closed' | 'error'>('loading')
  useEffect(() => {
    let mounted = true
    SiteInfo.get().then((info) => {
      if (mounted) setStatus(info.allow_registration ? 'open' : 'closed')
    }).catch(() => { if (mounted) setStatus('error') })
    return () => { mounted = false }
  }, [])

  return (
    <AuthLayout title={t('register.title')} icon="user" description={status === 'open' ? t('auth.registerHelp') : undefined}>
      {status === 'loading' && <LoadingState size="small" label={t('common.loading')} />}
      {status === 'closed' && <Alert variant="subtle" color="warning" size="small">{t('register.disabled')}</Alert>}
      {status === 'error' && <Alert variant="subtle" color="danger" size="small">{t('auth.accountError')}</Alert>}
      {status === 'open' && <CreateAccountForm onLogin={onLogin} />}
      <BackToLogin />
    </AuthLayout>
  )
}
