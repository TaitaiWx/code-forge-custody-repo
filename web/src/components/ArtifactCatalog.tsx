import { Alert, Badge, Button, Checkbox, Input, LoadingState, TextLink } from 'minerva-design'
import { useEffect, useState, type ReactNode } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Builds, type BuildArtifact } from '../api'
import { humanBytes } from './LanguageBar'
import RelativeTime from './RelativeTime'
import { useRepositoryAccess } from '../repoAccess'
import { repositoryPage } from '../repoPaths'
import { useLang, useT } from '../i18n'
import styles from './ArtifactCatalog.module.css'

export function BuildRow({ build, actions }: { build: BuildArtifact; actions?: ReactNode }) {
  const { owner = '', name = '' } = useParams()
  const base = repositoryPage(owner, name)
  const [lang] = useLang()
  const zh = lang === 'zh'
  const labels = build.labels.split(',').filter(s => !['self-hosted', 'cocoon'].includes(s))
  return <div className={styles.row}>
    <div className={styles.identity}>
      <div className={styles.line}>
        <TextLink href={Builds.download(build.id)}><strong>{build.name}</strong></TextLink>
        <span>{humanBytes(build.size)}</span>
        {build.verified_at
          ? <Badge size="small" color="success" variant="subtle" content={zh ? '已验签' : 'Verified'} />
          : <span>{build.signature_id ? (zh ? '待验签' : 'Unverified') : (zh ? '未签名' : 'Unsigned')}</span>}
        {build.signature_id && <TextLink href={Builds.download(build.signature_id)}>{build.name}.sig</TextLink>}
        {build.retained && <span>{zh ? '保留中' : 'Retained'}</span>}
        {build.status !== 'success' && <span>{build.status}</span>}
      </div>
      <div className={styles.line}>
        <TextLink asChild><Link to={base + '/pipelines/' + build.pipeline_id + '?job=' + build.job_id}>#{build.pipeline_id} · {build.job}</Link></TextLink>
        <span>{build.git_ref.replace(/^refs\/heads\//, '')}</span>
        <TextLink asChild><Link to={base + '/commits/' + build.commit_sha}><code>{build.commit_sha.slice(0, 10)}</code></Link></TextLink>
        {!!labels.length && <span>{labels.join(' · ')}</span>}
        <RelativeTime date={build.created_at} />
      </div>
      {build.sha256 && <code className={styles.digest}>SHA-256　{build.sha256}</code>}
    </div>
    {actions && <div className={styles.line}>{actions}</div>}
  </div>
}

type CatalogProps = {
  commit?: string
  selection?: BuildArtifact[]
  onSelect?: (item: BuildArtifact) => void
  filters?: boolean
  disabled?: (item: BuildArtifact) => boolean
}

export function Catalog({ commit = '', selection, onSelect, disabled, filters = true }: CatalogProps) {
  const { owner = '', name = '' } = useParams()
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const { canWrite } = useRepositoryAccess()
  const [values, setValues] = useState({ branch: '', tag: '', commit, platform: '', arch: '' })
  const [cursors, setCursors] = useState<number[]>([])
  const before = cursors.at(-1)
  const [rows, setRows] = useState<BuildArtifact[]>()
  const [busy, setBusy] = useState<number>()
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)
  const select = !!onSelect
  useEffect(() => {
    let active = true
    setRows(undefined)
    setError('')
    const timer = setTimeout(() => {
      const params = new URLSearchParams(values)
      if (before) params.set('before', String(before))
      if (select) params.set('successful', 'true')
      Builds.list(owner, name, params).then(items => { if (active) setRows(items) })
        .catch(err => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    }, 220)
    return () => { active = false; clearTimeout(timer) }
  }, [owner, name, values, before, select, revision, t])
  async function verify(id: number) {
    setBusy(id)
    setError('')
    try {
      const checked = await Builds.verify(owner, name, id)
      setRows(prev => prev?.map(b => b.id === id ? checked : b))
    } catch (err) {
      if (err instanceof ApiError && err.status === 422) setRows(prev => prev?.map(b => b.id === id ? { ...b, verified_at: '' } : b))
      setError(err instanceof ApiError && err.status === 422
        ? (zh ? '校验未通过，请检查仓库公钥、制品签名和校验清单。' : 'Check the trusted key, signature and checksum manifest.')
        : err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setBusy(undefined) }
  }
  const fields = { branch: zh ? '分支' : 'Branch', tag: 'Tag', commit: zh ? '提交 SHA' : 'Commit SHA', platform: zh ? '平台 · linux' : 'OS · linux', arch: zh ? '架构 · amd64' : 'Arch · amd64' }
  return <section className={styles.catalog} aria-label={t('work.artifacts')}>
    {filters && <div className={styles.filters}>
      {Object.entries(fields).map(([key, label]) => <Input key={key} placeholder={label} aria-label={label}
        value={values[key as keyof typeof fields]} onChange={e => { setCursors([]); setValues({ ...values, [key]: e.target.value.trim() }) }} />)}
      <Button type="button" variant="ghost" size="small" onClick={() => { setValues({ branch: '', tag: '', commit: '', platform: '', arch: '' }); setCursors([]) }}>{zh ? '重置' : 'Reset'}</Button>
    </div>}
    {error && <Alert color="danger" action={<Button type="button" variant="ghost" onClick={() => setRevision(n => n + 1)}>{t('common.refresh')}</Button>}>{error}</Alert>}
    {!rows && !error && <LoadingState size="small" label={t('common.loading')} />}
    {rows?.length === 0 && <p className={styles.muted}>{zh ? '没有匹配的构建产物。' : 'No matching artifacts.'}</p>}
    {rows?.slice(0, 50).map(b => <BuildRow key={b.id} build={b} actions={onSelect
      ? <Checkbox checked={selection?.some(item => item.id === b.id) ?? false} disabled={!b.signature_id || disabled?.(b)} onChange={() => onSelect(b)}>{zh ? '选择' : 'Select'}</Checkbox>
      : canWrite && b.status === 'success' && <Button variant="outline" size="small" type="button" disabled={busy !== undefined} onClick={() => verify(b.id)}>
        {busy === b.id ? t('common.loading') : b.signature_id ? (zh ? '验证签名' : 'Verify signature') : (zh ? '核对摘要' : 'Check digest')}
      </Button>} />)}
    {(before || (rows && rows.length > 50)) && <div className={styles.line}>
      <Button type="button" variant="ghost" disabled={!before} onClick={() => setCursors(c => c.slice(0, -1))}>{t('common.prev')}</Button>
      {cursors.length + 1}
      <Button type="button" variant="ghost" disabled={!rows || rows.length <= 50} onClick={() => rows && setCursors(c => [...c, rows[49].id])}>{t('common.next')}</Button>
    </div>}
  </section>
}
