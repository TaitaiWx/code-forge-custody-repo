import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useParams } from 'react-router-dom'
import { ApiError, CrossForkPR, type ForkSource } from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'

// Cross-fork PR form. Lets a contributor pick:
//   - source repo (fork they pushed to)
//   - source branch
//   - target branch (in the upstream repo we're already on)
// And opens a PR whose head is fetched into the upstream as refs/forks/<id>/<branch>.
export default function CrossForkPRPage() {
  const t = useT()
  const toast = useToast()
  const navigate = useNavigate()
  const { owner, name } = useParams<{ owner: string; name: string }>()

  const [sources, setSources] = useState<ForkSource[]>([])
  const [sourceID, setSourceID] = useState<number | ''>('')
  const [sourceBranch, setSourceBranch] = useState('')
  const [targetBranch, setTargetBranch] = useState('main')
  const [title, setTitle] = useState('')
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!owner || !name) return
    CrossForkPR.sources(owner, name).then(setSources).catch((e) =>
      setError(e instanceof ApiError ? e.message : 'load failed'))
  }, [owner, name])

  const selected = sources.find((s) => s.id === sourceID)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!owner || !name || !selected) return
    if (!sourceBranch.trim() || !title.trim()) {
      toast.error(t('crossfork.fillAll'))
      return
    }
    setBusy(true)
    try {
      const r = await CrossForkPR.create(owner, name, {
        title: title.trim(),
        description,
        source_owner: selected.owner,
        source_name: selected.name,
        source_branch: sourceBranch.trim(),
        target_branch: targetBranch.trim() || 'main',
      })
      toast.success(t('crossfork.created'))
      navigate(`/${owner}/${name}/prs/${r.number}`)
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : 'create failed')
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="max-w-2xl space-y-5">
      <div>
        <h1 className="text-lg font-semibold">{t('crossfork.title')}</h1>
        <p className="text-sm text-fg-muted mt-1">{t('crossfork.help')}</p>
      </div>

      {error && <div className="text-sm text-red-400">{error}</div>}

      {sources.length <= 1 && (
        <div className="panel p-4 text-sm text-fg-muted">
          {t('crossfork.noForks')}
        </div>
      )}

      {sources.length > 1 && (
        <form onSubmit={submit} className="space-y-3">
          <div>
            <label className="text-xs text-fg-subtle">{t('crossfork.sourceRepo')}</label>
            <select className="input w-full text-sm" required
              value={sourceID}
              onChange={(e) => setSourceID(e.target.value ? Number(e.target.value) : '')}>
              <option value="">{t('crossfork.pickFork')}</option>
              {sources.filter((s) => !s.is_root).map((s) => (
                <option key={s.id} value={s.id}>{s.owner}/{s.name}</option>
              ))}
            </select>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="text-xs text-fg-subtle">{t('crossfork.sourceBranch')}</label>
              <input className="input w-full text-sm font-mono" placeholder="feature-x"
                value={sourceBranch} onChange={(e) => setSourceBranch(e.target.value)} />
            </div>
            <div>
              <label className="text-xs text-fg-subtle">{t('crossfork.targetBranch')}</label>
              <input className="input w-full text-sm font-mono"
                value={targetBranch} onChange={(e) => setTargetBranch(e.target.value)} />
            </div>
          </div>

          <div>
            <label className="text-xs text-fg-subtle">{t('crossfork.titleField')}</label>
            <input className="input w-full text-sm" required maxLength={120}
              value={title} onChange={(e) => setTitle(e.target.value)} />
          </div>

          <div>
            <label className="text-xs text-fg-subtle">{t('crossfork.descField')}</label>
            <textarea className="input w-full text-sm" rows={5}
              value={description} onChange={(e) => setDescription(e.target.value)} />
          </div>

          <button disabled={busy} className="btn-primary text-sm">
            {busy ? t('crossfork.creating') : t('crossfork.submit')}
          </button>
        </form>
      )}
    </div>
  )
}
