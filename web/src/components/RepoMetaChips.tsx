import { useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { RepoLicenseAPI, RepoTopics, RepoContributors } from '../api'
import viewStyles from './RepoMetaChips.module.css'
import { Icon } from './Icon'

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
    <div className={viewStyles['row']}>
      {license?.spdx && (
        <Link to={`/${owner}/${name}/blob/HEAD/${license.path}`}
          className={viewStyles['link']}>
          <Icon name="file" size={12} /> {license.spdx}
        </Link>
      )}
      {topics.map((t) => (
        <Link key={t} to={`/discover?topic=${encodeURIComponent(t)}`}
          className={viewStyles['link-2']}>
          {t}
        </Link>
      ))}
      {contribCount !== null && contribCount > 0 && (
        <Link to={`/${owner}/${name}/contributors`}
          className={viewStyles['link-muted']}>
          {contribCount} contributors
        </Link>
      )}
    </div>
  )
}
