import { Alert, Badge, Button, Card, Checkbox, Empty, Input, LoadingState, Tag, Textarea, TextLink, Upload } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Builds, Releases as RelApi, Tags as TagApi, type BuildArtifact, type Release, type Tag as GitTag } from '../api'
import RelativeTime from '../components/RelativeTime'
import Markdown from '../components/Markdown'
import { toast } from '../components/Toast'
import { BuildRow, Catalog } from '../components/ArtifactCatalog'
import styles from '../components/ArtifactCatalog.module.css'
import { useLang, useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { confirm } from '../components/Confirm'
import viewStyles from './Releases.module.css'

export default function ReleasesPage() {
  const t = useT()
  const { canWrite, canManageEnvironment } = useRepositoryAccess()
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
            {t(tags.length === 1 ? 'releases.singleTag' : 'releases.tagCount', { count: tags.length })}
          </p>
        </div>
        <div className={styles.line}>
          <TextLink asChild><Link to={`/packages?${new URLSearchParams({owner,image:name})}`}>{t('packages.images')}</Link></TextLink>
          {canWrite && <Button variant="outline" color="neutral" size="small" onClick={() => setShowForm((v) => !v)}>
            {showForm ? t('common.cancel') : t('releases.new')}
          </Button>}
        </div>
      </header>

      {canWrite && showForm && (
        <NewReleaseForm key={owner + '/' + name}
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

      <div className={viewStyles['releases-page-list']}>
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
          releases.map((r) => <ReleaseCard commit={tags.find(tag => tag.name === r.tag)?.commit} key={r.id} owner={owner} name={name} rel={r} onChange={refresh} />)
        )}
      </div>
      {canManageEnvironment && <ReleaseRule key={owner + '/' + name} owner={owner} name={name} />}
    </div>
  )
}

function ReleaseCard({ owner, name, rel, onChange, commit }: { commit?: string; owner: string; name: string; rel: Release; onChange: () => void }) {
  const t = useT()
  const { canWrite } = useRepositoryAccess()
  const [uploading, setUploading] = useState<File | null>(null)
  const [editing, setEditing] = useState(false)
  const onChanged = (_updated: Release) => onChange()

  async function handleUpload(file: File) {
    setUploading(file)
    try {
      await RelApi.uploadAsset(owner, name, rel.tag, file)
      onChange()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Upload failed')
    } finally {
      setUploading(null)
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
            {rel.is_draft && <Badge variant="subtle" color="neutral" size="small" content={t('releases.field.draft')} />}
            {rel.is_prerelease && <Badge variant="subtle" color="warning" size="small" content={t('releases.field.prerelease')} />}
          </div>
          <div className={viewStyles['release-card-detail']}>
            {rel.author} · <RelativeTime date={rel.created_at} />
          </div>
        </div>
        {canWrite && <div className="inline-controls">
          <Button variant="ghost" color="neutral" size="small" onClick={() => setEditing((v) => !v)} className={viewStyles['release-card-action']}>
            {editing ? t('common.cancel') : t('common.edit')}
          </Button>
          <Button variant="ghost" color="danger" size="small" onClick={handleDelete}>
            {t('common.delete')}
          </Button>
        </div>}
      </div>
      {canWrite && editing && (
        <ReleaseEditForm commit={commit} rel={rel} onSaved={(updated) => { setEditing(false); onChanged(updated) }} owner={owner} name={name} />
      )}
      {rel.body && (
        <div className={viewStyles['release-card-detail-small']}>
          <Markdown>{rel.body}</Markdown>
        </div>
      )}
      <div className={viewStyles['release-card-assets']}>
        {rel.builds?.map(build => <BuildRow key={build.id} build={build} />)}
        {canWrite && <Upload
          label={t('releases.assets')}
          labels={{ select: t('releases.upload') }}
          value={uploading ? [{ id: uploading.name, name: uploading.name, status: 'uploading' }] : []}
          loading={uploading !== null}
          onFilesSelected={([file]) => { if (file) void handleUpload(file) }}
        />}
        {rel.assets && rel.assets.length > 0 ? (
          <div className={`rows ${viewStyles['release-card-content']}`}>
            {rel.assets.map((a) => (
              <div key={a.id} className={viewStyles['release-card-toolbar']}>
                <a href={a.url} className={viewStyles['release-card-link']}>{a.name}</a>
                <span className={viewStyles['release-card-identifier-muted']}>
                  {formatBytes(a.size)} · {t(a.download_count === 1 ? 'releases.singleDownload' : 'releases.downloadCount', { count: a.download_count })}
                </span>
              </div>
            ))}
          </div>
        ) : !rel.builds?.length && (
          <div className="quiet-caption">{t('releases.emptyAssets')}</div>
        )}
      </div>
    </Card>
  )
}

function ReleaseEditForm({ rel, owner, name, onSaved, commit }: { commit?: string; rel: Release; owner: string; name: string; onSaved: (r: Release) => void }) {
  const t = useT()
  const [selected, setSelected] = useState<BuildArtifact[]>([])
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
        name: title, body, is_draft: isDraft, is_prerelease: isPre, artifact_ids: selected.map(item => item.id),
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
      {commit && <ReleasePicker commit={commit} pinned={rel.builds} selected={selected} onChange={setSelected} />}
      <div className={viewStyles['release-edit-form-row-spaced']}>
        <Button variant="solid" size="small" type="submit" className={viewStyles['release-card-detail-small']} disabled={submitting}>
          {submitting ? t('common.saving') : t('common.save')}
        </Button>
      </div>
    </form>
  )
}

function ReleasePicker({ commit, selected, onChange, pinned = [] }: {
  commit?: string
  selected: BuildArtifact[]
  onChange: (items: BuildArtifact[]) => void
  pinned?: BuildArtifact[]
}) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  if (!commit) return <p className="quiet-caption">{zh ? '先推送 Git 标签，即可选择对应提交的制品。' : 'Push a Git tag to select artifacts from its commit.'}</p>
  const total = selected.length + pinned.length
  function toggle(build: BuildArtifact) {
    const others = selected.filter(item => item.name !== build.name)
    onChange(selected.some(item => item.id === build.id) ? others : [...others, build])
  }
  return <div>
    <p className="quiet-caption">{zh ? '可选同一提交的签名制品，发布前将重新验签。已选 ' : 'Signed artifacts at this commit will be verified again. Selected '}{total}/16</p>
    <Catalog commit={commit} filters={false} selection={[...pinned, ...selected]} onSelect={toggle}
      disabled={item => pinned.some(b => b.name === item.name) || (total >= 16 && !selected.some(b => b.name === item.name))} />
  </div>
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
  const [tag, setTag] = useState(tags[0]?.name || '')
  const [selected, setSelected] = useState<BuildArtifact[]>([])
  const matched = tags.find(item => item.name === tag)
  function changeTag(value: string) {
    setTag(value)
    setSelected([])
  }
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
      const r = await RelApi.create(owner, name, { tag, artifact_ids: selected.map(item => item.id), name: title || tag, body, is_draft: isDraft, is_prerelease: isPre })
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
            <Input value={tag} onChange={(e) => changeTag(e.target.value)} className={viewStyles['new-release-form-field']} required />
            {tags.length > 0 && (
              <div className={viewStyles['new-release-form-detail']}>
                {tags.slice(0, 5).map(tg => <Button type="button" size="small" variant="ghost" key={tg.name} onClick={() => changeTag(tg.name)}>{tg.name}</Button>)}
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
        <ReleasePicker key={matched?.commit} commit={matched?.commit} selected={selected} onChange={setSelected} />
        <div className={viewStyles['new-release-form-row']}>
          <Button variant="ghost" color="neutral" size="small" type="button" onClick={onCancel}>{t('common.cancel')}</Button>
          <Button variant="solid" size="small" type="submit" disabled={submitting || !tag || selected.length > 16}>{submitting ? t('common.loading') : t('releases.create')}</Button>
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

function ReleaseRule({ owner, name }: { owner: string; name: string }) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const [names, setNames] = useState('')
  const [saved, setSaved] = useState<string>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  useEffect(() => {
    let active = true
    Builds.rule(owner, name).then(list => { if (active) { setNames(list.join(', ')); setSaved(list.join(', ')) } })
      .catch(() => { if (active) setError(t('common.failed')) })
    return () => { active = false }
  }, [owner, name, t])
  return <form className={styles.rule} onSubmit={async e => {
    e.preventDefault()
    setBusy(true)
    setError('')
    try {
      const list = await Builds.saveRule(owner, name, names.split(',').map(n => n.trim()).filter(Boolean))
      setSaved(list.join(', '))
      setNames(list.join(', '))
    } catch (err) { setError(err instanceof ApiError ? err.message : t('common.failed')) }
    finally { setBusy(false) }
  }}>
    <div className={styles.line}><strong>{zh ? 'Tag 自动发布' : 'Tag releases'}</strong>
      {saved !== undefined && <span>{saved ? (zh ? '已开启' : 'Enabled') : (zh ? '已关闭' : 'Off')}</span>}
    </div>
    <p className={styles.muted}>{zh ? '推送新版本标签（如 v1.2.0）后，等待同一提交的 main 制品全部验签通过。v0 和预发布标签标为预发布。制品名用英文逗号分隔，清空保存即可关闭。' : 'New version tags wait for all signed main artifacts at the same commit. v0 and prerelease tags are marked as prereleases. Separate names with commas. Clear to disable.'}</p>
    <div className={styles.line}><Input aria-label={zh ? '制品名称' : 'Artifact names'} value={names} disabled={busy || saved === undefined} onChange={e => setNames(e.target.value)} placeholder="forge-linux-amd64, forge-web" />
      <Button size="small" type="submit" disabled={busy || saved === undefined || names === saved}>{t('common.save')}</Button></div>
    {error && <Alert color="danger">{error}</Alert>}
  </form>
}
