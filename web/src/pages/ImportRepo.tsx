import { Button, Card, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Import, type ImportStatus } from '../api'
import RelativeTime from '../components/RelativeTime'
import viewStyles from './ImportRepo.module.css'

export default function ImportRepoPage() {
  const navigate = useNavigate()
  const [url, setUrl] = useState('')
  const [name, setName] = useState('')
  const [token, setToken] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [history, setHistory] = useState<ImportStatus[]>([])

  async function refresh() {
    try { setHistory((await Import.list()) ?? []) } catch {}
  }
  useEffect(() => {
    refresh()
    const t = setInterval(refresh, 4000)
    return () => clearInterval(t)
  }, [])

  async function start(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const r = await Import.start({ url: url.trim(), name: name.trim() || undefined, token: token.trim() || undefined })
      setUrl(''); setName(''); setToken('')
      // Poll until done.
      pollUntilDone(r.import_id, navigate)
      refresh()
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div className={viewStyles['import-repo-page-section']}>
      <header>
        <h1 className={viewStyles['import-repo-page-heading']}>Import a repository</h1>
        <p className={viewStyles['import-repo-page-description']}>Clone any public git URL or paste a GitHub PAT to import a private repo.</p>
      </header>
      <form onSubmit={start} className={`panel ${viewStyles['import-repo-page-form']}`}>
        <div>
          <label className="label">Source URL</label>
          <Input value={url} onChange={(e) => setUrl(e.target.value)} className={viewStyles['import-repo-page-field']} placeholder="https://github.com/owner/repo.git" required />
        </div>
        <div>
          <label className="label">Name on this instance (optional)</label>
          <Input value={name} onChange={(e) => setName(e.target.value)}  placeholder="defaults to last path segment" />
        </div>
        <div>
          <label className="label">Auth token (optional, for private repos)</label>
          <Input value={token} onChange={(e) => setToken(e.target.value)} type="password" className={viewStyles['import-repo-page-field']} placeholder="GitHub PAT or other" />
        </div>
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['import-repo-page-content']}>
          <Button variant="solid" size="small" type="submit"  disabled={submitting || !url.trim()}>
            {submitting ? 'Starting…' : 'Begin import'}
          </Button>
        </div>
      </form>

      <section className={viewStyles['import-repo-page-section-2']}>
        <h2 className={viewStyles['import-repo-page-subheading']}>Recent imports</h2>
        {history.length === 0 ? (
          <div className="quiet-copy">No imports yet.</div>
        ) : (
          <Card padding="none" className="rows">
            {history.map((im) => (
              <div key={im.id} className={viewStyles['import-repo-page-toolbar']}>
                <div className="flexible-content">
                  <div className={viewStyles['import-repo-page-title']}>{im.url}</div>
                  <div className={viewStyles['import-repo-page-detail']}>
                    <span className={
                      im.status === 'success' ? viewStyles['import-repo-page-success'] :
                      im.status === 'failure' ? viewStyles['import-repo-page-error'] :
                      viewStyles['import-repo-page-warning']
                    }>{im.status}</span>
                    {im.error && <> · {im.error}</>}
                    {' · '}<RelativeTime date={im.created_at} />
                  </div>
                </div>
              </div>
            ))}
          </Card>
        )}
      </section>
    </div>
  )
}

async function pollUntilDone(id: number, navigate: (to: string) => void) {
  for (let i = 0; i < 60; i++) {
    try {
      const s = await Import.status(id)
      if (s.status === 'success' && s.target_repo_id) {
        // Look up the repo via /api/admin/repos isn't always possible; just navigate to /repos.
        navigate('/repos')
        return
      }
      if (s.status === 'failure') return
    } catch {}
    await new Promise((r) => setTimeout(r, 2000))
  }
}
