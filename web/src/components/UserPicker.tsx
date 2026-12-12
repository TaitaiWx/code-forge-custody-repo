import { AutoComplete } from 'minerva-design'
import { useEffect, useState } from 'react'
import { UserSearch } from '../api'
import { useT } from '../i18n'

type Hit = Awaited<ReturnType<typeof UserSearch.query>>[number]

export default function UserPicker({ value, onChange, onPick, placeholder, autoFocus }: {
  value: string
  onChange: (value: string) => void
  onPick?: (user: Hit) => void
  placeholder?: string
  autoFocus?: boolean
}) {
  const t = useT()
  const [hits, setHits] = useState<Hit[]>([])
  const [loading, setLoading] = useState(false)
  const [failed, setFailed] = useState(false)
  const query = value.trim()
  useEffect(() => {
    let current = true
    setHits([])
    setFailed(false)
    setLoading(Boolean(query))
    if (!query) return
    const timer = window.setTimeout(async () => {
      try {
        const matches = await UserSearch.query(query)
        if (current) setHits(matches)
      } catch {
        if (current) setFailed(true)
      } finally {
        if (current) setLoading(false)
      }
    }, 180)
    return () => { current = false; window.clearTimeout(timer) }
  }, [query])
  const label = placeholder ?? t('userpicker.placeholder')
  return <AutoComplete value={value} onChange={onChange} loading={loading} autoHighlight
    options={hits.map((user) => ({ value: user.username, label: user.username, description: user.email }))}
    filterOption={() => true}
    inputProps={{ autoFocus, placeholder: label, 'aria-label': label, autoComplete: 'off' }}
    renderEmpty={() => failed ? t('common.failed') : t('userpicker.empty')}
    onSelect={(option) => {
      const user = hits.find((hit) => hit.username === option.value)
      if (user) onPick?.(user)
    }}
  />
}
