import { Alert, Button, LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Navigate, useParams } from 'react-router-dom'
import { Repos } from '../api'
import { useT } from '../i18n'
import { repositoryPage } from '../repoPaths'

export default function RepoRedirectToDefault({ to }: { to: string }) {
  const { owner = '', name = '' } = useParams()
  const t = useT()
  const [branch, setBranch] = useState('')
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    setBranch('')
    setError('')
    Repos.get(owner, name).then((repo) => { if (current) setBranch(repo.default_branch || 'main') })
      .catch((err: unknown) => { if (current) setError(err instanceof Error ? err.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, attempt, t])
  if (error) return <Alert color="danger" action={<Button onClick={() => setAttempt(attempt + 1)}>{t('workspace.retry')}</Button>}>{error}</Alert>
  if (!branch) return <LoadingState label={t('common.loading')} />
  return <Navigate to={`${repositoryPage(owner, name)}/${to}/${encodeURIComponent(branch)}`} replace />
}
