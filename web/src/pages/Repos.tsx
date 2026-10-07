import { FormEvent, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, Repos as RepoApi, type Org, type Repo, type User } from '../api'
import RepoCard from '../components/RepoCard'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'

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
    <div className="space-y-6">
      <div className="flex flex-wrap items-baseline justify-between gap-3">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">{t('repos.title')}</h1>
          <p className="text-sm text-fg-muted mt-1">{t('repos.subtitle')}</p>
        </div>
        <button onClick={() => setShowForm((v) => !v)} className="btn-secondary">
          {showForm ? t('common.cancel') : t('repos.new')}
        </button>
      </div>

      {showForm && (
        <form onSubmit={handleCreate} className="panel p-5 space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <div>
              <label className="label">{t('repos.field.owner')}</label>
              <select value={owner} onChange={(e) => setOwner(e.target.value)} className="input">
                <option value={user.username}>{user.username} (me)</option>
                {orgs.map((o) => <option key={o.id} value={o.name}>{o.name} (org)</option>)}
              </select>
            </div>
            <div>
              <label className="label">{t('repos.field.name')}</label>
              <input
                value={name}
                onChange={(e) => setName(e.target.value)}
                className="input"
                placeholder="my-project"
                pattern="[A-Za-z0-9._\-]+"
                required
                autoFocus
              />
            </div>
            <div>
              <label className="label">{t('repos.field.visibility')}</label>
              <select
                value={isPrivate ? 'private' : 'public'}
                onChange={(e) => setIsPrivate(e.target.value === 'private')}
                className="input"
              >
                <option value="private">{t('repos.visibility.private')}</option>
                <option value="public">{t('repos.visibility.public')}</option>
              </select>
            </div>
          </div>
          <div>
            <label className="label">{t('repos.field.description')}</label>
            <input
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              className="input"
            />
          </div>
          <div className="flex justify-end gap-2 pt-1">
            <button type="button" className="btn-ghost" onClick={() => setShowForm(false)}>
              {t('common.cancel')}
            </button>
            <button type="submit" className="btn-primary" disabled={creating || !name.trim()}>
              {creating ? t('repos.creating') : t('repos.create')}
            </button>
          </div>
        </form>
      )}

      {error && (
        <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">
          {error}
        </div>
      )}

      <div className="panel rows">
        {repos === null ? (
          <div className="p-5 text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : repos.length === 0 ? (
          <EmptyRepos onCreate={() => setShowForm(true)} username={user.username} />
        ) : (
          repos.map((r) => <RepoCard key={r.id} repo={r} />)
        )}
      </div>

    </div>
  )
}

function EmptyRepos({ onCreate, username }: { onCreate: () => void; username: string }) {
  const t = useT()
  const host = typeof window !== 'undefined' ? window.location.host : 'host:8080'
  const httpURL = `${typeof window !== 'undefined' ? window.location.protocol : 'http:'}//${host}/${username}/<repo>.git`
  return (
    <div className="p-6 sm:p-8 space-y-5">
      <div>
        <div className="text-base font-semibold text-fg">{t('empty.repos.title')}</div>
        <div className="text-xs text-fg-subtle mt-1">{t('empty.repos.help')}</div>
      </div>

      <ol className="space-y-3 text-sm">
        <li className="flex items-start gap-3">
          <span className="inline-flex items-center justify-center w-6 h-6 rounded-full bg-accent/20 text-accent text-xs font-mono">1</span>
          <div className="flex-1">
            <div className="text-fg">{t('empty.repos.step1')}</div>
            <button onClick={onCreate} className="btn-primary text-xs mt-1.5">+ {t('repos.new')}</button>
          </div>
        </li>
        <li className="flex items-start gap-3">
          <span className="inline-flex items-center justify-center w-6 h-6 rounded-full bg-accent/20 text-accent text-xs font-mono">2</span>
          <div className="flex-1">
            <div className="text-fg">{t('empty.repos.step2')}</div>
            <Link to="/settings/keys" className="btn-secondary text-xs mt-1.5">{t('nav.settings')} → SSH</Link>
          </div>
        </li>
        <li className="flex items-start gap-3">
          <span className="inline-flex items-center justify-center w-6 h-6 rounded-full bg-accent/20 text-accent text-xs font-mono">3</span>
          <div className="flex-1 min-w-0">
            <div className="text-fg">{t('empty.repos.step3')}</div>
            <div className="mt-1.5 text-[11px] text-fg-subtle">{t('empty.repos.cli')}:</div>
            <code className="block bg-bg-subtle border border-line rounded p-2 mt-1 font-mono text-xs whitespace-pre-wrap break-all">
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
