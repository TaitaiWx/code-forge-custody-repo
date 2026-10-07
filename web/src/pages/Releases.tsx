import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useParams } from 'react-router-dom'
import { ApiError, Releases as RelApi, Tags as TagApi, type Release, type Tag } from '../api'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import StatusBadge from '../components/StatusBadge'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'

export default function ReleasesPage() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [releases, setReleases] = useState<Release[] | null>(null)
  const [tags, setTags] = useState<Tag[]>([])
  const [showForm, setShowForm] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      const [rs, ts] = await Promise.all([RelApi.list(owner, name), TagApi.list(owner, name)])
      setReleases(rs ?? [])
      setTags(ts ?? [])
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  useEffect(() => {
    refresh()
  }, [owner, name])

  return (
    <div className="space-y-6">
      <header className="flex items-baseline justify-between flex-wrap gap-3">
        <div>
          <h2 className="text-lg font-semibold">{t('releases.title')}</h2>
          <p className="text-sm text-fg-muted mt-1">
            {tags.length} tag{tags.length === 1 ? '' : 's'}
          </p>
        </div>
        <button onClick={() => setShowForm((v) => !v)} className="btn-secondary">
          {showForm ? t('common.cancel') : t('releases.new')}
        </button>
      </header>

      {showForm && (
        <NewReleaseForm
          tags={tags}
          onCancel={() => setShowForm(false)}
          onCreated={async (rel) => {
            setShowForm(false)
            await refresh()
            // Inline asset uploader could be added here
          }}
          owner={owner}
          name={name}
        />
      )}

      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="space-y-4">
        {releases === null ? (
          <div className="text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : releases.length === 0 ? (
          <div className="panel p-8 text-center text-sm text-fg-muted">
            {t('releases.empty')}
            {tags.length > 0 && (
              <div className="text-xs text-fg-subtle mt-2 font-mono">
                {tags[0].name}
              </div>
            )}
          </div>
        ) : (
          releases.map((r) => <ReleaseCard key={r.id} owner={owner} name={name} rel={r} onChange={refresh} />)
        )}
      </div>
    </div>
  )
}

function ReleaseCard({ owner, name, rel, onChange }: { owner: string; name: string; rel: Release; onChange: () => void }) {
  const t = useT()
  const [uploading, setUploading] = useState(false)
  const [editing, setEditing] = useState(false)
  const onChanged = (_updated: Release) => onChange()
  async function handleUpload(file: File) {
    setUploading(true)
    try {
      await RelApi.uploadAsset(owner, name, rel.tag, file)
      onChange()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Upload failed')
    } finally {
      setUploading(false)
    }
  }
  async function handleDelete() {
    if (!(await confirm(`Delete release ${rel.tag}?`))) return
    await RelApi.remove(owner, name, rel.tag)
    onChange()
  }
  // When `name` is missing fall back to the tag so we don't render an empty heading.
  const displayName = rel.name?.trim() ? rel.name : rel.tag
  const showSeparateTag = rel.name?.trim() && rel.name !== rel.tag
  return (
    <div className="panel p-5 space-y-3">
      <div className="flex items-baseline justify-between gap-3">
        <div>
          <div className="flex items-baseline gap-3 flex-wrap">
            <h3 className="text-base font-semibold">{displayName}</h3>
            {showSeparateTag && (
              <span className="font-mono text-sm text-accent">{rel.tag}</span>
            )}
            {rel.is_draft && <StatusBadge status="pending" />}
            {rel.is_prerelease && <span className="text-[10px] uppercase tracking-wider text-amber-400">prerelease</span>}
          </div>
          <div className="text-xs text-fg-subtle mt-1">
            by {rel.author} · <RelativeTime date={rel.created_at} />
          </div>
        </div>
        <div className="flex items-center gap-2">
          <button onClick={() => setEditing((v) => !v)} className="btn-ghost text-xs">
            {editing ? t('common.cancel') : t('common.edit') || 'Edit'}
          </button>
          <button onClick={handleDelete} className="btn-ghost text-red-400 text-xs">
            {t('common.delete')}
          </button>
        </div>
      </div>
      {editing && (
        <ReleaseEditForm rel={rel} onSaved={(updated) => { setEditing(false); onChanged(updated) }} owner={owner} name={name} />
      )}
      {rel.body && (
        <div className="text-sm">
          <Markdown>{rel.body}</Markdown>
        </div>
      )}
      <div className="space-y-2">
        <div className="text-xs text-fg-subtle">Assets</div>
        {rel.assets && rel.assets.length > 0 ? (
          <div className="rounded border border-line rows">
            {rel.assets.map((a) => (
              <div key={a.id} className="flex items-center justify-between p-2 text-sm">
                <a href={a.url} className="text-accent hover:underline font-mono">{a.name}</a>
                <span className="text-fg-subtle text-xs font-mono">
                  {formatBytes(a.size)} · {a.download_count} dl
                </span>
              </div>
            ))}
          </div>
        ) : (
          <div className="text-xs text-fg-subtle">No assets attached.</div>
        )}
        <label className="inline-flex items-center gap-2 text-xs text-fg-muted cursor-pointer">
          <input
            type="file"
            className="hidden"
            disabled={uploading}
            onChange={(e) => {
              const f = e.target.files?.[0]
              if (f) handleUpload(f)
            }}
          />
          <span className="btn-ghost">{uploading ? 'Uploading…' : '+ Attach asset'}</span>
        </label>
      </div>
    </div>
  )
}

function ReleaseEditForm({ rel, owner, name, onSaved }: { rel: Release; owner: string; name: string; onSaved: (r: Release) => void }) {
  const t = useT()
  const [title, setTitle] = useState(rel.name || '')
  const [body, setBody] = useState(rel.body || '')
  const [isDraft, setIsDraft] = useState(rel.is_draft)
  const [isPre, setIsPre] = useState(rel.is_prerelease)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  async function save(e: FormEvent) {
    e.preventDefault()
    setSubmitting(true); setError(null)
    try {
      const updated = await RelApi.update(owner, name, rel.tag, {
        name: title, body, is_draft: isDraft, is_prerelease: isPre,
      })
      onSaved(updated)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Save failed')
    } finally { setSubmitting(false) }
  }
  return (
    <form onSubmit={save} className="border border-line rounded p-3 space-y-3">
      <div>
        <label className="label">{t('releases.field.name')}</label>
        <input className="input w-full" value={title} onChange={(e) => setTitle(e.target.value)} placeholder={rel.tag} />
      </div>
      <div>
        <label className="label">{t('releases.field.body')}</label>
        <textarea className="input w-full" rows={5} value={body} onChange={(e) => setBody(e.target.value)} />
      </div>
      <div className="flex gap-4 text-sm">
        <label className="flex items-center gap-2"><input type="checkbox" checked={isDraft} onChange={(e) => setIsDraft(e.target.checked)} /> {t('releases.field.draft')}</label>
        <label className="flex items-center gap-2"><input type="checkbox" checked={isPre} onChange={(e) => setIsPre(e.target.checked)} /> {t('releases.field.prerelease')}</label>
      </div>
      {error && <div className="text-xs text-red-400">{error}</div>}
      <div className="flex gap-2">
        <button type="submit" className="btn-primary text-sm" disabled={submitting}>
          {submitting ? t('common.saving') : t('common.save')}
        </button>
      </div>
    </form>
  )
}

function NewReleaseForm({
  owner, name, tags, onCancel, onCreated,
}: {
  owner: string
  name: string
  tags: Tag[]
  onCancel: () => void
  onCreated: (r: Release) => void
}) {
  const t = useT()
  const [tag, setTag] = useState(tags[0]?.name || 'v0.1.0')
  const [title, setTitle] = useState('')
  const [body, setBody] = useState('')
  const [isDraft, setIsDraft] = useState(false)
  const [isPre, setIsPre] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const r = await RelApi.create(owner, name, { tag, name: title || tag, body, is_draft: isDraft, is_prerelease: isPre })
      onCreated(r)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
      setSubmitting(false)
    }
  }
  return (
    <form onSubmit={handleSubmit} className="panel p-5 space-y-4">
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
        <div>
          <label className="label">{t('releases.field.tag')}</label>
          <input value={tag} onChange={(e) => setTag(e.target.value)} className="input font-mono" required />
          {tags.length > 0 && (
            <div className="text-[11px] text-fg-subtle mt-1">
              {tags.slice(0, 5).map((tg) => tg.name).join(', ')}
            </div>
          )}
        </div>
        <div>
          <label className="label">{t('releases.field.name')}</label>
          <input value={title} onChange={(e) => setTitle(e.target.value)} className="input" />
        </div>
      </div>
      <div>
        <label className="label">{t('releases.field.body')}</label>
        <textarea value={body} onChange={(e) => setBody(e.target.value)} className="input h-32" />
      </div>
      <div className="flex gap-4 text-sm">
        <label className="flex items-center gap-2"><input type="checkbox" checked={isDraft} onChange={(e) => setIsDraft(e.target.checked)} /> {t('releases.field.draft')}</label>
        <label className="flex items-center gap-2"><input type="checkbox" checked={isPre} onChange={(e) => setIsPre(e.target.checked)} /> {t('releases.field.prerelease')}</label>
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="flex justify-end gap-2">
        <button type="button" className="btn-ghost" onClick={onCancel}>{t('common.cancel')}</button>
        <button type="submit" className="btn-primary" disabled={submitting || !tag}>{submitting ? t('common.loading') : t('releases.create')}</button>
      </div>
    </form>
  )
}

function formatBytes(n: number) {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`
}
