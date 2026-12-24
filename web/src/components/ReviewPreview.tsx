import { useEffect, useMemo, useState } from 'react'
import { Alert, Button, LoadingState, Select, SelectItem, TextLink } from 'minerva-design'
import { Link } from 'react-router-dom'
import { Deployments, Pipelines, PRs, Repos, type Deployment } from '../api'
import { repositoryPage } from '../repoPaths'
import { useLang } from '../i18n'
import { openArchive, renderPage } from './previewArchive'
import styles from './ReviewPreview.module.css'

export function useReviewPreview(owner: string, name: string, number: number, branch?: string, sha?: string) {
  const [run, setRun] = useState<Deployment>()
  useEffect(() => {
    setRun(undefined)
    if (!branch || !sha || branch.startsWith('refs/')) return
    let stopped = false
    let timer: number | undefined
    async function update() {
      try {
        const deployments = await Deployments.list(owner, name, 'preview')
        const current = deployments.find(d => d.branch === branch && d.commit_sha === sha && d.pipeline_id)
        if (stopped) return
        if (current?.state === 'success') {
          const [pr, branches] = await Promise.all([PRs.get(owner, name, number), Repos.branches(owner, name)])
          if (stopped) return
          if (pr.state !== 'open' || !branches.some(b => b.name === branch && b.commit === sha)) {
            setRun(undefined)
            return
          }
        }
        setRun(current)
        if (!deployments.length) return
      } catch {
        if (!stopped) setRun(undefined)
      }
      if (!stopped) timer = window.setTimeout(update, 15000)
    }
    void update()
    return () => { stopped = true; window.clearTimeout(timer) }
  }, [owner, name, number, branch, sha])
  return run?.commit_sha === sha && run?.branch === branch ? run : undefined
}

type Props = { owner: string; name: string; run: Deployment }

export default function ReviewPreview({ owner, name, run }: Props) {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const [files, setFiles] = useState<Map<string, string>>()
  const [page, setPage] = useState('index.html')
  const [error, setError] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    async function load() {
      if (!run.pipeline_id || run.state !== 'success') return
      const [detail, artifacts] = await Promise.all([
        Pipelines.get(owner, name, run.pipeline_id),
        Pipelines.artifacts(owner, name, run.pipeline_id),
      ])
      const { pipeline } = detail
      const artifact = artifacts.find(item => item.name === 'pr-preview')
      if (!artifact || pipeline.trigger !== 'pull_request' || pipeline.commit_sha !== run.commit_sha ||
        pipeline.ref !== run.branch || pipeline.status !== 'success') throw new Error()
      const pages = await openArchive(artifact, signal)
      if (!signal.aborted) setFiles(pages)
    }
    setError(false)
    void load().catch(() => { if (!signal.aborted) setError(true) })
    return () => controller.abort()
  }, [owner, name, run.pipeline_id, run.state, run.commit_sha, run.branch, attempt])
  const pages = useMemo(() => Array.from(files?.keys() ?? []).filter(p => p.endsWith('.html')).sort(), [files])
  const html = useMemo(() => files && renderPage(files, page), [files, page])
  const label = zh ? '静态预览' : 'Static preview'
  return <section className={styles.preview}>
    <div className={styles.toolbar}>
      <TextLink asChild><Link to={repositoryPage(owner, name) + '/pipelines/' + run.pipeline_id}>#{run.pipeline_id} · {run.commit_sha.slice(0, 8)}</Link></TextLink>
      {files && <Select aria-label={label} size="small" value={page} onChange={setPage}>
        {pages.map(path => <SelectItem key={path} value={path}>/{path.replace(/index\.html$/, '')}</SelectItem>)}
      </Select>}
      <span className="muted-copy">{zh ? '仅显示页面和样式，脚本与网络已禁用' : 'Static HTML and CSS only. Scripts and networking disabled.'}</span>
    </div>
    {error ? <Alert color="danger" variant="subtle">
      {zh ? '无法读取此版本的预览制品' : 'Preview artifact unavailable'}
      <Button size="small" variant="ghost" onClick={() => setAttempt(n => n + 1)}>{zh ? '重试' : 'Retry'}</Button>
    </Alert> : files ? <iframe key={page} title={label} sandbox="" referrerPolicy="no-referrer" srcDoc={html} />
      : <LoadingState size="small" label={label} />}
  </section>
}
