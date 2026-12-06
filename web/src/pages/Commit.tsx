import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, Verify, type CommitDetail } from '../api'
import RelativeTime from '../components/RelativeTime'
import Diff from '../components/Diff'
import { repositoryPage } from '../repoPaths'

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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!detail) return <div className="text-sm text-fg-subtle">Loading…</div>

  return (
    <div className="space-y-5">
      <div className="space-y-2">
        <div className="flex items-baseline gap-3">
          <h2 className="text-lg font-semibold">{detail.commit.Subject}</h2>
          {verify && verify.signed && (
            <span className={
              'text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 ' +
              (verify.verified
                ? 'bg-emerald-950/40 text-emerald-300 border border-emerald-900/50'
                : 'bg-amber-950/40 text-amber-300 border border-amber-900/50')
            } title={verify.signer || ''}>
              {verify.verified ? '✓ signature verified' : 'signed'}
            </span>
          )}
        </div>
        {detail.commit.Body && (
          <pre className="whitespace-pre-wrap text-sm text-fg-muted font-sans">{detail.commit.Body}</pre>
        )}
        <div className="text-xs text-fg-subtle font-mono flex gap-3">
          <Link to={`${repositoryPage(owner, name)}/commits/${detail.commit.Hash}`} className="hover:text-fg">
            {detail.commit.Hash.slice(0, 7)}
          </Link>
          <span>{detail.commit.Author}</span>
          <span>&lt;{detail.commit.Email}&gt;</span>
          <RelativeTime date={detail.commit.Timestamp} />
        </div>
        {detail.parents.length > 0 && (
          <div className="text-xs text-fg-subtle font-mono">
            Parent:{' '}
            {detail.parents.map((p, i) => (
              <span key={p}>
                {i > 0 && ', '}
                <Link to={`${repositoryPage(owner, name)}/commits/${p}`} className="hover:text-fg">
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
