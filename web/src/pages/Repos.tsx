import { Button, Card, Input, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, Repos as RepoApi, type Org, type Repo, type User } from '../api'
import RepoCard from '../components/RepoCard'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import viewStyles from './Repos.module.css'

export default function Repos({ user }: { user: User }) {
  const t = useT()
  useDocumentTitle(t('repos.title'))
  const [repos, setRepos] = useState<Repo[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [showForm, setShowForm] = useState(false)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [isPrivate, setIsPrivate] = useState(true)
  const [owner, setOwner] = useState(user.username)
  const [orgs, setOrgs] = useState<Org[]>([])

  useEffect(() => { OrgsApi.mine().then(setOrgs).catch(() => setOrgs([])) }, [])

  async function refresh() {
    try {
      const list = await RepoApi.list()
      setRepos(list ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load repos')
    }
  }

  useEffect(() => {
    refresh()
  }, [])

  async function handleCreate(e: FormEvent) {
    e.preventDefault()
    setCreating(true)
    setError(null)
    try {
      // Use direct fetch to send the optional owner field.
      const r = await fetch('/api/repos', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json', ...(await csrfHeader()) },
        body: JSON.stringify({
          name: name.trim(), description: description.trim(), is_private: isPrivate,
          owner: owner !== user.username ? owner : '',
        }),
      })
      if (!r.ok) throw new ApiError(r.status, (await r.json()).error || 'Create failed')
      setName(''); setDescription(''); setShowForm(false); refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Create failed')
    } finally {
      setCreating(false)
    }
  }

  return (
    <div className={viewStyles['section']}>
      <div className={viewStyles['split']}>
        <div>
          <h1 className={viewStyles['heading']}>{t('repos.title')}</h1>
          <p className={viewStyles['description']}>{t('repos.subtitle')}</p>
        </div>
        <Button variant="outline" color="neutral" size="small" onClick={() => setShowForm((v) => !v)} >
          {showForm ? t('common.cancel') : t('repos.new')}
        </Button>
      </div>

      {showForm && (
        <form onSubmit={handleCreate} className={`panel ${viewStyles['form']}`}>
          <div className={viewStyles['grid']}>
            <div>
              <label className="label">{t('repos.field.owner')}</label>
              <Select size="small" value={owner} onChange={(value) => setOwner(value)} >
                <SelectItem value={user.username}>{user.username} (me)</SelectItem>
                {orgs.map((o) => <SelectItem key={o.id} value={o.name}>{o.name} (org)</SelectItem>)}
              </Select>
            </div>
            <div>
              <label className="label">{t('repos.field.name')}</label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}

                placeholder="my-project"
                pattern="[A-Za-z0-9._\-]+"
                required
                autoFocus
              />
            </div>
            <div>
              <label className="label">{t('repos.field.visibility')}</label>
              <Select size="small"
                value={isPrivate ? 'private' : 'public'}
                onChange={(value) => setIsPrivate(value === 'private')}

              >
                <SelectItem value="private">{t('repos.visibility.private')}</SelectItem>
                <SelectItem value="public">{t('repos.visibility.public')}</SelectItem>
              </Select>
            </div>
          </div>
          <div>
            <label className="label">{t('repos.field.description')}</label>
            <Input
              value={description}
              onChange={(e) => setDescription(e.target.value)}

            />
          </div>
          <div className={viewStyles['row']}>
            <Button variant="ghost" color="neutral" size="small" type="button"  onClick={() => setShowForm(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="solid" size="small" type="submit"  disabled={creating || !name.trim()}>
              {creating ? t('repos.creating') : t('repos.create')}
            </Button>
          </div>
        </form>
      )}

      {error && (
        <div className={viewStyles['status']}>
          {error}
        </div>
      )}

      <Card padding="none" className="rows">
        {repos === null ? (
          <div className={viewStyles['detail']}>{t('common.loading')}</div>
        ) : repos.length === 0 ? (
          <EmptyRepos onCreate={() => setShowForm(true)} username={user.username} />
        ) : (
          repos.map((r) => <RepoCard key={r.id} repo={r} />)
        )}
      </Card>

    </div>
  )
}

function EmptyRepos({ onCreate, username }: { onCreate: () => void; username: string }) {
  const t = useT()
  const host = typeof window !== 'undefined' ? window.location.host : 'host:8080'
  const httpURL = `${typeof window !== 'undefined' ? window.location.protocol : 'http:'}//${host}/${username}/<repo>.git`
  return (
    <div className={viewStyles['empty-repos-section']}>
      <div>
        <div className={viewStyles['empty-repos-content']}>{t('empty.repos.title')}</div>
        <div className={viewStyles['empty-repos-detail']}>{t('empty.repos.help')}</div>
      </div>

      <ol className={viewStyles['empty-repos-ordered-list']}>
        <li className={viewStyles['empty-repos-item']}>
          <span className={viewStyles['empty-repos-identifier']}>1</span>
          <div className={viewStyles['empty-repos-content-2']}>
            <div className={viewStyles['empty-repos-content-3']}>{t('empty.repos.step1')}</div>
            <Button variant="solid" size="small" onClick={onCreate} className={viewStyles['empty-repos-action']}>+ {t('repos.new')}</Button>
          </div>
        </li>
        <li className={viewStyles['empty-repos-item']}>
          <span className={viewStyles['empty-repos-identifier']}>2</span>
          <div className={viewStyles['empty-repos-content-2']}>
            <div className={viewStyles['empty-repos-content-3']}>{t('empty.repos.step2')}</div>
            <Link to="/settings/keys" className={`btn-secondary ${viewStyles['empty-repos-action']}`}>{t('nav.settings')} → SSH</Link>
          </div>
        </li>
        <li className={viewStyles['empty-repos-item']}>
          <span className={viewStyles['empty-repos-identifier']}>3</span>
          <div className="flexible-content">
            <div className={viewStyles['empty-repos-content-3']}>{t('empty.repos.step3')}</div>
            <div className={viewStyles['empty-repos-detail-flow']}>{t('empty.repos.cli')}:</div>
            <code className={viewStyles['empty-repos-code']}>
{`git clone ${httpURL}
cd <repo>
git push origin main`}
            </code>
          </div>
        </li>
      </ol>
    </div>
  )
}
