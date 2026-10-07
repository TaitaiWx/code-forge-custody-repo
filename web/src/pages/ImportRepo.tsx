import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Import, type ImportStatus } from '../api'
import RelativeTime from '../components/RelativeTime'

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
    <div className="space-y-6 max-w-2xl">
      <header>
        <h1 className="text-xl font-semibold">Import a repository</h1>
        <p className="text-sm text-fg-muted mt-1">Clone any public git URL or paste a GitHub PAT to import a private repo.</p>
      </header>
      <form onSubmit={start} className="panel p-5 space-y-4">
        <div>
          <label className="label">Source URL</label>
          <input value={url} onChange={(e) => setUrl(e.target.value)} className="input font-mono" placeholder="https://github.com/owner/repo.git" required />
        </div>
        <div>
          <label className="label">Name on this instance (optional)</label>
          <input value={name} onChange={(e) => setName(e.target.value)} className="input" placeholder="defaults to last path segment" />
        </div>
        <div>
          <label className="label">Auth token (optional, for private repos)</label>
          <input value={token} onChange={(e) => setToken(e.target.value)} type="password" className="input font-mono" placeholder="GitHub PAT or other" />
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary" disabled={submitting || !url.trim()}>
            {submitting ? 'Starting…' : 'Begin import'}
          </button>
        </div>
      </form>

      <section className="space-y-3">
        <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Recent imports</h2>
        {history.length === 0 ? (
          <div className="text-sm text-fg-subtle">No imports yet.</div>
        ) : (
          <div className="panel rows">
            {history.map((im) => (
              <div key={im.id} className="p-3 text-sm flex items-center justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <div className="font-mono truncate">{im.url}</div>
                  <div className="text-xs text-fg-subtle mt-1">
                    <span className={
                      im.status === 'success' ? 'text-emerald-400' :
                      im.status === 'failure' ? 'text-red-400' :
                      'text-amber-400'
                    }>{im.status}</span>
                    {im.error && <> · {im.error}</>}
                    {' · '}<RelativeTime date={im.created_at} />
                  </div>
                </div>
              </div>
            ))}
          </div>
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
