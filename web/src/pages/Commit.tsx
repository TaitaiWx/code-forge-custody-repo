import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, Verify, type CommitDetail } from '../api'
import RelativeTime from '../components/RelativeTime'
import Diff from '../components/Diff'
import { repositoryPage } from '../repoPaths'
import viewStyles from './Commit.module.css'

export default function CommitView() {
  const { owner = '', name = '', hash = '' } = useParams<{ owner: string; name: string; hash: string }>()
  return <CommitContent key={JSON.stringify([owner, name, hash])} owner={owner} name={name} hash={hash} />
}

function CommitContent({ owner, name, hash }: { owner: string; name: string; hash: string }) {
  const [detail, setDetail] = useState<CommitDetail | null>(null)
  const [verify, setVerify] = useState<{ verified: boolean; signed: boolean; signer: string; method: string } | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    let active = true
    RepoApi.commit(owner, name, hash)
      .then((result) => {
        if (!active) return
        setDetail(result)
        Verify.commit(owner, name, result.commit.Hash)
          .then((verification) => { if (active) setVerify(verification) })
          .catch(() => {})
      })
      .catch((e) => { if (active) setError(e instanceof ApiError ? e.message : 'Failed') })
    return () => { active = false }
  }, [owner, name, hash])

  if (error) return <div className="validation-message">{error}</div>
  if (!detail) return <div className="quiet-copy">Loading…</div>

  return (
    <div className={viewStyles['commit-content-section']}>
      <div className={viewStyles['commit-content-section-2']}>
        <div className={viewStyles['commit-content-row']}>
          <h2 className={viewStyles['commit-content-subheading']}>{detail.commit.Subject}</h2>
          {verify && verify.signed && (
            <span className={
              `${viewStyles['commit-content-detail']} ` +
              (verify.verified
                ? viewStyles['commit-content-success']
                : viewStyles['commit-content-warning'])
            } title={verify.signer || ''}>
              {verify.verified ? '✓ signature verified' : 'signed'}
            </span>
          )}
        </div>
        {detail.commit.Body && (
          <pre className={viewStyles['commit-content-code']}>{detail.commit.Body}</pre>
        )}
        <div className={viewStyles['commit-content-row-compact']}>
          <Link to={`${repositoryPage(owner, name)}/commits/${detail.commit.Hash}`} className={viewStyles['commit-content-link']}>
            {detail.commit.Hash.slice(0, 7)}
          </Link>
          <span>{detail.commit.Author}</span>
          <span>&lt;{detail.commit.Email}&gt;</span>
          <RelativeTime date={detail.commit.Timestamp} />
        </div>
        {detail.parents.length > 0 && (
          <div className={viewStyles['commit-content-detail-compact']}>
            Parent:{' '}
            {detail.parents.map((p, i) => (
              <span key={p}>
                {i > 0 && ', '}
                <Link to={`${repositoryPage(owner, name)}/commits/${p}`} className={viewStyles['commit-content-link']}>
                  {p.slice(0, 7)}
                </Link>
              </span>
            ))}
          </div>
        )}
      </div>
      <Diff files={detail.files} />
    </div>
  )
}
