import { useEffect, useState } from 'react'
import { Navigate, useParams } from 'react-router-dom'
import { Repos } from '../api'
import { repositoryPage } from '../repoPaths'
import viewStyles from './RepoRedirect.module.css'

// Resolves bare repo subroutes (e.g. `/owner/name/commits` with no branch
// segment) to their default-branch equivalent (`/owner/name/commits/branch/main`).
// Without this, those URLs render blank because the route children don't match.
//
// Usage:
//   <Route path="commits" element={<RepoRedirectToDefault to="commits/branch" />} />
//   <Route path="tree" element={<RepoRedirectToDefault to="tree" />} />
export default function RepoRedirectToDefault({ to }: { to: string }) {
  const { owner, name } = useParams<{ owner: string; name: string }>()
  const [branch, setBranch] = useState<string | null>(null)
  const [error, setError] = useState(false)

  useEffect(() => {
    if (!owner || !name) return
    Repos.get(owner, name)
      .then((r) => setBranch(r.default_branch || 'main'))
      .catch(() => { setError(true); setBranch('main') })
  }, [owner, name])

  if (error || !branch || !owner || !name) {
    return (
      <div className={viewStyles['repo-redirect-to-default-detail']}>Loading…</div>
    )
  }
  return <Navigate to={`${repositoryPage(owner, name)}/${to}/${encodeURIComponent(branch)}`} replace />
}
