import { Alert, Badge, Button, Card, Checkbox, Empty, Input, LoadingState, Tag, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { useParams } from 'react-router-dom'
import { ApiError, Releases as RelApi, Tags as TagApi, type Release, type Tag as GitTag } from '../api'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import StatusBadge from '../components/StatusBadge'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'
import viewStyles from './Releases.module.css'

export default function ReleasesPage() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [releases, setReleases] = useState<Release[] | null>(null)
  const [tags, setTags] = useState<GitTag[]>([])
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
    <div className={viewStyles['releases-page-section']}>
      <header className={viewStyles['releases-page-split']}>
        <div>
          <h2 className={viewStyles['releases-page-subheading']}>{t('releases.title')}</h2>
          <p className={viewStyles['releases-page-description']}>
            {tags.length} tag{tags.length === 1 ? '' : 's'}
          </p>
        </div>
        <Button variant="outline" color="neutral" size="small" onClick={() => setShowForm((v) => !v)}>
          {showForm ? t('common.cancel') : t('releases.new')}
        </Button>
      </header>

      {showForm && (
        <NewReleaseForm
          tags={tags}
          onCancel={() => setShowForm(false)}
          onCreated={async () => {
            setShowForm(false)
            await refresh()
          }}
          owner={owner}
          name={name}
        />
      )}

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <div className={viewStyles['releases-page-section-2']}>
        {releases === null ? (
          <LoadingState size="small" label={t('common.loading')} />
        ) : releases.length === 0 ? (
          <Empty
            size="small"
            description={t('releases.empty')}
          >
            {tags.length > 0 && <Tag variant="subtle" color="neutral" size="small">{tags[0].name}</Tag>}
          </Empty>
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
  const fileInputRef = useRef<HTMLInputElement | null>(null)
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

  const displayName = rel.name?.trim() ? rel.name : rel.tag
  const showSeparateTag = rel.name?.trim() && rel.name !== rel.tag

  return (
    <Card padding="none" className={viewStyles['release-card-section']}>
      <div className={viewStyles['release-card-split']}>
        <div>
          <div className={viewStyles['release-card-row']}>
            <h3 className={viewStyles['release-card-group-heading']}>{displayName}</h3>
            {showSeparateTag && (
              <Tag variant="subtle" color="neutral" size="small">{rel.tag}</Tag>
            )}
            {rel.is_draft && <StatusBadge status="pending" />}
            {rel.is_prerelease && <Badge variant="subtle" color="warning" size="small" content="prerelease" />}
          </div>
          <div className={viewStyles['release-card-detail']}>
            by {rel.author} · <RelativeTime date={rel.created_at} />
          </div>
        </div>
        <div className="inline-controls">
          <Button variant="ghost" color="neutral" size="small" onClick={() => setEditing((v) => !v)} className={viewStyles['release-card-action']}>
            {editing ? t('common.cancel') : t('common.edit') || 'Edit'}
          </Button>
          <Button variant="ghost" color="danger" size="small" onClick={handleDelete}>
            {t('common.delete')}
          </Button>
        </div>
      </div>
      {editing && (
        <ReleaseEditForm rel={rel} onSaved={(updated) => { setEditing(false); onChanged(updated) }} owner={owner} name={name} />
      )}
      {rel.body && (
        <div className={viewStyles['release-card-detail-small']}>
          <Markdown>{rel.body}</Markdown>
        </div>
      )}
      <div className={viewStyles['release-card-section-2']}>
        <div className="quiet-caption">Assets</div>
        {rel.assets && rel.assets.length > 0 ? (
          <div className={`rows ${viewStyles['release-card-content']}`}>
            {rel.assets.map((a) => (
              <div key={a.id} className={viewStyles['release-card-toolbar']}>
                <a href={a.url} className={viewStyles['release-card-link']}>{a.name}</a>
                <span className={viewStyles['release-card-identifier-muted']}>
                  {formatBytes(a.size)} · {a.download_count} dl
                </span>
              </div>
            ))}
          </div>
        ) : (
          <div className="quiet-caption">No assets attached.</div>
        )}
        <div>
          <input
            ref={fileInputRef}
            type="file"
            className={viewStyles['release-card-field']}
            disabled={uploading}
            onChange={(e) => {
              const f = e.target.files?.[0]
              if (f) handleUpload(f)
              e.target.value = ''
            }}
          />
          <Button
            variant="outline"
            color="neutral"
            size="small"
            disabled={uploading}
            loading={uploading}
            onClick={() => fileInputRef.current?.click()}
          >
            {uploading ? 'Uploading…' : '+ Attach asset'}
          </Button>
        </div>
      </div>
    </Card>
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
    <form onSubmit={save} className={viewStyles['release-edit-form-form']}>
      <div>
        <label className="label">{t('releases.field.name')}</label>
        <Input className={viewStyles['release-edit-form-field']} value={title} onChange={(e) => setTitle(e.target.value)} placeholder={rel.tag} />
      </div>
      <div>
        <label className="label">{t('releases.field.body')}</label>
        <Textarea className={viewStyles['release-edit-form-field']} rows={5} value={body} onChange={(e) => setBody(e.target.value)} />
      </div>
      <div className={viewStyles['release-edit-form-row']}>
        <div className="inline-controls"><Checkbox checked={isDraft} onChange={(checked) => setIsDraft(checked)}>{t('releases.field.draft')}</Checkbox></div>
        <div className="inline-controls"><Checkbox checked={isPre} onChange={(checked) => setIsPre(checked)}>{t('releases.field.prerelease')}</Checkbox></div>
      </div>
      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
      <div className={viewStyles['release-edit-form-row-spaced']}>
        <Button variant="solid" size="small" type="submit" className={viewStyles['release-card-detail-small']} disabled={submitting}>
          {submitting ? t('common.saving') : t('common.save')}
        </Button>
      </div>
    </form>
  )
}

function NewReleaseForm({
  owner, name, tags, onCancel, onCreated,
}: {
  owner: string
  name: string
  tags: GitTag[]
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
    <Card padding="none">
      <form onSubmit={handleSubmit} className={viewStyles['new-release-form-form']}>
        <div className={viewStyles['new-release-form-grid']}>
          <div>
            <label className="label">{t('releases.field.tag')}</label>
            <Input value={tag} onChange={(e) => setTag(e.target.value)} className={viewStyles['new-release-form-field']} required />
            {tags.length > 0 && (
              <div className={viewStyles['new-release-form-detail']}>
                {tags.slice(0, 5).map((tg) => tg.name).join(', ')}
              </div>
            )}
          </div>
          <div>
            <label className="label">{t('releases.field.name')}</label>
            <Input value={title} onChange={(e) => setTitle(e.target.value)} />
          </div>
        </div>
        <div>
          <label className="label">{t('releases.field.body')}</label>
          <Textarea value={body} onChange={(e) => setBody(e.target.value)} className={viewStyles['new-release-form-editor']} />
        </div>
        <div className={viewStyles['release-edit-form-row']}>
          <div className="inline-controls"><Checkbox checked={isDraft} onChange={(checked) => setIsDraft(checked)}>{t('releases.field.draft')}</Checkbox></div>
          <div className="inline-controls"><Checkbox checked={isPre} onChange={(checked) => setIsPre(checked)}>{t('releases.field.prerelease')}</Checkbox></div>
        </div>
        {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
        <div className={viewStyles['new-release-form-row']}>
          <Button variant="ghost" color="neutral" size="small" type="button" onClick={onCancel}>{t('common.cancel')}</Button>
          <Button variant="solid" size="small" type="submit" disabled={submitting || !tag}>{submitting ? t('common.loading') : t('releases.create')}</Button>
        </div>
      </form>
    </Card>
  )
}

function formatBytes(n: number) {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`
}
