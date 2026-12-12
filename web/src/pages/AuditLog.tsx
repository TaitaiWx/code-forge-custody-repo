import { Button, DataTable, FormField, Input, PageHeader, Select, SelectItem, TextLink, Toolbar } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Audit, type AuditEvent } from '../api'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import styles from './AuditLog.module.css'

const emptyQuery = { action: '', target_type: '', limit: 200 }

export default function AuditLog() {
  const t = useT()
  useDocumentTitle(t('audit.title'))
  const [draft, setDraft] = useState(emptyQuery)
  const [query, setQuery] = useState(emptyQuery)
  const [rows, setRows] = useState<AuditEvent[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  useEffect(() => {
    let current = true
    setLoading(true)
    setError('')
    Audit.list(query).then((events) => {
      if (current) setRows(events)
    }).catch((err: unknown) => {
      if (current) setError(err instanceof Error ? err.message : t('common.failed'))
    }).finally(() => { if (current) setLoading(false) })
    return () => { current = false }
  }, [query, t])

  return <section className={styles.page}>
    <PageHeader title={t('audit.title')} description={t('audit.help')} actions={
      !loading && !error && <TextLink href={Audit.exportCSV(query)}>{t('audit.exportCSV')}</TextLink>
    } />
    <Toolbar asChild>
      <form className={styles.filters} onSubmit={(event) => {
        event.preventDefault()
        setQuery({ ...draft, action: draft.action.trim() })
      }}>
        <FormField label={t('audit.action')}><Input value={draft.action} placeholder="repo.delete"
          onChange={(event) => setDraft({ ...draft, action: event.target.value })} /></FormField>
        <FormField label={t('audit.targetType')}>
          <Select aria-label={t('audit.targetType')} value={draft.target_type || 'all'}
            onChange={(value) => setDraft({ ...draft, target_type: value === 'all' ? '' : value })}>
            <SelectItem value="all">{t('audit.allTargets')}</SelectItem>
            {['org', 'repo', 'user', 'secret'].map((target) => <SelectItem key={target} value={target}>{target}</SelectItem>)}
          </Select>
        </FormField>
        <Button type="submit" variant="solid">{t('audit.refresh')}</Button>
        {(query.action || query.target_type || draft.action || draft.target_type) && <Button type="button" color="neutral" variant="ghost"
          onClick={() => { setDraft(emptyQuery); setQuery({ ...emptyQuery }) }}>{t('audit.clear')}</Button>}
      </form>
    </Toolbar>
    <DataTable<AuditEvent> aria-label={t('audit.title')} variant="striped" size="small" scroll={{ x: 760 }}
      data={rows} rowKey={(row) => row.id} loading={loading} error={error || undefined} emptyText={t('audit.empty')}
      retryLabel={t('workspace.retry')} onRetry={() => setQuery({ ...query })}
      columns={[
        { key: 'ts', header: t('audit.time'), render: (event) => <time dateTime={event.ts}>{new Date(event.ts).toLocaleString()}</time> },
        { key: 'actor_name', header: t('audit.actor'), render: (event) => event.actor_name || t('audit.system') },
        { key: 'action', header: t('audit.action'), render: (event) => <code>{event.action}</code> },
        { key: 'target', header: t('audit.target'), render: (event) => [event.target_type, event.target_name || event.target_id].filter(Boolean).join(' · ') },
        { key: 'detail', header: t('audit.detail'), render: (event) => <span className={styles.detail}>{event.detail}</span> },
      ]} />
  </section>
}
