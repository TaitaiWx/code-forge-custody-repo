import { Button, Checkbox, FormField, Input, TextLink } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { api, ApiError, type Repo } from '../api'
import { useLang, useT } from '../i18n'
import { confirm } from './Confirm'
import RelativeTime from './RelativeTime'

type Page = {
  branch: string
  directory: string
  commit_sha: string
  public_access: boolean
  published_at: string
}

export default function PagesSettings({ repo }: { repo: Repo }) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const endpoint = '/api/repos/' + encodeURIComponent(repo.owner) + '/' + encodeURIComponent(repo.name) + '/pages'
  const [page, setPage] = useState<Page | null>()
  const [domains, setDomains] = useState<string[]>([])
  const [branch, setBranch] = useState(repo.default_branch)
  const [directory, setDirectory] = useState('docs')
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    api.get<{ publication: Page | null; domains: string[] }>(endpoint).then(({ publication, domains }) => {
      if (!active) return
      setPage(publication)
      setDomains(domains)
      if (publication) {
        setBranch(publication.branch)
        setDirectory(publication.directory)
        setOpen(publication.public_access)
      }
    }).catch((e: unknown) => { if (active) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { active = false }
  }, [endpoint, repo.is_private, t])

  async function submit(event?: FormEvent) {
    event?.preventDefault()
    if (busy) return
    if (!event && !await confirm(zh ? '停止发布这个站点？' : 'Unpublish this site?')) return
    setError('')
    setBusy(true)
    try {
      if (event) {
        setPage(await api.put<Page>(endpoint, { branch, directory, public_access: !repo.is_private && open }))
      } else {
        await api.delete(endpoint)
        setPage(null)
      }
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  return <section aria-labelledby="pages-title">
    <h2 id="pages-title">Pages</h2>
    <p className="supporting-copy">{zh ? '发布所选分支的当前提交。目录需包含 index.html，留空将发布仓库根目录。' : 'Publish the current commit. Select a folder with index.html or leave blank to publish the repository root.'}</p>
    {page && <div className="inline-controls">
      <TextLink href={'/-/pages/' + repo.id + '/'} target="_blank" rel="noopener noreferrer">{zh ? '打开站点' : 'Open site'}</TextLink>
      <code>{page.branch} · /{page.directory} · {page.commit_sha.slice(0, 8)}</code>
      <RelativeTime date={page.published_at} />
    </div>}
    {page?.public_access && !repo.is_private && domains.length > 0 && <ul className="record-list">
      {domains.map(host => <li key={host}>
        <TextLink href={'https://' + host + '/'} target="_blank" rel="noopener noreferrer">{host}</TextLink>
      </li>)}
    </ul>}
    {page !== undefined && <form onSubmit={submit} className="inline-controls">
      <FormField label={zh ? '来源分支' : 'Source branch'}>
        <Input size="small" required value={branch} onChange={e => setBranch(e.target.value)} />
      </FormField>
      <FormField label={zh ? '发布目录' : 'Site directory'}>
        <Input size="small" value={directory} onChange={e => setDirectory(e.target.value)} />
      </FormField>
      {!repo.is_private && <Checkbox checked={open} onChange={setOpen}>{zh ? '允许匿名访问' : 'Allow anonymous visitors'}</Checkbox>}
      <Button type="submit" size="small" disabled={busy || repo.is_archived}>{page ? (zh ? '重新发布' : 'Republish') : (zh ? '发布站点' : 'Publish site')}</Button>
      {page && <Button type="button" size="small" variant="outline" color="neutral" disabled={busy} onClick={() => void submit()}>{zh ? '停止发布' : 'Unpublish'}</Button>}
    </form>}
    <p className="supporting-caption">{repo.is_private ? (zh ? '仅仓库读者可访问。' : 'Only repository readers have access. ') : (zh ? '未公开时仅仓库写入者可访问。' : 'Restricted sites require write access. ')}
      {zh ? 'Forge 站内地址禁用脚本。公开站点绑定独立域名后可运行本站脚本。' : 'Scripts run only on a dedicated public site domain.'}</p>
    {error && <p role="alert" className="validation-message">{error}</p>}
  </section>
}
