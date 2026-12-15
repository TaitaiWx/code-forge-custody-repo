import { Alert, Button, LoadingState, Pagination } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Repos, type TreeEntry } from '../api'
import { Icon } from '../components/Icon'
import { useT } from '../i18n'
import styles from './FileEdit.module.css'

type Props = {
  owner: string
  name: string
  commit: string
  active?: string
  initialPath: string
  disabled: boolean
  openFile: (path: string) => void
}

export default function FileEditTree(props: Props & { directory?: string }) {
  const { owner, name, commit, directory = '' } = props
  const t = useT()
  const [page, setPage] = useState(1)
  const [attempt, retry] = useState(0)
  const [listing, setListing] = useState<{ items: TreeEntry[]; total: number }>()
  const [error, setError] = useState(false)

  useEffect(() => {
    let current = true
    setError(false)
    setListing(undefined)
    Repos.treePage(owner, name, commit, directory, page)
      .then(result => { if (current) setListing(result) })
      .catch(() => { if (current) setError(true) })
    return () => { current = false }
  }, [owner, name, commit, directory, page, attempt])

  if (error) return <Alert color="danger" size="small" action={
    <Button type="button" size="small" variant="ghost" onClick={() => retry(n => n + 1)}>{t('workspace.retry')}</Button>
  }>{t('common.failed')}</Alert>
  if (!listing) return <LoadingState size="small" label={t('common.loading')} />
  return <>
    {listing.total > 100 && <Pagination simple size="small" current={page} total={listing.total}
      pageSize={100} showSizeChanger={false} onChange={next => setPage(next)} />}
    <ul className={styles.tree}>
      {listing.items.map(entry => {
        const path = directory ? directory + '/' + entry.Name : entry.Name
        return <li key={path}>{entry.Type === 'tree'
          ? <Folder {...props} directory={path} label={entry.Name} />
          : <button type="button" title={path} aria-current={path === props.active || undefined}
              disabled={props.disabled || entry.Type !== 'blob'} onClick={() => props.openFile(path)}>
              <Icon name="file" size={15} />{entry.Name}
            </button>}
        </li>
      })}
    </ul>
  </>
}

function Folder({ label, ...props }: Props & { directory: string; label: string }) {
  const [expanded, setExpanded] = useState(props.initialPath.startsWith(props.directory + '/'))
  return <>
    <button type="button" title={props.directory} aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      <Icon name={expanded ? 'chevronDown' : 'chevron'} size={13} />
      <Icon name="folder" size={15} />{label}
    </button>
    {expanded && <FileEditTree {...props} />}
  </>
}
