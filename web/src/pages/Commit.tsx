import { Alert, Badge, LoadingState, TextLink } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, Verify, type CommitDetail } from '../api'
import RevisionRuns from '../components/RevisionRuns'
import { useRepositoryAccess } from '../repoAccess'
import { useT } from '../i18n'
import RelativeTime from '../components/RelativeTime'
import Diff from '../components/Diff'
import { repositoryPage } from '../repoPaths'
import viewStyles from './Commit.module.css'

export default function CommitView() {
  const { owner = '', name = '', hash = '' } = useParams<{ owner: string; name: string; hash: string }>()
  return <CommitContent key={JSON.stringify([owner, name, hash])} owner={owner} name={name} hash={hash} />
}

function CommitContent({ owner, name, hash }: { owner: string; name: string; hash: string }) {
  const t = useT()
  const { viewer } = useRepositoryAccess()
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

  if (error) return <Alert color="danger">{error}</Alert>
  if (!detail) return <LoadingState label={t('common.loading')} />

  return (
    <article className={viewStyles.commit}>
      <div className={viewStyles.overview}>
        <header>
          <p className={viewStyles.sha}><code>{detail.commit.Hash}</code>
            {verify?.signed && <Badge title={verify.signer} color={verify.verified ? 'success' : 'neutral'}
              variant="subtle" size="small">{t(verify.verified ? 'revision.verified' : 'revision.signed')}</Badge>}
          </p>
          <h2>{detail.commit.Subject}</h2>
          {detail.commit.Body && <pre>{detail.commit.Body}</pre>}
          <p className={viewStyles.byline}>
            <strong title={detail.commit.Email}>{detail.commit.Author}</strong>
            <RelativeTime date={detail.commit.Timestamp} />
          </p>
          {detail.parents.length > 0 && <div className={viewStyles.parents}>
            {t('revision.parents')}
            <ul className="record-list">
              {detail.parents.map(parent => <li key={parent}><TextLink asChild>
                <Link to={repositoryPage(owner, name) + '/commits/' + parent}><code>{parent.slice(0, 8)}</code></Link>
              </TextLink></li>)}
            </ul>
          </div>}
        </header>
        {viewer && <RevisionRuns owner={owner} name={name} sha={detail.commit.Hash} context="commit" />}
      </div>
      <h3 className={viewStyles.files}>{t('revision.files')} <Badge variant="subtle" color="neutral" content={detail.files.length} /></h3>
      <Diff files={detail.files} />
    </article>
  )
}
