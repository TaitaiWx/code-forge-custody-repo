import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Wiki, type WikiPage } from '../api'
import Markdown from '../components/Markdown'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'

export default function WikiList() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [pages, setPages] = useState<WikiPage[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const navigate = useNavigate()

  async function refresh() {
    try {
      setPages(await Wiki.list(owner, name))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  useEffect(() => {
    refresh()
  }, [owner, name])

  return (
    <div className="space-y-4">
      <header className="flex items-baseline justify-between flex-wrap gap-3">
        <h2 className="text-lg font-semibold">{t('wiki.title')}</h2>
        <button onClick={() => navigate(`/${owner}/${name}/wiki/edit/Home`)} className="btn-secondary">
          {t('wiki.new')}
        </button>
      </header>
      {error && <div className="text-sm text-red-400">{error}</div>}
      {pages === null ? (
        <div className="text-sm text-fg-subtle">{t('common.loading')}</div>
      ) : pages.length === 0 ? (
        <div className="panel p-8 text-center">
          <div className="text-sm text-fg-muted">{t('wiki.empty')}</div>
          <button
            onClick={() => navigate(`/${owner}/${name}/wiki/edit/Home`)}
            className="btn-primary mt-3"
          >
            {t('wiki.new')}
          </button>
        </div>
      ) : (
        <div className="panel rows">
          {pages.map((p) => (
            <Link key={p.name} to={`/${owner}/${name}/wiki/${encodeURIComponent(p.name)}`} className="block p-4 row-hover">
              <div className="font-medium text-fg">{p.name}</div>
              <div className="text-xs text-fg-subtle mt-1">
                {p.updated_by && <>Edited by {p.updated_by} · </>}
                {p.updated_at && <RelativeTime date={p.updated_at} />}
              </div>
            </Link>
          ))}
        </div>
      )}
    </div>
  )
}

export function WikiPageView() {
  const t = useT()
  const { owner = '', name = '', page = '' } = useParams<{ owner: string; name: string; page: string }>()
  const decoded = decodeURIComponent(page)
  const [content, setContent] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const navigate = useNavigate()

  useEffect(() => {
    Wiki.get(owner, name, decoded)
      .then((r) => setContent(r.content))
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, decoded])

  return (
    <div className="space-y-4">
      <header className="flex items-baseline justify-between">
        <div className="flex items-baseline gap-3">
          <Link to={`/${owner}/${name}/wiki`} className="text-fg-muted text-sm hover:text-fg">← {t('wiki.title')}</Link>
          <h2 className="text-lg font-semibold">{decoded}</h2>
        </div>
        <button onClick={() => navigate(`/${owner}/${name}/wiki/edit/${encodeURIComponent(decoded)}`)} className="btn-secondary">
          {t('wiki.edit')}
        </button>
      </header>
      {error && <div className="text-sm text-red-400">{error}</div>}
      {content === null ? (
        <div className="text-sm text-fg-subtle">{t('common.loading')}</div>
      ) : (
        <div className="panel p-6">
          <Markdown>{content || '*This page is empty.*'}</Markdown>
        </div>
      )}
    </div>
  )
}

export function WikiEdit() {
  const t = useT()
  const { owner = '', name = '', page = '' } = useParams<{ owner: string; name: string; page: string }>()
  const navigate = useNavigate()
  const decoded = decodeURIComponent(page)
  const [pageName, setPageName] = useState(decoded)
  const [content, setContent] = useState('')
  const [message, setMessage] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  useEffect(() => {
    if (decoded) {
      Wiki.get(owner, name, decoded).then((r) => setContent(r.content)).catch(() => {})
    }
  }, [owner, name, decoded])

  async function handleSave(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      await Wiki.put(owner, name, pageName, { content, message })
      navigate(`/${owner}/${name}/wiki/${encodeURIComponent(pageName)}`)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Save failed')
      setSubmitting(false)
    }
  }
  async function handleDelete() {
    if (!(await confirm(`Delete wiki page ${pageName}?`))) return
    try {
      await Wiki.remove(owner, name, decoded)
      navigate(`/${owner}/${name}/wiki`)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Delete failed')
    }
  }

  return (
    <form onSubmit={handleSave} className="space-y-4">
      <h2 className="text-lg font-semibold">{decoded ? t('wiki.edit') : t('wiki.new')}</h2>
      <div>
        <label className="label">{t('wiki.field.name')}</label>
        <input value={pageName} onChange={(e) => setPageName(e.target.value)} className="input" required />
      </div>
      <div>
        <label className="label">{t('wiki.field.content')}</label>
        <textarea value={content} onChange={(e) => setContent(e.target.value)} className="input font-mono text-xs h-72" />
      </div>
      <div>
        <label className="label">Commit message</label>
        <input value={message} onChange={(e) => setMessage(e.target.value)} className="input" placeholder={`Update ${pageName}`} />
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="flex justify-between gap-2 flex-wrap">
        {decoded ? (
          <button type="button" onClick={handleDelete} className="btn-ghost text-red-400">{t('wiki.delete')}</button>
        ) : <span />}
        <div className="flex gap-2">
          <button type="button" className="btn-ghost" onClick={() => navigate(-1)}>{t('common.cancel')}</button>
          <button type="submit" className="btn-primary" disabled={submitting || !pageName.trim()}>
            {submitting ? t('common.loading') : t('wiki.save')}
          </button>
        </div>
      </div>
    </form>
  )
}
