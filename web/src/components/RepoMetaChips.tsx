import { useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { RepoLicenseAPI, RepoTopics, RepoContributors } from '../api'

// Compact row of chips below the repo title: license + topic tags + contributor count.
export default function RepoMetaChips({ owner, name }: { owner: string; name: string }) {
  const [license, setLicense] = useState<{ spdx: string; path: string } | null>(null)
  const [topics, setTopics] = useState<string[]>([])
  const [contribCount, setContribCount] = useState<number | null>(null)

  useEffect(() => {
    RepoLicenseAPI.get(owner, name).then(setLicense).catch(() => setLicense(null))
    RepoTopics.list(owner, name).then((r) => setTopics(r.topics || [])).catch(() => {})
    RepoContributors.list(owner, name, 200)
      .then((c) => setContribCount(c.length))
      .catch(() => setContribCount(null))
  }, [owner, name])

  if ((!license?.spdx) && topics.length === 0 && !contribCount) return null

  return (
    <div className="flex flex-wrap items-center gap-1.5 text-xs">
      {license?.spdx && (
        <Link to={`/${owner}/${name}/blob/HEAD/${license.path}`}
          className="px-1.5 py-0.5 bg-bg-subtle border border-line rounded text-fg-muted hover:text-fg">
          📄 {license.spdx}
        </Link>
      )}
      {topics.map((t) => (
        <Link key={t} to={`/discover?topic=${encodeURIComponent(t)}`}
          className="px-1.5 py-0.5 bg-accent/10 text-accent rounded hover:bg-accent/20">
          {t}
        </Link>
      ))}
      {contribCount !== null && contribCount > 0 && (
        <Link to={`/${owner}/${name}/contributors`}
          className="ml-auto text-fg-subtle hover:text-fg">
          {contribCount} contributors
        </Link>
      )}
    </div>
  )
}
