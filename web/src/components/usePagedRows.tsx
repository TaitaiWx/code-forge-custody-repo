import { Pagination } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Repos, type Branch } from '../api'
import { useT } from '../i18n'
import { useSearchParams } from 'react-router-dom'

const pageSize = 100

export function usePagedRows(total?: number) {
  const [params, setParams] = useSearchParams()
  const requested = Number(params.get('page'))
  const page = Number.isSafeInteger(requested) && requested > 0 && requested <= 0xffffffff ? requested : 1
  const lastPage = total === undefined ? page : Math.max(1, Math.ceil(total / pageSize))

  function changePage(nextPage: number, replace = false) {
    const next = new URLSearchParams(params)
    if (nextPage === 1) next.delete('page')
    else next.set('page', String(nextPage))
    setParams(next, { replace })
  }

  useEffect(() => {
    if (page > lastPage) changePage(lastPage, true)
  }, [page, lastPage])

  return {
    page,
    start: (page - 1) * pageSize,
    end: page * pageSize,
    pagination: total !== undefined && total > pageSize && <Pagination size="small" current={page} pageSize={pageSize}
      total={total} showSizeChanger={false} onChange={next => changePage(next)} />,
  }
}

export function useBranchOptions(owner: string, name: string, focus: string, enabled = true) {
  const t = useT()
  const [page, setPage] = useState(1)
  const [attempt, retry] = useState(0)
  const [branches, setBranches] = useState<Branch[] | null>(null)
  const [total, setTotal] = useState(0)
  const [branchesError, setError] = useState('')

  useEffect(() => {
    let current = true
    setBranches(null)
    setError('')
    if (!enabled) {
      setPage(1)
      setTotal(0)
      return
    }
    Repos.branchPage(owner, name, page, focus)
      .then(({ items, total, focus: selected }) => {
        if (!current) return
        setTotal(total)
        const last = Math.max(1, Math.ceil(total / pageSize))
        if (page > last) return setPage(last)
        setBranches(selected && !items.some(b => b.name === selected.name) ? [selected, ...items] : items)
      })
      .catch(e => { if (current) setError(e instanceof Error ? e.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, page, focus, enabled, attempt])

  return {
    branches, branchesError, refreshBranches: () => retry(n => n + 1),
    branchPager: total > pageSize && <Pagination simple size="small" current={page} total={total}
      pageSize={pageSize} showSizeChanger={false} onChange={next => setPage(next)} />,
  }
}
