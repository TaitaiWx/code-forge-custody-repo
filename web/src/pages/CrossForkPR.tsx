import { Button, Card, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useParams } from 'react-router-dom'
import { ApiError, CrossForkPR, type ForkSource } from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import viewStyles from './CrossForkPR.module.css'

// Cross-fork PR form. Lets a contributor pick:
//   - source repo (fork they pushed to)
//   - source branch
//   - target branch (in the upstream repo we're already on)
// Forge imports the fork's head as a review snapshot in the upstream repository.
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
    <div className={viewStyles['cross-fork-pr-page-section']}>
      <div>
        <h1 className={viewStyles['cross-fork-pr-page-heading']}>{t('crossfork.title')}</h1>
        <p className={viewStyles['cross-fork-pr-page-description']}>{t('crossfork.help')}</p>
      </div>

      {error && <div className="validation-message">{error}</div>}

      {sources.length <= 1 && (
        <Card padding="none" className={viewStyles['cross-fork-pr-page-detail']}>
          {t('crossfork.noForks')}
        </Card>
      )}

      {sources.length > 1 && (
        <form onSubmit={submit} className={viewStyles['cross-fork-pr-page-form']}>
          <div>
            <label className="quiet-caption">{t('crossfork.sourceRepo')}</label>
            <select className={`input ${viewStyles['cross-fork-pr-page-choice']}`} required
              value={sourceID}
              onChange={(e) => setSourceID(e.target.value ? Number(e.target.value) : '')}>
              <option value="">{t('crossfork.pickFork')}</option>
              {sources.filter((s) => !s.is_root).map((s) => (
                <option key={s.id} value={s.id}>{s.owner}/{s.name}</option>
              ))}
            </select>
          </div>

          <div className={viewStyles['cross-fork-pr-page-grid']}>
            <div>
              <label className="quiet-caption">{t('crossfork.sourceBranch')}</label>
              <Input className={viewStyles['cross-fork-pr-page-field']} placeholder="feature-x"
                value={sourceBranch} onChange={(e) => setSourceBranch(e.target.value)} />
            </div>
            <div>
              <label className="quiet-caption">{t('crossfork.targetBranch')}</label>
              <Input className={viewStyles['cross-fork-pr-page-field']}
                value={targetBranch} onChange={(e) => setTargetBranch(e.target.value)} />
            </div>
          </div>

          <div>
            <label className="quiet-caption">{t('crossfork.titleField')}</label>
            <Input className={viewStyles['cross-fork-pr-page-choice']} required maxLength={120}
              value={title} onChange={(e) => setTitle(e.target.value)} />
          </div>

          <div>
            <label className="quiet-caption">{t('crossfork.descField')}</label>
            <Textarea className={viewStyles['cross-fork-pr-page-choice']} rows={5}
              value={description} onChange={(e) => setDescription(e.target.value)} />
          </div>

          <Button type="submit" variant="solid" size="small" disabled={busy} className={viewStyles['cross-fork-pr-page-action']}>
            {busy ? t('crossfork.creating') : t('crossfork.submit')}
          </Button>
        </form>
      )}
    </div>
  )
}
