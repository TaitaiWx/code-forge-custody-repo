import { Button, Card, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Wiki, type WikiPage } from '../api'
import Markdown from '../components/Markdown'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'
import viewStyles from './Wiki.module.css'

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
    <div className={viewStyles['wiki-list-section']}>
      <header className={viewStyles['wiki-list-split']}>
        <h2 className={viewStyles['wiki-list-subheading']}>{t('wiki.title')}</h2>
        <Button variant="outline" color="neutral" size="small" onClick={() => navigate(`/${owner}/${name}/wiki/edit/Home`)} >
          {t('wiki.new')}
        </Button>
      </header>
      {error && <div className="validation-message">{error}</div>}
      {pages === null ? (
        <div className="quiet-copy">{t('common.loading')}</div>
      ) : pages.length === 0 ? (
        <Card padding="none" className={viewStyles['wiki-list-content']}>
          <div className="supporting-copy">{t('wiki.empty')}</div>
          <Button variant="solid" size="small"
            onClick={() => navigate(`/${owner}/${name}/wiki/edit/Home`)}
            className={viewStyles['wiki-list-action']}
          >
            {t('wiki.new')}
          </Button>
        </Card>
      ) : (
        <Card padding="none" className="rows">
          {pages.map((p) => (
            <Link key={p.name} to={`/${owner}/${name}/wiki/${encodeURIComponent(p.name)}`} className={`row-hover ${viewStyles['wiki-list-link']}`}>
              <div className={viewStyles['wiki-list-content-2']}>{p.name}</div>
              <div className={viewStyles['wiki-list-detail']}>
                {p.updated_by && <>Edited by {p.updated_by} · </>}
                {p.updated_at && <RelativeTime date={p.updated_at} />}
              </div>
            </Link>
          ))}
        </Card>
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
    <div className={viewStyles['wiki-list-section']}>
      <header className={viewStyles['wiki-page-view-split']}>
        <div className={viewStyles['wiki-page-view-row']}>
          <Link to={`/${owner}/${name}/wiki`} className={viewStyles['wiki-page-view-link']}>← {t('wiki.title')}</Link>
          <h2 className={viewStyles['wiki-list-subheading']}>{decoded}</h2>
        </div>
        <Button variant="outline" color="neutral" size="small" onClick={() => navigate(`/${owner}/${name}/wiki/edit/${encodeURIComponent(decoded)}`)} >
          {t('wiki.edit')}
        </Button>
      </header>
      {error && <div className="validation-message">{error}</div>}
      {content === null ? (
        <div className="quiet-copy">{t('common.loading')}</div>
      ) : (
        <Card padding="none" className={viewStyles['wiki-page-view-content']}>
          <Markdown>{content || '*This page is empty.*'}</Markdown>
        </Card>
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
    <form onSubmit={handleSave} className={viewStyles['wiki-list-section']}>
      <h2 className={viewStyles['wiki-list-subheading']}>{decoded ? t('wiki.edit') : t('wiki.new')}</h2>
      <div>
        <label className="label">{t('wiki.field.name')}</label>
        <Input value={pageName} onChange={(e) => setPageName(e.target.value)}  required />
      </div>
      <div>
        <label className="label">{t('wiki.field.content')}</label>
        <Textarea value={content} onChange={(e) => setContent(e.target.value)} className={viewStyles['wiki-edit-editor']} />
      </div>
      <div>
        <label className="label">Commit message</label>
        <Input value={message} onChange={(e) => setMessage(e.target.value)}  placeholder={`Update ${pageName}`} />
      </div>
      {error && <div className="validation-message">{error}</div>}
      <div className={viewStyles['wiki-edit-split']}>
        {decoded ? (
          <Button variant="ghost" color="neutral" size="small" type="button" onClick={handleDelete} className={viewStyles['wiki-edit-action']}>{t('wiki.delete')}</Button>
        ) : <span />}
        <div className={viewStyles['wiki-edit-row']}>
          <Button variant="ghost" color="neutral" size="small" type="button"  onClick={() => navigate(-1)}>{t('common.cancel')}</Button>
          <Button variant="solid" size="small" type="submit"  disabled={submitting || !pageName.trim()}>
            {submitting ? t('common.loading') : t('wiki.save')}
          </Button>
        </div>
      </div>
    </form>
  )
}
